use super::{
    background_update_settled_age_ms, completed_difference_age,
    request_background_update_difference, suspend_settled_background_updates,
};
use crate::construct::create_client;
use crate::registry::{CLIENTS, destroy_client, get_client};
use crate::updates::{drain_updates_with, start_updates};
use mono_proto_runtime::{rpc, tcp};
use mono_proto_storage::client_session::ChannelRecovery;
use mono_proto_types::peers::chat_id_for_channel;
use mono_proto_types::updates_state::UpdatesStateDto;
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

struct Fixture(u64, Arc<crate::client::Client>);

impl Fixture {
    fn new() -> Self {
        let handle = create_client(1, "hash".into(), String::new());
        let client = get_client(handle).unwrap();
        {
            let mut data = client.data.lock();
            data.user_id = Some(42);
            data.home_auth_key = Some(vec![1; 256]);
            data.updates = Some(UpdatesStateDto {
                pts: 1,
                qts: 0,
                date: 1,
                seq: 0,
            });
        }
        client
            .policy
            .main_session_allowance
            .store(1, Ordering::Relaxed);
        start_updates(handle).unwrap();
        Self(handle, client)
    }

    fn attach_transport(&self, caught_up_at: Instant) -> TcpStream {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = listener.local_addr().unwrap().to_string();
        let conn = tcp::connect_obfuscated_timeout_obf(&endpoint, 2, Some(2), None).unwrap();
        let (peer, _) = listener.accept().unwrap();
        let mut io = self.1.main.lock();
        io.snapshot.auth_key = Some(vec![1; 256]);
        io.transport = Some(rpc::LiveTransport {
            ping_sent: None,
            updates_caught_up_at: Some(caught_up_at),
            updates: Vec::new(),
            updates_bytes: 0,
            dc_id: io.snapshot.dc_id,
            endpoint,
            conn,
            framing: Default::default(),
            input: Default::default(),
            recv_buf: Vec::new(),
            last_io: caught_up_at,
        });
        peer
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        destroy_client(self.0);
    }
}

fn wait_for_probe(mut probe: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(1);
    while !probe() {
        assert!(Instant::now() < deadline, "probe never became available");
        std::thread::yield_now();
    }
}

#[test]
fn settlement_uses_the_monotonic_boundary_and_refuses_pending_cursor_work() {
    let Fixture(_, ref client) = Fixture::new();
    let mut io = client.main.lock();
    let mut data = client.data.lock();
    let boundary = Instant::now();
    let now = boundary + Duration::from_secs(59);
    assert_eq!(
        completed_difference_age(&data, &io, boundary, now),
        Some(59_000)
    );
    assert_eq!(
        completed_difference_age(&data, &io, boundary, now + Duration::from_secs(1)),
        None
    );

    let journal = Arc::make_mut(&mut data.journal);
    let batch = journal.push(Vec::new(), None, Vec::new());
    journal.mark_delivered(batch.batch_id);
    assert!(!journal.has_undelivered());
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    let journal = Arc::make_mut(&mut data.journal);
    assert!(journal.acknowledge(journal.account_generation, batch.batch_id));
    data.persist_epoch += 1;
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    data.persisted_epoch = data.persist_epoch;

    data.difference_flood_wait = Some((now, Duration::from_secs(1)));
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    data.difference_flood_wait = None;
    let chat_id = chat_id_for_channel(7);
    data.channel_recovery.push_back(ChannelRecovery {
        chat_id,
        due_at: u64::MAX,
        watching: false,
    });
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    data.channel_recovery.clear();
    data.lazy_channel_updates = true;
    data.lazy_channel_recovery.insert(chat_id);
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    data.lazy_channel_recovery.clear();

    assert_eq!(
        completed_difference_age(&data, &io, boundary, now),
        Some(59_000)
    );
    io.pending_push.append(vec![vec![1]]);
    assert_eq!(completed_difference_age(&data, &io, boundary, now), None);
    assert!(!io.pending_push.is_empty());
}

#[test]
fn probes_return_promptly_under_registry_lane_and_data_contention() {
    let fixture = Fixture::new();
    let handle = fixture.0;
    let client = &fixture.1;
    let _peer = fixture.attach_transport(Instant::now());
    let assert_unavailable = || {
        assert_eq!(background_update_settled_age_ms(handle), None);
        assert!(!request_background_update_difference(handle));
        assert_eq!(suspend_settled_background_updates(handle), None);
    };
    {
        let _registry = CLIENTS.lock();
        assert_unavailable();
    }
    {
        let _main = client.main.lock();
        assert_unavailable();
    }
    {
        let _data = client.data.lock();
        assert_unavailable();
    }
    client.active_update_request.lock().protected = true;
    assert_unavailable();
    client.active_update_request.lock().protected = false;
    client.interactive_waiters.store(1, Ordering::Release);
    assert_unavailable();
    client.interactive_waiters.store(0, Ordering::Release);
    wait_for_probe(|| background_update_settled_age_ms(handle).is_some());
    wait_for_probe(|| request_background_update_difference(handle));
}

#[test]
fn settlement_accepts_a_fresh_bound_temporary_home_session() {
    let fixture = Fixture::new();
    let _peer = fixture.attach_transport(Instant::now());
    {
        let mut io = fixture.1.main.lock();
        io.snapshot.session_id ^= 1;
        io.snapshot.auth_key = Some(vec![2; 256]);
        io.perm_key = Some(vec![1; 256]);
        io.temp_expires_at = i32::MAX;
    }
    wait_for_probe(|| background_update_settled_age_ms(fixture.0).is_some());
    fixture.1.main.lock().temp_expires_at = 1;
    assert_eq!(background_update_settled_age_ms(fixture.0), None);
}

#[test]
fn suspension_closes_home_socket_and_wake_requires_difference_from_saved_cursor() {
    let fixture = Fixture::new();
    let handle = fixture.0;
    let client = &fixture.1;
    let mut old_peer = fixture.attach_transport(Instant::now());
    old_peer
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let old_socket = client
        .main
        .lock()
        .transport
        .as_ref()
        .unwrap()
        .conn
        .update_readiness_socket()
        .unwrap();
    let old_snapshot = client.main.lock().snapshot.clone();
    let old_cursor = {
        let mut data = client.data.lock();
        data.channel_pts.insert(chat_id_for_channel(7), 23);
        data.updates.clone().unwrap()
    };

    client
        .main
        .lock()
        .snapshot
        .pending_acknowledgements
        .insert(4);
    assert_eq!(suspend_settled_background_updates(handle), None);
    assert!(client.main.lock().transport.is_some());
    client.main.lock().snapshot.pending_acknowledgements.clear();

    wait_for_probe(|| suspend_settled_background_updates(handle).is_some());
    assert!(client.main.lock().transport.is_none());
    assert_eq!(client.main.lock().snapshot, old_snapshot);
    assert!(Arc::ptr_eq(&get_client(handle).unwrap(), client));
    {
        let data = client.data.lock();
        assert!(data.updates_started);
        assert_eq!(data.home_auth_key, old_snapshot.auth_key);
        assert_eq!(data.updates.as_ref(), Some(&old_cursor));
        assert_eq!(data.channel_pts.get(&chat_id_for_channel(7)), Some(&23));
    }
    let mut handshake = Vec::new();
    old_peer.read_to_end(&mut handshake).unwrap();
    drop(old_socket);
    assert_eq!(background_update_settled_age_ms(handle), None);

    let mut requested_difference = false;
    drain_updates_with(
        handle,
        mono_proto_updates::recovery::recovery_now,
        Instant::now,
        |_, needs_difference| {
            assert!(needs_difference);
            Ok(None)
        },
        |_, _| panic!("suspension must retain the existing cursor"),
        |snapshot, _, _, _, cursor, _| {
            assert_eq!(*snapshot, old_snapshot);
            assert_eq!(*cursor, old_cursor);
            requested_difference = true;
            Ok((Vec::new(), false))
        },
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    assert!(requested_difference);
}

#[test]
fn forced_difference_remains_due_after_foreground_defers_a_drain() {
    let fixture = Fixture::new();
    let handle = fixture.0;
    let client = &fixture.1;
    let _peer = fixture.attach_transport(Instant::now());
    wait_for_probe(|| background_update_settled_age_ms(handle).is_some());
    {
        let mut io = client.main.lock();
        let transport = io.transport.as_mut().unwrap();
        transport
            .updates
            .push(mono_proto_types::events::UpdatePacket {
                body: vec![1],
                origin: mono_proto_types::events::UpdatePacketOrigin::Unspecified,
            });
    }
    assert_eq!(background_update_settled_age_ms(handle), None);
    client
        .main
        .lock()
        .transport
        .as_mut()
        .unwrap()
        .updates
        .clear();
    wait_for_probe(|| request_background_update_difference(handle));
    assert_eq!(background_update_settled_age_ms(handle), None);

    client.interactive_waiters.store(1, Ordering::Release);
    drain_updates_with(
        handle,
        mono_proto_updates::recovery::recovery_now,
        Instant::now,
        |_, _| panic!("foreground must defer receive"),
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| panic!("foreground must defer difference"),
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    client.interactive_waiters.store(0, Ordering::Release);
    assert_eq!(background_update_settled_age_ms(handle), None);
    drain_updates_with(
        handle,
        mono_proto_updates::recovery::recovery_now,
        Instant::now,
        |_, needs_difference| {
            assert!(needs_difference);
            Ok(None)
        },
        |_, _| panic!("unexpected bootstrap"),
        |_, _, _, _, _, _| Ok((Vec::new(), false)),
        |_, _, _, _, _, _| panic!("unexpected channel difference"),
    )
    .unwrap();
    wait_for_probe(|| background_update_settled_age_ms(handle).is_some());
}
