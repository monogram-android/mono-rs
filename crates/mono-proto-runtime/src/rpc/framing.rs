use mono_proto::transport::{
    GetFutureSaltsRequest, MsgResendReqConstructor, MsgsAckConstructor, MsgsStateReqConstructor,
    PingRequest, Vector, VectorConstructor,
};
use mono_proto_crypto::fill_random;
use mono_proto_engine::{Engine, OutboundMessage};
use mono_proto_session::{Clock, OsRandom, Snapshot};
use mono_proto_transport::{Connection, Framing, PaddedIntermediate};
use mono_proto_types::events::{UpdatePacket, UpdatePacketOrigin};

use crate::MtprotoError;
use crate::tcp::{self, ObfuscatedTcp};

use super::dc::{resolved_endpoints, resolved_same_ip_endpoints};
use super::inbound::{MAX_UNPACKED_BYTES, encode_boxed_bytes};
use super::live::LiveTransport;
use super::supervisor::is_waitable_io;
use super::timeout::{
    LAST_INBOUND_CTOR, fail_fast_idle, idle_empty_first_byte, idle_needs_liveness_probe,
    is_mid_frame, recv_wait_deadline, rpc_timeout_message,
};

#[cfg(test)]
#[path = "../../tests/unit/rpc_control_tests.rs"]
mod control_tests;

pub struct SystemClock;
impl Clock for SystemClock {
    fn unix_micros(&self) -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0)
    }
}

#[derive(Default)]
pub struct FramedInput {
    bytes: Vec<u8>,
    read_pos: usize,
    first_observed_at: Option<std::time::Instant>,
    last_observed_at: Option<std::time::Instant>,
}

impl FramedInput {
    pub(super) fn as_slice(&self) -> &[u8] {
        &self.bytes[self.read_pos..]
    }

    pub(super) fn len(&self) -> usize {
        self.bytes.len().saturating_sub(self.read_pos)
    }

    pub fn is_empty(&self) -> bool {
        self.read_pos >= self.bytes.len()
    }

    pub(super) fn record_read(&mut self, bytes: &[u8], observed_at: std::time::Instant) {
        if self.is_empty() {
            self.bytes.clear();
            self.read_pos = 0;
            self.first_observed_at = Some(observed_at);
        }
        self.last_observed_at = Some(observed_at);
        self.bytes.extend_from_slice(bytes);
    }

    fn consume(&mut self, count: usize) -> Option<std::time::Instant> {
        let first = self.first_observed_at;
        self.read_pos = self.read_pos.saturating_add(count).min(self.bytes.len());
        if self.read_pos >= self.bytes.len() {
            self.bytes.clear();
            self.read_pos = 0;
            self.first_observed_at = None;
        } else {
            if self.read_pos >= 32 * 1024 {
                self.bytes.drain(..self.read_pos);
                self.read_pos = 0;
            }
            // Reads only occur while the first frame is incomplete. Anything
            // left after that frame came entirely from the last successful read.
            self.first_observed_at = self.last_observed_at;
        }
        first
    }
}

#[derive(Debug)]
pub struct ReceivedFrame {
    pub payload: Vec<u8>,
    pub first_observed_at: Option<std::time::Instant>,
}

pub fn make_padding(body_len: usize) -> Result<Vec<u8>, MtprotoError> {
    // 32 + body + padding must be % 16 == 0, padding in 12..=1024.
    let mut pad_len = 12;
    while !(32 + body_len + pad_len).is_multiple_of(16) {
        pad_len += 1;
    }
    let mut padding = vec![0_u8; pad_len];
    fill_random(&mut padding).map_err(|e| MtprotoError::Message(e.to_string()))?;
    Ok(padding)
}

pub fn send_framed(
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    payload: &[u8],
) -> Result<(), MtprotoError> {
    let packet = framing
        .encode(payload)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    conn.send(&packet)
        .map_err(|e| MtprotoError::Message(e.to_string()))
}

fn consume_control(payload: &[u8]) -> Result<bool, MtprotoError> {
    match mono_proto_transport::payload_control(payload) {
        Some(mono_proto_transport::Control::QuickAck(_)) => Ok(true),
        Some(mono_proto_transport::Control::TransportError(code)) => Err(MtprotoError::Message(
            format!("MTProto transport error {code}"),
        )),
        None => Ok(false),
    }
}

pub fn try_decode_complete(
    framing: &mut PaddedIntermediate,
    input: &mut FramedInput,
) -> Result<Option<ReceivedFrame>, MtprotoError> {
    for _ in 0..256 {
        match framing.decode(input.as_slice()) {
            Ok(packet) => {
                let consumed = packet.consumed;
                let payload = packet.payload;
                let first_observed_at = input.consume(consumed);
                if !consume_control(&payload)? {
                    return Ok(Some(ReceivedFrame {
                        payload,
                        first_observed_at,
                    }));
                }
            }
            Err(mono_proto_transport::Error::Incomplete { .. }) => return Ok(None),
            Err(e) => return Err(MtprotoError::Message(e.to_string())),
        }
    }
    Err(MtprotoError::Message("MTProto control frame limit".into()))
}

pub fn recv_framed(
    conn: &mut crate::tcp::ObfuscatedTcp,
    framing: &mut PaddedIntermediate,
    input: &mut FramedInput,
    received: &mut usize,
    attempt_deadline: std::time::Instant,
    overall_deadline: std::time::Instant,
    reused: bool,
    idle_wait_ms: u64,
    recv_buf: &mut Vec<u8>,
) -> Result<ReceivedFrame, MtprotoError> {
    let mut controls = 0;
    loop {
        // Decode before the deadline check. A blocking recv can return a complete
        // padded-intermediate frame after the attempt clock; timing out first is
        // `recv=2880 needed=4 prefix=488 last_ctor=0x0` (never decrypted).
        match framing.decode(input.as_slice()) {
            Ok(packet) => {
                let consumed = packet.consumed;
                let payload = packet.payload;
                let first_observed_at = input.consume(consumed);
                if consume_control(&payload)? {
                    controls += 1;
                    if controls >= 256 || std::time::Instant::now() >= overall_deadline {
                        return Err(MtprotoError::Message("MTProto control frame limit".into()));
                    }
                    continue;
                }
                return Ok(ReceivedFrame {
                    payload,
                    first_observed_at,
                });
            }
            Err(mono_proto_transport::Error::Incomplete {
                needed: n,
                available: a,
            }) => {
                let needed = n;
                let available = a;
                if std::time::Instant::now()
                    > recv_wait_deadline(attempt_deadline, overall_deadline, needed, available)
                {
                    return Err(MtprotoError::Message(rpc_timeout_message(
                        *received,
                        input.as_slice(),
                        needed,
                        available,
                    )));
                }
                let now = std::time::Instant::now();
                let last_ctor = LAST_INBOUND_CTOR.with(|c| c.get());
                let wait_ms = if fail_fast_idle(reused, *received, needed, available, last_ctor) {
                    500
                } else if idle_empty_first_byte(*received, needed, available)
                    || idle_needs_liveness_probe(*received, needed, available, last_ctor)
                {
                    idle_wait_ms
                } else if is_mid_frame(needed, available) {
                    overall_deadline.saturating_duration_since(now).as_millis() as u64
                } else {
                    attempt_deadline.saturating_duration_since(now).as_millis() as u64
                };
                let strict_ms = crate::rpc_timeout::reuse_remaining_ms()?;
                conn.set_io_timeout_ms(strict_ms.unwrap_or_else(|| wait_ms.max(50)));
                let n = match conn.receive(recv_buf) {
                    Ok(n) => n,
                    Err(e) if is_waitable_io(&e.to_string()) => {
                        let last_ctor = LAST_INBOUND_CTOR.with(|c| c.get());
                        if strict_ms.is_some()
                            || fail_fast_idle(reused, *received, needed, available, last_ctor)
                            || idle_empty_first_byte(*received, needed, available)
                            || idle_needs_liveness_probe(*received, needed, available, last_ctor)
                        {
                            return Err(MtprotoError::Message(rpc_timeout_message(
                                *received,
                                input.as_slice(),
                                needed,
                                available,
                            )));
                        }
                        continue;
                    }
                    Err(e) => return Err(MtprotoError::Message(e.to_string())),
                };
                if n == 0 {
                    return Err(MtprotoError::Message(format!(
                        "connection closed recv={received}"
                    )));
                }
                *received = received.saturating_add(n);
                input.record_read(&recv_buf[..n], std::time::Instant::now());
            }
            Err(e) => return Err(MtprotoError::Message(e.to_string())),
        }
    }
}

pub fn open_transport_skip(
    snapshot: &Snapshot,
    skip: usize,
    connect_secs: u64,
) -> Result<
    (
        ObfuscatedTcp,
        PaddedIntermediate,
        std::borrow::Cow<'static, str>,
    ),
    MtprotoError,
> {
    let addrs = if snapshot.auth_key.as_ref().map(|k| k.len()) == Some(256) {
        resolved_same_ip_endpoints(snapshot.dc_id)
    } else {
        resolved_endpoints(snapshot.dc_id)
    };
    let addrs = crate::connection::route_hints::order_endpoints(snapshot.dc_id, addrs);
    let len = addrs.len();
    if len == 0 {
        return Err(MtprotoError::Message("no DC endpoints".into()));
    }
    let addr = addrs[skip % len].clone();
    let secret = crate::dns_endpoints::secret_for(snapshot.dc_id, addr.as_ref());
    let conn = if let Some(secret) = secret {
        tcp::connect_obfuscated_timeout_obf(
            addr.as_ref(),
            connect_secs,
            Some(snapshot.dc_id as i16),
            Some(&secret),
        )
    } else {
        tcp::connect_obfuscated_timeout_obf(
            addr.as_ref(),
            connect_secs,
            Some(snapshot.dc_id as i16),
            None,
        )
    }
    .map_err(|e| {
        crate::connection::route_hints::record_failure(snapshot.dc_id, addr.as_ref());
        MtprotoError::Message(format!("connection open failed: {e} via {addr}"))
    })?;
    Ok((conn, PaddedIntermediate::default(), addr))
}

pub fn open_live(
    dc_id: i32,
    snapshot: &Snapshot,
    timeout_secs: u64,
    skip: usize,
) -> Result<LiveTransport, MtprotoError> {
    let (mut conn, framing, endpoint) = open_transport_skip(snapshot, skip, timeout_secs)?;
    conn.set_io_timeout(timeout_secs);
    Ok(LiveTransport {
        ping_sent: None,
        updates_caught_up_at: None,
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id,
        endpoint: endpoint.into_owned(),
        conn,
        framing,
        input: Default::default(),
        recv_buf: vec![0_u8; 64 * 1024],
        last_io: std::time::Instant::now(),
    })
}

pub fn queue_update(
    transport: &mut LiveTransport,
    body: Vec<u8>,
    origin: UpdatePacketOrigin,
) -> Result<(), MtprotoError> {
    if transport.updates.len() >= 256
        || transport.updates_bytes.saturating_add(body.len()) > MAX_UNPACKED_BYTES
    {
        return Err(MtprotoError::Message(
            "updates queue overflow; recovery required".into(),
        ));
    }
    transport.updates_bytes += body.len();
    transport.updates.push(UpdatePacket { body, origin });
    Ok(())
}

pub fn queue_authenticated_update(
    transport: &mut LiveTransport,
    body: Vec<u8>,
    copied: bool,
    first_observed_at: Option<std::time::Instant>,
) -> Result<(), MtprotoError> {
    queue_update(
        transport,
        body,
        if copied {
            UpdatePacketOrigin::Retransmitted
        } else {
            UpdatePacketOrigin::AuthenticatedUnsolicited {
                authenticated_at: std::time::Instant::now(),
                first_observed_at,
            }
        },
    )
}

/// Read a subscribed socket without issuing another getDifference. It does not
/// use RPC's fail-fast reused-socket policy: a quiet subscribed socket is
/// expected, so it can wait for a bounded idle window before yielding. The

pub fn open_live_addr(
    dc_id: i32,
    addr: &str,
    secret: Option<&[u8]>,
    timeout_secs: u64,
) -> Result<LiveTransport, MtprotoError> {
    let mut conn =
        tcp::connect_obfuscated_timeout_obf(addr, timeout_secs, Some(dc_id as i16), secret)
            .map_err(|e| {
                crate::connection::route_hints::record_failure(dc_id, addr);
                MtprotoError::Message(format!("connection open failed: {e} via {addr}"))
            })?;
    conn.set_io_timeout(timeout_secs);
    Ok(LiveTransport {
        ping_sent: None,
        updates_caught_up_at: None,
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id,
        endpoint: addr.to_owned(),
        conn,
        framing: PaddedIntermediate::default(),
        input: Default::default(),
        recv_buf: vec![0_u8; 64 * 1024],
        last_io: std::time::Instant::now(),
    })
}

/// Content-unrelated ping. Does not start the server disconnect timer.
/// `ping_delay_disconnect` is omitted: without a background pinger it would
/// close a parked TCP after disconnect_delay (docs: 75s if pinging every 60s).
/// https://core.telegram.org/mtproto/service_messages#ping-messages-ping-pong
/// https://core.telegram.org/mtproto/service_messages_about_messages
/// A status notification does not deliver its answer. Never acknowledge unseen data.
pub fn detailed_answer_request(
    snapshot: &mut Snapshot,
    answer_msg_id: i64,
) -> Result<Option<Vec<u8>>, MtprotoError> {
    if snapshot.received_message_ids.contains_key(&answer_msg_id) {
        snapshot
            .acknowledge(answer_msg_id)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        return Ok(None);
    }
    let request = MsgResendReqConstructor {
        msg_ids: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![answer_msg_id],
        })),
    };
    encode_boxed_bytes(&request).map(Some)
}

pub fn recover_detailed_answer<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    transport: &mut LiveTransport,
    answer_msg_id: i64,
    clock: &SystemClock,
) -> Result<(), MtprotoError> {
    let Some(body) = detailed_answer_request(&mut engine.session, answer_msg_id)? else {
        return Ok(());
    };
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let sequence = engine
        .session
        .next_sequence(false)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let outbound = OutboundMessage {
        message_id,
        sequence,
        body,
    };
    let padding = make_padding(outbound.body.len())?;
    let sealed = engine
        .seal_outbound(&outbound, &padding)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    send_framed(&mut transport.conn, &mut transport.framing, &sealed)?;
    transport.last_io = std::time::Instant::now();
    Ok(())
}

pub fn build_msgs_ack_body(ids: Vec<i64>) -> Result<Vec<u8>, MtprotoError> {
    let count = ids.len() as u32;
    let ack = MsgsAckConstructor {
        msg_ids: Box::new(Vector::Vector(VectorConstructor {
            field_0: count,
            field_1: ids,
        })),
    };
    encode_boxed_bytes(&ack)
}

pub fn encode_msg_container(messages: &[OutboundMessage]) -> Result<Vec<u8>, MtprotoError> {
    let total_payload: usize = messages.iter().map(|m| 16 + m.body.len()).sum();
    let mut buf = Vec::with_capacity(8 + total_payload);
    buf.extend_from_slice(&super::inbound::MSG_CONTAINER.to_le_bytes());
    buf.extend_from_slice(&(messages.len() as i32).to_le_bytes());
    for msg in messages {
        let len = i32::try_from(msg.body.len())
            .map_err(|_| MtprotoError::Message("msg_container item too large".into()))?;
        buf.extend_from_slice(&msg.message_id.to_le_bytes());
        buf.extend_from_slice(&msg.sequence.to_le_bytes());
        buf.extend_from_slice(&len.to_le_bytes());
        buf.extend_from_slice(&msg.body);
    }
    Ok(buf)
}

pub fn make_ping_outbound<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    clock: &SystemClock,
) -> Result<(i64, OutboundMessage), MtprotoError> {
    let mut raw = [0_u8; 8];
    fill_random(&mut raw).map_err(|e| MtprotoError::Message(e.to_string()))?;
    let ping_id = i64::from_le_bytes(raw);
    let body = encode_boxed_bytes(&PingRequest { ping_id })?;
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    remember_plaintext(engine.session.session_id, message_id, false, body.clone());
    let sequence = engine
        .session
        .next_sequence(false)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    Ok((
        ping_id,
        OutboundMessage {
            message_id,
            sequence,
            body,
        },
    ))
}

pub fn make_ping_delay_disconnect_outbound<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    clock: &SystemClock,
    disconnect_delay: i32,
) -> Result<(i64, OutboundMessage), MtprotoError> {
    let mut raw = [0_u8; 8];
    fill_random(&mut raw).map_err(|e| MtprotoError::Message(e.to_string()))?;
    let ping_id = i64::from_le_bytes(raw);
    let body = encode_boxed_bytes(&mono_proto::transport::PingDelayDisconnectRequest {
        ping_id,
        disconnect_delay,
    })?;
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    remember_plaintext(engine.session.session_id, message_id, false, body.clone());
    let sequence = engine
        .session
        .next_sequence(false)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    Ok((
        ping_id,
        OutboundMessage {
            message_id,
            sequence,
            body,
        },
    ))
}

pub fn seal_outbound_batch<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    messages: &[OutboundMessage],
    clock: &SystemClock,
) -> Result<Vec<u8>, MtprotoError> {
    if messages.len() == 1 {
        let padding = make_padding(messages[0].body.len())?;
        return engine
            .seal_outbound(&messages[0], &padding)
            .map_err(|e| MtprotoError::Message(e.to_string()));
    }
    let container_body = encode_msg_container(messages)?;
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let sequence = engine
        .session
        .next_sequence(false)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let padding = make_padding(container_body.len())?;
    engine
        .seal_outbound(
            &OutboundMessage {
                message_id,
                sequence,
                body: container_body,
            },
            &padding,
        )
        .map_err(|e| MtprotoError::Message(e.to_string()))
}

pub fn send_ping<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
) -> Result<i64, MtprotoError> {
    let (ping_id, outbound) = make_ping_outbound(engine, clock)?;
    let padding = make_padding(outbound.body.len())?;
    let sealed = engine
        .seal_outbound(&outbound, &padding)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    send_framed(conn, framing, &sealed)?;
    Ok(ping_id)
}

pub fn send_state_probe<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    ids: &[i64],
    clock: &SystemClock,
) -> Result<i64, MtprotoError> {
    let body = encode_boxed_bytes(&MsgsStateReqConstructor {
        msg_ids: Box::new(Vector::Vector(VectorConstructor {
            field_0: ids.len() as u32,
            field_1: ids.to_vec(),
        })),
    })?;
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let sequence = engine
        .session
        .next_sequence(false)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let padding = make_padding(body.len())?;
    let sealed = engine
        .seal_outbound(
            &OutboundMessage {
                message_id,
                sequence,
                body,
            },
            &padding,
        )
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    send_framed(conn, framing, &sealed)?;
    Ok(message_id)
}

struct StoredPlain {
    content_related: bool,
    body: Vec<u8>,
}

struct PlaintextCache {
    sessions: std::collections::HashMap<i64, std::collections::VecDeque<(i64, StoredPlain)>>,
    order: std::collections::VecDeque<i64>,
}

static PLAINTEXT_SENT: std::sync::LazyLock<std::sync::Mutex<PlaintextCache>> =
    std::sync::LazyLock::new(|| {
        std::sync::Mutex::new(PlaintextCache {
            sessions: std::collections::HashMap::new(),
            order: std::collections::VecDeque::new(),
        })
    });

const PLAINTEXT_CAP: usize = 64;
const MAX_PLAINTEXT_SESSIONS: usize = 32;

pub fn remember_plaintext(session_id: i64, message_id: i64, content_related: bool, body: Vec<u8>) {
    let mut cache = PLAINTEXT_SENT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let is_new = !cache.sessions.contains_key(&session_id);
    if is_new {
        while cache.order.len() >= MAX_PLAINTEXT_SESSIONS {
            if let Some(evicted) = cache.order.pop_front() {
                cache.sessions.remove(&evicted);
            }
        }
        cache.order.push_back(session_id);
    }
    let queue = cache.sessions.entry(session_id).or_default();
    queue.push_back((
        message_id,
        StoredPlain {
            content_related,
            body,
        },
    ));
    while queue.len() > PLAINTEXT_CAP {
        queue.pop_front();
    }
}

pub fn forget_plaintext_session(session_id: i64) {
    let mut cache = PLAINTEXT_SENT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    if cache.sessions.remove(&session_id).is_some() {
        cache.order.retain(|id| *id != session_id);
    }
}

pub fn replay_plaintext(session_id: i64, message_id: i64) -> Option<(bool, Vec<u8>)> {
    PLAINTEXT_SENT
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .sessions
        .get(&session_id)?
        .iter()
        .find(|(id, _)| *id == message_id)
        .map(|(_, stored)| (stored.content_related, stored.body.clone()))
}

pub fn resend_plaintext<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
    bad_msg_id: i64,
) -> Result<bool, MtprotoError> {
    let session_id = engine.session.session_id;
    let Some((content_related, body)) = replay_plaintext(session_id, bad_msg_id) else {
        return Ok(false);
    };
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let sequence = engine
        .session
        .next_sequence(content_related)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    remember_plaintext(session_id, message_id, content_related, body.clone());
    let outbound = OutboundMessage {
        message_id,
        sequence,
        body,
    };
    let padding = make_padding(outbound.body.len())?;
    let sealed = engine
        .seal_outbound(&outbound, &padding)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    send_framed(conn, framing, &sealed)?;
    Ok(true)
}

pub fn send_future_salts<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
) -> Result<i64, MtprotoError> {
    let body = encode_boxed_bytes(&GetFutureSaltsRequest { num: 32 })?;
    let message_id = engine
        .session
        .next_message_id(clock)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    remember_plaintext(engine.session.session_id, message_id, true, body.clone());
    let sequence = engine
        .session
        .next_sequence(true)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let outbound = OutboundMessage {
        message_id,
        sequence,
        body,
    };
    let padding = make_padding(outbound.body.len())?;
    let sealed = engine
        .seal_outbound(&outbound, &padding)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    send_framed(conn, framing, &sealed)?;
    Ok(message_id)
}

pub fn flush_acks<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
) -> Result<(), MtprotoError> {
    prefetch_future_salts(engine, conn, framing, clock)?;
    loop {
        let ids = engine.session.take_acknowledgements(64);
        if ids.is_empty() {
            return Ok(());
        }
        let retry_ids = ids.clone();
        let body = build_msgs_ack_body(ids)?;
        let message_id = engine
            .session
            .next_message_id(clock)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        remember_plaintext(engine.session.session_id, message_id, false, body.clone());
        let sequence = engine
            .session
            .next_sequence(false)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        let outbound = OutboundMessage {
            message_id,
            sequence,
            body,
        };
        let padding = make_padding(outbound.body.len())?;
        let sealed = engine
            .seal_outbound(&outbound, &padding)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        if let Err(error) = send_framed(conn, framing, &sealed) {
            for id in retry_ids {
                let _ = engine.session.acknowledge(id);
            }
            return Err(error);
        }
    }
}

pub fn flush_outbound_with_acks<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
    mut messages: Vec<OutboundMessage>,
    pack_container: bool,
    force_acks: bool,
) -> Result<Vec<(i64, Vec<u8>)>, MtprotoError> {
    prefetch_future_salts(engine, conn, framing, clock)?;
    let should_attach_acks = !messages.is_empty()
        || force_acks
        || engine.session.pending_acknowledgements.len() >= 16;
    let mut ack_retry_ids = Vec::new();
    if should_attach_acks && !engine.session.pending_acknowledgements.is_empty() {
        let ids = engine.session.take_acknowledgements(64);
        if !ids.is_empty() {
            ack_retry_ids = ids.clone();
            let ack_body = build_msgs_ack_body(ids)?;
            let message_id = engine
                .session
                .next_message_id(clock)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            remember_plaintext(engine.session.session_id, message_id, false, ack_body.clone());
            let sequence = engine
                .session
                .next_sequence(false)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            messages.push(OutboundMessage {
                message_id,
                sequence,
                body: ack_body,
            });
        }
    }
    if messages.is_empty() {
        return Ok(Vec::new());
    }
    let mut sent_records = Vec::with_capacity(messages.len());
    if pack_container && messages.len() > 1 {
        let mut idx = 0;
        while idx < messages.len() {
            let mut batch_bytes = 0usize;
            let start = idx;
            while idx < messages.len()
                && (idx - start) < 64
                && (idx == start || batch_bytes + 16 + messages[idx].body.len() <= 512 * 1024)
            {
                batch_bytes += 16 + messages[idx].body.len();
                idx += 1;
            }
            let slice = &messages[start..idx];
            let sealed = seal_outbound_batch(engine, slice, clock)?;
            if let Err(error) = send_framed(conn, framing, &sealed) {
                for id in ack_retry_ids {
                    let _ = engine.session.acknowledge(id);
                }
                return Err(error);
            }
            for m in slice {
                sent_records.push((m.message_id, m.body.clone()));
            }
        }
    } else {
        for m in messages {
            let padding = make_padding(m.body.len())?;
            let sealed = engine
                .seal_outbound(&m, &padding)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            if let Err(error) = send_framed(conn, framing, &sealed) {
                for id in ack_retry_ids {
                    let _ = engine.session.acknowledge(id);
                }
                return Err(error);
            }
            sent_records.push((m.message_id, m.body));
        }
    }
    Ok(sent_records)
}

fn prefetch_future_salts<P: mono_proto_engine::RetryPolicy>(
    engine: &mut Engine<P>,
    conn: &mut dyn Connection,
    framing: &mut PaddedIntermediate,
    clock: &SystemClock,
) -> Result<(), MtprotoError> {
    let now = (clock.unix_micros() / 1_000_000) as i32;
    super::salts::apply_preferred_salt(&mut engine.session, now);
    if !super::salts::should_prefetch(engine.session.session_id, now) {
        return Ok(());
    }
    send_future_salts(engine, conn, framing, clock)?;
    super::salts::mark_requested(engine.session.session_id, now);
    Ok(())
}

pub fn bad_msg_should_reconnect(error_code: i32) -> bool {
    matches!(error_code, 17 | 18 | 19 | 32 | 33 | 64)
}

pub fn recreate_session_after_bad_message(snapshot: &mut Snapshot) -> Result<(), MtprotoError> {
    forget_plaintext_session(snapshot.session_id);
    let fresh = Snapshot::new(snapshot.dc_id, &mut OsRandom)
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    snapshot.session_id = fresh.session_id;
    snapshot.last_message_id = 0;
    snapshot.content_sequence = 0;
    snapshot.pending_acknowledgements.clear();
    snapshot.received_message_ids.clear();
    snapshot.reconnect = Default::default();
    Ok(())
}

pub fn repair_clock_from_server_msg_id(
    snapshot: &mut Snapshot,
    server_msg_id: i64,
    clock: &SystemClock,
) {
    snapshot.time_offset_micros = snapshot
        .time_offset_micros
        .saturating_add(clock_delta_micros(
            server_msg_id,
            clock.unix_micros(),
            snapshot.time_offset_micros,
        ));
}

pub fn clock_delta_micros(server_msg_id: i64, local_micros: i64, current_offset: i64) -> i64 {
    let server_seconds = server_msg_id >> 32;
    let local_seconds = local_micros
        .saturating_add(current_offset)
        .div_euclid(1_000_000);
    server_seconds.saturating_sub(local_seconds) * 1_000_000
}

#[cfg(test)]
#[path = "../../tests/unit/rpc_framing_plaintext_tests.rs"]
mod plaintext_tests;
