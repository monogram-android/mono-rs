use std::fs;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn unknown_probe_rechecks_healthy_boundary_and_is_rate_limited() {
    use mono_proto_runtime::{rpc, scheduler::RequestClass, tcp};
    use std::net::TcpListener;
    use std::sync::{atomic::AtomicBool, mpsc};
    use std::time::{Duration, Instant};
    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    {
        let mut data = client.data.lock();
        data.user_id = Some(42);
        data.updates = Some(mono_proto_types::updates_state::UpdatesStateDto {
            pts: 1,
            qts: 0,
            date: 1,
            seq: 0,
        });
    }
    super::start_updates(handle).unwrap();
    client.interactive_waiters.store(1, Ordering::Release);
    let now = Instant::now();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let conn = tcp::connect_obfuscated_timeout_obf(&address, 2, Some(2), None).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let gate = client
        .main_gate
        .try_acquire(RequestClass::InteractiveRead)
        .unwrap();
    let mut main = client.main.lock();
    main.transport = Some(rpc::LiveTransport {
        ping_sent: None,
        updates_caught_up_at: Some(now),
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id: 2,
        endpoint: address,
        conn,
        framing: Default::default(),
        input: Default::default(),
        recv_buf: Vec::new(),
        last_io: now,
    });
    let poll = |at| {
        super::drain_updates_with(
            handle,
            super::recovery_now,
            || at,
            |_, _| panic!("unexpected receive"),
            |_, _| panic!("unexpected bootstrap"),
            |_, _, _, _, _, _| panic!("unexpected difference"),
            |_, _, _, _, _, _| panic!("unexpected channel"),
        )
    };
    poll(now).unwrap();
    let (tx, rx) = mpsc::channel();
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
            |_, _, _, _, _, _| panic!("healthy boundary must not call difference"),
            |_, _, _, _, _, _| panic!("unexpected channel"),
        )
    });
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
    drop(main);
    drop(gate);
    assert!(worker.join().unwrap().unwrap().batches.is_empty());
    let main = client.main.lock();
    poll(now + Duration::from_secs(20)).unwrap();
    poll(now + Duration::from_secs(30)).unwrap();
    assert!(
        client
            .data
            .lock()
            .global_reservation_age
            .candidate
            .is_none()
    );
    drop(main);
    client.interactive_waiters.store(0, Ordering::Release);
    crate::registry::destroy_client(handle);
}

#[test]
fn visible_dialog_prunes_other_watchers_but_keeps_gaps() {
    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    let selected = super::chat_id_for_channel(1);
    let other = super::chat_id_for_channel(2);
    {
        let mut data = client.data.lock();
        for (chat_id, watching) in [(selected, true), (other, true), (other, false)] {
            data.channel_recovery.push_back(super::ChannelRecovery {
                chat_id,
                due_at: 0,
                watching,
            });
        }
    }
    super::set_visible_update_dialog(handle, Some(selected));
    {
        let data = client.data.lock();
        assert_eq!(data.channel_recovery.len(), 2);
        assert!(
            data.channel_recovery
                .iter()
                .any(|entry| entry.chat_id == selected && entry.watching)
        );
        assert!(
            data.channel_recovery
                .iter()
                .any(|entry| entry.chat_id == other && !entry.watching)
        );
    }
    super::set_visible_update_dialog(handle, None);
    assert!(
        client
            .data
            .lock()
            .channel_recovery
            .iter()
            .all(|entry| !entry.watching)
    );
    crate::registry::destroy_client(handle);
}

#[test]
fn oldest_eligible_recovery_wins_under_contention() {
    use super::ReservedRecovery::{Channel, Global, Lazy};
    use std::time::Duration;
    let candidates = [
        (Some((1, 7)), Some(Duration::from_secs(6)), Channel),
        (Some((1, 0)), Some(Duration::from_secs(8)), Lazy),
        (Some((1, 0)), Some(Duration::from_secs(7)), Global),
    ];
    assert!(matches!(
        super::oldest_recovery(true, candidates),
        Some((_, Lazy))
    ));
    assert!(super::oldest_recovery(false, candidates).is_none());
}

#[test]
fn admission_age_tracks_only_continuously_eligible_open_gap() {
    use std::time::{Duration, Instant};

    let mut age = super::ChannelAdmissionAge::default();
    let now = Instant::now();
    assert_eq!(age.observe(1, Some((1, 7)), now), Some(Duration::ZERO));
    assert_eq!(
        age.observe(1, Some((1, 7)), now + Duration::from_secs(5)),
        Some(Duration::from_secs(5))
    );
    assert_eq!(age.observe(1, None, now + Duration::from_secs(6)), None);
    assert_eq!(
        age.observe(1, Some((1, 7)), now + Duration::from_secs(7)),
        Some(Duration::ZERO)
    );
    assert_eq!(
        age.observe(1, Some((1, 8)), now + Duration::from_secs(8)),
        Some(Duration::ZERO)
    );
    assert_eq!(
        age.observe(1, Some((2, 8)), now + Duration::from_secs(9)),
        Some(Duration::ZERO)
    );
    assert_eq!(
        age.observe(3, Some((2, 8)), now + Duration::from_secs(20)),
        Some(Duration::ZERO)
    );
}

#[test]
fn reservation_age_is_independent_of_recording_and_resets_when_ineligible() {
    use std::time::{Duration, Instant};
    let mut age = super::ChannelReservationAge::default();
    let now = Instant::now();
    assert_eq!(age.observe(Some((1, 7)), now), Some(Duration::ZERO));
    assert_eq!(
        age.observe(Some((1, 7)), now + Duration::from_secs(5)),
        Some(Duration::from_secs(5))
    );
    assert_eq!(age.observe(None, now + Duration::from_secs(6)), None);
    assert_eq!(
        age.observe(Some((1, 7)), now + Duration::from_secs(7)),
        Some(Duration::ZERO)
    );
    assert_eq!(
        age.observe(Some((2, 7)), now + Duration::from_secs(8)),
        Some(Duration::ZERO)
    );
}

#[test]
fn expired_global_gap_is_ready_without_consuming_buffered_packets() {
    use std::time::{Duration, Instant};

    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    client.data.lock().user_id = Some(42);
    super::start_updates(handle).unwrap();
    {
        let mut io = client.main.lock();
        io.pending_push.append(vec![vec![1]]);
        assert!(
            !io.pending_push
                .resolve(Instant::now() - Duration::from_secs(1), |_| Ok::<_, ()>(
                    false
                ))
                .unwrap()
        );
    }
    assert!(super::updates_ready(handle, None));
    assert!(super::updates_ready(handle, None));
    assert!(!client.main.lock().pending_push.is_empty());
    client.interactive_waiters.store(1, Ordering::Release);
    assert!(!super::updates_ready(handle, None));
    client.interactive_waiters.store(0, Ordering::Release);
    client.data.lock().difference_flood_wait = Some((Instant::now(), Duration::from_secs(60)));
    assert!(!super::updates_ready(handle, None));
    client.data.lock().difference_flood_wait = None;
    assert!(super::updates_ready(handle, None));
    {
        let mut data = client.data.lock();
        let journal = std::sync::Arc::make_mut(&mut data.journal);
        for _ in 0..mono_proto_storage::update_journal::MAX_UNACKED_BATCHES {
            journal.push(Vec::new(), None, Vec::new());
        }
    }
    assert!(!super::updates_ready(handle, None));
    crate::registry::destroy_client(handle);
}

#[test]
fn buffered_update_probe_neither_consumes_packets_nor_waits_for_the_lane() {
    use mono_proto_runtime::{rpc, tcp};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    let handle = crate::construct::create_client(1, "test-api-hash".into(), String::new());
    let client = crate::registry::get_client(handle).expect("client");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let conn = tcp::connect_obfuscated_timeout_obf(&address, 2, Some(2), None).unwrap();
    let (_peer, _) = listener.accept().unwrap();
    let mut main = client.main.lock();
    main.transport = Some(rpc::LiveTransport {
        ping_sent: None,
        updates_caught_up_at: None,
        updates: Vec::new(),
        updates_bytes: 0,
        dc_id: 2,
        endpoint: address,
        conn,
        framing: Default::default(),
        input: Default::default(),
        recv_buf: Vec::new(),
        last_io: Instant::now(),
    });
    rpc::with_live_transport(&mut main.transport, || {
        rpc::queue_rpc_updates(2, vec![1, 2, 3, 4]).unwrap();
    });
    assert!(!super::updates_ready(handle, None));
    assert_eq!(super::update_health(handle), None);
    drop(main);
    assert!(!super::updates_ready(handle, None));
    assert!(super::update_readiness_socket(handle).is_none());
    client.data.lock().user_id = Some(1);
    super::start_updates(handle).unwrap();
    assert!(super::notification_recovery_boundary(handle).is_none());
    let caught_up = Instant::now();
    {
        let mut main = client.main.lock();
        rpc::with_live_transport(&mut main.transport, || {
            rpc::set_update_catch_up(2, Some(caught_up));
        });
    }
    assert_eq!(
        super::notification_recovery_boundary(handle),
        Some(caught_up)
    );
    assert!(super::updates_ready(handle, None));
    assert_eq!(
        super::update_health(handle),
        Some(super::UpdateHealth::Current)
    );
    assert_eq!(
        super::update_readiness_socket(handle)
            .unwrap()
            .peer_addr()
            .unwrap(),
        listener.local_addr().unwrap()
    );
    assert!(super::updates_ready(handle, None));
    client.interactive_waiters.store(1, Ordering::Release);
    assert!(!super::updates_ready(handle, None));
    assert!(super::update_readiness_socket(handle).is_none());
    assert!(super::notification_recovery_boundary(handle).is_none());
    client.interactive_waiters.store(0, Ordering::Release);
    {
        let mut data = client.data.lock();
        data.is_syncing = true;
        data.difference_flood_wait = Some((Instant::now(), Duration::from_secs(60)));
    }
    assert_eq!(
        super::update_health(handle),
        Some(super::UpdateHealth::Delayed)
    );
    assert!(!super::updates_ready(handle, None));
    assert!(super::notification_recovery_boundary(handle).is_none());
    client.data.lock().difference_flood_wait = None;
    assert_eq!(
        super::update_health(handle),
        Some(super::UpdateHealth::CatchingUp)
    );
    assert!(super::updates_ready(handle, None));
    {
        let main = client.main.lock();
        let updates = &main.transport.as_ref().unwrap().updates;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].body, [1, 2, 3, 4]);
        assert_eq!(
            updates[0].origin,
            mono_proto_types::events::UpdatePacketOrigin::RpcResponse
        );
    }
    {
        let mut main = client.main.lock();
        rpc::with_live_transport(&mut main.transport, rpc::drop_live_transport);
    }
    assert!(super::notification_recovery_boundary(handle).is_none());
    crate::registry::destroy_client(handle);
    assert!(!super::updates_ready(handle, None));
    assert_eq!(super::update_health(handle), None);
}

#[test]
fn interactive_admission_cancels_active_background_update_request() {
    let path = std::env::temp_dir().join(format!(
        "monogram-update-cancel-{}.session",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos(),
    ));
    let handle =
        crate::construct::create_client(1, "test-api-hash".into(), path.to_string_lossy().into());
    let client = crate::registry::get_client(handle).expect("client");
    let request = mono_proto_runtime::request_control::create();
    let previous = mono_proto_runtime::request_control::bind(request);
    let active = super::ActiveUpdateRequest::register(&client, false);

    let result = crate::access::with_interactive_client_mut(handle, |_| Ok(()));

    assert!(result.is_err());
    assert!(mono_proto_runtime::request_control::check().is_err());
    drop(active);
    mono_proto_runtime::request_control::bind(previous);
    mono_proto_runtime::request_control::release(request);
    crate::registry::destroy_client(handle);
    let _ = fs::remove_file(path);
}

#[test]
fn reserved_update_is_protected_at_registration_until_its_recovery_attempt() {
    use mono_proto_runtime::request_control;

    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    let request = request_control::create();
    let previous = request_control::bind(request);

    let active = super::ActiveUpdateRequest::register(&client, true);
    crate::access::cancel_active_update(&client);
    assert!(request_control::check().is_ok());
    drop(active);
    let registration = client.active_update_request.lock();
    assert_eq!(registration.request, 0);
    assert!(!registration.protected);
    drop(registration);

    let active = super::ActiveUpdateRequest::register(&client, true);
    let protected = super::ProtectedRecovery::grant_inner(&client, true)
        .unwrap()
        .unwrap();
    drop(protected);
    crate::access::cancel_active_update(&client);
    assert!(request_control::check().is_err());
    drop(active);
    request_control::bind(previous);
    request_control::release(request);

    let cancelled = request_control::create();
    let previous = request_control::bind(cancelled);
    let active = super::ActiveUpdateRequest::register(&client, true);
    request_control::cancel(cancelled);
    assert!(super::ProtectedRecovery::grant_inner(&client, true).is_err());
    drop(active);
    request_control::bind(previous);
    request_control::release(cancelled);
    crate::registry::destroy_client(handle);
}

#[test]
fn protected_recovery_and_interactive_cancellation_are_serialized() {
    use mono_proto_runtime::request_control;
    use std::sync::{Arc, mpsc};

    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    let request = request_control::create();
    let previous = request_control::bind(request);
    client.active_update_request.lock().request = request;

    let protected = super::ProtectedRecovery::grant_inner(&client, false)
        .unwrap()
        .unwrap();
    let (sent, received) = mpsc::channel();
    let other = Arc::clone(&client);
    let thread = std::thread::spawn(move || {
        crate::access::cancel_active_update(&other);
        sent.send(()).unwrap();
    });
    received.recv().unwrap();
    thread.join().unwrap();
    assert!(request_control::check().is_ok());
    request_control::cancel(request);
    assert!(request_control::check().is_err());
    drop(protected);
    assert!(super::ProtectedRecovery::grant_inner(&client, false).is_err());

    request_control::bind(previous);
    request_control::release(request);
    crate::registry::destroy_client(handle);
}

#[test]
fn pending_interactive_request_prevents_protection() {
    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    client.interactive_waiters.store(1, Ordering::Release);
    assert!(
        super::ProtectedRecovery::grant_inner(&client, false)
            .unwrap()
            .is_none()
    );
    crate::registry::destroy_client(handle);
}

#[test]
fn preemption_winning_the_lock_prevents_a_recovery_grant() {
    use mono_proto_runtime::request_control;
    use std::sync::{Arc, mpsc};

    let handle = crate::construct::create_client(1, "hash".into(), String::new());
    let client = crate::registry::get_client(handle).unwrap();
    let request = request_control::create();
    let previous = request_control::bind(request);
    client.active_update_request.lock().request = request;
    let (sent, received) = mpsc::channel();
    let other = Arc::clone(&client);
    let thread = std::thread::spawn(move || {
        crate::access::cancel_active_update(&other);
        sent.send(()).unwrap();
    });
    received.recv().unwrap();
    thread.join().unwrap();
    assert!(super::ProtectedRecovery::grant_inner(&client, false).is_err());
    request_control::bind(previous);
    request_control::release(request);
    crate::registry::destroy_client(handle);
}

#[test]
fn background_update_admission_defers_for_interactive_waiters() {
    let path = std::env::temp_dir().join(format!(
        "monogram-update-lane-{}.session",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos(),
    ));
    let handle =
        crate::construct::create_client(1, "test-api-hash".into(), path.to_string_lossy().into());
    let client = crate::registry::get_client(handle).expect("client");

    assert!(
        super::lock_updates_lane(&client)
            .expect("background admission")
            .is_some()
    );

    client.interactive_waiters.store(0, Ordering::Release);
    let raced = super::lock_updates_lane_with(&client, || {
        client.interactive_waiters.store(1, Ordering::Release);
    })
    .expect("race-window admission");
    assert!(raced.is_none());

    client.interactive_waiters.store(0, Ordering::Release);
    assert!(
        super::lock_updates_lane(&client)
            .expect("released background admission")
            .is_some()
    );

    client.interactive_waiters.store(1, Ordering::Release);
    assert!(
        super::lock_updates_lane(&client)
            .expect("interactive deferral")
            .is_none()
    );

    client.interactive_waiters.store(0, Ordering::Release);
    let held_gate = client
        .main_gate
        .try_acquire(mono_proto_runtime::scheduler::RequestClass::InteractiveRead)
        .expect("interactive gate");
    assert!(
        super::lock_updates_lane(&client)
            .expect("busy gate deferral")
            .is_none()
    );
    drop(held_gate);

    crate::registry::destroy_client(handle);
    let _ = fs::remove_file(path);
}
