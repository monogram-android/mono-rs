//! Multiplexed non-blocking MTProto session actor over `mio`.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use crate::{HashMap, HashMapExt};
use std::io::{ErrorKind, Read, Write};
use std::net::TcpStream as StdTcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use mio::net::TcpStream as MioTcpStream;
use mio::{Events, Interest, Poll, Token, Waker};
use mono_proto_engine::{Engine, ExponentialBackoff, OutboundMessage};
use mono_proto_session::{Clock, ReceivedMessageResult, Snapshot};
use mono_proto_transport::{Framing, ObfuscatedStream, PaddedIntermediate};
use mono_proto_types::events::{UpdatePacket, UpdatePacketOrigin};
use parking_lot::{Condvar, Mutex};

use crate::MtprotoError;

use super::framing::{
    FramedInput, SystemClock, bad_msg_should_reconnect, build_msgs_ack_body,
    detailed_answer_request, forget_plaintext_session, make_ping_delay_disconnect_outbound,
    recreate_session_after_bad_message, remember_plaintext, seal_outbound_batch,
};
use super::inbound::{
    InboundEvent, MAX_UNPACKED_BYTES, apply_new_session_salt, map_rpc_error, parse_authenticated,
    should_process_inbound,
};
use super::invoke::{RawMethod, RpcRetryPolicy, take_salt_resend};
use super::live::LiveTransport;
use super::main_policy::ACK_DELAY;
use super::timeout::trim_padded_mtproto_packet;

const SOCKET_TOKEN: Token = Token(0);
const WAKER_TOKEN: Token = Token(1);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(60);
const KEEPALIVE_DISCONNECT_DELAY_SECS: i32 = 75;
const KEEPALIVE_RESPONSE_TIMEOUT: Duration = Duration::from_secs(20);
const ACK_COALESCE_THRESHOLD: usize = 16;
const MAX_MUX_QUEUE_COUNT: usize = 256;
const MAX_MUX_QUEUE_BYTES: usize = 16 * 1024 * 1024;
const RESERVED_INTERACTIVE_SLOTS: usize = 16;

struct ReplySlot {
    result: Mutex<Option<Result<(Vec<u8>, Snapshot), MtprotoError>>>,
    wake: Arc<Condvar>,
}

impl ReplySlot {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            result: Mutex::new(None),
            wake: Arc::new(Condvar::new()),
        })
    }

    fn resolve(&self, outcome: Result<(Vec<u8>, Snapshot), MtprotoError>) {
        let mut guard = self.result.lock();
        if guard.is_none() {
            *guard = Some(outcome);
            self.wake.notify_all();
        }
    }

    fn wait(&self, deadline: Instant) -> Result<(Vec<u8>, Snapshot), MtprotoError> {
        let _cancel_wake = crate::request_control::wake_condvar_on_request_change(&self.wake);
        let mut guard = self.result.lock();
        loop {
            if let Some(outcome) = guard.take() {
                return outcome;
            }
            crate::request_control::check().map_err(|e| MtprotoError::Message(e.to_string()))?;
            if Instant::now() >= deadline {
                return Err(MtprotoError::Message("RPC timeout".into()));
            }
            let _ = self.wake.wait_until(&mut guard, deadline);
        }
    }
}

struct PendingMuxRequest {
    message_id: i64,
    media_rpc: Option<u32>,
    reply: Arc<ReplySlot>,
    sent_at: Instant,
    deadline: Instant,
}

enum MuxCommand {
    Submit {
        body: Vec<u8>,
        class: crate::request_class::RequestClass,
        media_rpc: Option<u32>,
        deadline: Instant,
        reply: Arc<ReplySlot>,
    },
    SetCaughtUp(Option<Instant>),
    Shutdown,
}

impl MuxCommand {
    fn payload_bytes(&self) -> usize {
        match self {
            MuxCommand::Submit { body, .. } => body.len(),
            MuxCommand::SetCaughtUp(_) | MuxCommand::Shutdown => 0,
        }
    }

    fn sort_priority(&self) -> u8 {
        match self {
            MuxCommand::Shutdown => 0,
            MuxCommand::SetCaughtUp(_) => 1,
            MuxCommand::Submit { class, .. } => 2 + class.priority(),
        }
    }
}

#[derive(Default)]
struct MuxQueueInner {
    commands: Vec<MuxCommand>,
    bytes: usize,
    closed: bool,
}

struct MuxCommandQueue {
    inner: Mutex<MuxQueueInner>,
}

impl MuxCommandQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(MuxQueueInner::default()),
        })
    }

    fn push_control(&self, cmd: MuxCommand) {
        let mut guard = self.inner.lock();
        if matches!(cmd, MuxCommand::Shutdown) {
            guard.closed = true;
        }
        guard.bytes = guard.bytes.saturating_add(cmd.payload_bytes());
        guard.commands.push(cmd);
    }

    fn try_submit(
        &self,
        body: Vec<u8>,
        class: crate::request_class::RequestClass,
        media_rpc: Option<u32>,
        deadline: Instant,
        reply: Arc<ReplySlot>,
    ) -> Result<(), MtprotoError> {
        let is_background = matches!(
            class,
            crate::request_class::RequestClass::BackgroundRead
                | crate::request_class::RequestClass::BackgroundMedia
        );
        let len = body.len();
        let mut guard = self.inner.lock();
        if guard.closed {
            return Err(MtprotoError::Message("connection closed".into()));
        }
        let max_count = if is_background {
            MAX_MUX_QUEUE_COUNT - RESERVED_INTERACTIVE_SLOTS
        } else {
            MAX_MUX_QUEUE_COUNT
        };
        let max_bytes = if is_background {
            MAX_MUX_QUEUE_BYTES
        } else {
            MAX_MUX_QUEUE_BYTES * 2
        };
        if guard.commands.len() >= max_count || guard.bytes.saturating_add(len) > max_bytes {
            return Err(MtprotoError::Message("session mux queue saturated".into()));
        }
        guard.bytes = guard.bytes.saturating_add(len);
        guard.commands.push(MuxCommand::Submit {
            body,
            class,
            media_rpc,
            deadline,
            reply,
        });
        Ok(())
    }

    fn drain_batch(&self) -> Vec<MuxCommand> {
        let mut guard = self.inner.lock();
        if guard.commands.is_empty() {
            return Vec::new();
        }
        guard.bytes = 0;
        let mut batch = std::mem::take(&mut guard.commands);
        if batch.len() > 1 {
            batch.sort_by_key(MuxCommand::sort_priority);
        }
        batch
    }
}

struct MuxUpdatesInner {
    packets: Vec<UpdatePacket>,
    bytes: usize,
    snapshot: Snapshot,
    updates_caught_up_at: Option<Instant>,
    closed_error: Option<String>,
}

struct MuxUpdatesShared {
    inner: Mutex<MuxUpdatesInner>,
    wake: Arc<Condvar>,
}

struct MuxInner {
    queue: Arc<MuxCommandQueue>,
    waker: Arc<Waker>,
    dc_id: i32,
    endpoint: String,
    auth_key: Option<Vec<u8>>,
    readiness_socket: Arc<StdTcpStream>,
    dead: Arc<AtomicBool>,
    updates: Arc<MuxUpdatesShared>,
}

#[derive(Clone)]
pub struct SessionMux {
    inner: Arc<MuxInner>,
}

impl Drop for MuxInner {
    fn drop(&mut self) {
        self.dead.store(true, Ordering::Release);
        self.queue.push_control(MuxCommand::Shutdown);
        let _ = self.waker.wake();
    }
}

impl SessionMux {
    pub fn try_from_live(
        transport: LiveTransport,
        snapshot: &Snapshot,
    ) -> Result<Self, Box<Option<LiveTransport>>> {
        let Ok(poll) = Poll::new() else {
            return Err(Box::new(Some(transport)));
        };
        let Ok(waker) = Waker::new(poll.registry(), WAKER_TOKEN) else {
            return Err(Box::new(Some(transport)));
        };
        let waker = Arc::new(waker);

        let LiveTransport {
            ping_sent,
            updates_caught_up_at,
            updates,
            updates_bytes,
            dc_id,
            endpoint,
            conn,
            framing,
            input,
            recv_buf,
            last_io,
        } = transport;

        let (std_stream, readiness_socket, obf, connection_id) = match conn.try_into_mux_parts() {
            Ok(parts) => parts,
            Err(conn) => {
                return Err(Box::new(Some(LiveTransport {
                    ping_sent,
                    updates_caught_up_at,
                    updates,
                    updates_bytes,
                    dc_id,
                    endpoint,
                    conn,
                    framing,
                    input,
                    recv_buf,
                    last_io,
                })));
            }
        };
        if std_stream.set_nonblocking(true).is_err() {
            let _ = readiness_socket.shutdown(std::net::Shutdown::Both);
            return Err(Box::new(None));
        }
        let mut mio_stream = MioTcpStream::from_std(std_stream);
        if poll
            .registry()
            .register(&mut mio_stream, SOCKET_TOKEN, Interest::READABLE)
            .is_err()
        {
            let _ = readiness_socket.shutdown(std::net::Shutdown::Both);
            return Err(Box::new(None));
        }

        let queue = MuxCommandQueue::new();
        let dead = Arc::new(AtomicBool::new(false));
        let updates_shared = Arc::new(MuxUpdatesShared {
            inner: Mutex::new(MuxUpdatesInner {
                packets: updates,
                bytes: updates_bytes,
                snapshot: snapshot.clone(),
                updates_caught_up_at,
                closed_error: None,
            }),
            wake: Arc::new(Condvar::new()),
        });
        let mux = Self {
            inner: Arc::new(MuxInner {
                queue: Arc::clone(&queue),
                waker: Arc::clone(&waker),
                dc_id,
                endpoint: endpoint.clone(),
                auth_key: snapshot.auth_key.clone(),
                readiness_socket: Arc::clone(&readiness_socket),
                dead: Arc::clone(&dead),
                updates: Arc::clone(&updates_shared),
            }),
        };

        let actor_snapshot = snapshot.clone();
        let actor_dead = Arc::clone(&dead);
        let actor_updates = Arc::clone(&updates_shared);
        let actor_endpoint = endpoint;
        let actor_readiness = Arc::clone(&readiness_socket);
        let spawned = std::thread::Builder::new()
            .name("mtproto-mux".into())
            .spawn(move || {
                run_mux_loop(
                    poll,
                    mio_stream,
                    actor_readiness,
                    obf,
                    framing,
                    input,
                    recv_buf,
                    actor_snapshot,
                    dc_id,
                    actor_endpoint,
                    connection_id,
                    last_io,
                    ping_sent,
                    updates_caught_up_at,
                    queue,
                    actor_dead,
                    actor_updates,
                );
            });
        if spawned.is_err() {
            dead.store(true, Ordering::Release);
            let _ = readiness_socket.shutdown(std::net::Shutdown::Both);
            return Err(Box::new(None));
        }
        Ok(mux)
    }

    pub fn dc_id(&self) -> i32 {
        self.inner.dc_id
    }

    pub fn auth_key(&self) -> Option<&[u8]> {
        self.inner.auth_key.as_deref()
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    pub fn is_dead(&self) -> bool {
        self.inner.dead.load(Ordering::Acquire)
    }

    pub fn readiness_socket(&self) -> Arc<StdTcpStream> {
        Arc::clone(&self.inner.readiness_socket)
    }

    pub fn has_buffered_updates(&self) -> bool {
        !self.inner.updates.inner.lock().packets.is_empty()
    }

    pub fn updates_caught_up_at(&self) -> Option<Instant> {
        self.inner.updates.inner.lock().updates_caught_up_at
    }

    pub fn set_updates_caught_up_at(&self, at: Option<Instant>) {
        self.inner.updates.inner.lock().updates_caught_up_at = at;
        self.inner.queue.push_control(MuxCommand::SetCaughtUp(at));
        let _ = self.inner.waker.wake();
    }

    pub fn snapshot(&self) -> Snapshot {
        self.inner.updates.inner.lock().snapshot.clone()
    }

    /// Buffers an RPC response's updates for the update lane, like `queue_update` on a live transport.
    pub fn queue_rpc_updates(&self, body: Vec<u8>) -> Result<(), MtprotoError> {
        let mut guard = self.inner.updates.inner.lock();
        if guard.packets.len() >= 256 || guard.bytes.saturating_add(body.len()) > MAX_UNPACKED_BYTES
        {
            return Err(MtprotoError::Message(
                "updates queue overflow; recovery required".into(),
            ));
        }
        guard.bytes += body.len();
        guard.packets.push(UpdatePacket {
            body,
            origin: UpdatePacketOrigin::RpcResponse,
        });
        self.inner.updates.wake.notify_all();
        Ok(())
    }

    pub fn invoke(
        &self,
        body: Vec<u8>,
        timeout: Duration,
        media_rpc: Option<u32>,
    ) -> Result<(Vec<u8>, Snapshot), MtprotoError> {
        if self.is_dead() {
            let reason = self
                .inner
                .updates
                .inner
                .lock()
                .closed_error
                .clone()
                .unwrap_or_else(|| "connection closed".into());
            return Err(MtprotoError::Message(reason));
        }
        let reply = ReplySlot::new();
        let deadline = Instant::now() + timeout;
        let class = crate::request_class::current_class();
        self.inner.queue.try_submit(
            body,
            class,
            media_rpc,
            deadline,
            Arc::clone(&reply),
        )?;
        let _ = self.inner.waker.wake();
        reply.wait(deadline)
    }

    pub fn take_updates(&self, wait: Duration) -> Result<(Vec<UpdatePacket>, Snapshot), MtprotoError> {
        let _cancel_wake =
            crate::request_control::wake_condvar_on_request_change(&self.inner.updates.wake);
        let deadline = Instant::now() + wait;
        let mut guard = self.inner.updates.inner.lock();
        loop {
            if !guard.packets.is_empty() {
                let packets = std::mem::take(&mut guard.packets);
                guard.bytes = 0;
                let snap = guard.snapshot.clone();
                return Ok((packets, snap));
            }
            if let Some(err) = &guard.closed_error {
                return Err(MtprotoError::Message(err.clone()));
            }
            if crate::request_control::check().is_err() || Instant::now() >= deadline {
                return Ok((Vec::new(), guard.snapshot.clone()));
            }
            let _ = self.inner.updates.wake.wait_until(&mut guard, deadline);
        }
    }

    pub fn shutdown(&self) {
        self.inner.dead.store(true, Ordering::Release);
        self.inner.queue.push_control(MuxCommand::Shutdown);
        let _ = self.inner.waker.wake();
        let _ = self.inner.readiness_socket.shutdown(std::net::Shutdown::Both);
    }
}

thread_local! {
    static ACTIVE_MUX: RefCell<Option<SessionMux>> = const { RefCell::new(None) };
}

pub fn with_session_mux<T>(mux: Option<&SessionMux>, body: impl FnOnce() -> T) -> T {
    struct Restore(Option<SessionMux>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ACTIVE_MUX.with(|cell| cell.replace(self.0.take()));
        }
    }
    let _restore = Restore(ACTIVE_MUX.with(|cell| cell.replace(mux.cloned())));
    body()
}

pub fn current_session_mux() -> Option<SessionMux> {
    ACTIVE_MUX.with(|cell| cell.borrow().clone())
}

static MUX_POLICY: LazyLock<RpcRetryPolicy> = LazyLock::new(|| RpcRetryPolicy {
    replay_safe: false,
    backoff: ExponentialBackoff {
        timeout_micros: 20_000_000,
        initial_delay_micros: 0,
        max_attempts: 1,
    },
});

struct MuxActor {
    socket: MioTcpStream,
    readiness_socket: Arc<StdTcpStream>,
    obf: ObfuscatedStream,
    framing: PaddedIntermediate,
    input: FramedInput,
    recv_buf: Vec<u8>,
    engine: Engine<RpcRetryPolicy>,
    clock: SystemClock,
    dc_id: i32,
    endpoint: String,
    tx_queue: VecDeque<u8>,
    pending: HashMap<i64, PendingMuxRequest>,
    queued_outbound: Vec<OutboundMessage>,
    sent_for_clock: BTreeMap<i64, Instant>,
    last_io: Instant,
    next_ping_at: Instant,
    ping_inflight: Option<(i64, Instant)>,
    ack_deadline: Option<Instant>,
    updates: Arc<MuxUpdatesShared>,
    updates_caught_up_at: Option<Instant>,
}

impl MuxActor {
    fn sync_snapshot(&self) {
        self.updates.inner.lock().snapshot = self.engine.session.clone();
    }

    fn flush_outbound(&mut self, include_acks: bool) -> Result<(), MtprotoError> {
        let now = Instant::now();
        let mut messages = std::mem::take(&mut self.queued_outbound);
        let should_attach_acks = !messages.is_empty()
            || include_acks
            || self.engine.session.pending_acknowledgements.len() >= ACK_COALESCE_THRESHOLD
            || self.ack_deadline.is_some_and(|due| now >= due);
        if should_attach_acks && !self.engine.session.pending_acknowledgements.is_empty() {
            let ids = self.engine.session.take_acknowledgements(64);
            if !ids.is_empty() {
                let body = build_msgs_ack_body(ids)?;
                let message_id = self
                    .engine
                    .session
                    .next_message_id(&self.clock)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                remember_plaintext(self.engine.session.session_id, message_id, false, body.clone());
                let sequence = self
                    .engine
                    .session
                    .next_sequence(false)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                messages.push(OutboundMessage {
                    message_id,
                    sequence,
                    body,
                });
            }
            if self.engine.session.pending_acknowledgements.is_empty() {
                self.ack_deadline = None;
            }
        }
        if messages.is_empty() {
            return Ok(());
        }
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
            let sealed = seal_outbound_batch(&mut self.engine, slice, &self.clock)?;
            let mut framed = self
                .framing
                .encode(&sealed)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            self.obf.encrypt(&mut framed);
            self.tx_queue.extend(framed);
        }
        self.last_io = now;
        self.next_ping_at = now + KEEPALIVE_INTERVAL;
        self.write_tx()
    }

    fn write_tx(&mut self) -> Result<(), MtprotoError> {
        while !self.tx_queue.is_empty() {
            let (front, _) = self.tx_queue.as_slices();
            let slice = if front.is_empty() {
                self.tx_queue.make_contiguous();
                self.tx_queue.as_slices().0
            } else {
                front
            };
            match self.socket.write(slice) {
                Ok(0) => return Err(MtprotoError::Message("connection closed on write".into())),
                Ok(n) => {
                    self.tx_queue.drain(..n);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(MtprotoError::Message(format!("mux write: {err}"))),
            }
        }
        Ok(())
    }

    fn read_rx(&mut self) -> Result<bool, MtprotoError> {
        let mut any = false;
        loop {
            match self.socket.read(&mut self.recv_buf) {
                Ok(0) => {
                    return if any {
                        Ok(true)
                    } else {
                        Err(MtprotoError::Message("connection closed".into()))
                    };
                }
                Ok(n) => {
                    any = true;
                    let now = Instant::now();
                    self.obf.decrypt(&mut self.recv_buf[..n]);
                    self.input.record_read(&self.recv_buf[..n], now);
                    self.last_io = now;
                    self.next_ping_at = now + KEEPALIVE_INTERVAL;
                    self.ping_inflight = None;
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => return Ok(any),
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(err) => return Err(MtprotoError::Message(format!("mux read: {err}"))),
            }
        }
    }

    fn process_frames(&mut self) -> Result<(), MtprotoError> {
        while let Some(frame) = super::framing::try_decode_complete(&mut self.framing, &mut self.input)? {
            let first_observed_at = frame.first_observed_at;
            let trimmed = trim_padded_mtproto_packet(&frame.payload);
            let inbound = self
                .engine
                .open_inbound(trimmed, &self.clock, true, MAX_UNPACKED_BYTES)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            if inbound.disposition == ReceivedMessageResult::InvalidTime {
                let mut corrected = false;
                if inbound.message.body.len() == 20
                    && u32::from_le_bytes(inbound.message.body[0..4].try_into().unwrap())
                        == super::inbound::BAD_MSG_NOTIFICATION
                {
                    let id = i64::from_le_bytes(inbound.message.body[4..12].try_into().unwrap());
                    let code = i32::from_le_bytes(inbound.message.body[16..20].try_into().unwrap());
                    if matches!(code, 16 | 17)
                        && self
                            .sent_for_clock
                            .get(&id)
                            .is_some_and(|t| t.elapsed() <= Duration::from_secs(300))
                    {
                        super::framing::repair_clock_from_server_msg_id(
                            &mut self.engine.session,
                            inbound.message.message_id,
                            &self.clock,
                        );
                        corrected = true;
                    }
                }
                if !corrected {
                    return Err(MtprotoError::Message(
                        "invalid inbound message time; reconnect".into(),
                    ));
                }
            }
            if !should_process_inbound(inbound.disposition) {
                continue;
            }
            let outer_id = inbound.message.message_id;
            let events = parse_authenticated(
                &inbound.message.body,
                outer_id,
                &mut self.engine.session,
                &self.clock,
            )?;
            for event in events {
                self.handle_event(event, outer_id, first_observed_at)?;
            }
        }
        if !self.engine.session.pending_acknowledgements.is_empty() && self.ack_deadline.is_none() {
            self.ack_deadline = Some(Instant::now() + ACK_DELAY);
        }
        self.sync_snapshot();
        Ok(())
    }

    fn handle_event(
        &mut self,
        event: InboundEvent,
        outer_id: i64,
        first_observed_at: Option<Instant>,
    ) -> Result<(), MtprotoError> {
        match event {
            InboundEvent::RpcResult { req_msg_id, body } => {
                if let Some(pending) = self.pending.remove(&req_msg_id) {
                    self.sent_for_clock.remove(&req_msg_id);
                    let _ = self.engine.session.acknowledge(outer_id);
                    let _ = self.engine.receive_result(req_msg_id, Vec::new(), outer_id);
                    let media_err = pending.media_rpc.map(|id| (id, map_rpc_error(&body)));
                    if let Some((id, err)) = media_err {
                        crate::api_invoke::record_media_rpc_response(id, err.as_ref());
                    }
                    let snap = self.engine.session.clone();
                    if let Some(err) = map_rpc_error(&body) {
                        self.updates.inner.lock().snapshot = snap;
                        pending.reply.resolve(Err(err));
                    } else {
                        self.updates.inner.lock().snapshot = snap.clone();
                        crate::connection::route_hints::record_success(self.dc_id, &self.endpoint);
                        pending.reply.resolve(Ok((body, snap)));
                    }
                }
            }
            InboundEvent::SaltUpdated { body } => {
                apply_new_session_salt(&mut self.engine.session, &body)?;
                if body.starts_with(&super::inbound::NEW_SESSION_CREATED.to_le_bytes()) {
                    self.updates_caught_up_at = None;
                    self.updates.inner.lock().updates_caught_up_at = None;
                }
            }
            InboundEvent::RetryableFailure { message_id } => {
                self.resend_message(message_id)?;
            }
            InboundEvent::BadMessage {
                bad_msg_id,
                error_code,
            } => {
                if self
                    .engine
                    .session
                    .apply_bad_message(error_code, bad_msg_id, outer_id)
                    .is_err()
                {
                    self.engine.session.last_message_id = 0;
                }
                if bad_msg_should_reconnect(error_code) {
                    recreate_session_after_bad_message(&mut self.engine.session)?;
                    return Err(MtprotoError::Message(format!(
                        "bad_msg_notification {error_code}"
                    )));
                }
                if matches!(error_code, 19 | 64) {
                    return Err(MtprotoError::Message(format!(
                        "bad_msg_notification {error_code}"
                    )));
                }
                self.resend_message(bad_msg_id)?;
            }
            InboundEvent::FutureSalts(windows) => {
                super::salts::store_windows(self.engine.session.session_id, &windows);
                let now = (self.clock.unix_micros() / 1_000_000) as i32;
                if let Some(salt) = super::salts::choose_salt(&windows, now) {
                    self.engine.session.server_salt = salt;
                }
            }
            InboundEvent::Pong { .. } => {
                self.ping_inflight = None;
            }
            InboundEvent::Updates { body, copied } => {
                let mut guard = self.updates.inner.lock();
                if guard.packets.len() < 256 && guard.bytes + body.len() <= MAX_UNPACKED_BYTES {
                    let origin = if copied {
                        UpdatePacketOrigin::Retransmitted
                    } else {
                        UpdatePacketOrigin::AuthenticatedUnsolicited {
                            authenticated_at: Instant::now(),
                            first_observed_at,
                        }
                    };
                    guard.bytes += body.len();
                    guard.packets.push(UpdatePacket { body, origin });
                    self.updates.wake.notify_all();
                } else {
                    return Err(MtprotoError::Message(
                        "updates queue overflow; recovery required".into(),
                    ));
                }
            }
            InboundEvent::AnswerAvailable { answer_msg_id } => {
                if let Some(body) = detailed_answer_request(&mut self.engine.session, answer_msg_id)? {
                    let message_id = self
                        .engine
                        .session
                        .next_message_id(&self.clock)
                        .map_err(|e| MtprotoError::Message(e.to_string()))?;
                    let sequence = self
                        .engine
                        .session
                        .next_sequence(false)
                        .map_err(|e| MtprotoError::Message(e.to_string()))?;
                    self.queued_outbound.push(OutboundMessage {
                        message_id,
                        sequence,
                        body,
                    });
                }
            }
            InboundEvent::MessageStatus { .. } | InboundEvent::Ignored => {}
        }
        Ok(())
    }

    fn resend_message(&mut self, old_msg_id: i64) -> Result<(), MtprotoError> {
        let resent = take_salt_resend(&mut self.engine, old_msg_id, &self.clock)?;
        if !resent.is_empty() {
            for outbound in resent {
                if let Some(mut pending) = self.pending.remove(&old_msg_id) {
                    pending.message_id = outbound.message_id;
                    pending.sent_at = Instant::now();
                    self.sent_for_clock.insert(outbound.message_id, pending.sent_at);
                    self.pending.insert(outbound.message_id, pending);
                }
                self.queued_outbound.push(outbound);
            }
            return Ok(());
        }
        if let Some((content_related, body)) =
            super::framing::replay_plaintext(self.engine.session.session_id, old_msg_id)
        {
            let message_id = self
                .engine
                .session
                .next_message_id(&self.clock)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            let sequence = self
                .engine
                .session
                .next_sequence(content_related)
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            remember_plaintext(self.engine.session.session_id, message_id, content_related, body.clone());
            if let Some(mut pending) = self.pending.remove(&old_msg_id) {
                pending.message_id = message_id;
                pending.sent_at = Instant::now();
                self.sent_for_clock.insert(message_id, pending.sent_at);
                self.pending.insert(message_id, pending);
            }
            self.queued_outbound.push(OutboundMessage {
                message_id,
                sequence,
                body,
            });
        }
        Ok(())
    }

    fn submit_rpc(
        &mut self,
        body: Vec<u8>,
        media_rpc: Option<u32>,
        deadline: Instant,
        reply: Arc<ReplySlot>,
    ) -> Result<(), MtprotoError> {
        let method = RawMethod { body };
        let handle = self
            .engine
            .invoke(&method, &self.clock)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        while let Some(outbound) = self.engine.next_outbound() {
            let now = Instant::now();
            self.sent_for_clock.insert(outbound.message_id, now);
            let msg_id = outbound.message_id;
            self.queued_outbound.push(outbound);
            if msg_id == handle.message_id() {
                self.pending.insert(
                    msg_id,
                    PendingMuxRequest {
                        message_id: msg_id,
                        media_rpc,
                        reply: Arc::clone(&reply),
                        sent_at: now,
                        deadline,
                    },
                );
            }
        }
        Ok(())
    }

    fn fail_all(&mut self, error: &str) {
        self.sync_snapshot();
        {
            let mut guard = self.updates.inner.lock();
            guard.snapshot = self.engine.session.clone();
            guard.closed_error = Some(error.to_owned());
            self.updates.wake.notify_all();
        }
        for (_, pending) in self.pending.drain() {
            pending.reply.resolve(Err(MtprotoError::Message(error.to_owned())));
        }
        let _ = self.readiness_socket.shutdown(std::net::Shutdown::Both);
    }
}

#[allow(clippy::too_many_arguments)]
fn run_mux_loop(
    mut poll: Poll,
    socket: MioTcpStream,
    readiness_socket: Arc<StdTcpStream>,
    obf: ObfuscatedStream,
    framing: PaddedIntermediate,
    input: FramedInput,
    recv_buf: Vec<u8>,
    snapshot: Snapshot,
    dc_id: i32,
    endpoint: String,
    _connection_id: u64,
    last_io: Instant,
    ping_sent: Option<Instant>,
    updates_caught_up_at: Option<Instant>,
    queue: Arc<MuxCommandQueue>,
    dead: Arc<AtomicBool>,
    updates: Arc<MuxUpdatesShared>,
) {
    let Ok(engine) = Engine::new(snapshot, *MUX_POLICY) else {
        dead.store(true, Ordering::Release);
        return;
    };
    let mut actor = MuxActor {
        socket,
        readiness_socket,
        obf,
        framing,
        input,
        recv_buf,
        engine,
        clock: SystemClock,
        dc_id,
        endpoint,
        tx_queue: VecDeque::new(),
        pending: HashMap::new(),
        queued_outbound: Vec::new(),
        sent_for_clock: BTreeMap::new(),
        last_io,
        next_ping_at: last_io + KEEPALIVE_INTERVAL,
        ping_inflight: ping_sent.map(|at| (0, at)),
        ack_deadline: None,
        updates,
        updates_caught_up_at,
    };
    let mut events = Events::with_capacity(16);
    let mut current_interest = Interest::READABLE;
    let close_reason;

    if !actor.input.is_empty()
        && let Err(err) = actor.process_frames()
    {
        close_reason = err.to_string();
        forget_plaintext_session(actor.engine.session.session_id);
        dead.store(true, Ordering::Release);
        actor.fail_all(&close_reason);
        return;
    }

    'actor: loop {
        for cmd in queue.drain_batch() {
            match cmd {
                MuxCommand::Submit {
                    body,
                    class: _,
                    media_rpc,
                    deadline,
                    reply,
                } => {
                    if let Err(err) = actor.submit_rpc(body, media_rpc, deadline, reply.clone()) {
                        reply.resolve(Err(err));
                    }
                }
                MuxCommand::SetCaughtUp(at) => {
                    actor.updates_caught_up_at = at;
                }
                MuxCommand::Shutdown => {
                    close_reason = "client closed".into();
                    break 'actor;
                }
            }
        }

        let now = Instant::now();
        if let Some((_, ping_at)) = actor.ping_inflight
            && now.duration_since(ping_at) >= KEEPALIVE_RESPONSE_TIMEOUT
        {
            close_reason = "keepalive ping timeout via mux".into();
            break 'actor;
        }
        if actor.ping_inflight.is_none() && now >= actor.next_ping_at {
            match make_ping_delay_disconnect_outbound(
                &mut actor.engine,
                &actor.clock,
                KEEPALIVE_DISCONNECT_DELAY_SECS,
            ) {
                Ok((ping_id, msg)) => {
                    actor.ping_inflight = Some((ping_id, now));
                    actor.queued_outbound.push(msg);
                }
                Err(err) => {
                    close_reason = err.to_string();
                    break 'actor;
                }
            }
        }

        // Expire any timed-out pending RPC without dropping the shared mux unless all timed out.
        let expired: Vec<i64> = actor
            .pending
            .iter()
            .filter(|(_, p)| now >= p.deadline)
            .map(|(id, _)| *id)
            .collect();
        for id in expired {
            if let Some(p) = actor.pending.remove(&id) {
                actor.sent_for_clock.remove(&id);
                p.reply
                    .resolve(Err(MtprotoError::Message("RPC timeout".into())));
            }
        }

        if let Err(err) = actor.flush_outbound(false) {
            close_reason = err.to_string();
            break 'actor;
        }

        let desired_interest = if actor.tx_queue.is_empty() {
            Interest::READABLE
        } else {
            Interest::READABLE | Interest::WRITABLE
        };
        if desired_interest != current_interest {
            let _ = poll
                .registry()
                .reregister(&mut actor.socket, SOCKET_TOKEN, desired_interest);
            current_interest = desired_interest;
        }

        let mut next_wake = actor.next_ping_at;
        if let Some((_, ping_at)) = actor.ping_inflight {
            next_wake = next_wake.min(ping_at + KEEPALIVE_RESPONSE_TIMEOUT);
        }
        if let Some(ack_due) = actor.ack_deadline {
            next_wake = next_wake.min(ack_due);
        }
        for p in actor.pending.values() {
            next_wake = next_wake.min(p.deadline);
        }
        let poll_timeout = next_wake.saturating_duration_since(Instant::now());
        if let Err(err) = poll.poll(&mut events, Some(poll_timeout)) {
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            close_reason = format!("mux poll: {err}");
            break 'actor;
        }

        for event in events.iter() {
            if event.token() == SOCKET_TOKEN {
                if event.is_writable() && let Err(err) = actor.write_tx() {
                    close_reason = err.to_string();
                    break 'actor;
                }
                if event.is_readable() || event.is_read_closed() {
                    match actor.read_rx() {
                        Ok(true) => {
                            if let Err(err) = actor.process_frames() {
                                close_reason = err.to_string();
                                break 'actor;
                            }
                        }
                        Ok(false) => {
                            if event.is_read_closed() {
                                close_reason = "connection closed".into();
                                break 'actor;
                            }
                        }
                        Err(err) => {
                            close_reason = err.to_string();
                            break 'actor;
                        }
                    }
                }
            }
        }
    }

    forget_plaintext_session(actor.engine.session.session_id);
    dead.store(true, Ordering::Release);
    actor.fail_all(&close_reason);
}

#[cfg(test)]
#[path = "../../tests/unit/rpc_mux_tests.rs"]
mod tests;
