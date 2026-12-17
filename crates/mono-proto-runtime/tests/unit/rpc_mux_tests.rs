use super::*;
use crate::request_class::RequestClass;
use mono_proto::latest::api::UpdatesTooLongConstructor;
use mono_proto_crypto::{AesCtr, Direction, MessageToEncrypt, decrypt_message, encrypt_message};
use mono_proto_session::{OsRandom, Snapshot};
use mono_proto_transport::PaddedIntermediate;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::Duration;

#[test]
fn mux_handles_concurrent_out_of_order_rpcs_and_instant_updates() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let auth_key = vec![7_u8; 256];
    snapshot.auth_key = Some(auth_key.clone());

    let session_id = snapshot.session_id;
    let peer_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut header = [0_u8; 64];
        stream.read_exact(&mut header).unwrap();
        let mut incoming = AesCtr::new(&header[8..40], &header[40..56]).unwrap();
        let mut decoded = header;
        incoming.apply(&mut decoded);
        assert_eq!(&decoded[56..60], &0xdddd_dddd_u32.to_le_bytes());
        header.reverse();
        let mut peer_obf = AesCtr::new(&header[8..40], &header[40..56]).unwrap();
        let mut framing = PaddedIntermediate::default();
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 4096];

        let mut id_for_1 = None;
        let mut id_for_2 = None;
        while id_for_1.is_none() || id_for_2.is_none() {
            let n = stream.read(&mut chunk).unwrap();
            assert!(n > 0);
            incoming.apply(&mut chunk[..n]);
            buf.extend_from_slice(&chunk[..n]);
            while let Ok(pkt) = framing.decode(&buf) {
                let consumed = pkt.consumed;
                let trimmed = trim_padded_mtproto_packet(&pkt.payload);
                let dec = decrypt_message(
                    &auth_key,
                    trimmed,
                    Direction::ClientToServer,
                    session_id,
                    64 * 1024,
                )
                .unwrap();
                buf.drain(..consumed);
                if dec.body.len() >= 4
                    && u32::from_le_bytes(dec.body[..4].try_into().unwrap())
                        == super::super::inbound::MSG_CONTAINER
                {
                    let count = i32::from_le_bytes(dec.body[4..8].try_into().unwrap());
                    let mut off = 8;
                    for _ in 0..count {
                        let id = i64::from_le_bytes(dec.body[off..off + 8].try_into().unwrap());
                        let len =
                            i32::from_le_bytes(dec.body[off + 12..off + 16].try_into().unwrap())
                                as usize;
                        let item_body = &dec.body[off + 16..off + 16 + len];
                        off += 16 + len;
                        if item_body == [1, 0, 0, 0] {
                            id_for_1 = Some(id);
                        } else if item_body == [2, 0, 0, 0] {
                            id_for_2 = Some(id);
                        }
                    }
                } else if dec.body == [1, 0, 0, 0] {
                    id_for_1 = Some(dec.message_id);
                } else if dec.body == [2, 0, 0, 0] {
                    id_for_2 = Some(dec.message_id);
                }
            }
        }
        let id_for_1 = id_for_1.unwrap();
        let id_for_2 = id_for_2.unwrap();

        let base_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | 1;
        let mut send_server = |msg_id: i64, seq: i32, body: &[u8]| {
            let pad_len = (32 + body.len()).next_multiple_of(16) - (32 + body.len()) + 16;
            let pad = vec![0x33_u8; pad_len.clamp(12, 1024)];
            let mut full_pad = pad;
            while !(32 + body.len() + full_pad.len()).is_multiple_of(16) {
                full_pad.push(0x33);
            }
            let enc = encrypt_message(
                &auth_key,
                MessageToEncrypt {
                    server_salt: 0,
                    session_id,
                    message_id: msg_id,
                    sequence: seq,
                    body,
                    padding: &full_pad,
                },
                Direction::ServerToClient,
            )
            .unwrap();
            let mut wire = framing.encode(&enc).unwrap();
            peer_obf.apply(&mut wire);
            stream.write_all(&wire).unwrap();
        };

        // Respond to req 2 first + push unsolicited UpdatesTooLong, before req 1!
        let mut resp2 = super::super::inbound::RPC_RESULT.to_le_bytes().to_vec();
        resp2.extend_from_slice(&id_for_2.to_le_bytes());
        resp2.extend_from_slice(&[0x15, 0x99, 0x72, 0x99]);
        send_server(base_id, 1, &resp2);

        let upd = UpdatesTooLongConstructor::ID.to_le_bytes();
        send_server(base_id + 4, 3, &upd);

        let mut resp1 = super::super::inbound::RPC_RESULT.to_le_bytes().to_vec();
        resp1.extend_from_slice(&id_for_1.to_le_bytes());
        resp1.extend_from_slice(&[0x26, 0x77, 0x72, 0x99]);
        send_server(base_id + 8, 5, &resp1);
        let _ = stream.flush();
    });

    let transport = super::super::framing::open_live_addr(2, &addr, None, 5).unwrap();
    let Ok(mux) = SessionMux::try_from_live(transport, &snapshot) else {
        panic!("expected SessionMux");
    };

    std::thread::scope(|scope| {
        let mux1 = mux.clone();
        let h1 = scope.spawn(move || {
            mux1.invoke(vec![1, 0, 0, 0], Duration::from_secs(5), None)
                .unwrap()
                .0
        });
        let mux2 = mux.clone();
        let h2 = scope.spawn(move || {
            mux2.invoke(vec![2, 0, 0, 0], Duration::from_secs(5), None)
                .unwrap()
                .0
        });
        assert_eq!(h2.join().unwrap(), vec![0x15, 0x99, 0x72, 0x99]);
        assert_eq!(h1.join().unwrap(), vec![0x26, 0x77, 0x72, 0x99]);
    });

    let (updates, _) = mux.take_updates(Duration::from_secs(2)).unwrap();
    assert_eq!(updates.len(), 1);
    mux.shutdown();
    peer_thread.join().unwrap();
}

#[test]
fn mux_command_queue_reserves_interactive_slots_under_background_saturation() {
    let queue = MuxCommandQueue::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let bg_limit = MAX_MUX_QUEUE_COUNT - RESERVED_INTERACTIVE_SLOTS;

    for i in 0..bg_limit {
        let reply = ReplySlot::new();
        queue
            .try_submit(
                vec![i as u8; 8],
                RequestClass::BackgroundRead,
                None,
                deadline,
                reply,
            )
            .expect("background request below reservation cap should be admitted");
    }

    let bg_rejected = queue.try_submit(
        vec![1, 2, 3, 4],
        RequestClass::BackgroundRead,
        None,
        deadline,
        ReplySlot::new(),
    );
    assert!(bg_rejected.is_err(), "background read must be rejected at cap");

    let media_rejected = queue.try_submit(
        vec![1, 2, 3, 4],
        RequestClass::BackgroundMedia,
        None,
        deadline,
        ReplySlot::new(),
    );
    assert!(media_rejected.is_err(), "background media must be rejected at cap");

    for _ in 0..RESERVED_INTERACTIVE_SLOTS {
        queue
            .try_submit(
                vec![9, 9, 9, 9],
                RequestClass::InteractiveWrite,
                None,
                deadline,
                ReplySlot::new(),
            )
            .expect("interactive write must use reserved slots");
    }

    let full_rejected = queue.try_submit(
        vec![9, 9, 9, 9],
        RequestClass::InteractiveWrite,
        None,
        deadline,
        ReplySlot::new(),
    );
    assert!(full_rejected.is_err(), "queue must reject interactive when completely full");
}

#[test]
fn mux_updates_queue_overflow_returns_recovery_error() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    let auth_key = vec![7_u8; 256];
    snapshot.auth_key = Some(auth_key.clone());

    let session_id = snapshot.session_id;
    let (keep_open_tx, keep_open_rx) = std::sync::mpsc::channel::<()>();
    let peer_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        stream.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut header = [0_u8; 64];
        stream.read_exact(&mut header).unwrap();
        header.reverse();
        let mut peer_obf = AesCtr::new(&header[8..40], &header[40..56]).unwrap();
        let mut framing = PaddedIntermediate::default();

        let base_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | 1;
        let upd = UpdatesTooLongConstructor::ID.to_le_bytes();
        let pad = vec![0x33_u8; 12];
        for i in 0..260_i64 {
            let enc = encrypt_message(
                &auth_key,
                MessageToEncrypt {
                    server_salt: 0,
                    session_id,
                    message_id: base_id + i * 4,
                    sequence: (i * 2 + 1) as i32,
                    body: &upd,
                    padding: &pad,
                },
                Direction::ServerToClient,
            )
            .unwrap();
            let mut wire = framing.encode(&enc).unwrap();
            peer_obf.apply(&mut wire);
            if stream.write_all(&wire).is_err() {
                break;
            }
        }
        let _ = stream.flush();
        let _ = keep_open_rx.recv();
    });

    let transport = super::super::framing::open_live_addr(2, &addr, None, 5).unwrap();
    let Ok(mux) = SessionMux::try_from_live(transport, &snapshot) else {
        panic!("expected SessionMux");
    };

    let err = loop {
        match mux.invoke(vec![1, 0, 0, 0], Duration::from_secs(5), None) {
            Err(err) => break err,
            Ok(_) => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    assert!(
        err.to_string().contains("updates queue overflow"),
        "expected updates queue overflow error, got: {err}"
    );
    let _ = keep_open_tx.send(());
    mux.shutdown();
    peer_thread.join().unwrap();
}
