use super::*;
use crate::registry::{destroy_client, get_client};
use mono_proto::codec::{Decoder, Limits, TlDecode};
use mono_proto_crypto::{AesCtr, Direction, MessageToEncrypt, decrypt_message, encrypt_message};
use mono_proto_runtime::{
    rpc::{LiveTransport, encode_boxed_bytes},
    tcp::connect_obfuscated_timeout_obf,
};
use mono_proto_transport::{Framing, PaddedIntermediate};
use mono_proto_types::peers::{CachedPeer, PeerKind};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const RPC_RESULT: u32 = 0xf35c_6d01;
const DRAFT_RPC_IDS: &[u32] = &[
    MessagesGetAllDraftsRequest::ID,
    MessagesSaveDraftRequest::ID,
];

fn synthetic_client(name: &str, address: &str) -> (u64, Arc<crate::client::Client>, i64) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "mono-drafts-client-{name}-{}-{nanos}.json",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    let handle = crate::construct::create_client(1, "test".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let auth_key = vec![7_u8; 256];
    let session_id;
    {
        let mut main = client.main.lock();
        main.snapshot.dc_id = 2;
        main.snapshot.auth_key = Some(auth_key.clone());
        session_id = main.snapshot.session_id;
        main.temp_expires_at = 0;
        main.perm_key = None;
        let conn = connect_obfuscated_timeout_obf(address, 2, None, None).unwrap();
        main.transport = Some(LiveTransport {
            ping_sent: None,
            updates_caught_up_at: None,
            updates: Vec::new(),
            updates_bytes: 0,
            dc_id: 2,
            endpoint: address.to_owned(),
            conn,
            framing: PaddedIntermediate::default(),
            input: Default::default(),
            recv_buf: vec![0_u8; 64 * 1024],
            last_io: Instant::now(),
        });
    }
    {
        let mut data = client.data.lock();
        data.user_id = Some(42);
        data.home_dc = 2;
        data.home_auth_key = Some(auth_key);
        data.home_snapshot = client.main.lock().snapshot.clone();
        data.peers.insert(
            7,
            CachedPeer {
                kind: PeerKind::User,
                id: 7,
                access_hash: 77,
                min_hash: false,
            },
        );
        data.peers.insert(
            -1_000_000_000_012,
            CachedPeer {
                kind: PeerKind::Channel,
                id: 12,
                access_hash: 88,
                min_hash: false,
            },
        );
    }
    (handle, client, session_id)
}

fn finish_client(handle: u64, client: Arc<crate::client::Client>) {
    let path = client.data.lock().session_path.clone();
    destroy_client(handle);
    drop(client);
    let _ = std::fs::remove_file(path);
}

fn serve_rpcs(
    listener: TcpListener,
    session_id: i64,
    rounds: usize,
    request_ids: &'static [u32],
    mut handler: impl FnMut(&[u8]) -> Vec<u8> + Send + 'static,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        socket
            .set_write_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut header = [0_u8; 64];
        socket.read_exact(&mut header).unwrap();
        let mut incoming = AesCtr::new(&header[8..40], &header[40..56]).unwrap();
        let mut decoded_header = header;
        incoming.apply(&mut decoded_header);
        assert_eq!(&decoded_header[56..60], &0xdddddddd_u32.to_le_bytes());
        let mut reversed = header;
        reversed.reverse();
        let mut outgoing = AesCtr::new(&reversed[8..40], &reversed[40..56]).unwrap();
        let mut seq = 1_i32;

        for _ in 0..rounds {
            let mut handled = false;
            for _ in 0..8 {
                let mut length = [0_u8; 4];
                socket.read_exact(&mut length).unwrap();
                incoming.apply(&mut length);
                let length = u32::from_le_bytes(length) as usize;
                assert!(length < 16 * 1024);
                let mut packet = vec![0_u8; length];
                socket.read_exact(&mut packet).unwrap();
                incoming.apply(&mut packet);
                let sealed_len = 24 + ((packet.len() - 24) / 16) * 16;
                let request = decrypt_message(
                    &[7_u8; 256],
                    &packet[..sealed_len],
                    Direction::ClientToServer,
                    session_id,
                    16 * 1024,
                )
                .unwrap();
                if request.body.len() < 4 {
                    continue;
                }
                let ctor = u32::from_le_bytes(request.body[..4].try_into().unwrap());
                if !request_ids.contains(&ctor) {
                    continue;
                }
                let result = handler(&request.body);
                let mut body = RPC_RESULT.to_le_bytes().to_vec();
                body.extend_from_slice(&request.message_id.to_le_bytes());
                body.extend_from_slice(&result);
                let padding = vec![3_u8; 12 + (16 - ((32 + body.len() + 12) % 16)) % 16];
                let server_secs = i64::from(crate::bind_temp::unix_now());
                let response = encrypt_message(
                    &[7_u8; 256],
                    MessageToEncrypt {
                        server_salt: 0,
                        session_id,
                        message_id: (server_secs << 32) | (seq as i64 * 2 + 1),
                        sequence: seq,
                        body: &body,
                        padding: &padding,
                    },
                    Direction::ServerToClient,
                )
                .unwrap();
                seq += 2;
                let mut framed = PaddedIntermediate::default().encode(&response).unwrap();
                outgoing.apply(&mut framed);
                socket.write_all(&framed).unwrap();
                handled = true;
                break;
            }
            assert!(handled, "expected RPC request");
        }
    })
}

#[test]
fn channel_history_read_accepts_bool_false_but_propagates_rpc_errors() {
    use mono_proto::latest::api::{BoolFalseConstructor, ChannelsReadHistoryRequest};
    use mono_proto::transport::RpcErrorConstructor;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (handle, client, session_id) = synthetic_client("read-channel-history", &address);
    let server = serve_rpcs(
        listener,
        session_id,
        2,
        &[ChannelsReadHistoryRequest::ID],
        |body| {
            let mut decoder = Decoder::new(body, Limits::default()).unwrap();
            assert_eq!(decoder.read_u32().unwrap(), ChannelsReadHistoryRequest::ID);
            let request = ChannelsReadHistoryRequest::decode(&mut decoder).unwrap();
            decoder.finish().unwrap();
            match request.max_id {
                50 => encode_boxed_bytes(&BoolFalseConstructor {}).unwrap(),
                51 => encode_boxed_bytes(&RpcErrorConstructor {
                    error_code: 400,
                    error_message: "MSG_ID_INVALID".into(),
                })
                .unwrap(),
                other => panic!("unexpected read boundary {other}"),
            }
        },
    );

    let chat_id = -1_000_000_000_012;
    let no_change = crate::dispatch::read_history(handle, chat_id, 50);
    let invalid = crate::dispatch::read_history(handle, chat_id, 51);
    server.join().unwrap();
    finish_client(handle, client);
    no_change.unwrap();
    assert!(
        invalid
            .unwrap_err()
            .to_string()
            .contains("RPC 400: MSG_ID_INVALID")
    );
}

#[test]
fn unsupported_draft_is_rejected_before_client_lookup() {
    let draft = CloudDraft {
        chat_id: 1,
        thread_id: 0,
        text: String::new(),
        entities_json: None,
        reply_to_message_id: 0,
        date: 0,
        no_webpage: false,
        has_unsupported_content: true,
        rich_message: None,
    };
    assert!(
        save_cloud_draft(0, draft)
            .unwrap_err()
            .to_string()
            .contains("content")
    );
    assert!(
        clear_cloud_draft(0, 1, -1)
            .unwrap_err()
            .to_string()
            .contains("invalid")
    );
}

#[test]
fn synthetic_transport_fetches_saves_and_clears_root_and_topic_drafts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (handle, client, session_id) = synthetic_client("save-clear", &address);

    let seen = Arc::new(parking_lot::Mutex::new(Vec::<(String, i32, String)>::new()));
    let seen_server = Arc::clone(&seen);
    let server = serve_rpcs(listener, session_id, 5, DRAFT_RPC_IDS, move |body| {
        let mut decoder = Decoder::new(body, Limits::default()).unwrap();
        let ctor = decoder.read_u32().unwrap();
        match ctor {
            MessagesGetAllDraftsRequest::ID => {
                let _ = MessagesGetAllDraftsRequest::decode(&mut decoder).unwrap();
                decoder.finish().unwrap();
                let updates = UpdatesConstructor {
                    updates: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 2,
                        field_1: vec![
                            Box::new(Update::UpdateDraftMessage(UpdateDraftMessageConstructor {
                                flags: 0,
                                peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
                                top_msg_id: None,
                                saved_peer_id: None,
                                draft: Box::new(DraftMessage::DraftMessage(
                                    DraftMessageConstructor {
                                        flags: 0,
                                        no_webpage: None,
                                        invert_media: None,
                                        reply_to: None,
                                        message: "from server".into(),
                                        entities: None,
                                        media: None,
                                        date: 100,
                                        effect: None,
                                        suggested_post: None,
                                        rich_message: None,
                                        ai_style: None,
                                    },
                                )),
                            })),
                            Box::new(Update::UpdateDraftMessage(UpdateDraftMessageConstructor {
                                flags: 1,
                                peer: Box::new(Peer::PeerChannel(PeerChannelConstructor {
                                    channel_id: 12,
                                })),
                                top_msg_id: Some(99),
                                saved_peer_id: None,
                                draft: Box::new(DraftMessage::DraftMessage(
                                    DraftMessageConstructor {
                                        flags: 0,
                                        no_webpage: None,
                                        invert_media: None,
                                        reply_to: None,
                                        message: "topic server".into(),
                                        entities: None,
                                        media: None,
                                        date: 101,
                                        effect: None,
                                        suggested_post: None,
                                        rich_message: None,
                                        ai_style: None,
                                    },
                                )),
                            })),
                        ],
                    })),
                    users: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 0,
                        field_1: Vec::new(),
                    })),
                    chats: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 0,
                        field_1: Vec::new(),
                    })),
                    date: 105,
                    seq: 1,
                };
                encode_boxed_bytes(&updates).unwrap()
            }
            MessagesSaveDraftRequest::ID => {
                let req = MessagesSaveDraftRequest::decode(&mut decoder).unwrap();
                decoder.finish().unwrap();
                let topic = match req.reply_to.as_deref() {
                    Some(InputReplyTo::InputReplyToMessage(r)) => r.top_msg_id.unwrap_or(0),
                    _ => 0,
                };
                seen_server
                    .lock()
                    .push(("save".into(), topic, req.message.clone()));
                if req.message == "forbidden" {
                    encode_boxed_bytes(&mono_proto::transport::RpcErrorConstructor {
                        error_code: 403,
                        error_message: "CHAT_WRITE_FORBIDDEN".into(),
                    })
                    .unwrap()
                } else {
                    encode_boxed_bytes(&BoolTrueConstructor {}).unwrap()
                }
            }
            other => panic!("unexpected ctor {other:#x}"),
        }
    });

    let fetched = get_cloud_drafts(handle).unwrap();
    assert_eq!(fetched.len(), 2);
    assert_eq!(
        (
            fetched[0].chat_id,
            fetched[0].thread_id,
            fetched[0].text.as_str()
        ),
        (7, 0, "from server")
    );
    assert_eq!(
        (
            fetched[1].chat_id,
            fetched[1].thread_id,
            fetched[1].text.as_str()
        ),
        (-1_000_000_000_012, 99, "topic server")
    );

    save_cloud_draft(
        handle,
        CloudDraft {
            chat_id: 7,
            thread_id: 0,
            text: "local edit".into(),
            entities_json: None,
            reply_to_message_id: 0,
            date: 0,
            no_webpage: false,
            has_unsupported_content: false,
            rich_message: None,
        },
    )
    .unwrap();
    clear_cloud_draft(handle, 7, 0).unwrap();
    clear_cloud_draft(handle, -1_000_000_000_012, 99).unwrap();
    let err = save_cloud_draft(
        handle,
        CloudDraft {
            chat_id: 7,
            thread_id: 0,
            text: "forbidden".into(),
            entities_json: None,
            reply_to_message_id: 0,
            date: 0,
            no_webpage: false,
            has_unsupported_content: false,
            rich_message: None,
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("CHAT_WRITE_FORBIDDEN"));

    server.join().unwrap();
    let recorded = seen.lock().clone();
    assert_eq!(
        recorded,
        vec![
            ("save".into(), 0, "local edit".into()),
            ("save".into(), 0, "".into()),
            ("save".into(), 99, "".into()),
            ("save".into(), 0, "forbidden".into()),
        ]
    );
    finish_client(handle, client);
}

#[test]
fn synthetic_transport_handles_bool_false_and_peer_caching_from_all_drafts() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let (handle, client, session_id) = synthetic_client("bool-false-peers", &address);
    {
        client.data.lock().peers.remove(&999);
    }

    let server = serve_rpcs(listener, session_id, 2, DRAFT_RPC_IDS, move |body| {
        let mut decoder = Decoder::new(body, Limits::default()).unwrap();
        let ctor = decoder.read_u32().unwrap();
        match ctor {
            MessagesGetAllDraftsRequest::ID => {
                let _ = MessagesGetAllDraftsRequest::decode(&mut decoder).unwrap();
                decoder.finish().unwrap();
                let updates = UpdatesConstructor {
                    updates: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 1,
                        field_1: vec![Box::new(Update::UpdateDraftMessage(
                            UpdateDraftMessageConstructor {
                                flags: 0,
                                peer: Box::new(Peer::PeerUser(PeerUserConstructor {
                                    user_id: 999,
                                })),
                                top_msg_id: None,
                                saved_peer_id: None,
                                draft: Box::new(DraftMessage::DraftMessage(
                                    DraftMessageConstructor {
                                        flags: 0,
                                        no_webpage: None,
                                        invert_media: None,
                                        reply_to: None,
                                        message: "new peer draft".into(),
                                        entities: None,
                                        media: None,
                                        date: 200,
                                        effect: None,
                                        suggested_post: None,
                                        rich_message: None,
                                        ai_style: None,
                                    },
                                )),
                            },
                        ))],
                    })),
                    users: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 1,
                        field_1: vec![Box::new(User::User(UserConstructor {
                            flags: UserConstructor::ACCESS_HASH_FLAG
                                | UserConstructor::FIRST_NAME_FLAG,
                            flags2: 0,
                            self_: None,
                            contact: None,
                            mutual_contact: None,
                            deleted: None,
                            bot: None,
                            bot_chat_history: None,
                            bot_nochats: None,
                            verified: None,
                            restricted: None,
                            min: None,
                            bot_inline_geo: None,
                            support: None,
                            scam: None,
                            apply_min_photo: None,
                            fake: None,
                            bot_attach_menu: None,
                            premium: None,
                            attach_menu_enabled: None,
                            bot_can_edit: None,
                            close_friend: None,
                            stories_hidden: None,
                            stories_unavailable: None,
                            contact_require_premium: None,
                            bot_business: None,
                            bot_has_main_app: None,
                            bot_forum_view: None,
                            bot_forum_can_manage_topics: None,
                            bot_can_manage_bots: None,
                            bot_guestchat: None,
                            bot_guard: None,
                            bot_forum_sidebar: None,
                            id: 999,
                            access_hash: Some(555),
                            first_name: Some("Synt".into()),
                            last_name: None,
                            username: None,
                            phone: None,
                            photo: None,
                            status: None,
                            bot_info_version: None,
                            restriction_reason: None,
                            bot_inline_placeholder: None,
                            lang_code: None,
                            emoji_status: None,
                            usernames: None,
                            stories_max_id: None,
                            color: None,
                            profile_color: None,
                            bot_active_users: None,
                            bot_verification_icon: None,
                            send_paid_messages_stars: None,
                            linked_community_id: None,
                        }))],
                    })),
                    chats: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 0,
                        field_1: Vec::new(),
                    })),
                    date: 201,
                    seq: 1,
                };
                encode_boxed_bytes(&updates).unwrap()
            }
            MessagesSaveDraftRequest::ID => {
                let req = MessagesSaveDraftRequest::decode(&mut decoder).unwrap();
                decoder.finish().unwrap();
                assert!(matches!(
                    req.peer.as_ref(),
                    InputPeer::InputPeerUser(u) if u.user_id == 999 && u.access_hash == 555
                ));
                encode_boxed_bytes(&BoolFalseConstructor {}).unwrap()
            }
            other => panic!("unexpected ctor {other:#x}"),
        }
    });

    let drafts = get_cloud_drafts(handle).unwrap();
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].chat_id, 999);
    let err = clear_cloud_draft(handle, 999, 0).unwrap_err();
    assert!(err.to_string().contains("draft was not saved"));

    server.join().unwrap();
    finish_client(handle, client);
}
