use super::*;
use mono_proto_types::events::UpdatePacketOrigin;

#[test]
fn detailed_info_is_a_service_notification() {
    use mono_proto::transport::{MsgDetailedInfoConstructor, MsgNewDetailedInfoConstructor};
    let messages = [
        encode_boxed_bytes(&MsgDetailedInfoConstructor {
            msg_id: 4,
            answer_msg_id: 9,
            bytes: 128,
            status: 0,
        })
        .unwrap(),
        encode_boxed_bytes(&MsgNewDetailedInfoConstructor {
            answer_msg_id: 9,
            bytes: 128,
            status: 0,
        })
        .unwrap(),
    ];
    for body in messages {
        assert!(parse_service_or_result(&body).is_ok());
        for length in 4..body.len() {
            assert!(parse_service_or_result(&body[..length]).is_err());
        }
        let mut trailing = body.clone();
        trailing.extend_from_slice(&[0; 4]);
        assert!(parse_service_or_result(&trailing).is_err());
    }
}

#[test]
fn detailed_info_resends_missing_answer_and_acknowledges_received_answer() {
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let body = detailed_answer_request(&mut snapshot, 9).unwrap().unwrap();
    let mut decoder = Decoder::new(&body, Limits::default()).unwrap();
    assert_eq!(decoder.read_u32().unwrap(), MsgResendReqConstructor::ID);
    let request = MsgResendReqConstructor::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    let Vector::Vector(ids) = *request.msg_ids;
    assert_eq!(ids.field_1, vec![9]);
    assert!(snapshot.pending_acknowledgements.is_empty());
    assert!(!snapshot.received_message_ids.contains_key(&9));

    snapshot.received_message_ids.insert(9, true);
    assert!(detailed_answer_request(&mut snapshot, 9).unwrap().is_none());
    assert_eq!(snapshot.take_acknowledgements(64), vec![9]);
}

#[test]
fn push_reader_authenticates_buffered_frame_and_parks_socket() {
    check_buffered_update_origin(false);
}

#[test]
fn push_reader_keeps_a_copied_update_for_sync_without_fresh_push_evidence() {
    check_buffered_update_origin(true);
}

fn check_buffered_update_origin(copied: bool) {
    use mono_proto::latest::api::UpdatesTooLongConstructor;
    use mono_proto_crypto::{Direction, MessageToEncrypt, encrypt_message};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    snapshot.auth_key = Some(vec![7; 256]);
    let body = UpdatesTooLongConstructor::ID.to_le_bytes().to_vec();
    let message_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | 1;
    let mut wrapped = Vec::new();
    let wire_body = if copied {
        wrapped.extend_from_slice(&MSG_COPY.to_le_bytes());
        wrapped.extend_from_slice(&(message_id - 4).to_le_bytes());
        wrapped.extend_from_slice(&1_i32.to_le_bytes());
        wrapped.extend_from_slice(&(body.len() as i32).to_le_bytes());
        wrapped.extend_from_slice(&body);
        wrapped.as_slice()
    } else {
        body.as_slice()
    };
    let padding_len = (wire_body.len() + 12).next_multiple_of(16) - wire_body.len();
    let padding = [3; 27];
    let packet = encrypt_message(
        snapshot.auth_key.as_ref().unwrap(),
        MessageToEncrypt {
            server_salt: 0,
            session_id: snapshot.session_id,
            message_id,
            sequence: 1,
            body: wire_body,
            padding: &padding[..padding_len],
        },
        Direction::ServerToClient,
    )
    .unwrap();
    let read = [(packet.len() as u32).to_le_bytes().as_slice(), &packet].concat();
    let first_read = std::time::Instant::now() - std::time::Duration::from_millis(100);
    transport.input.record_read(&read, first_read);
    let mut slot = Some(transport);
    let started = std::time::Instant::now();
    let updates = with_live_transport(&mut slot, || receive_update_packets(&mut snapshot)).unwrap();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].body, body);
    if copied {
        assert_eq!(updates[0].origin, UpdatePacketOrigin::Retransmitted);
        assert!(
            snapshot
                .received_message_ids
                .contains_key(&(message_id - 4))
        );
    } else {
        assert!(
            matches!(updates[0].origin, UpdatePacketOrigin::AuthenticatedUnsolicited {
                authenticated_at, first_observed_at: Some(observed_at)
            } if authenticated_at >= started && observed_at == first_read)
        );
    }
    assert!(slot.is_some());
    assert!(snapshot.received_message_ids.contains_key(&message_id));
}

#[test]
fn push_reader_drains_already_complete_buffered_frames() {
    use mono_proto::latest::api::UpdatesTooLongConstructor;
    use mono_proto_crypto::{Direction, MessageToEncrypt, encrypt_message};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    snapshot.auth_key = Some(vec![7; 256]);
    let body = UpdatesTooLongConstructor::ID.to_le_bytes().to_vec();
    let base_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | 1;
    let mut read = Vec::new();
    for (offset, message_id) in [base_id, base_id + 4].into_iter().enumerate() {
        let packet = encrypt_message(
            snapshot.auth_key.as_ref().unwrap(),
            MessageToEncrypt {
                server_salt: 0,
                session_id: snapshot.session_id,
                message_id,
                sequence: 1 + offset as i32,
                body: &body,
                padding: &[3; 12],
            },
            Direction::ServerToClient,
        )
        .unwrap();
        read.extend_from_slice(&(packet.len() as u32).to_le_bytes());
        read.extend_from_slice(&packet);
    }
    transport
        .input
        .record_read(&read, std::time::Instant::now());
    let mut slot = Some(transport);
    let updates = with_live_transport(&mut slot, || receive_updates(&mut snapshot)).unwrap();
    assert_eq!(updates, vec![body.clone(), body]);
    assert!(slot.is_some());
    assert!(snapshot.received_message_ids.contains_key(&base_id));
    assert!(snapshot.received_message_ids.contains_key(&(base_id + 4)));
    assert!(slot.as_ref().unwrap().input.is_empty());
}

#[test]
fn management_results_enter_the_existing_push_queue_without_advancing_the_snapshot() {
    use mono_proto::latest::api::UpdatesTooLongConstructor;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let mut slot = Some(transport);
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let session_id = snapshot.session_id;
    let body = UpdatesTooLongConstructor::ID.to_le_bytes().to_vec();
    with_live_transport(&mut slot, || queue_rpc_updates(2, body.clone())).unwrap();
    assert_eq!(slot.as_ref().unwrap().updates.len(), 1);
    assert_eq!(slot.as_ref().unwrap().updates[0].body, body);
    assert_eq!(
        slot.as_ref().unwrap().updates[0].origin,
        UpdatePacketOrigin::RpcResponse
    );
    assert_eq!(slot.as_ref().unwrap().updates_bytes, body.len());
    let received = with_live_transport(&mut slot, || receive_updates(&mut snapshot)).unwrap();
    assert_eq!(received, vec![body]);
    assert_eq!(snapshot.session_id, session_id);
    assert!(snapshot.received_message_ids.is_empty());
    assert!(slot.as_ref().unwrap().updates.is_empty());
}

#[test]
fn management_queue_overflow_drops_transport_for_recovery() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    transport.updates_bytes = MAX_UNPACKED_BYTES;
    let mut slot = Some(transport);
    assert!(with_live_transport(&mut slot, || queue_rpc_updates(2, vec![0; 4])).is_err());
    assert!(slot.is_none());
}

#[test]
fn queued_push_is_bounded_and_unknown_constructor_requires_recovery() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    for _ in 0..256 {
        queue_update(&mut transport, vec![1; 4], UpdatePacketOrigin::Unspecified).unwrap();
    }
    assert!(queue_update(&mut transport, vec![1; 4], UpdatePacketOrigin::Unspecified).is_err());
    assert_eq!(transport.updates_bytes, 1024);
    transport.updates.clear();
    transport.updates_bytes = MAX_UNPACKED_BYTES;
    assert!(queue_update(&mut transport, vec![1; 4], UpdatePacketOrigin::Unspecified).is_err());
    match parse_service_or_result(&0x01020304u32.to_le_bytes()) {
        Err(error) => assert!(error.to_string().contains("0x01020304")),
        Ok(_) => panic!("unknown constructor must require recovery"),
    }
}

#[test]
fn silent_push_socket_is_closed_after_unanswered_ping() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut transport =
        open_live_addr(2, &listener.local_addr().unwrap().to_string(), None, 1).unwrap();
    let (mut peer, _) = listener.accept().unwrap();
    peer.set_read_timeout(Some(std::time::Duration::from_secs(1)))
        .unwrap();
    peer.read_exact(&mut [0; 64]).unwrap();
    transport.ping_sent = Some(std::time::Instant::now() - std::time::Duration::from_secs(21));
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    snapshot.auth_key = Some(vec![7; 256]);
    let mut slot = Some(transport);
    assert!(with_live_transport(&mut slot, || receive_updates(&mut snapshot)).is_err());
    assert!(slot.is_none());
    assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
}

#[test]
fn supervisor_rejects_reentry_but_allows_independent_media_lane() {
    let mut home = None;
    with_live_transport(&mut home, || {
        let owner = ConnectionSupervisor::acquire(2).unwrap();
        assert!(ConnectionSupervisor::acquire(2).is_err());
        let mut media = None;
        with_live_transport(&mut media, || {
            let _media_owner = ConnectionSupervisor::acquire(4).unwrap();
            assert!(ConnectionSupervisor::acquire(4).is_err());
        });
        assert!(ConnectionSupervisor::acquire(2).is_err());
        drop(owner);
        assert!(ConnectionSupervisor::acquire(2).is_ok());
    });
}

#[test]
fn supervisor_cancellation_does_not_open_or_retry_socket() {
    let control = std::sync::Arc::new(tcp::ConnectionControl::default());
    control.close();
    tcp::with_connection_control(&control, || {
        let mut supervisor = ConnectionSupervisor::acquire(2).unwrap();
        assert!(
            supervisor
                .backoff(std::time::Duration::from_secs(60))
                .is_err()
        );
        assert_eq!(supervisor.state, ConnectionState::Disconnected);
        assert!(
            supervisor
                .connect(|| panic!("cancelled connection opened"))
                .is_err()
        );
    });
}

#[test]
fn supervisor_closes_failed_socket_before_replacement_and_parks_ready_socket() {
    use std::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut slot = None;
    with_live_transport(&mut slot, || {
        let mut supervisor = ConnectionSupervisor::acquire(2).unwrap();
        assert!(
            !supervisor
                .connect(|| open_live_addr(2, &addr, None, 1))
                .unwrap()
        );
        assert_eq!(supervisor.state, ConnectionState::Handshaking);
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        peer.read_exact(&mut [0; 64]).unwrap();
        supervisor.backoff(std::time::Duration::ZERO).unwrap();
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
        assert!(
            !supervisor
                .connect(|| open_live_addr(2, &addr, None, 1))
                .unwrap()
        );
        supervisor.park_ready();
        assert_eq!(supervisor.state, ConnectionState::Ready);
    });
    assert!(slot.is_some());
    with_live_transport(&mut slot, || {
        let mut supervisor = ConnectionSupervisor::acquire(2).unwrap();
        assert!(
            supervisor
                .connect(|| panic!("healthy connection replaced"))
                .unwrap()
        );
        // Error/unwind drops the unparked transport and releases the lane.
    });
    assert!(slot.is_none());
}

#[test]
fn supervisor_unwind_releases_retry_owner() {
    let mut slot = None;
    with_live_transport(&mut slot, || {
        assert!(
            std::panic::catch_unwind(|| {
                let _owner = ConnectionSupervisor::acquire(2).unwrap();
                panic!("test unwind");
            })
            .is_err()
        );
        assert!(ConnectionSupervisor::acquire(2).is_ok());
    });
}

static PERF_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct PerfGuard;
impl PerfGuard {
    fn start() -> (std::sync::MutexGuard<'static, ()>, Self) {
        let guard = PERF_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        crate::perf::set_enabled(true);
        let _ = crate::perf::snapshot_json(true);
        (guard, Self)
    }
}
impl Drop for PerfGuard {
    fn drop(&mut self) {
        let _ = crate::perf::snapshot_json(true);
        crate::perf::set_enabled(false);
    }
}

fn perf_counter(name: &str) -> u64 {
    let raw = crate::perf::snapshot_json(false);
    let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    value["counters"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|entry| {
            (entry[0].as_str() == Some(name))
                .then(|| entry[1].as_u64())
                .flatten()
        })
        .unwrap_or(0)
}

struct SyntheticPeer<'a> {
    socket: std::net::TcpStream,
    incoming: mono_proto_crypto::AesCtr,
    outgoing: mono_proto_crypto::AesCtr,
    auth_key: Vec<u8>,
    session_id: i64,
    server_seq: i32,
    msg_counter: &'a std::sync::atomic::AtomicI64,
}

impl<'a> SyntheticPeer<'a> {
    fn accept(
        listener: &std::net::TcpListener,
        auth_key: Vec<u8>,
        session_id: i64,
        msg_counter: &'a std::sync::atomic::AtomicI64,
    ) -> Self {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut header = [0_u8; 64];
        socket.read_exact(&mut header).unwrap();
        let mut incoming = mono_proto_crypto::AesCtr::new(&header[8..40], &header[40..56]).unwrap();
        let mut decoded = header;
        incoming.apply(&mut decoded);
        assert_eq!(&decoded[56..60], &0xdddddddd_u32.to_le_bytes());
        let mut reversed = header;
        reversed.reverse();
        let outgoing = mono_proto_crypto::AesCtr::new(&reversed[8..40], &reversed[40..56]).unwrap();
        Self {
            socket,
            incoming,
            outgoing,
            auth_key,
            session_id,
            server_seq: 1,
            msg_counter,
        }
    }

    fn read_app_request(&mut self) -> mono_proto_crypto::DecryptedMessage {
        for _ in 0..8 {
            let mut len = [0_u8; 4];
            self.socket.read_exact(&mut len).unwrap();
            self.incoming.apply(&mut len);
            let len = u32::from_le_bytes(len) as usize;
            let mut packet = vec![0_u8; len];
            self.socket.read_exact(&mut packet).unwrap();
            self.incoming.apply(&mut packet);
            let sealed_len = 24 + ((packet.len() - 24) / 16) * 16;
            let msg = mono_proto_crypto::decrypt_message(
                &self.auth_key,
                &packet[..sealed_len],
                mono_proto_crypto::Direction::ClientToServer,
                self.session_id,
                64 * 1024,
            )
            .unwrap();
            if msg.body.len() >= 4 {
                let ctor = u32::from_le_bytes(msg.body[..4].try_into().unwrap());
                if ctor == MSGS_ACK || ctor == PingRequest::ID || ctor == 0xb921bd04 {
                    continue;
                }
            }
            return msg;
        }
        panic!("expected application request");
    }

    fn send_encrypted(&mut self, body: &[u8]) {
        use std::io::Write;
        let pad_len = 12 + (16 - ((32 + body.len() + 12) % 16)) % 16;
        let padding = vec![3_u8; pad_len];
        let slot = self
            .msg_counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let msg_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | (slot * 4 + 1);
        let seq = self.server_seq;
        self.server_seq += 2;
        let encrypted = mono_proto_crypto::encrypt_message(
            &self.auth_key,
            mono_proto_crypto::MessageToEncrypt {
                server_salt: 0,
                session_id: self.session_id,
                message_id: msg_id,
                sequence: seq,
                body,
                padding: &padding,
            },
            mono_proto_crypto::Direction::ServerToClient,
        )
        .unwrap();
        let mut framed = PaddedIntermediate::default().encode(&encrypted).unwrap();
        self.outgoing.apply(&mut framed);
        self.socket.write_all(&framed).unwrap();
    }

    fn send_rpc_result(&mut self, req_msg_id: i64, payload: &[u8]) {
        let mut body = RPC_RESULT.to_le_bytes().to_vec();
        body.extend_from_slice(&req_msg_id.to_le_bytes());
        body.extend_from_slice(payload);
        self.send_encrypted(&body);
    }
}

#[test]
fn idle_dropped_socket_reconnects_through_failed_attempts_and_recovers() {
    use mono_proto::latest::api::UpdatesTooLongConstructor;
    let (_lock, _perf) = PerfGuard::start();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let auth_key = vec![7_u8; 256];
    snapshot.auth_key = Some(auth_key.clone());
    let session_id = snapshot.session_id;

    let (drop_idle_tx, drop_idle_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (idle_dropped_tx, idle_dropped_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (finish_tx, finish_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let server = std::thread::spawn(move || {
        let counter = std::sync::atomic::AtomicI64::new(1);
        // 1. Initial parked idle connection: push one update, then drop the socket.
        let mut idle = SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
        let push = UpdatesTooLongConstructor::ID.to_le_bytes();
        idle.send_encrypted(&push);
        drop_idle_rx.recv().unwrap();
        drop(idle);
        idle_dropped_tx.send(()).unwrap();

        // 2. Catch-up RPC attempt=0: accept and immediately drop after reading request.
        let mut attempt0 = SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
        let req0 = attempt0.read_app_request();
        assert_eq!(req0.body, b"diff-req");
        drop(attempt0);

        // 3. Reconnect attempt=1: failed reconnect (accept and drop before responding).
        let mut attempt1 = SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
        let req1 = attempt1.read_app_request();
        assert_eq!(req1.body, b"diff-req");
        drop(attempt1);

        // 4. Reconnect attempt=2: succeeds and delivers catch-up response, then push.
        let mut attempt2 = SyntheticPeer::accept(&listener, auth_key, session_id, &counter);
        let req2 = attempt2.read_app_request();
        assert_eq!(req2.body, b"diff-req");
        assert_ne!(req0.message_id, req2.message_id);
        attempt2.send_rpc_result(req2.message_id, b"diff-ok!");
        attempt2.send_encrypted(&push);
        finish_rx.recv().unwrap();
    });

    let mut slot = Some(open_live_addr(2, &addr, None, 2).unwrap());
    let first_push = with_live_transport(&mut slot, || receive_updates(&mut snapshot)).unwrap();
    assert_eq!(first_push.len(), 1);
    assert!(slot.is_some());

    // Idle socket is dropped by peer: receive_updates detects EOF and drops transport.
    drop_idle_tx.send(()).unwrap();
    idle_dropped_rx.recv().unwrap();
    let drop_err = with_live_transport(&mut slot, || receive_updates(&mut snapshot)).unwrap_err();
    assert!(is_transport_error(&drop_err));
    assert!(slot.is_none());

    // Catch-up RPC runs through attempt=0 (drop), attempt=1 (failed reconnect), attempt=2 (recovery).
    let mut new_conn_flags = Vec::new();
    let result = with_dc_endpoints_override(2, &[&addr, &addr, &addr], || {
        with_live_transport(&mut slot, || {
            with_rpc_timeout_secs(8, || {
                invoke_raw_with_retry_factory(&mut snapshot, true, |new_conn| {
                    new_conn_flags.push(new_conn);
                    Ok(b"diff-req".to_vec())
                })
            })
        })
    })
    .unwrap();
    assert_eq!(result, b"diff-ok!");
    assert_eq!(new_conn_flags, vec![true, true, true]);
    assert_eq!(perf_counter("rpc.reconnect.attempt"), 2);
    assert_eq!(perf_counter("rpc.reconnect.recovered"), 1);
    assert!(slot.is_some());

    // Resumed update delivery works on the recovered parked socket.
    let resumed_push = with_live_transport(&mut slot, || receive_updates(&mut snapshot)).unwrap();
    assert_eq!(resumed_push.len(), 1);
    finish_tx.send(()).unwrap();
    drop(slot);
    server.join().unwrap();
}

#[test]
fn parked_idle_socket_drop_triggers_attempt_one_and_exhaustion_is_bounded() {
    let (_lock, _perf) = PerfGuard::start();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let auth_key = vec![7_u8; 256];
    snapshot.auth_key = Some(auth_key.clone());
    let session_id = snapshot.session_id;

    let (drop_now_tx, drop_now_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (dropped_tx, dropped_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let server = std::thread::spawn(move || {
        let counter = std::sync::atomic::AtomicI64::new(1);
        // 1. Parked idle connection dropped silently before RPC.
        let parked = SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
        drop(parked);

        // 2. Reconnect attempt=1 recovers with InitConnection=true.
        let mut attempt1 = SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
        let req1 = attempt1.read_app_request();
        assert_eq!(req1.body, b"new-conn");
        attempt1.send_rpc_result(req1.message_id, b"recover!");
        drop_now_rx.recv().unwrap();
        drop(attempt1);
        dropped_tx.send(()).unwrap();

        // 3. Exhaustion: 2 more fresh reconnect attempts fail (attempts 0..3 total on 3 endpoints).
        for _ in 0..2 {
            let mut failed =
                SyntheticPeer::accept(&listener, auth_key.clone(), session_id, &counter);
            let _ = failed.read_app_request();
            drop(failed);
        }
    });

    // Subcase A: parked socket is dropped -> attempt=0 (reused=true) fails -> attempt=1 recovers.
    let mut slot = Some(open_live_addr(2, &addr, None, 2).unwrap());
    let mut new_conn_flags = Vec::new();
    let recovered = with_dc_endpoints_override(2, &[&addr, &addr, &addr], || {
        with_live_transport(&mut slot, || {
            with_rpc_timeout_secs(8, || {
                invoke_raw_with_retry_factory(&mut snapshot, true, |new_conn| {
                    new_conn_flags.push(new_conn);
                    Ok(if new_conn {
                        b"new-conn".to_vec()
                    } else {
                        b"reused!!".to_vec()
                    })
                })
            })
        })
    })
    .unwrap();
    assert_eq!(recovered, b"recover!");
    assert_eq!(new_conn_flags, vec![false, true]);
    assert_eq!(perf_counter("rpc.reconnect.attempt"), 1);
    assert_eq!(perf_counter("rpc.reconnect.recovered"), 1);
    assert!(slot.is_some());

    // Subcase B: drop parked socket and fail all reconnect attempts -> bounded at max_attempts (3).
    drop_now_tx.send(()).unwrap();
    dropped_rx.recv().unwrap();
    let _ = crate::perf::snapshot_json(true);
    let mut exhausted_flags = Vec::new();
    let err = with_dc_endpoints_override(2, &[&addr, &addr, &addr], || {
        with_live_transport(&mut slot, || {
            with_rpc_timeout_secs(8, || {
                invoke_raw_with_retry_factory(&mut snapshot, true, |new_conn| {
                    exhausted_flags.push(new_conn);
                    Ok(b"exhaust!".to_vec())
                })
            })
        })
    })
    .unwrap_err();
    assert!(is_transport_error(&err));
    assert_eq!(exhausted_flags, vec![false, true, true]);
    assert_eq!(perf_counter("rpc.reconnect.attempt"), 2);
    assert_eq!(perf_counter("rpc.reconnect.recovered"), 0);
    assert!(slot.is_none());

    server.join().unwrap();
}
