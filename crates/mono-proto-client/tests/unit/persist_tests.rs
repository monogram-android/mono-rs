use super::*;

#[test]
fn generation_lookup_does_not_wait_for_disk_write() {
    let write = PERSIST_WRITE.lock();
    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let clock = persist_generation(Path::new("generation-lookup-test"));
        tx.send(clock.load(Ordering::Acquire)).unwrap();
    });
    let result = rx.recv_timeout(std::time::Duration::from_millis(500));
    drop(write);
    worker.join().unwrap();
    assert_eq!(result.ok(), Some(0));
}

#[test]
fn generations_are_per_file_and_visible_to_existing_captures() {
    let first = persist_generation(Path::new("generation-first-test"));
    let same = persist_generation(Path::new("generation-first-test"));
    let other = persist_generation(Path::new("generation-other-test"));
    let previous = first.load(Ordering::Acquire);
    let unrelated = other.load(Ordering::Acquire);
    bump_persist_clock(&first);
    assert_eq!(same.load(Ordering::Acquire), previous + 1);
    assert_eq!(other.load(Ordering::Acquire), unrelated);
    assert!(captured_session_is_stale(
        previous,
        same.load(Ordering::Acquire),
        1,
        1
    ));
}

#[test]
fn bound_peers_preserves_protected_and_evicts_unusable_before_usable() {
    use mono_proto_types::media_types::{MediaLocation, MediaRef};

    let mut peers = MonoHashMap::default();
    let user_id = Some(1);
    peers.insert(
        1,
        CachedPeer {
            kind: PeerKind::User,
            id: 1,
            access_hash: 100,
            min_hash: false,
        },
    );
    let chan_pts_id = -1_000_000_000_002;
    peers.insert(
        chan_pts_id,
        CachedPeer {
            kind: PeerKind::Channel,
            id: 2,
            access_hash: 200,
            min_hash: false,
        },
    );
    let recovery_id = -1_000_000_000_003;
    peers.insert(
        recovery_id,
        CachedPeer {
            kind: PeerKind::Channel,
            id: 3,
            access_hash: 300,
            min_hash: false,
        },
    );
    let media_peer_id = 4;
    peers.insert(
        media_peer_id,
        CachedPeer {
            kind: PeerKind::User,
            id: 4,
            access_hash: 400,
            min_hash: false,
        },
    );
    for n in 100..=(MAX_PERSISTED_PEERS as i64 + 160) {
        let min_hash = n < 150;
        peers.insert(
            n,
            CachedPeer {
                kind: if n % 2 == 0 {
                    PeerKind::User
                } else {
                    PeerKind::Channel
                },
                id: n,
                access_hash: if min_hash { 0 } else { n * 7 },
                min_hash,
            },
        );
    }

    let mut channel_pts = MonoHashMap::default();
    channel_pts.insert(chan_pts_id, 50);
    let mut channel_recovery = VecDeque::new();
    channel_recovery.push_back(ChannelRecovery {
        chat_id: recovery_id,
        due_at: 10,
        watching: true,
    });
    let channel_flood_until = MonoHashMap::default();
    let mut media = MediaIndex::default();
    media.insert(
        (media_peer_id, 0),
        MediaRef {
            file_size: None,
            kind: "photo".into(),
            cache_key: "avatar:4".into(),
            location: MediaLocation::PeerPhoto {
                peer_kind: PeerKind::User,
                peer_id: 4,
                access_hash: 400,
                photo_id: 99,
                big: true,
                dc_id: 2,
            },
            thumb_cache_key: None,
            thumb_location: None,
            display_cache_key: None,
            display_location: None,
            sticker_set_id: None,
            sticker_set_access_hash: None,
            source_url: None,
            refresh_source: None,
            webpage_id: None,
            video_start_ms: None,
            avatar_video_preview: None,
        },
    );

    bound_peers(
        &mut peers,
        user_id,
        &channel_pts,
        &channel_recovery,
        &channel_flood_until,
        &media,
    );

    assert_eq!(peers.len(), MAX_PERSISTED_PEERS);
    assert!(peers.contains_key(&1));
    assert!(peers.contains_key(&chan_pts_id));
    assert!(peers.contains_key(&recovery_id));
    assert!(peers.contains_key(&media_peer_id));
    // All non-protected min_hash peers (100..150) must have been evicted first.
    for n in 100..150 {
        assert!(!peers.contains_key(&n), "min_hash peer {n} should be evicted first");
    }
}

#[test]
fn journal_sync_writes_hot_session_without_rewriting_cold_cache() {
    use mono_proto_types::updates_state::UpdatesStateDto;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("mono-client-split-persist-{uniq}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.json");
    let cache = cache_path(&path);

    let handle = crate::construct::create_client(1, "hash".into(), path.to_string_lossy().into());
    let client = crate::registry::get_client(handle).unwrap();
    let session_id = {
        let mut d = client.data.lock();
        d.home_auth_key = Some(vec![0x42; 256]);
        d.home_snapshot.auth_key = d.home_auth_key.clone();
        d.user_id = Some(42);
        d.peers.make_mut().insert(
            42,
            CachedPeer {
                kind: PeerKind::User,
                id: 42,
                access_hash: 12345,
                min_hash: false,
            },
        );
        d.persist_epoch = 1;
        d.cache_epoch = 1;
        d.home_session_id
    };
    flush_persist(&client);
    assert!(path.is_file());
    assert!(cache.is_file());

    let sentinel = b"CACHE_SENTINEL_UNTOUCHED";
    std::fs::write(&cache, sentinel).unwrap();
    let before_cache_len = std::fs::metadata(&cache).unwrap().len();
    assert_eq!(before_cache_len, sentinel.len() as u64);

    // JournalSync advances hot cursor/epoch cleanly without rewriting .cache.
    {
        let mut d = client.data.lock();
        d.updates = Some(UpdatesStateDto {
            pts: 10,
            qts: 0,
            date: 20,
            seq: 1,
        });
        d.persist_epoch += 1;
    }
    persist_update_journal_sync(&client, session_id).unwrap();
    assert_eq!(std::fs::read(&cache).unwrap(), sentinel);

    // Mutate peer cache and trigger Worker save; .cache is rewritten cleanly.
    {
        let mut d = client.data.lock();
        d.peers.make_mut().insert(
            77,
            CachedPeer {
                kind: PeerKind::User,
                id: 77,
                access_hash: 54321,
                min_hash: false,
            },
        );
        d.cache_epoch += 1;
    }
    flush_persist(&client);
    assert_ne!(std::fs::read(&cache).unwrap(), sentinel);
    std::thread::sleep(Duration::from_millis(10));

    crate::registry::destroy_client(handle);
    let reopened = crate::construct::create_client(1, "hash".into(), path.to_string_lossy().into());
    let reopened_client = crate::registry::get_client(reopened).unwrap();
    {
        let d = reopened_client.data.lock();
        assert_eq!(d.updates.as_ref().unwrap().pts, 10);
        assert!(d.peers.contains_key(&77));
    }
    crate::registry::destroy_client(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}
