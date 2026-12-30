use crate::{
    construct::create_client,
    persist::{flush_persist, persist_journal_sync},
    registry::{destroy_client, get_client},
    updates::{acknowledge_update_batch, pending_update_batches},
};
use mono_proto_storage::update_journal::*;
use mono_proto_types::{event_types::UpdateEventDto, updates_state::UpdatesStateDto};
use std::sync::Arc;

struct PerfRecording {
    _guard: parking_lot::MutexGuard<'static, ()>,
}

impl PerfRecording {
    fn start() -> Self {
        static RECORDING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        let guard = RECORDING.lock();
        mono_proto_media::perf::set_enabled(true);
        Self { _guard: guard }
    }
}

impl Drop for PerfRecording {
    fn drop(&mut self) {
        mono_proto_media::perf::set_enabled(false);
    }
}

#[test]
fn recovery_age_retains_first_detection_across_rescheduling_and_resets_for_session() {
    let first = std::time::Instant::now();
    let later = first + std::time::Duration::from_secs(9);
    let mut ages = super::RecoveryAges::default();
    ages.configure(Some(1), Some(42), 1);
    ages.start_global(first);
    ages.start_global(later);
    super::RecoveryAges::start(&mut ages.channel, 7, first);
    super::RecoveryAges::start(&mut ages.channel, 7, later);
    super::RecoveryAges::start(&mut ages.lazy, 7, first);
    super::RecoveryAges::start(&mut ages.lazy, 7, later);
    assert_eq!(ages.global, Some(first));
    assert_eq!(ages.channel.get(&7), Some(&first));
    assert_eq!(ages.lazy.get(&7), Some(&first));
    ages.configure(Some(1), Some(42), 1);
    assert_eq!(ages.global, Some(first));
    ages.configure(Some(3), Some(42), 1);
    assert!(ages.global.is_none());
    assert!(ages.channel.is_empty());
    assert!(ages.lazy.is_empty());
    ages.start_global(later);
    ages.configure(None, Some(42), 1);
    assert!(ages.global.is_none());
    ages.configure(Some(5), Some(42), 1);
    ages.start_global(later);
    assert_eq!(ages.global, Some(later));
    let chat = mono_proto_types::peers::chat_id_for_channel(7);
    let lazy = [chat].into_iter().collect();
    ages.schedule_channels(&[chat], &lazy, later);
    ages.schedule_channels(&[chat], &lazy, later + std::time::Duration::from_secs(1));
    assert_eq!(ages.channel.get(&chat), Some(&later));
    assert_eq!(ages.lazy.get(&chat), Some(&later));
    ages.configure(Some(5), Some(42), 2);
    assert!(ages.global.is_none());
}

fn message_event(id: i32) -> UpdateEventDto {
    UpdateEventDto::MessagesDeleted {
        chat_id: Some(7),
        message_ids: vec![id],
    }
}

fn new_message(chat_id: i64, id: i32) -> UpdateEventDto {
    UpdateEventDto::NewMessage {
        message: serde_json::from_value(serde_json::json!({
            "chat_id": chat_id,
            "id": id,
            "text": "fixture",
            "date": 100,
            "outgoing": false,
            "noforwards": false,
            "supports_streaming": false,
            "replies_count": 0,
            "forum_topic": false
        }))
        .unwrap(),
    }
}

fn invalidation(kind: &str) -> UpdateEventDto {
    UpdateEventDto::Ignored { kind: kind.into() }
}

#[test]
fn filtered_global_search_dispatch_rejects_invalid_filters() {
    let path = temp_session("global-search-filter");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let err = crate::dispatch::search_global_filtered(
        handle,
        "query".into(),
        "pinned".into(),
        0,
        0,
        0,
        20,
        0,
    )
    .unwrap_err();
    assert!(
        err.to_string()
            .contains("unsupported global search filter: pinned")
    );
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn global_invalidation_resets_seen_at_its_position() {
    let mut seen = super::HashSet::default();
    seen.insert((7, 1));
    seen.insert((8, 1));
    let mut events = vec![
        new_message(7, 1),
        new_message(7, 2),
        invalidation("difference_too_long"),
        new_message(7, 1),
        new_message(8, 1),
        new_message(7, 1),
        UpdateEventDto::ChatsChanged,
        UpdateEventDto::ChatsChanged,
    ];

    // Only the first two events came from push. The first is already seen;
    // recovery later admits the same identity, which must not inherit provenance.
    let evidence = super::filter_update_events(
        &mut events,
        &mut seen,
        |index| fixture_origin((0..2).contains(&index)),
        |_, _| {},
    );
    assert!(matches!(evidence.as_slice(), [push] if (push.chat_id, push.message_id) == (7, 2)));

    assert!(matches!(
        events.as_slice(),
        [UpdateEventDto::NewMessage { message: before },
         UpdateEventDto::Ignored { kind },
         UpdateEventDto::NewMessage { message: first },
         UpdateEventDto::NewMessage { message: second },
         UpdateEventDto::ChatsChanged]
            if (before.chat_id, before.id) == (7, 2)
                && kind == "difference_too_long"
                && (first.chat_id, first.id) == (7, 1)
                && (second.chat_id, second.id) == (8, 1)
    ));
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&(7, 1)) && seen.contains(&(8, 1)));
}

#[test]
fn channel_invalidation_only_resets_selected_chat() {
    let mut seen = super::HashSet::default();
    seen.insert((-1007, 1));
    seen.insert((-1008, 1));
    let mut events = vec![
        new_message(-1007, 1),
        invalidation("channel_difference_too_long:not-a-chat"),
        new_message(-1007, 1),
        invalidation("channel_difference_too_long:-1007"),
        new_message(-1008, 1),
        new_message(-1007, 1),
        new_message(-1007, 1),
    ];

    assert!(
        super::filter_update_events(&mut events, &mut seen, |_| fixture_origin(false), |_, _| {})
            .is_empty()
    );

    assert!(matches!(
        events.as_slice(),
        [UpdateEventDto::Ignored { kind: invalid },
         UpdateEventDto::Ignored { kind: marker },
         UpdateEventDto::NewMessage { message }]
            if invalid == "channel_difference_too_long:not-a-chat"
                && marker == "channel_difference_too_long:-1007"
                && (message.chat_id, message.id) == (-1007, 1)
    ));
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&(-1007, 1)) && seen.contains(&(-1008, 1)));
}

#[test]
fn push_evidence_excludes_outgoing_service_and_invalid_identities() {
    let mut events = vec![
        new_message(-3, 1),
        new_message(-3, 2),
        new_message(-3, 3),
        new_message(0, 4),
        new_message(-3, 0),
    ];
    if let UpdateEventDto::NewMessage { message } = &mut events[0] {
        message.outgoing = true;
    }
    if let UpdateEventDto::NewMessage { message } = &mut events[1] {
        message.media_kind = Some("service".into());
    }
    let range = 0..events.len();
    let evidence = super::filter_update_events(
        &mut events,
        &mut super::HashSet::default(),
        |index| fixture_origin(range.contains(&index)),
        |_, _| {},
    );
    assert!(matches!(evidence.as_slice(), [push] if (push.chat_id, push.message_id) == (-3, 3)));
    assert_eq!(
        events.len(),
        5,
        "evidence must not change journal filtering"
    );
}

fn fixture_origin(push: bool) -> super::UpdatePacketOrigin {
    if push {
        super::UpdatePacketOrigin::AuthenticatedUnsolicited {
            authenticated_at: std::time::Instant::now(),
            first_observed_at: None,
        }
    } else {
        super::UpdatePacketOrigin::Unspecified
    }
}

fn no_push(
    _: &mut mono_proto_session::Snapshot,
    needs_difference: bool,
) -> Result<Option<Vec<super::UpdatePacket>>, super::MtprotoError> {
    assert!(needs_difference);
    Ok(None)
}

fn cursor(pts: i32) -> Option<UpdatesStateDto> {
    Some(UpdatesStateDto {
        pts,
        qts: 0,
        date: 1,
        seq: 1,
    })
}

fn temp_session(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!(
        "monogram-journal-{name}-{}.session",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn opening_channel_promotes_gap_before_offscreen_retry() {
    use std::time::{Duration, Instant};

    let path = temp_session("open-channel-priority");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let chat = super::chat_id_for_channel(40);
    let other = super::chat_id_for_channel(41);
    let now = super::recovery_now();
    let started = Instant::now();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.channel_pts.insert(chat, 10);
        data.lazy_retry_at = Some((started, Duration::from_secs(60)));
        data.lazy_channel_recovery.extend([chat, other]);
        data.channel_recovery.push_back(super::ChannelRecovery {
            chat_id: chat,
            due_at: now + 60,
            watching: true,
        });
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    super::observe_history_dialog(handle, chat);
    assert!(super::updates_ready(handle, Some(chat)));
    super::set_visible_update_dialog(handle, None);
    crate::config::update_lazy_sync_config(handle, true, Vec::new());
    super::observe_history_dialog(handle, chat);
    assert!(!super::updates_ready(handle, Some(chat)));
    super::set_visible_update_dialog(handle, Some(chat));
    super::observe_history_dialog(handle, other);
    assert!(super::updates_ready(handle, Some(chat)));
    assert!(!super::updates_ready(handle, Some(other)));
    assert!(!super::updates_ready(handle, None));
    client
        .data
        .lock()
        .channel_flood_until
        .insert(chat, now + 60);
    assert!(!super::updates_ready(handle, Some(chat)));
    client.data.lock().channel_flood_until.clear();

    let drained = super::drain_updates_with(
        handle,
        || now,
        || started,
        |_, _| Ok(Some(Vec::new())),
        |_, _| panic!("cursor already initialized"),
        |_, _, _, _, _, _| panic!("account difference already settled"),
        |_, _, _, _, peer, pts| {
            assert_eq!((peer, pts), (chat, 10));
            Ok(super::updates_rpc::ChannelDifferencePage {
                events: vec![new_message(chat, 11)],
                pts: 11,
                final_page: true,
                timeout: Some(30),
                pending_channels: Vec::new(),
            })
        },
    )
    .unwrap();
    assert_eq!(drained.batches.len(), 1);
    assert_eq!(drained.batches[0].channel_pts_after[0].chat_id, chat);
    assert_eq!(drained.batches[0].channel_pts_after[0].pts, 11);
    assert!(client.data.lock().lazy_channel_recovery.contains(&other));
    assert!(!super::updates_ready(handle, Some(chat)));
    super::set_visible_update_dialog(handle, Some(other));
    assert!(super::updates_ready(handle, Some(other)));
    super::set_visible_update_dialog(handle, None);
    assert!(!super::updates_ready(handle, Some(other)));
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

fn queue(handle: u64, id: i32) -> DurableBatch {
    let client = get_client(handle).unwrap();
    let mut d = client.data.lock();
    let batch =
        Arc::make_mut(&mut d.journal).push(vec![message_event(id)], cursor(id), vec![(9, id)]);
    d.updates = cursor(id);
    d.persist_epoch += 1;
    batch
}

fn message_push(id: i32, pts: i32) -> Vec<u8> {
    use mono_proto::codec::{Encoder, TlEncode};
    use mono_proto::latest::api::{
        Message, MessageConstructor, Peer, PeerChatConstructor, Update,
        UpdateNewMessageConstructor, UpdateShortConstructor, Updates,
    };

    let message = Message::Message(MessageConstructor {
        flags: 0,
        out: None,
        mentioned: None,
        media_unread: None,
        silent: None,
        post: None,
        from_scheduled: None,
        legacy: None,
        edit_hide: None,
        pinned: None,
        noforwards: None,
        invert_media: None,
        flags2: 0,
        offline: None,
        video_processing_pending: None,
        paid_suggested_post_stars: None,
        paid_suggested_post_ton: None,
        id,
        from_id: None,
        from_boosts_applied: None,
        from_rank: None,
        peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 })),
        saved_peer_id: None,
        fwd_from: None,
        via_bot_id: None,
        via_business_bot_id: None,
        guestchat_via_from: None,
        reply_to: None,
        date: 100,
        message: "fixture push body".into(),
        media: None,
        reply_markup: None,
        entities: None,
        views: None,
        forwards: None,
        replies: None,
        edit_date: None,
        post_author: None,
        grouped_id: None,
        reactions: None,
        restriction_reason: None,
        ttl_period: None,
        quick_reply_shortcut_id: None,
        effect: None,
        factcheck: None,
        report_delivery_until_date: None,
        paid_message_stars: None,
        suggested_post: None,
        schedule_repeat_period: None,
        summary_from_language: None,
        rich_message: None,
    });
    let packet = Updates::UpdateShort(UpdateShortConstructor {
        update: Box::new(Update::UpdateNewMessage(UpdateNewMessageConstructor {
            message: Box::new(message),
            pts,
            pts_count: 1,
        })),
        date: 101,
    });
    let mut encoder = Encoder::new();
    packet.encode(&mut encoder).unwrap();
    encoder.into_bytes()
}

#[test]
fn admitted_push_evidence_identifies_the_real_persisted_batch_but_not_redelivery() {
    use mono_proto_types::dto::AdmittedPushMessageDto;

    let path = temp_session("admitted-push");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.seen_messages.insert((-3, 10));
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let first_observed_at = std::time::Instant::now() - std::time::Duration::from_millis(80);
    let result = super::drain_updates_with(
        handle,
        super::recovery_now,
        std::time::Instant::now,
        // Substitute an available live lane without opening a connection.
        |_, _| {
            let mut packets: Vec<_> = [
                message_push(12, 108), // unresolved gap
                message_push(11, 101), // admitted
                message_push(13, 101), // duplicate pts
                message_push(10, 102), // admitted pts, discarded event
            ]
            .into_iter()
            .map(|body| super::UpdatePacket {
                body,
                origin: super::UpdatePacketOrigin::AuthenticatedUnsolicited {
                    authenticated_at: std::time::Instant::now(),
                    first_observed_at: Some(first_observed_at),
                },
            })
            .collect();
            packets.push(super::UpdatePacket {
                body: message_push(14, 103),
                origin: super::UpdatePacketOrigin::RpcResponse,
            });
            packets.push(super::UpdatePacket {
                body: message_push(15, 104),
                origin: super::UpdatePacketOrigin::Retransmitted,
            });
            Ok(Some(packets))
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("unexpected account difference"),
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    let [batch] = result.batches.as_slice() else {
        panic!("expected one batch")
    };
    let identity = AdmittedPushMessageDto {
        account_generation: batch.account_generation,
        batch_id: batch.batch_id,
        chat_id: -3,
        message_id: 11,
    };
    assert_eq!(result.admitted_push_messages, [identity]);
    assert_eq!(
        result.admitted_push_timing,
        [mono_proto_types::dto::AdmittedPushTiming {
            forum_topic_hint: Some(0),
            message: identity,
            first_observed_at,
            sent_at_unix_seconds: 100,
        }]
    );
    assert_eq!(batch.cursor_after.as_ref().unwrap().pts, 104);

    // Simulate restart without a shutdown flush. Only the batch, not its
    // drain-only provenance, should be available from the saved journal.
    crate::registry::CLIENTS.lock().remove(&handle);
    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let drain = super::drain_updates(restarted).unwrap();
    assert!(drain.replay_required);
    assert!(drain.admitted_push_messages.is_empty());
    assert!(drain.admitted_push_timing.is_empty());
    let pending = pending_update_batches(restarted).unwrap();
    let [replay] = pending.as_slice() else {
        panic!("expected one replay batch")
    };
    assert_eq!(
        (replay.account_generation, replay.batch_id),
        (identity.account_generation, identity.batch_id)
    );
    let [
        UpdateEventDto::NewMessage { message },
        UpdateEventDto::NewMessage { message: rpc },
        UpdateEventDto::NewMessage { message: copied },
    ] = replay.events.as_slice()
    else {
        panic!("expected the original push, RPC result and copied message");
    };
    assert_eq!(
        (message.chat_id, message.id),
        (identity.chat_id, identity.message_id)
    );
    assert_eq!((rpc.chat_id, rpc.id), (-3, 14));
    assert_eq!((copied.chat_id, copied.id), (-3, 15));
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn expired_global_gap_recovers_during_live_message_delivery() {
    let path = temp_session("global-recovery-during-delivery");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    {
        let mut io = client.main.lock();
        io.snapshot.auth_key = Some(vec![1; 256]);
        io.pending_push.append(vec![message_push(12, 108)]);
        assert!(
            !io.pending_push
                .resolve(
                    std::time::Instant::now() - std::time::Duration::from_secs(1),
                    |_| Ok::<_, ()>(false),
                )
                .unwrap()
        );
    }
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    let mut called = false;
    let drain = super::drain_updates_with(
        handle,
        super::recovery_now,
        std::time::Instant::now,
        |_, _| {
            Ok(Some(vec![super::UpdatePacket {
                body: message_push(11, 101),
                origin: super::UpdatePacketOrigin::RpcResponse,
            }]))
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, state, _| {
            called = true;
            assert_eq!(state.pts, 101);
            state.pts = 108;
            Ok((Vec::new(), false))
        },
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    assert!(called);
    let [batch] = drain.batches.as_slice() else {
        panic!("expected one batch")
    };
    assert!(batch.events.iter().any(|event| matches!(event,
        UpdateEventDto::NewMessage { message } if message.id == 11
    )));
    assert_eq!(batch.cursor_after.as_ref().unwrap().pts, 108);
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

fn park_caught_up_updates(client: &crate::client::Client) -> std::net::TcpListener {
    use mono_proto_runtime::{rpc, tcp};
    use std::net::TcpListener;
    let dc_id = client.data.lock().home_dc;
    let now = super::Instant::now();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    let conn = tcp::connect_obfuscated_timeout_obf(&endpoint, 2, Some(2), None).unwrap();
    client.main.lock().transport = Some(rpc::LiveTransport {
        ping_sent: None,
        updates_caught_up_at: Some(now),
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id,
        endpoint,
        conn,
        framing: Default::default(),
        input: Default::default(),
        recv_buf: Vec::new(),
        last_io: now,
    });
    listener
}

fn seed_expired_global_gap(client: &crate::client::Client) {
    let mut io = client.main.lock();
    io.pending_push.append(vec![message_push(12, 108)]);
    assert!(
        !io.pending_push
            .resolve(
                super::Instant::now() - super::Duration::from_secs(1),
                |_| Ok::<_, ()>(false)
            )
            .unwrap()
    );
}

#[test]
fn live_difference_batches_replay_until_the_scheduled_ack_save() {
    use mono_proto_storage::session_store::FileSessionStore;
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let _recording = PerfRecording::start();
    let path = temp_session("live-difference-ack-reopen");
    let open_client = || create_client(1, "hash".into(), path.to_string_lossy().into());
    let handle = open_client();
    let client = get_client(handle).unwrap();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    let _listener = park_caught_up_updates(&client);
    seed_expired_global_gap(&client);
    client
        .policy
        .main_session_allowance
        .store(1, Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let message_ids = |events: &[UpdateEventDto]| {
        events
            .iter()
            .filter_map(|event| match event {
                UpdateEventDto::NewMessage { message } => Some(message.id),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let saved_cursor = |pts| {
        Some(UpdatesStateDto {
            pts,
            qts: 0,
            date: 101,
            seq: 1,
        })
    };
    let mut live_packets = [message_push(11, 101), message_push(13, 109)].into_iter();
    let store = FileSessionStore::new(&path);
    let mut batches = Vec::new();
    for (needs_difference, page, pts_after, ids) in [
        (false, Some((101, 105, 20, true)), 105, &[11, 20][..]),
        (true, Some((105, 108, 12, false)), 108, &[12][..]),
        (false, None, 109, &[13][..]),
    ] {
        let mut page = page;
        let drained = super::drain_updates_with(
            handle,
            super::recovery_now,
            Instant::now,
            |_, catch_up_pending| {
                assert_eq!(catch_up_pending, needs_difference);
                if catch_up_pending {
                    // Live traffic stays queued while the next difference page is fetched.
                    assert_eq!(live_packets.len(), 1);
                    return Ok(None);
                }
                Ok(Some(vec![super::UpdatePacket {
                    body: live_packets.next().expect("queued live packet"),
                    origin: fixture_origin(true),
                }]))
            },
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, state, _| {
                let (before, after, id, has_more) = page.take().expect("unexpected difference");
                assert_eq!(state.pts, before);
                state.pts = after;
                Ok((vec![new_message(-3, id)], has_more))
            },
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
        .unwrap();
        assert!(page.is_none(), "expected difference page to run");
        assert!(!drained.replay_required);
        let [batch] = drained.batches.as_slice() else {
            panic!("expected one durable batch at pts {pts_after}");
        };
        assert_eq!(batch.cursor_after, saved_cursor(pts_after));
        assert_eq!(message_ids(&batch.events), ids);
        batches.push((batch.account_generation, batch.batch_id));

        let saved = store
            .load_with_migration(|_| panic!("in-test session must need no migration"))
            .unwrap()
            .expect("drain must save the session before returning");
        assert_eq!(saved.updates, saved_cursor(pts_after));
        assert_eq!(saved.journal.account_generation, batch.account_generation);
        assert_eq!(saved.journal.batches.len(), batches.len());
        let saved_batch = saved.journal.batches.back().unwrap();
        assert_eq!(saved_batch.batch_id, batch.batch_id);
        assert_eq!(saved_batch.cursor_after, batch.cursor_after);
        assert_eq!(message_ids(&saved_batch.events), ids);
    }
    assert_eq!(live_packets.len(), 0);
    {
        let data = client.data.lock();
        let trace = &data.global_gap_trace;
        let (started, None) = trace.tracked(batches[0].1).unwrap() else {
            panic!("premature ack")
        };
        assert_eq!(trace.tracked(batches[1].1), Some((started, None)));
        assert_eq!(trace.tracked(batches[2].1), None);
        assert!(trace.observation.is_none());
    }

    let (generation, acknowledged) = batches[0];
    let previous_epoch = client.data.lock().persisted_epoch;
    let deadline = Instant::now() + Duration::from_secs(5);
    acknowledge_update_batch(handle, generation, acknowledged).unwrap();
    let ack_epoch = client.data.lock().persist_epoch;
    assert_eq!(ack_epoch, previous_epoch + 1);
    while client.persist_running.load(Ordering::Acquire) {
        assert!(
            Instant::now() < deadline,
            "scheduled ack save did not finish within five seconds"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!client.persist_exhausted.load(Ordering::Acquire));
    assert!(!client.persist_queued.load(Ordering::Acquire));
    assert_eq!(client.data.lock().persisted_epoch, ack_epoch);
    {
        let data = client.data.lock();
        assert_eq!(data.global_gap_trace.tracked(acknowledged), None);
        assert!(data.global_gap_trace.tracked(batches[1].1).is_some());
    }

    // Bypass shutdown's flush so the reopen observes only the scheduled ack save.
    crate::registry::CLIENTS.lock().remove(&handle);
    client.connections.close();
    drop(client);
    let reopened = open_client();
    let drained = super::drain_updates(reopened).unwrap();
    assert!(drained.replay_required);
    assert!(drained.batches.is_empty());
    assert_eq!(
        get_client(reopened).unwrap().data.lock().updates,
        saved_cursor(109)
    );
    let pending = pending_update_batches(reopened).unwrap();
    let [final_page, resumed_push] = pending.as_slice() else {
        panic!("expected only the unacknowledged difference page and live batch");
    };
    for (batch, id, pts, ids) in [
        (final_page, batches[1], 108, &[12][..]),
        (resumed_push, batches[2], 109, &[13][..]),
    ] {
        assert_eq!((batch.account_generation, batch.batch_id), id);
        assert_eq!(batch.cursor_after, saved_cursor(pts));
        assert_eq!(message_ids(&batch.events), ids);
    }
    destroy_client(reopened);
    let _ = std::fs::remove_file(path);
}

#[test]
fn global_gap_trace_survives_empty_pages_and_failed_saves_without_claiming_live_events() {
    use super::{Duration, Instant, Ordering};
    use mono_proto_storage::session_store::FileSessionStore;

    let _recording = PerfRecording::start();
    let path = temp_session("gap-trace-save");
    let blocker = path.with_extension("blocked");
    std::fs::create_dir(&blocker).unwrap();
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    let _listener = park_caught_up_updates(&client);
    client
        .policy
        .main_session_allowance
        .store(1, Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let drain = |pushes, pts, events, more| {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            Instant::now,
            |_, _| Ok(pushes),
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, state, _| {
                state.pts = pts;
                Ok((events, more))
            },
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
    };
    let periodic = drain(None, 100, vec![new_message(-3, 10)], false).unwrap();
    assert_eq!(
        client
            .data
            .lock()
            .global_gap_trace
            .tracked(periodic.batches[0].batch_id),
        None
    );

    seed_expired_global_gap(&client);
    let mixed = drain(
        Some(vec![super::UpdatePacket {
            body: message_push(11, 101),
            origin: fixture_origin(true),
        }]),
        105,
        vec![new_message(-3, 11)],
        true,
    )
    .unwrap();
    let [live] = mixed.batches.as_slice() else {
        panic!("expected only live message")
    };
    assert_eq!(live.events.len(), 1);
    let started = {
        let data = client.data.lock();
        assert_eq!(data.global_gap_trace.tracked(live.batch_id), None);
        data.global_gap_trace.observation.unwrap()
    };
    assert!(
        drain(None, 105, Vec::new(), true)
            .unwrap()
            .batches
            .is_empty()
    );
    assert!(client.data.lock().global_gap_trace.observation == Some(started));
    let (_, started) = started;

    client.data.lock().session_path = blocker.clone();
    assert!(drain(None, 108, vec![new_message(-3, 12)], false).is_err());
    let batch_id = {
        let mut data = client.data.lock();
        let id = data.journal.batches.back().unwrap().batch_id;
        assert_eq!(data.global_gap_trace.tracked(id), Some((started, None)));
        assert!(data.global_gap_trace.observation.is_none());
        data.session_path = path.clone();
        id
    };
    let replay = pending_update_batches(handle).unwrap();
    let recovered = replay.last().unwrap();
    assert_eq!(recovered.batch_id, batch_id);
    let generation = recovered.account_generation;
    acknowledge_update_batch(handle, generation + 1, batch_id).unwrap();
    assert_eq!(
        client.data.lock().global_gap_trace.tracked(batch_id),
        Some((started, None))
    );

    let main = client.main.lock();
    client.data.lock().session_path = blocker.clone();
    acknowledge_update_batch(handle, generation, batch_id).unwrap();
    acknowledge_update_batch(handle, generation, batch_id).unwrap();
    let ack_epoch = {
        let mut data = client.data.lock();
        let epoch = data.persist_epoch;
        let journal = Arc::clone(&data.journal);
        data.global_gap_trace
            .saved(epoch - 1, &journal, Instant::now());
        assert_eq!(
            data.global_gap_trace.tracked(batch_id),
            Some((started, Some(epoch)))
        );
        epoch
    };
    drop(main);
    let deadline = Instant::now() + Duration::from_secs(5);
    while client.persist_running.load(Ordering::Acquire) {
        assert!(Instant::now() < deadline, "failed ack save did not finish");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(client.persist_exhausted.load(Ordering::Acquire));
    {
        let mut data = client.data.lock();
        assert!(data.persisted_epoch < ack_epoch);
        assert_eq!(
            data.global_gap_trace.tracked(batch_id),
            Some((started, Some(ack_epoch)))
        );
        data.session_path = path.clone();
    }
    flush_persist(&client);
    assert_eq!(client.data.lock().global_gap_trace.tracked(batch_id), None);
    let saved = FileSessionStore::new(&path)
        .load_with_migration(|_| panic!("unexpected migration"))
        .unwrap()
        .unwrap();
    assert!(
        !saved
            .journal
            .batches
            .iter()
            .any(|batch| batch.batch_id == batch_id)
    );
    destroy_client(handle);
    std::fs::remove_dir(blocker).unwrap();
    std::fs::remove_file(path).unwrap();
}

#[test]
fn global_gap_trace_is_bounded_and_resets_for_account_and_recording() {
    use mono_proto_media::perf;
    use mono_proto_updates::rpc::GlobalCursorGap;
    let _recording = PerfRecording::start();
    let path = temp_session("gap-trace-scope");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let mut data = client.data.lock();
    data.user_id = Some(42);
    let now = super::Instant::now();
    let scope = data.global_gap_scope();
    let trace = data.global_gap_trace(scope).unwrap();
    trace.observe(Some((GlobalCursorGap::Pts(7), now)));
    for id in 1..=MAX_UNACKED_BATCHES as i64 {
        assert!(trace.admit(id, now, now));
        trace.acknowledge(id, 4);
    }
    assert!(!trace.admit(MAX_UNACKED_BATCHES as i64 + 1, now, now));
    assert!(trace.tracked(1).is_some());
    Arc::make_mut(&mut data.journal).reset_account();
    assert!(data.global_gap_trace(scope).is_none());
    let scope = data.global_gap_scope();
    let trace = data.global_gap_trace(scope).unwrap();
    assert!(trace.tracked(1).is_none() && trace.observation.is_none());
    trace.observe(Some((GlobalCursorGap::Pts(7), now)));
    assert!(trace.admit(1, now, now));
    perf::set_enabled(false);
    perf::set_enabled(true);
    assert!(data.global_gap_trace(scope).is_none());
    let scope = data.global_gap_scope();
    let trace = data.global_gap_trace(scope).unwrap();
    assert!(trace.tracked(1).is_none() && trace.observation.is_none());
    drop(data);
    destroy_client(handle);
}

#[test]
fn a_filled_global_gap_does_not_start_the_clock_for_a_later_gap() {
    use mono_proto_updates::rpc::GlobalCursorGap;
    let _recording = PerfRecording::start();
    let path = temp_session("replaced-global-gap");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    let _listener = park_caught_up_updates(&client);
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    let now = super::Instant::now();
    for (at, positions, missing) in [
        (now, &[103][..], 102),
        (
            now + super::Duration::from_millis(20),
            &[101, 102, 108][..],
            107,
        ),
    ] {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || at,
            |_, _| {
                Ok(Some(
                    positions
                        .iter()
                        .map(|&pts| super::UpdatePacket {
                            body: message_push(pts, pts),
                            origin: fixture_origin(true),
                        })
                        .collect(),
                ))
            },
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, _| Ok((Vec::new(), true)),
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
        .unwrap();
        assert!(
            client.data.lock().global_gap_trace.observation
                == Some((GlobalCursorGap::Pts(missing), at))
        );
    }
    destroy_client(handle);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn unknown_global_due_gets_reserved_and_rechecked_after_lane_acquisition() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};
    let path = temp_session("unknown-global-turn");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    client.interactive_waiters.store(1, Ordering::Release);
    let now = Instant::now();
    let gate = client
        .main_gate
        .try_acquire(mono_proto_runtime::scheduler::RequestClass::InteractiveRead)
        .unwrap();
    let main = client.main.lock();
    super::drain_updates_with(
        handle,
        super::recovery_now,
        || now,
        |_, _| panic!("unexpected receive"),
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("too early"),
        |_, _, _, _, _, _| panic!("unexpected channel"),
    )
    .unwrap();
    let (tx, rx) = mpsc::channel();
    let other = client.clone();
    let worker = std::thread::spawn(move || {
        let notified = AtomicBool::new(false);
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || {
                if !notified.swap(true, Ordering::SeqCst) {
                    tx.send(()).unwrap();
                }
                now + Duration::from_secs(6)
            },
            |_, _| panic!("unexpected receive"),
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, state, _| {
                assert!(other.active_update_request.lock().protected);
                assert_eq!(state.pts, 100);
                state.pts = 101;
                Ok((vec![message_event(24)], false))
            },
            |_, _, _, _, _, _| panic!("unexpected channel"),
        )
    });
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(main);
    drop(gate);
    let result = worker.join().unwrap().unwrap();
    assert_eq!(result.batches.len(), 1);
    assert_eq!(result.batches[0].cursor_after.as_ref().unwrap().pts, 101);
    client.interactive_waiters.store(0, Ordering::Release);
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn aged_global_turn_runs_one_page_under_contention_and_replays() {
    let path = temp_session("reserved-global-turn");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    let now = std::time::Instant::now();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    client
        .interactive_waiters
        .store(1, super::Ordering::Release);
    let poll = |at| {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || at,
            |_, _| panic!("unexpected receive"),
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, _| panic!("unexpected global difference"),
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
        .unwrap();
    };
    poll(now);
    client.data.lock().difference_flood_wait = Some((now, std::time::Duration::from_secs(10)));
    poll(now + std::time::Duration::from_secs(6));
    client.data.lock().difference_flood_wait = None;
    poll(now + std::time::Duration::from_secs(7));
    let mut calls = 0;
    let result = super::drain_updates_with(
        handle,
        super::recovery_now,
        || now + std::time::Duration::from_secs(13),
        |_, _| panic!("unexpected receive"),
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, state, _| {
            calls += 1;
            assert!(client.active_update_request.lock().protected);
            assert_eq!(state.pts, 100);
            state.pts = 101;
            Ok((vec![message_event(23)], true))
        },
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(result.batches.len(), 1);
    assert_eq!(result.batches[0].cursor_after.as_ref().unwrap().pts, 101);
    client
        .interactive_waiters
        .store(0, super::Ordering::Release);
    crate::registry::CLIENTS.lock().remove(&handle);
    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let batches = pending_update_batches(restarted).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].cursor_after.as_ref().unwrap().pts, 101);
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
#[ignore = "46s synthetic recovery harness; run with -- --ignored --nocapture"]
fn measure_three_global_recovery_pages_under_continuous_interactive_reads() {
    use crate::access::InteractiveWaiter;
    use mono_proto_runtime::scheduler::RequestClass;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    let path = temp_session("three-queued-global-pages");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let started = Instant::now();
    let stopping = Arc::new(AtomicBool::new(false));
    let reads = Arc::new(AtomicU64::new(0));
    let workers = (0..2)
        .map(|_| {
            let (client, stopping, reads) = (client.clone(), stopping.clone(), reads.clone());
            std::thread::spawn(move || {
                let mut samples = vec![];
                while !stopping.load(Ordering::Acquire)
                    && started.elapsed() < Duration::from_secs(55)
                {
                    client.interactive_waiters.fetch_add(1, Ordering::AcqRel);
                    let _waiter = InteractiveWaiter(&client.interactive_waiters);
                    let wait_since = Instant::now();
                    let _gate = client
                        .main_gate
                        .acquire(RequestClass::InteractiveRead)
                        .unwrap();
                    let granted = Instant::now();
                    samples.push((wait_since, granted));
                    let _io = client.main.lock();
                    reads.fetch_add(1, Ordering::Relaxed);
                    std::thread::sleep(Duration::from_millis(8));
                }
                samples
            })
        })
        .collect::<Vec<_>>();
    while reads.load(Ordering::Relaxed) == 0 && started.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(reads.load(Ordering::Relaxed) > 0);

    let mut pages = vec![];
    let mut durable_at = vec![];
    let mut receipts = vec![];
    while pages.len() < 3 && started.elapsed() < Duration::from_secs(50) {
        let result = super::drain_updates_with(
            handle,
            super::recovery_now,
            Instant::now,
            |_, _| panic!("unexpected receive"),
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, state, _| {
                let page = pages.len();
                assert!(client.active_update_request.lock().protected);
                assert!(client.interactive_waiters.load(Ordering::Acquire) > 0);
                assert_eq!(state.pts, 100 + page as i32);
                let entered = Instant::now();
                std::thread::sleep(Duration::from_millis([100, 250, 500][page]));
                pages.push((entered, Instant::now(), reads.load(Ordering::Relaxed)));
                state.pts += 1;
                Ok((vec![message_event(40 + page as i32)], page < 2))
            },
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
        .unwrap();
        for batch in result.batches {
            durable_at.push(Instant::now());
            let persisted = pending_update_batches(handle).unwrap();
            assert_eq!(persisted.len(), 1);
            assert_eq!(persisted[0].batch_id, batch.batch_id);
            receipts.push(batch.cursor_after.as_ref().unwrap().pts);
            acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    flush_persist(&client);
    let catch_up = started.elapsed();
    stopping.store(true, Ordering::Release);
    let samples = workers
        .into_iter()
        .flat_map(|worker| worker.join().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(receipts, [101, 102, 103]);
    assert!(pages.windows(2).all(|pair| pair[0].2 < pair[1].2));
    assert!(pending_update_batches(handle).unwrap().is_empty());

    let p95 = |values: &mut Vec<u128>| {
        values.sort_unstable();
        values[(values.len() * 95).div_ceil(100) - 1]
    };
    let mut waits = samples
        .iter()
        .map(|(start, end)| end.duration_since(*start).as_micros())
        .collect::<Vec<_>>();
    let overall_p95 = p95(&mut waits);
    eprintln!(
        "PROBE recovery reads={} gate_p95_us={} gate_max_us={} final_durable_ms={} final_ack_flush_ms={}",
        waits.len(),
        overall_p95,
        waits.last().unwrap(),
        durable_at
            .last()
            .unwrap()
            .duration_since(started)
            .as_millis(),
        catch_up.as_millis()
    );
    for (i, ((from, to, _), committed)) in pages.iter().zip(durable_at).enumerate() {
        let mut overlap = samples
            .iter()
            .filter(|(wait_from, wait_to)| *wait_from < *to && *wait_to > *from)
            .map(|(from, to)| to.duration_since(*from).as_micros())
            .collect::<Vec<_>>();
        assert!(!overlap.is_empty());
        let tail = p95(&mut overlap);
        eprintln!(
            "PROBE page={} start_ms={} rpc_ms={} durable_ms={} overlap_reads={} overlap_p95_us={} overlap_max_us={}",
            i + 1,
            from.duration_since(started).as_millis(),
            to.duration_since(*from).as_millis(),
            committed.duration_since(started).as_millis(),
            overlap.len(),
            tail,
            overlap.last().unwrap()
        );
    }
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn aged_lazy_turn_runs_under_contention_and_keeps_durable_gap() {
    use mono_proto_types::peers::{CachedPeer, PeerKind};
    let path = temp_session("reserved-lazy-turn");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let chat = super::chat_id_for_channel(17);
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    let now = std::time::Instant::now();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.lazy_channel_updates = true;
        data.lazy_channel_recovery.insert(chat);
        data.channel_recovery.push_back(super::ChannelRecovery {
            chat_id: chat,
            due_at: 0,
            watching: false,
        });
        data.peers.insert(
            chat,
            CachedPeer {
                kind: PeerKind::Channel,
                id: 17,
                access_hash: 123,
                min_hash: false,
            },
        );
        let session = data.home_session_id;
        data.lazy_reservation_age
            .observe(Some((session, 0)), now - std::time::Duration::from_secs(6));
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    client
        .interactive_waiters
        .store(1, super::Ordering::Release);
    let mut called = false;
    let drain = super::drain_updates_with_lazy(
        handle,
        super::recovery_now,
        || now,
        |_, _| panic!("unexpected receive"),
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("unexpected global difference"),
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
        |_, _, _, _, _, batch| {
            called = true;
            assert_eq!(batch, [chat]);
            assert!(client.active_update_request.lock().protected);
            Ok(super::updates_rpc::LazyChannelPage {
                chats: Vec::new(),
                unresolved: Vec::new(),
            })
        },
    )
    .unwrap();
    assert!(called);
    assert!(drain.batches.is_empty());
    let data = client.data.lock();
    assert!(
        data.channel_recovery
            .iter()
            .any(|entry| entry.chat_id == chat && !entry.watching)
    );
    assert!(!data.lazy_channel_recovery.contains(&chat));
    let session = data.home_session_id;
    drop(data);
    persist_journal_sync(&client, session).unwrap();
    client
        .interactive_waiters
        .store(0, super::Ordering::Release);
    destroy_client(handle);
    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let restored = get_client(restarted).unwrap();
    assert!(
        restored
            .data
            .lock()
            .channel_recovery
            .iter()
            .any(|entry| entry.chat_id == chat && !entry.watching)
    );
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn aged_open_channel_recovery_runs_one_reserved_turn_with_interactive_waiter() {
    let path = temp_session("reserved-channel-turn");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let chat = mono_proto_types::peers::chat_id_for_channel(7);
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    let now = std::time::Instant::now();
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.channel_pts.insert(chat, 50);
        data.last_history_chat_id = chat;
        data.channel_recovery.push_back(super::ChannelRecovery {
            chat_id: chat,
            due_at: 0,
            watching: false,
        });
        let session = data.home_session_id;
        data.channel_reservation_age.observe(
            Some((session, chat)),
            now - std::time::Duration::from_secs(6),
        );
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    client
        .interactive_waiters
        .store(1, super::Ordering::Release);
    let mut calls = 0;
    let drain = super::drain_updates_with(
        handle,
        super::recovery_now,
        || now,
        |_, _| panic!("reserved turn must not receive"),
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("unexpected global difference"),
        |_, _, _, _, requested, pts| {
            calls += 1;
            assert_eq!((requested, pts), (chat, 50));
            assert!(client.active_update_request.lock().protected);
            Ok(super::updates_rpc::ChannelDifferencePage {
                events: vec![new_message(chat, 11)],
                pts: 51,
                final_page: true,
                timeout: None,
                pending_channels: Vec::new(),
            })
        },
    )
    .unwrap();
    assert_eq!(calls, 1);
    let [batch] = drain.batches.as_slice() else {
        panic!("expected durable batch")
    };
    assert_eq!(batch.channel_pts_after[0].pts, 51);
    assert_eq!(batch.cursor_after.as_ref().unwrap().pts, 100);
    assert!(!client.active_update_request.lock().protected);
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
    client
        .interactive_waiters
        .store(0, super::Ordering::Release);
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn due_channel_recovery_runs_despite_live_message_delivery() {
    let path = temp_session("channel-recovery-during-delivery");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let chat_id = mono_proto_types::peers::chat_id_for_channel(7);
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.channel_pts.insert(chat_id, 50);
        data.last_history_chat_id = chat_id;
        data.channel_recovery.push_back(super::ChannelRecovery {
            chat_id,
            due_at: 0,
            watching: false,
        });
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    let mut requests = Vec::new();
    let drain = super::drain_updates_with(
        handle,
        super::recovery_now,
        std::time::Instant::now,
        |_, _| {
            Ok(Some(vec![super::UpdatePacket {
                body: message_push(11, 101),
                origin: super::UpdatePacketOrigin::RpcResponse,
            }]))
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("unexpected account difference"),
        |_, _, _, _, requested_chat, pts| {
            requests.push((requested_chat, pts));
            Ok(super::updates_rpc::ChannelDifferencePage {
                events: Vec::new(),
                pts: 51,
                final_page: true,
                timeout: None,
                pending_channels: Vec::new(),
            })
        },
    )
    .unwrap();
    assert_eq!(requests, [(chat_id, 50)]);
    let [batch] = drain.batches.as_slice() else {
        panic!("expected one batch");
    };
    assert!(batch.events.iter().any(|event| matches!(event,
        UpdateEventDto::NewMessage { message } if message.id == 11
    )));
    assert_eq!(batch.channel_pts_after[0].pts, 51);
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn reconnect_requires_a_new_difference_before_admitting_live_recovery_evidence() {
    use mono_proto_runtime::{rpc, tcp};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let path = temp_session("reconnected-catch-up");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let dc_id = {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
        data.home_dc
    };
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    let connect = |updates_caught_up_at| {
        let conn = tcp::connect_obfuscated_timeout_obf(&endpoint, 2, Some(2), None).unwrap();
        let (_peer, _) = listener.accept().unwrap();
        client.main.lock().transport = Some(rpc::LiveTransport {
            ping_sent: None,
            updates_caught_up_at,
            updates: Vec::new(),
            updates_bytes: 0,
            dc_id,
            endpoint: endpoint.clone(),
            conn,
            framing: Default::default(),
            input: Default::default(),
            recv_buf: Vec::new(),
            last_io: Instant::now(),
        });
    };
    let drain_push = |id, pts| {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            Instant::now,
            |_, needs_difference| {
                assert!(!needs_difference);
                let observed = Instant::now();
                Ok(Some(vec![super::UpdatePacket {
                    body: message_push(id, pts),
                    origin: super::UpdatePacketOrigin::AuthenticatedUnsolicited {
                        authenticated_at: observed,
                        first_observed_at: Some(observed),
                    },
                }]))
            },
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, _| panic!("unexpected account difference"),
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
        .unwrap()
    };

    let before = Instant::now() - Duration::from_millis(100);
    connect(Some(before));
    let first = drain_push(11, 101);
    assert_eq!(first.catch_up_completed_at, Some(before));
    let batch = &first.batches[0];
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();

    connect(None);
    assert!(super::notification_recovery_boundary(handle).is_none());
    let recovery = super::drain_updates_with(
        handle,
        super::recovery_now,
        Instant::now,
        |_, needs_difference| {
            assert!(needs_difference);
            Ok(None)
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, live, _| {
            assert_eq!(live.pts, 101);
            Ok((Vec::new(), false))
        },
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    assert!(recovery.admitted_push_timing.is_empty());
    let after = super::notification_recovery_boundary(handle).unwrap();
    assert!(after > before);
    let second = drain_push(12, 102);
    assert_eq!(second.catch_up_completed_at, Some(after));
    assert_eq!(second.admitted_push_timing[0].message.message_id, 12);
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn pending_rechecks_batches_added_after_a_save() {
    let path = temp_session("pending-race");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let first = queue(handle, 1);
    let client = get_client(handle).unwrap();
    let mut calls = 0;
    let batches = super::pending_update_batches_with(&client, || {
        calls += 1;
        if calls == 1 {
            queue(handle, 2);
        }
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].batch_id, first.batch_id);
    assert!(client.data.lock().journal.has_undelivered());
    let both = pending_update_batches(handle).unwrap();
    assert_eq!(both.len(), 2);
    crate::registry::CLIENTS.lock().remove(&handle);
    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let restored = pending_update_batches(restarted).unwrap();
    assert_eq!(
        restored.iter().map(|b| b.batch_id).collect::<Vec<_>>(),
        both.iter().map(|b| b.batch_id).collect::<Vec<_>>()
    );
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn pending_succeeds_when_unrelated_state_changes_after_save() {
    let path = temp_session("pending-busy");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let batch = queue(handle, 1);
    let client = get_client(handle).unwrap();
    let result = super::pending_update_batches_with(&client, || {
        client.data.lock().persist_epoch += 1;
    })
    .unwrap();
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].batch_id, batch.batch_id);
    assert!(!client.data.lock().journal.has_undelivered());
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn pending_does_not_resurrect_acknowledged_batches_or_deliver_new_ones() {
    let path = temp_session("pending-ack");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let first = queue(handle, 1);
    let client = get_client(handle).unwrap();
    let batches = super::pending_update_batches_with(&client, || {
        let mut data = client.data.lock();
        let generation = data.journal.account_generation;
        assert!(Arc::make_mut(&mut data.journal).acknowledge(generation, first.batch_id));
        Arc::make_mut(&mut data.journal).push(vec![message_event(2)], cursor(2), vec![]);
        data.persist_epoch += 1;
    })
    .unwrap();
    assert!(batches.is_empty());
    assert!(client.data.lock().journal.has_undelivered());
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn pending_drops_snapshot_after_account_reset() {
    let path = temp_session("pending-reset");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    queue(handle, 1);
    let client = get_client(handle).unwrap();
    let batches = super::pending_update_batches_with(&client, || {
        let mut data = client.data.lock();
        Arc::make_mut(&mut data.journal).reset_account();
        Arc::make_mut(&mut data.journal).push(vec![message_event(2)], cursor(2), vec![]);
        data.persist_epoch += 1;
    })
    .unwrap();
    assert!(batches.is_empty());
    assert!(client.data.lock().journal.has_undelivered());
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn journal_survives_process_restart_and_is_replayable() {
    let path = temp_session("restart");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let batch = queue(handle, 5);
    let session_id = get_client(handle).unwrap().data.lock().home_session_id;
    persist_journal_sync(&get_client(handle).unwrap(), session_id).unwrap();
    destroy_client(handle);

    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let drained = crate::updates::drain_updates(restarted).unwrap();
    assert!(
        drained.replay_required,
        "unacknowledged batch must block new delivery"
    );
    let pending = pending_update_batches(restarted).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].batch_id, batch.batch_id);
    assert_eq!(pending[0].cursor_after.as_ref().map(|c| c.pts), Some(5));
    assert_eq!(pending[0].channel_pts_after[0].pts, 5);
    assert!(matches!(
        pending[0].events[0],
        UpdateEventDto::MessagesDeleted { .. }
    ));
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn dialog_refresh_before_channel_recovery_preserves_the_durable_gap() {
    let path = temp_session("dialog-refresh-channel-gap");
    let open_client = || create_client(1, "hash".into(), path.to_string_lossy().into());
    let handle = open_client();
    let client = get_client(handle).unwrap();
    let chat_id = mono_proto_types::peers::chat_id_for_channel(7);
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(1);
        data.channel_pts.insert(chat_id, 100);
        data.last_history_chat_id = chat_id;
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();
    super::with_read_lane(handle, |state| {
        mono_proto_messages::dialogs::merge_channel_pts(&mut state.channel_pts, chat_id, Some(105));
        Ok(())
    })
    .unwrap();

    let drain = |handle, expected_pts| {
        let mut requests = Vec::new();
        let result = super::drain_updates_with(
            handle,
            super::recovery_now,
            std::time::Instant::now,
            no_push,
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, _| Ok((vec![], false)),
            |_, _, _, _, requested_chat, pts| {
                requests.push((requested_chat, pts));
                let events = if pts == 100 {
                    vec![UpdateEventDto::MessagesDeleted {
                        chat_id: Some(chat_id),
                        message_ids: vec![11, 12],
                    }]
                } else {
                    vec![]
                };
                Ok(mono_proto_updates::rpc::ChannelDifferencePage {
                    events,
                    pts: 105,
                    final_page: true,
                    timeout: None,
                    pending_channels: vec![],
                })
            },
        )
        .unwrap();
        assert_eq!(requests, [(chat_id, expected_pts)]);
        assert!(!result.replay_required);
        assert!(result.admitted_push_messages.is_empty());
        result.batches
    };
    let assert_gap_batch = |batch: &mono_proto_types::dto::UpdateBatchDto| {
        assert!(matches!(
            batch.events.as_slice(),
            [UpdateEventDto::MessagesDeleted { chat_id: Some(id), message_ids }]
                if *id == chat_id && message_ids == &[11, 12]
        ));
        assert_eq!(batch.channel_pts_after.len(), 1);
        assert_eq!(batch.channel_pts_after[0].chat_id, chat_id);
        assert_eq!(batch.channel_pts_after[0].pts, 105);
    };
    let batches = drain(handle, 100);
    assert_eq!(batches.len(), 1);
    assert_gap_batch(&batches[0]);

    // Reopen without a shutdown flush: the drain must already have saved the batch.
    crate::registry::CLIENTS.lock().remove(&handle);
    let restarted = open_client();
    assert!(super::drain_updates(restarted).unwrap().replay_required);
    let replay = pending_update_batches(restarted).unwrap();
    assert_eq!(replay.len(), 1);
    assert_eq!(replay[0].batch_id, batches[0].batch_id);
    assert_gap_batch(&replay[0]);
    acknowledge_update_batch(restarted, replay[0].account_generation, replay[0].batch_id).unwrap();
    destroy_client(restarted);

    let restarted = open_client();
    assert!(pending_update_batches(restarted).unwrap().is_empty());
    let client = get_client(restarted).unwrap();
    {
        let mut data = client.data.lock();
        data.last_history_chat_id = chat_id;
        data.channel_recovery.clear();
    }
    super::start_updates(restarted).unwrap();
    assert!(drain(restarted, 105).is_empty());
    assert!(pending_update_batches(restarted).unwrap().is_empty());
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn bootstrap_retries_only_after_the_flood_wait_deadline() {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    let path = temp_session("bootstrap-flood-wait");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let started = Instant::now();
    let received = started + Duration::from_millis(250);
    let now = Cell::new(started);
    let requests = Cell::new(0);
    let drain = || {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || now.get(),
            no_push,
            |_, _| {
                let request = requests.get();
                requests.set(request + 1);
                if request == 0 {
                    now.set(received);
                    return Err(super::MtprotoError::Message("FLOOD_WAIT_17".into()));
                }
                assert_eq!(now.get(), received + Duration::from_millis(17_000));
                Ok(cursor(100).unwrap())
            },
            |_, _, _, _, live, _| {
                assert_eq!(client.data.lock().updates, None);
                assert_eq!(live.pts, 100);
                live.pts = 105;
                Ok((vec![new_message(7, 11)], false))
            },
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
    };
    assert!(matches!(
        drain(),
        Err(super::MtprotoError::Message(message)) if message == "FLOOD_WAIT_17"
    ));
    assert_eq!(client.data.lock().updates, None);

    now.set(received + Duration::from_millis(16_999));
    super::start_updates(handle).unwrap();
    super::clear_active_dialog(handle).unwrap();
    let pending = drain().unwrap();
    assert!(!pending.replay_required);
    assert!(pending.batches.is_empty());
    assert!(pending_update_batches(handle).unwrap().is_empty());
    assert_eq!(requests.get(), 1);
    assert_eq!(client.data.lock().updates, None);

    now.set(received + Duration::from_millis(17_000));
    let recovered = drain().unwrap();
    assert_eq!(requests.get(), 2);
    assert_eq!(client.data.lock().updates, cursor(105));
    assert_eq!(recovered.batches.len(), 1);
    assert_eq!(recovered.batches[0].cursor_after, cursor(105));
    assert!(recovered.admitted_push_messages.is_empty());
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn account_difference_retries_only_after_the_flood_wait_deadline() {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    let path = temp_session("account-difference-flood-wait");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let started = Instant::now();
    let received = started + Duration::from_millis(250);
    let now = Cell::new(started);
    let mut requests = Vec::new();
    let mut drain = || {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || now.get(),
            no_push,
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, live, _| {
                requests.push(live.pts);
                if requests.len() == 1 {
                    now.set(received);
                    return Err(super::MtprotoError::Message("FLOOD_WAIT_17".into()));
                }
                live.pts = 105;
                Ok((vec![message_event(11)], false))
            },
            |_, _, _, _, _, _| panic!("unexpected channel difference"),
        )
    };
    assert!(matches!(
        drain(),
        Err(super::MtprotoError::Message(message)) if message == "FLOOD_WAIT_17"
    ));
    now.set(received + Duration::from_millis(16_999));
    let pending = drain().unwrap();
    assert!(!pending.replay_required);
    assert!(pending.batches.is_empty());
    assert!(pending_update_batches(handle).unwrap().is_empty());
    assert_eq!(client.data.lock().updates, cursor(100));

    now.set(received + Duration::from_millis(17_000));
    let recovered = drain().unwrap();
    assert_eq!(requests, [100, 100]);
    assert_eq!(client.data.lock().updates, cursor(105));
    assert_eq!(recovered.batches.len(), 1);
    let batch = &recovered.batches[0];
    assert_eq!(batch.cursor_after, cursor(105));
    assert!(matches!(
        batch.events.as_slice(),
        [UpdateEventDto::MessagesDeleted { message_ids, .. }] if message_ids == &[11]
    ));
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
    assert!(pending_update_batches(handle).unwrap().is_empty());
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn channel_flood_wait_survives_watch_changes_and_gaps_until_the_exact_deadline() {
    check_channel_flood_wait(false);
}

#[test]
fn channel_flood_wait_survives_restart_and_watch_changes() {
    check_channel_flood_wait(true);
}

fn check_channel_flood_wait(restart: bool) {
    use mono_proto_types::peers::chat_id_for_channel;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    let path = temp_session(if restart {
        "channel-flood-restart"
    } else {
        "channel-difference-flood-wait"
    });
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let chat = chat_id_for_channel(7);
    let other = chat_id_for_channel(8);
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(1);
        data.channel_pts.insert(chat, 100);
        data.channel_pts.insert(other, 10);
        data.last_history_chat_id = chat;
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let epoch = Instant::now();
    let elapsed = Cell::new(Duration::from_millis(500));
    let received = Duration::from_millis(750);
    let active_handle = Cell::new(handle);
    let drain = |pending: &[i64], expected| {
        let mut request = None;
        let drained = super::drain_updates_with(
            active_handle.get(),
            || 1_000 + elapsed.get().as_secs(),
            || epoch + elapsed.get(),
            no_push,
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, gaps| {
                gaps.extend_from_slice(pending);
                Ok((vec![], false))
            },
            |_, _, _, _, id, pts| {
                assert_eq!(request.replace((id, pts)), None);
                assert_eq!(request, expected);
                if elapsed.get() < received {
                    elapsed.set(received);
                    return Err(super::MtprotoError::Message(
                        "RPC 420: FLOOD_WAIT_17".into(),
                    ));
                }
                Ok(mono_proto_updates::rpc::ChannelDifferencePage {
                    events: if id == chat {
                        vec![UpdateEventDto::MessagesDeleted {
                            chat_id: Some(chat),
                            message_ids: vec![11],
                        }]
                    } else {
                        vec![]
                    },
                    pts: pts + 5,
                    final_page: true,
                    timeout: Some(3),
                    pending_channels: vec![],
                })
            },
        )
        .unwrap();
        assert_eq!(request, expected);
        assert!(!drained.replay_required);
        drained.batches
    };
    assert!(drain(&[], Some((chat, 100))).is_empty());
    assert!(client.data.lock().channel_recovery[0].watching);
    if restart {
        destroy_client(handle);
        let reopened = create_client(1, "hash".into(), path.to_string_lossy().into());
        active_handle.set(reopened);
        let restored = get_client(reopened).unwrap();
        restored
            .policy
            .main_session_allowance
            .store(1, super::Ordering::Relaxed);
        restored.data.lock().last_history_chat_id = chat;
        super::start_updates(reopened).unwrap();
        assert!(drain(&[], None).is_empty());
    }
    let handle = active_handle.get();
    let client = get_client(handle).unwrap();

    elapsed.set(received + Duration::from_millis(16_999));
    assert!(drain(&[], None).is_empty());
    super::clear_active_dialog(handle).unwrap();
    client.data.lock().last_history_chat_id = chat;
    assert!(drain(&[], None).is_empty());
    assert!(drain(&[chat, other], Some((other, 10))).is_empty());
    assert!(drain(&[chat], None).is_empty());
    super::clear_active_dialog(handle).unwrap();
    {
        let data = client.data.lock();
        assert_eq!(data.channel_pts[&chat], 100);
        assert_eq!(data.channel_pts[&other], 15);
        assert_eq!(data.channel_recovery.len(), 1);
        assert_eq!(data.channel_recovery[0].chat_id, chat);
        assert!(!data.channel_recovery[0].watching);
    }
    client.data.lock().last_history_chat_id = chat;

    elapsed.set(received + Duration::from_millis(17_000));
    let batches = drain(&[], Some((chat, 100)));
    assert_eq!(batches.len(), 1);
    let batch = &batches[0];
    assert!(matches!(
        batch.events.as_slice(),
        [UpdateEventDto::MessagesDeleted { chat_id: Some(id), message_ids }]
            if *id == chat && message_ids == &[11]
    ));
    assert_eq!(batch.channel_pts_after.len(), 1);
    assert_eq!(batch.channel_pts_after[0].chat_id, chat);
    assert_eq!(batch.channel_pts_after[0].pts, 105);
    acknowledge_update_batch(handle, batch.account_generation, batch.batch_id).unwrap();
    assert!(drain(&[], None).is_empty());
    {
        let data = client.data.lock();
        assert_eq!(data.channel_pts[&chat], 105);
        assert_eq!(data.channel_recovery.len(), 1);
        assert!(data.channel_recovery[0].watching);
    }
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn lazy_channel_refresh_waits_until_the_exact_monotonic_deadline() {
    use std::time::{Duration, Instant};

    let epoch = Instant::now();
    let received = epoch + Duration::from_millis(750);
    assert!(super::lazy_retry_due(None, epoch));

    let flood = super::MtprotoError::Message("FLOOD_WAIT_17".into());
    let short_flood = super::MtprotoError::Message("FLOOD_WAIT_2".into());
    for (error, wait) in [(None, 5), (Some(&short_flood), 5), (Some(&flood), 17)] {
        let deadline = Some(super::lazy_retry_deadline(received, error));
        let due = received + Duration::from_secs(wait);
        assert!(!super::lazy_retry_due(
            deadline,
            due - Duration::from_millis(1),
        ));
        assert!(super::lazy_retry_due(deadline, due));
    }
}

#[test]
fn crash_before_the_journal_write_loses_nothing_the_cursor_did_not_claim() {
    let path = temp_session("before-save");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let session_id = get_client(handle).unwrap().data.lock().home_session_id;
    persist_journal_sync(&get_client(handle).unwrap(), session_id).unwrap();
    queue(handle, 3);
    // A hard kill: no orderly shutdown flush.
    crate::registry::CLIENTS.lock().remove(&handle);

    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    assert!(pending_update_batches(restarted).unwrap().is_empty());
    let client = get_client(restarted).unwrap();
    assert!(
        client.data.lock().updates.is_none(),
        "cursor stays behind the unwritten batch"
    );
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_superseded_save_is_retried_until_the_batch_is_on_disk() {
    let path = temp_session("stale-retry");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let batch = queue(handle, 11);
    let client = get_client(handle).unwrap();
    let session_id = client.data.lock().home_session_id;
    crate::persist::FORCE_STALE_SAVES.store(1, std::sync::atomic::Ordering::SeqCst);
    persist_journal_sync(&client, session_id).expect("retry must write after a stale skip");
    assert_eq!(
        crate::persist::FORCE_STALE_SAVES.load(std::sync::atomic::Ordering::SeqCst),
        0
    );
    destroy_client(handle);

    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let pending = pending_update_batches(restarted).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].batch_id, batch.batch_id);
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn an_older_snapshot_does_not_replace_a_newer_live_journal() {
    let mut older = UpdateJournal::default();
    let generation = older.account_generation;
    let mut newer = older.clone();
    newer.push(vec![message_event(1)], None, vec![]);
    let saved = crate::persist::journal_to_save(older, Some(newer.clone()));
    assert_eq!(saved.next_batch_id, newer.next_batch_id);
    assert_eq!(saved.batches.len(), 1);
    let reset = UpdateJournal::default();
    assert_ne!(reset.account_generation, generation);
    let explicit_reset = crate::persist::journal_to_save(reset.clone(), Some(newer));
    assert_eq!(explicit_reset.account_generation, reset.account_generation);
    assert!(explicit_reset.batches.is_empty());
}

#[test]
fn acknowledgement_survives_an_older_same_generation_snapshot() {
    let mut live = UpdateJournal::default();
    let generation = live.account_generation;
    let batch = live.push(vec![message_event(1)], cursor(1), vec![]);
    let snapshot = live.clone();
    assert!(live.acknowledge(generation, batch.batch_id));
    let saved = crate::persist::journal_to_save(snapshot, Some(live.clone()));
    assert!(
        saved.batches.is_empty(),
        "an older snapshot must not restore an ack"
    );
    assert_eq!(saved.next_batch_id, live.next_batch_id);
}

#[test]
fn drain_before_updates_start_creates_no_batch() {
    let path = temp_session("empty-drain");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let drained = crate::updates::drain_updates(handle).unwrap();
    assert!(drained.batches.is_empty());
    assert!(drained.live_events.is_empty());
    assert!(!drained.replay_required);
    assert!(
        get_client(handle)
            .unwrap()
            .data
            .lock()
            .journal
            .batches
            .is_empty()
    );
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn acknowledgement_is_idempotent_and_compaction_is_persisted() {
    let path = temp_session("ack");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let batch = queue(handle, 8);
    let session_id = client.data.lock().home_session_id;
    persist_journal_sync(&client, session_id).unwrap();
    let generation = pending_update_batches(handle).unwrap()[0].account_generation;

    acknowledge_update_batch(handle, generation + 1, batch.batch_id).unwrap();
    assert_eq!(
        client.data.lock().journal.batches.len(),
        1,
        "foreign generation is ignored"
    );
    acknowledge_update_batch(handle, generation, batch.batch_id).unwrap();
    acknowledge_update_batch(handle, generation, batch.batch_id).unwrap();
    flush_persist(&client);
    destroy_client(handle);

    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    assert!(pending_update_batches(restarted).unwrap().is_empty());
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[test]
fn exhausted_persistence_reports_the_error_and_keeps_the_batch() {
    let path = temp_session("exhausted");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    queue(handle, 4);
    let session_id = client.data.lock().home_session_id;
    let blocker = std::env::temp_dir().join(format!("monogram-journal-dir-{}", std::process::id()));
    std::fs::create_dir_all(&blocker).unwrap();
    client.data.lock().session_path = blocker.clone();

    assert!(persist_journal_sync(&client, session_id).is_err());
    assert!(
        client
            .persist_exhausted
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(client.data.lock().journal.batches.len(), 1);
    assert!(
        pending_update_batches(handle).is_err(),
        "an unwritten batch must not be handed out"
    );

    client.data.lock().session_path = path.clone();
    persist_journal_sync(&client, session_id).unwrap();
    assert!(
        !client
            .persist_exhausted
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(pending_update_batches(handle).unwrap().len(), 1);
    destroy_client(handle);
    let _ = std::fs::remove_dir(blocker);
    let _ = std::fs::remove_file(path);
}

#[test]
fn old_session_files_without_a_journal_still_load() {
    let session = mono_proto_storage::client_session::ClientSession {
        snapshot: mono_proto_session::Snapshot::new(2, &mut mono_proto_session::OsRandom).unwrap(),
        user_id: None,
        peers: Default::default(),
        updates: None,
        media: Default::default(),
        media_order: Vec::new(),
        channel_pts: Default::default(),
        channel_recovery: Default::default(),
        channel_flood_until: Default::default(),
        seen_messages: Default::default(),
        session_dead: false,
        logout_tokens: Vec::new(),
        new_session: None,
        test_dc: false,
        dc_auth_keys: Default::default(),
        journal: Default::default(),
    };
    let mut value = serde_json::to_value(&session).unwrap();
    value.as_object_mut().unwrap().remove("journal");
    let loaded: mono_proto_storage::client_session::ClientSession =
        serde_json::from_value(value).unwrap();
    assert!(loaded.journal.batches.is_empty());
    assert_eq!(loaded.journal.next_batch_id, 1);
}

#[test]
fn dialog_unread_mark_journals_with_cursor_and_survives_restart() {
    use mono_proto::codec::{Encoder, TlEncode};
    use mono_proto::latest::api::{
        DialogPeer, DialogPeerConstructor, Peer, PeerChatConstructor, True, TrueConstructor,
        Update, UpdateDialogUnreadMarkConstructor, UpdateReadHistoryInboxConstructor, Updates,
        UpdatesConstructor, Vector, VectorConstructor,
    };

    let path = temp_session("unread-mark-journal");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    client.main.lock().snapshot.auth_key = Some(vec![1; 256]);
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(vec![1; 256]);
        data.user_id = Some(42);
        data.updates = cursor(100);
    }
    client
        .policy
        .main_session_allowance
        .store(1, super::Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let chat_peer = Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 }));
    let packet = Updates::Updates(UpdatesConstructor {
        updates: Box::new(Vector::Vector(VectorConstructor {
            field_0: 2,
            field_1: vec![
                Box::new(Update::UpdateDialogUnreadMark(
                    UpdateDialogUnreadMarkConstructor {
                        flags: UpdateDialogUnreadMarkConstructor::UNREAD_FLAG,
                        unread: Some(Box::new(True::True(TrueConstructor {}))),
                        peer: Box::new(DialogPeer::DialogPeer(DialogPeerConstructor {
                            peer: chat_peer.clone(),
                        })),
                        saved_peer_id: None,
                    },
                )),
                Box::new(Update::UpdateReadHistoryInbox(
                    UpdateReadHistoryInboxConstructor {
                        flags: 0,
                        folder_id: None,
                        peer: chat_peer,
                        top_msg_id: None,
                        max_id: 15,
                        still_unread_count: 0,
                        pts: 101,
                        pts_count: 1,
                    },
                )),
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
        date: 120,
        seq: 2,
    });
    let mut encoder = Encoder::new();
    packet.encode(&mut encoder).unwrap();
    let raw = encoder.into_bytes();

    let result = super::drain_updates_with(
        handle,
        super::recovery_now,
        std::time::Instant::now,
        |_, _| {
            Ok(Some(vec![super::UpdatePacket {
                body: raw,
                origin: super::UpdatePacketOrigin::Unspecified,
            }]))
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("unexpected account difference"),
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    let [batch] = result.batches.as_slice() else {
        panic!("expected one durable batch");
    };
    assert_eq!(batch.cursor_after.as_ref().unwrap().pts, 101);
    assert_eq!(batch.cursor_after.as_ref().unwrap().seq, 2);
    assert!(matches!(
        batch.events.as_slice(),
        [
            UpdateEventDto::Ignored { kind },
            UpdateEventDto::ReadInbox {
                chat_id: -3,
                max_id: 15,
                still_unread: 0,
            }
        ] if kind == "dialog_unread_mark:-3:1"
    ));

    // Drop without flushing async ack persistence, then reopen and recover from journal.
    crate::registry::CLIENTS.lock().remove(&handle);
    let restarted = create_client(1, "hash".into(), path.to_string_lossy().into());
    let drain = super::drain_updates(restarted).unwrap();
    assert!(drain.replay_required);
    let pending = pending_update_batches(restarted).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(
        (pending[0].account_generation, pending[0].batch_id),
        (batch.account_generation, batch.batch_id)
    );
    acknowledge_update_batch(
        restarted,
        pending[0].account_generation,
        pending[0].batch_id,
    )
    .unwrap();
    assert!(pending_update_batches(restarted).unwrap().is_empty());
    destroy_client(restarted);
    let _ = std::fs::remove_file(path);
}

#[cfg(feature = "test-support")]
#[test]
fn idle_reconnect_recovers_missed_updates_without_duplicates_and_resumes_push_delivery() {
    use mono_proto::codec::{Encoder, TlEncode};
    use mono_proto::latest::api::{
        InvokeWithLayerRequest, Message, MessageConstructor, Peer, PeerChatConstructor, Update,
        UpdateNewMessageConstructor, Updates, UpdatesConstructor, UpdatesDifferenceConstructor,
        UpdatesDifferenceEmptyConstructor, UpdatesState, UpdatesStateConstructor, Vector,
        VectorConstructor,
    };
    use mono_proto::transport::{
        MsgContainerConstructor, MsgsAckConstructor, PingRequest, RpcResultConstructor,
    };
    use mono_proto_crypto::{
        AesCtr, Direction, MessageToEncrypt, decrypt_message, encrypt_message,
    };
    use mono_proto_runtime::perf;
    use mono_proto_runtime::rpc::{SystemClock, encode_boxed_bytes, with_dc_endpoints_override};
    use mono_proto_session::Clock;
    use mono_proto_transport::{Framing, PaddedIntermediate};
    use mono_proto_types::dto::UpdateDrainDto;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::mpsc::sync_channel;

    fn make_message(id: i32, date: i32, text: &str) -> Box<Message> {
        Box::new(Message::Message(MessageConstructor {
            flags: 0,
            out: None,
            mentioned: None,
            media_unread: None,
            silent: None,
            post: None,
            from_scheduled: None,
            legacy: None,
            edit_hide: None,
            pinned: None,
            noforwards: None,
            invert_media: None,
            flags2: 0,
            offline: None,
            video_processing_pending: None,
            paid_suggested_post_stars: None,
            paid_suggested_post_ton: None,
            id,
            from_id: None,
            from_boosts_applied: None,
            from_rank: None,
            peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 })),
            saved_peer_id: None,
            fwd_from: None,
            via_bot_id: None,
            via_business_bot_id: None,
            guestchat_via_from: None,
            reply_to: None,
            date,
            message: text.into(),
            media: None,
            reply_markup: None,
            entities: None,
            views: None,
            forwards: None,
            replies: None,
            edit_date: None,
            post_author: None,
            grouped_id: None,
            reactions: None,
            restriction_reason: None,
            ttl_period: None,
            quick_reply_shortcut_id: None,
            effect: None,
            factcheck: None,
            report_delivery_until_date: None,
            paid_message_stars: None,
            suggested_post: None,
            schedule_repeat_period: None,
            summary_from_language: None,
            rich_message: None,
        }))
    }

    fn extract_app_query(msg_id: i64, body: &[u8]) -> Option<(i64, Vec<u8>)> {
        let body = mono_proto_runtime::rpc::ungzip_if_needed(body).unwrap();
        if body.len() < 4 {
            return None;
        }
        let ctor = u32::from_le_bytes(body[..4].try_into().unwrap());
        if ctor == MsgsAckConstructor::ID || ctor == PingRequest::ID || ctor == 0xb921_bd04 {
            return None;
        }
        if ctor == MsgContainerConstructor::ID {
            let count = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
            let mut off = 8;
            for _ in 0..count {
                let child_id = i64::from_le_bytes(body[off..off + 8].try_into().unwrap());
                let len = u32::from_le_bytes(body[off + 12..off + 16].try_into().unwrap()) as usize;
                let child = &body[off + 16..off + 16 + len];
                off += 16 + len;
                if let Some(found) = extract_app_query(child_id, child) {
                    return Some(found);
                }
            }
            return None;
        }
        Some((msg_id, body))
    }

    struct WirePeer<'a> {
        socket: std::net::TcpStream,
        incoming: AesCtr,
        outgoing: AesCtr,
        auth_key: &'a [u8],
        msg_counter: &'a AtomicI64,
        session_id: i64,
        seq: i32,
    }

    impl<'a> WirePeer<'a> {
        fn accept(
            listener: &std::net::TcpListener,
            auth_key: &'a [u8],
            msg_counter: &'a AtomicI64,
            session_id: i64,
        ) -> Self {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            socket
                .set_write_timeout(Some(std::time::Duration::from_secs(3)))
                .unwrap();
            let mut header = [0_u8; 64];
            socket.read_exact(&mut header).unwrap();
            let mut incoming = AesCtr::new(&header[8..40], &header[40..56]).unwrap();
            let mut decoded = header;
            incoming.apply(&mut decoded);
            assert_eq!(&decoded[56..60], &0xdddddddd_u32.to_le_bytes());
            let mut reversed = header;
            reversed.reverse();
            let outgoing = AesCtr::new(&reversed[8..40], &reversed[40..56]).unwrap();
            Self {
                socket,
                incoming,
                outgoing,
                auth_key,
                msg_counter,
                session_id,
                seq: 1,
            }
        }

        fn read_query(&mut self) -> (i64, Vec<u8>) {
            for _ in 0..16 {
                let mut len = [0_u8; 4];
                self.socket.read_exact(&mut len).unwrap();
                self.incoming.apply(&mut len);
                let len = u32::from_le_bytes(len) as usize;
                let mut packet = vec![0_u8; len];
                self.socket.read_exact(&mut packet).unwrap();
                self.incoming.apply(&mut packet);
                let sealed_len = 24 + ((packet.len() - 24) / 16) * 16;
                let msg = decrypt_message(
                    self.auth_key,
                    &packet[..sealed_len],
                    Direction::ClientToServer,
                    self.session_id,
                    64 * 1024,
                )
                .unwrap();
                if let Some(found) = extract_app_query(msg.message_id, &msg.body) {
                    return found;
                }
            }
            panic!("expected query");
        }

        fn send_body(&mut self, body: &[u8]) {
            let pad_len = 12 + (16 - ((32 + body.len() + 12) % 16)) % 16;
            let padding = vec![3_u8; pad_len];
            let slot = self.msg_counter.fetch_add(1, Ordering::Relaxed);
            let msg_id = ((SystemClock.unix_micros() / 1_000_000) << 32) | (slot * 4 + 1);
            let seq = self.seq;
            self.seq += 2;
            let encrypted = encrypt_message(
                self.auth_key,
                MessageToEncrypt {
                    server_salt: 0,
                    session_id: self.session_id,
                    message_id: msg_id,
                    sequence: seq,
                    body,
                    padding: &padding,
                },
                Direction::ServerToClient,
            )
            .unwrap();
            let mut framed = PaddedIntermediate::default().encode(&encrypted).unwrap();
            self.outgoing.apply(&mut framed);
            self.socket.write_all(&framed).unwrap();
        }

        fn send_rpc_result(&mut self, req_msg_id: i64, payload: &[u8]) {
            let mut body = RpcResultConstructor::ID.to_le_bytes().to_vec();
            body.extend_from_slice(&req_msg_id.to_le_bytes());
            body.extend_from_slice(payload);
            self.send_body(&body);
        }
    }

    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let auth_key = vec![9_u8; 256];
    let path = temp_session("idle-reconnect-e2e");
    let handle = create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let session_id = {
        let mut main = client.main.lock();
        main.snapshot.auth_key = Some(auth_key.clone());
        main.snapshot.session_id
    };
    {
        let mut data = client.data.lock();
        data.home_auth_key = Some(auth_key.clone());
        data.user_id = Some(42);
    }
    client
        .policy
        .main_session_allowance
        .store(1, Ordering::Relaxed);
    super::start_updates(handle).unwrap();

    let (push_initial_tx, push_initial_rx) = sync_channel::<()>(1);
    let (push_resumed_tx, push_resumed_rx) = sync_channel::<()>(1);
    let (drop_idle_tx, drop_idle_rx) = sync_channel::<()>(1);
    let (idle_dropped_tx, idle_dropped_rx) = sync_channel::<()>(1);
    let (drop_recovered_tx, drop_recovered_rx) = sync_channel::<()>(1);
    let (recovered_dropped_tx, recovered_dropped_rx) = sync_channel::<()>(1);
    let (drop_stale_tx, drop_stale_rx) = sync_channel::<()>(1);
    let (stale_dropped_tx, stale_dropped_rx) = sync_channel::<()>(1);

    let server_key = auth_key.clone();
    let server = std::thread::spawn(move || {
        let counter = AtomicI64::new(1);

        // 1. Initial connection: getState -> getDifference(Empty) -> live push(id=10, pts=101, seq=2).
        let mut conn1 = WirePeer::accept(&listener, &server_key, &counter, session_id);
        let (state_id, state_body) = conn1.read_query();
        assert_eq!(
            u32::from_le_bytes(state_body[..4].try_into().unwrap()),
            InvokeWithLayerRequest::<()>::ID
        );
        let state_res = encode_boxed_bytes(&UpdatesStateConstructor {
            pts: 100,
            qts: 0,
            date: 1000,
            seq: 1,
            unread_count: 0,
        })
        .unwrap();
        conn1.send_rpc_result(state_id, &state_res);

        let (diff1_id, _) = conn1.read_query();
        let diff1_res =
            encode_boxed_bytes(&UpdatesDifferenceEmptyConstructor { date: 1000, seq: 1 }).unwrap();
        conn1.send_rpc_result(diff1_id, &diff1_res);

        push_initial_rx.recv().unwrap();
        let push10 = Updates::Updates(UpdatesConstructor {
            updates: Box::new(Vector::Vector(VectorConstructor {
                field_0: 1,
                field_1: vec![Box::new(Update::UpdateNewMessage(
                    UpdateNewMessageConstructor {
                        message: make_message(10, 1001, "live-10"),
                        pts: 101,
                        pts_count: 1,
                    },
                ))],
            })),
            users: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            chats: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            date: 1001,
            seq: 2,
        });
        let mut enc = Encoder::new();
        push10.encode(&mut enc).unwrap();
        conn1.send_body(&enc.into_bytes());

        drop_idle_rx.recv().unwrap();
        drop(conn1);
        idle_dropped_tx.send(()).unwrap();

        // 2. After idle drop: getDifference attempt=0 drops, attempt=1 drops, attempt=2 recovers.
        for _ in 0..2 {
            let mut failed = WirePeer::accept(&listener, &server_key, &counter, session_id);
            let (_, body) = failed.read_query();
            assert_eq!(
                u32::from_le_bytes(body[..4].try_into().unwrap()),
                InvokeWithLayerRequest::<()>::ID
            );
            drop(failed);
        }
        let mut conn2 = WirePeer::accept(&listener, &server_key, &counter, session_id);
        let (diff2_id, body2) = conn2.read_query();
        assert_eq!(
            u32::from_le_bytes(body2[..4].try_into().unwrap()),
            InvokeWithLayerRequest::<()>::ID
        );
        // Include duplicate id=10 and missed id=11 in recovery difference.
        let diff2_res = encode_boxed_bytes(&UpdatesDifferenceConstructor {
            flags: 0,
            topics: None,
            new_messages: Box::new(Vector::Vector(VectorConstructor {
                field_0: 2,
                field_1: vec![
                    make_message(10, 1001, "live-10"),
                    make_message(11, 1010, "missed-11"),
                ],
            })),
            new_encrypted_messages: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            other_updates: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            chats: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            users: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            state: Box::new(UpdatesState::UpdatesState(UpdatesStateConstructor {
                pts: 102,
                qts: 0,
                date: 1010,
                seq: 3,
                unread_count: 0,
            })),
        })
        .unwrap();
        conn2.send_rpc_result(diff2_id, &diff2_res);

        // Resumed live push id=12 on the recovered socket.
        push_resumed_rx.recv().unwrap();
        let push12 = Updates::Updates(UpdatesConstructor {
            updates: Box::new(Vector::Vector(VectorConstructor {
                field_0: 1,
                field_1: vec![Box::new(Update::UpdateNewMessage(
                    UpdateNewMessageConstructor {
                        message: make_message(12, 1011, "resumed-12"),
                        pts: 103,
                        pts_count: 1,
                    },
                ))],
            })),
            users: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            chats: Box::new(Vector::Vector(VectorConstructor {
                field_0: 0,
                field_1: Vec::new(),
            })),
            date: 1011,
            seq: 4,
        });
        let mut enc2 = Encoder::new();
        push12.encode(&mut enc2).unwrap();
        conn2.send_body(&enc2.into_bytes());

        drop_recovered_rx.recv().unwrap();
        drop(conn2);
        recovered_dropped_tx.send(()).unwrap();

        // 3. Direct parked-socket drop on getDifference: attempt=0 (reused) fails -> attempt=1 recovers.
        let mut conn3 = WirePeer::accept(&listener, &server_key, &counter, session_id);
        let (diff3_id, body3) = conn3.read_query();
        assert_eq!(
            u32::from_le_bytes(body3[..4].try_into().unwrap()),
            InvokeWithLayerRequest::<()>::ID
        );
        let diff3_res =
            encode_boxed_bytes(&UpdatesDifferenceEmptyConstructor { date: 1020, seq: 4 }).unwrap();
        conn3.send_rpc_result(diff3_id, &diff3_res);

        drop_stale_rx.recv().unwrap();
        drop(conn3);
        stale_dropped_tx.send(()).unwrap();

        // 4. Exhaustion: attempt=0 (dead parked) fails -> attempt=1 & attempt=2 drop -> bounded error.
        for _ in 0..2 {
            let mut failed = WirePeer::accept(&listener, &server_key, &counter, session_id);
            let _ = failed.read_query();
            drop(failed);
        }
    });

    let _recording = PerfRecording::start();
    let _ = perf::snapshot_json(true);

    // The production drain can yield an empty result while the main lane is busy.
    let wait_for_drain = |stage: &str, complete: &dyn Fn(&UpdateDrainDto) -> bool| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let result = super::drain_updates(handle);
            if result
                .as_ref()
                .map_or(true, |drain| drain.replay_required || complete(drain))
            {
                return result;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {stage}: {}",
                perf::snapshot_json(false)
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    };
    let delivered = |drain: &UpdateDrainDto| !drain.batches.is_empty();
    let caught_up = |_: &UpdateDrainDto| {
        client
            .main
            .lock()
            .transport
            .as_ref()
            .is_some_and(|transport| transport.updates_caught_up_at.is_some())
    };

    with_dc_endpoints_override(2, &[&addr, &addr, &addr], || {
        // Step 1: initial catch-up + live push id=10.
        let initial = wait_for_drain("initial catch-up", &caught_up).unwrap();
        assert!(initial.batches.is_empty());
        push_initial_tx.send(()).unwrap();
        let live10 = wait_for_drain("initial push", &delivered).unwrap();
        assert_eq!(live10.batches.len(), 1);
        assert!(matches!(
            live10.batches[0].events.as_slice(),
            [UpdateEventDto::NewMessage { message }] if message.id == 10
        ));
        acknowledge_update_batch(
            handle,
            live10.batches[0].account_generation,
            live10.batches[0].batch_id,
        )
        .unwrap();

        // Step 2: idle socket drops -> drain_updates fails and clears parked transport.
        drop_idle_tx.send(()).unwrap();
        idle_dropped_rx.recv().unwrap();
        let after_drop = wait_for_drain("idle disconnect", &delivered);
        assert!(
            after_drop.is_err(),
            "expected Err after idle socket drop, got {after_drop:?} (transport={})",
            client.main.lock().transport.is_some()
        );
        assert!(client.main.lock().transport.is_none());

        // Step 3: reconnect through failed attempt=1, recover at attempt=2, deduplicate id=10, deliver id=11.
        let _ = perf::snapshot_json(true);
        let recovered = wait_for_drain("recovery delivery", &delivered).unwrap();
        assert_eq!(recovered.batches.len(), 1);
        assert!(matches!(
            recovered.batches[0].events.as_slice(),
            [UpdateEventDto::NewMessage { message }] if message.id == 11
        ));
        assert_eq!(client.data.lock().updates.as_ref().unwrap().pts, 102);
        assert_eq!(client.data.lock().updates.as_ref().unwrap().seq, 3);
        let stats: serde_json::Value = serde_json::from_str(&perf::snapshot_json(true)).unwrap();
        let count_of = |name: &str| -> u64 {
            stats["counters"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|e| {
                    (e[0].as_str() == Some(name))
                        .then(|| e[1].as_u64())
                        .flatten()
                })
                .unwrap_or(0)
        };
        assert_eq!(count_of("rpc.reconnect.attempt"), 2);
        assert_eq!(count_of("rpc.reconnect.recovered"), 1);
        acknowledge_update_batch(
            handle,
            recovered.batches[0].account_generation,
            recovered.batches[0].batch_id,
        )
        .unwrap();

        // Step 4: resumed live push id=12 on the recovered parked socket.
        push_resumed_tx.send(()).unwrap();
        let resumed = wait_for_drain("resumed push", &delivered).unwrap();
        assert_eq!(resumed.batches.len(), 1);
        assert!(matches!(
            resumed.batches[0].events.as_slice(),
            [UpdateEventDto::NewMessage { message }] if message.id == 12
        ));
        acknowledge_update_batch(
            handle,
            resumed.batches[0].account_generation,
            resumed.batches[0].batch_id,
        )
        .unwrap();

        // Step 5: direct parked-socket drop on getDifference -> attempt=1 recovery.
        client
            .main
            .lock()
            .transport
            .as_mut()
            .unwrap()
            .updates_caught_up_at = None;
        drop_recovered_tx.send(()).unwrap();
        recovered_dropped_rx.recv().unwrap();
        let direct = wait_for_drain("parked-socket recovery", &caught_up).unwrap();
        assert!(direct.batches.is_empty());
        let stats: serde_json::Value = serde_json::from_str(&perf::snapshot_json(true)).unwrap();
        let count_of = |name: &str| -> u64 {
            stats["counters"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|e| {
                    (e[0].as_str() == Some(name))
                        .then(|| e[1].as_u64())
                        .flatten()
                })
                .unwrap_or(0)
        };
        assert_eq!(count_of("rpc.reconnect.attempt"), 1);
        assert_eq!(count_of("rpc.reconnect.recovered"), 1);

        // Step 6: bounded exhaustion leaves cursor and journal intact.
        client
            .main
            .lock()
            .transport
            .as_mut()
            .unwrap()
            .updates_caught_up_at = None;
        drop_stale_tx.send(()).unwrap();
        stale_dropped_rx.recv().unwrap();
        assert!(wait_for_drain("retry exhaustion", &delivered).is_err());
        assert!(client.main.lock().transport.is_none());
        assert_eq!(client.data.lock().updates.as_ref().unwrap().pts, 103);
        assert_eq!(client.data.lock().updates.as_ref().unwrap().seq, 4);
        assert!(client.data.lock().journal.batches.is_empty());
        let stats: serde_json::Value = serde_json::from_str(&perf::snapshot_json(true)).unwrap();
        let count_of = |name: &str| -> u64 {
            stats["counters"]
                .as_array()
                .into_iter()
                .flatten()
                .find_map(|e| {
                    (e[0].as_str() == Some(name))
                        .then(|| e[1].as_u64())
                        .flatten()
                })
                .unwrap_or(0)
        };
        assert_eq!(count_of("rpc.reconnect.attempt"), 2);
        assert_eq!(count_of("rpc.reconnect.recovered"), 0);
    });

    server.join().unwrap();
    destroy_client(handle);
    let _ = std::fs::remove_file(path);
}
