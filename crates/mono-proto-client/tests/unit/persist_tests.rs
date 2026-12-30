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
        assert!(
            !peers.contains_key(&n),
            "min_hash peer {n} should be evicted first"
        );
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

fn synthetic_legacy_session(
    avatars: usize,
    catalog_docs: usize,
    message_media: usize,
    total_peers: usize,
) -> mono_proto_storage::client_session::ClientSession {
    use mono_proto_media::media::media_ref_peer_photo;
    use mono_proto_session::{OsRandom, Snapshot};
    use mono_proto_storage::client_session::ClientSession;
    use mono_proto_types::media_types::{MediaLocation, MediaRef, MediaRefreshSource};
    use mono_proto_types::updates_state::UpdatesStateDto;

    let mut snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    snapshot.auth_key = Some(vec![0x5A; 256]);
    snapshot.validate().unwrap();
    let stripped = [1_u8, 40, 30, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x11, 0x22, 0x33];

    let mut session = ClientSession {
        snapshot,
        user_id: Some(1),
        peers: MonoHashMap::default(),
        updates: Some(UpdatesStateDto {
            pts: 555_000,
            qts: 120,
            date: 1_750_000_000,
            seq: 90,
        }),
        media: MonoHashMap::default(),
        media_order: Vec::with_capacity(avatars + catalog_docs + message_media),
        channel_pts: MonoHashMap::default(),
        channel_recovery: VecDeque::new(),
        channel_flood_until: MonoHashMap::default(),
        seen_messages: MonoHashSet::default(),
        session_dead: false,
        logout_tokens: Vec::new(),
        new_session: None,
        test_dc: false,
        dc_auth_keys: MonoHashMap::default(),
        journal: Default::default(),
    };

    for n in 1..=total_peers {
        let id = n as i64;
        session.peers.insert(
            id,
            CachedPeer {
                kind: PeerKind::User,
                id,
                access_hash: id * 1337,
                min_hash: n % 5 == 0,
            },
        );
    }

    for n in 1..=avatars {
        let chat_id = n as i64;
        let key = format!("{chat_id}:0");
        let entry = media_ref_peer_photo(
            PeerKind::User,
            chat_id,
            chat_id * 1337,
            chat_id * 91,
            2,
            format!("avatar:{chat_id}"),
            false,
            Some(&stripped),
        );
        session.media_order.push(key.clone());
        session.media.insert(key, entry);
    }

    for n in 1..=catalog_docs {
        let doc_id = 1_000_000_i64 + n as i64;
        let key = format!("{doc_id}:0");
        let entry = MediaRef {
            file_size: Some(16_384 + n as i64),
            kind: "sticker_animated".into(),
            cache_key: format!("doc:{doc_id}"),
            location: MediaLocation::Document {
                id: doc_id,
                access_hash: doc_id * 7,
                file_reference: vec![0x44; 96],
                thumb_size: String::new(),
                dc_id: 2,
                mime_type: "application/x-tgsticker".into(),
            },
            thumb_cache_key: Some(format!("doc:{doc_id}:thumb")),
            thumb_location: Some(MediaLocation::Inline {
                bytes: mono_proto_types::stripped_jpeg::expand_stripped_jpeg(&stripped).unwrap(),
                extension: "jpg".into(),
            }),
            display_cache_key: None,
            display_location: None,
            sticker_set_id: Some(900 + (n as i64 / 50)),
            sticker_set_access_hash: Some(77_777),
            source_url: None,
            refresh_source: Some(MediaRefreshSource::SavedGifs),
            webpage_id: None,
            video_start_ms: None,
            avatar_video_preview: None,
        };
        session.media_order.push(key.clone());
        session.media.insert(key, entry);
    }

    for n in 1..=message_media {
        let chat_id = 10_000_i64 + (n as i64 % 250);
        let msg_id = 50_000 + n as i32;
        let key = format!("{chat_id}:{msg_id}");
        let entry = MediaRef {
            file_size: Some(2_048_000),
            kind: "video".into(),
            cache_key: format!("doc:msg:{n}"),
            location: MediaLocation::Document {
                id: 9_000_000 + n as i64,
                access_hash: n as i64 * 99,
                file_reference: vec![0x77; 128],
                thumb_size: String::new(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            },
            thumb_cache_key: Some(format!("doc:msg:{n}:thumb")),
            thumb_location: Some(MediaLocation::Document {
                id: 9_000_000 + n as i64,
                access_hash: n as i64 * 99,
                file_reference: vec![0x77; 128],
                thumb_size: "m".into(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            }),
            display_cache_key: None,
            display_location: None,
            sticker_set_id: None,
            sticker_set_access_hash: None,
            source_url: None,
            refresh_source: None,
            webpage_id: None,
            video_start_ms: None,
            avatar_video_preview: None,
        };
        session.media_order.push(key.clone());
        session.media.insert(key, entry);
    }

    session
}

#[test]
fn legacy_encrypted_json_auto_migrates_and_bounds_on_open() {
    use mono_proto_media::media::{AVATAR_MEDIA_CAP, MESSAGE_MEDIA_CAP};
    use std::time::{SystemTime, UNIX_EPOCH};

    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("mono-client-legacy-json-{uniq}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.json");
    let cache = cache_path(&path);
    let enc_key = vec![0x5E; 32];

    let total_avatars = AVATAR_MEDIA_CAP + 40;
    let total_msg_media = MESSAGE_MEDIA_CAP + 20;
    let total_peers = MAX_PERSISTED_PEERS + 50;
    let legacy = synthetic_legacy_session(total_avatars, 0, total_msg_media, total_peers);
    let json_bytes = serde_json::to_vec(&legacy).unwrap();
    {
        let key = mono_proto_storage::session_crypto::register(&path, &enc_key).unwrap();
        let encrypted = mono_proto_storage::session_crypto::encrypt(&json_bytes, &key).unwrap();
        std::fs::write(&path, &encrypted).unwrap();
    }
    let original_disk_bytes = std::fs::metadata(&path).unwrap().len();

    let handle = crate::construct::create_encrypted_client(
        1,
        "hash".into(),
        path.to_string_lossy().into(),
        enc_key.clone(),
    )
    .unwrap();
    let client = crate::registry::get_client(handle).unwrap();
    {
        let d = client.data.lock();
        assert_eq!(d.media.len(), AVATAR_MEDIA_CAP + MESSAGE_MEDIA_CAP);
        assert_eq!(d.peers.len(), MAX_PERSISTED_PEERS);
        assert!(!d.media.contains_key(&(1, 0)));
        assert!(d.media.contains_key(&(total_avatars as i64, 0)));
    }
    // Auto-scheduled on open: flushing finishes splitting without waiting for RPCs.
    flush_persist(&client);
    let hot_bytes = std::fs::metadata(&path).unwrap().len();
    let cold_bytes = std::fs::metadata(&cache).unwrap().len();
    assert!(
        hot_bytes < 4_096,
        "hot session unexpectedly large: {hot_bytes}"
    );
    assert!(
        hot_bytes + cold_bytes < original_disk_bytes / 5,
        "expected >5x shrink: before={original_disk_bytes} after={}",
        hot_bytes + cold_bytes
    );

    crate::registry::destroy_client(handle);
    let reopened = crate::construct::create_encrypted_client(
        1,
        "hash".into(),
        path.to_string_lossy().into(),
        enc_key,
    )
    .unwrap();
    let reopened_client = crate::registry::get_client(reopened).unwrap();
    {
        let d = reopened_client.data.lock();
        assert_eq!(d.user_id, Some(1));
        assert_eq!(d.updates.as_ref().unwrap().pts, 555_000);
        assert_eq!(d.media.len(), AVATAR_MEDIA_CAP + MESSAGE_MEDIA_CAP);
        assert_eq!(d.peers.len(), MAX_PERSISTED_PEERS);
        let newest_key = format!("{total_avatars}:0");
        assert_eq!(
            d.media.get(&(total_avatars as i64, 0)),
            legacy.media.get(&newest_key)
        );
    }
    crate::registry::destroy_client(reopened);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "75MB real-device legacy JSON migration benchmark; run explicitly in release"]
fn native_workload_75mb_legacy_json_migration() {
    use mono_proto_media::media::{AVATAR_MEDIA_CAP, CATALOG_DOCUMENT_CAP, MESSAGE_MEDIA_CAP};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    assert!(!cfg!(debug_assertions), "run with --release");
    let uniq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("mono-client-75mb-bench-{uniq}"));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("session.json");
    let cache = cache_path(&path);
    let enc_key = vec![0x6B; 32];

    let legacy = synthetic_legacy_session(18_500, 7_500, 600, 28_000);
    let json_bytes = serde_json::to_vec(&legacy).unwrap();
    {
        let key = mono_proto_storage::session_crypto::register(&path, &enc_key).unwrap();
        let encrypted = mono_proto_storage::session_crypto::encrypt(&json_bytes, &key).unwrap();
        std::fs::write(&path, &encrypted).unwrap();
    }
    drop(legacy);
    let legacy_disk_bytes = std::fs::metadata(&path).unwrap().len();
    assert!(
        legacy_disk_bytes >= 65 * 1024 * 1024,
        "expected >=65MB legacy fixture, got {legacy_disk_bytes}"
    );

    let open_start = Instant::now();
    let handle = crate::construct::create_encrypted_client(
        1,
        "hash".into(),
        path.to_string_lossy().into(),
        enc_key.clone(),
    )
    .unwrap();
    let open_bound_ms = open_start.elapsed().as_secs_f64() * 1000.0;
    let client = crate::registry::get_client(handle).unwrap();
    {
        let d = client.data.lock();
        assert_eq!(
            d.media.len(),
            AVATAR_MEDIA_CAP + CATALOG_DOCUMENT_CAP + MESSAGE_MEDIA_CAP
        );
        assert_eq!(d.peers.len(), MAX_PERSISTED_PEERS);
    }

    let flush_start = Instant::now();
    flush_persist(&client);
    let migrate_flush_ms = flush_start.elapsed().as_secs_f64() * 1000.0;
    crate::registry::destroy_client(handle);

    let hot_bytes = std::fs::metadata(&path).unwrap().len();
    let cache_bytes = std::fs::metadata(&cache).unwrap().len();

    let reopen_start = Instant::now();
    let reopened = crate::construct::create_encrypted_client(
        1,
        "hash".into(),
        path.to_string_lossy().into(),
        enc_key,
    )
    .unwrap();
    let reopen_split_ms = reopen_start.elapsed().as_secs_f64() * 1000.0;
    {
        let c = crate::registry::get_client(reopened).unwrap();
        let d = c.data.lock();
        assert_eq!(
            d.media.len(),
            AVATAR_MEDIA_CAP + CATALOG_DOCUMENT_CAP + MESSAGE_MEDIA_CAP
        );
        assert_eq!(d.peers.len(), MAX_PERSISTED_PEERS);
    }
    crate::registry::destroy_client(reopened);

    println!(
        "NATIVE_75MB_MIGRATION legacy_json_bytes={legacy_disk_bytes} hot_bytes={hot_bytes} cache_bytes={cache_bytes} total_after_bytes={} ratio={:.2}x open_bound_ms={open_bound_ms:.2} migrate_flush_ms={migrate_flush_ms:.2} reopen_split_ms={reopen_split_ms:.2}",
        hot_bytes + cache_bytes,
        legacy_disk_bytes as f64 / (hot_bytes + cache_bytes) as f64,
    );
    let _ = std::fs::remove_dir_all(&dir);
}
