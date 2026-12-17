use super::*;
use crate::client_session::{ChannelRecovery, DcAuthKey};
use crate::updates_state::UpdatesStateDto;
use mono_proto_session::OsRandom;

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let mut nonce = [0_u8; 16];
        mono_proto_crypto::fill_random(&mut nonce).unwrap();
        let path = std::env::temp_dir().join(format!(
            "mtproto-session-{:032x}",
            u128::from_le_bytes(nonce)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn store(&self) -> FileSessionStore {
        FileSessionStore::new(self.0.join("session.json"))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn seed(store: &FileSessionStore) -> ClientSession {
    let snapshot = Snapshot::new(2, &mut OsRandom).unwrap();
    fs::write(&store.path, serde_json::to_vec(&snapshot).unwrap()).unwrap();
    store.load().unwrap().unwrap()
}

#[test]
fn missing_session_is_absent_but_empty_and_corrupt_files_fail() {
    let dir = TestDir::new();
    let store = dir.store();
    assert!(store.load().unwrap().is_none());
    for bytes in [b"".as_slice(), b"{\"snapshot\":", b"{}"] {
        fs::write(&store.path, bytes).unwrap();
        assert!(store.load().is_err());
    }
}

#[test]
fn legacy_snapshot_and_full_session_round_trip() {
    let dir = TestDir::new();
    let store = dir.store();
    let mut session = seed(&store);
    assert!(session.dc_auth_keys.is_empty());
    assert!(session.channel_recovery.is_empty());
    session.dc_auth_keys.insert(
        4,
        DcAuthKey {
            key: vec![9; 256],
            salt: 11,
        },
    );
    session.user_id = Some(42);
    session.channel_pts.insert(-1000000000001, 17);
    session.channel_recovery.push_back(ChannelRecovery {
        chat_id: -1000000000001,
        due_at: 123,
        watching: false,
    });
    session.updates = Some(UpdatesStateDto {
        pts: 4,
        qts: 5,
        seq: 6,
        date: 7,
    });
    store.save(&session).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.snapshot.session_id, session.snapshot.session_id);
    assert_eq!(loaded.user_id, Some(42));
    assert_eq!(loaded.channel_pts, session.channel_pts);
    assert_eq!(loaded.channel_recovery, session.channel_recovery);
    assert_eq!(loaded.updates.unwrap().qts, 5);
    assert_eq!(loaded.dc_auth_keys.len(), 1);
    assert_eq!(loaded.dc_auth_keys[&4].salt, 11);
    assert_eq!(loaded.dc_auth_keys[&4].key, vec![9; 256]);
    let legacy = serde_json::json!({"snapshot": loaded.snapshot});
    let without_keys: ClientSession = serde_json::from_value(legacy).unwrap();
    assert!(without_keys.dc_auth_keys.is_empty());
    store.clear().unwrap();
    store.clear().unwrap();
}

#[test]
fn concurrent_writers_never_share_or_leave_temporary_files() {
    let dir = TestDir::new();
    let store = dir.store();
    let session = seed(&store);
    std::thread::scope(|scope| {
        for user_id in 1..=8 {
            let mut session = session.clone();
            let path = store.path.clone();
            scope.spawn(move || {
                session.user_id = Some(user_id);
                let store = FileSessionStore::new(path);
                for _ in 0..8 {
                    store.save(&session).unwrap();
                    assert!(store.load().unwrap().unwrap().user_id.is_some());
                }
            });
        }
    });
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn invalid_snapshot_does_not_replace_valid_session() {
    let dir = TestDir::new();
    let store = dir.store();
    let mut session = seed(&store);
    let original = fs::read(&store.path).unwrap();
    session.snapshot.auth_key = Some(vec![1; 3]);
    assert!(store.save(&session).is_err());
    assert_eq!(fs::read(&store.path).unwrap(), original);
}

#[test]
fn encrypted_saves_emit_both_origin_and_process_wide_stage_names() {
    let dir = TestDir::new();
    let store = dir.store();
    let session = seed(&store);
    let _key = crate::session_crypto::register(&store.path, &[9; 32]).unwrap();

    crate::perf::set_enabled(true);
    for origin in [
        SessionSaveOrigin::JournalSync,
        SessionSaveOrigin::Worker,
        SessionSaveOrigin::FloodWait,
    ] {
        store.save_open_with_origin(&session, Some(origin)).unwrap();
    }
    crate::perf::set_enabled(false);
    let stats: serde_json::Value = serde_json::from_str(&crate::perf::snapshot_json(true)).unwrap();
    let ops = stats["ops"].as_array().unwrap();
    let stages = ["encode", "encrypt", "write", "fsync"];
    #[cfg(unix)]
    let stages = stages.into_iter().chain(["directory_sync"]);
    for stage in stages {
        let count = |prefix: &str| {
            let name = format!("{prefix}.{stage}");
            ops.iter()
                .find(|op| op["op"] == name)
                .unwrap_or_else(|| panic!("missing {name}"))["count"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(count("session_save.journal_sync"), 1);
        assert_eq!(count("session_save.worker"), 1);
        assert_eq!(count("session_save.flood_wait"), 1);
        assert!(count("session_save") >= 3);
    }
}

#[test]
fn encryption_migrates_legacy_session_without_losing_identity() {
    let dir = TestDir::new();
    let store = dir.store();
    let mut session = seed(&store);
    session.user_id = Some(42);
    session.snapshot.auth_key = Some(vec![7; 256]);
    store.save(&session).unwrap();
    let key = crate::session_crypto::register(&store.path, &[9; 32]).unwrap();
    let restored = store.load().unwrap().unwrap();
    assert_eq!(restored.user_id, Some(42));
    assert_eq!(restored.snapshot.auth_key, session.snapshot.auth_key);
    let first = fs::read(&store.path).unwrap();
    assert!(first.starts_with(crate::session_crypto::MAGIC));
    assert!(serde_json::from_slice::<serde_json::Value>(&first).is_err());
    store.save(&restored).unwrap();
    assert_ne!(first, fs::read(&store.path).unwrap());
    assert_eq!(store.load().unwrap().unwrap().user_id, Some(42));
    drop(key);
    assert!(store.load().is_err());
    let _wrong_key = crate::session_crypto::register(&store.path, &[8; 32]).unwrap();
    assert!(store.load().is_err());
}

#[test]
fn encrypted_tampering_and_truncation_fail_without_replacing_session() {
    let dir = TestDir::new();
    let store = dir.store();
    let session = seed(&store);
    let _key = crate::session_crypto::register(&store.path, &[9; 32]).unwrap();
    store.save(&session).unwrap();
    let valid = fs::read(&store.path).unwrap();
    for index in [0, crate::session_crypto::MAGIC.len(), valid.len() - 1] {
        let mut damaged = valid.clone();
        damaged[index] ^= 1;
        fs::write(&store.path, &damaged).unwrap();
        assert!(store.load().is_err());
        assert_eq!(fs::read(&store.path).unwrap(), damaged);
    }
    fs::write(&store.path, &valid[..valid.len() - 1]).unwrap();
    assert!(store.load().is_err());
}

#[test]
fn encryption_reads_legacy_magic_and_rewrites_current() {
    let dir = TestDir::new();
    let store = dir.store();
    let mut session = seed(&store);
    session.user_id = Some(42);
    let key = crate::session_crypto::register(&store.path, &[9; 32]).unwrap();
    let plaintext = serde_json::to_vec(&session).unwrap();
    let encrypted = crate::session_crypto::encrypt_legacy(&plaintext, &key).unwrap();
    assert!(encrypted.starts_with(crate::session_crypto::LEGACY_MAGIC));
    fs::write(&store.path, &encrypted).unwrap();
    let restored = store.load().unwrap().unwrap();
    assert_eq!(restored.user_id, Some(42));
    store.save(&restored).unwrap();
    assert!(
        fs::read(&store.path)
            .unwrap()
            .starts_with(crate::session_crypto::MAGIC)
    );
}

#[test]
fn binary_round_trip_media_and_journal_and_rejects_truncation() {
    use crate::media_types::{AvatarVideoPreview, MediaLocation, MediaRef, MediaRefreshSource};
    use crate::peers::{CachedPeer, PeerKind};

    let dir = TestDir::new();
    let store = dir.store();
    let _key = crate::session_crypto::register(&store.path, &[0x2a; 32]).unwrap();
    let mut session = seed(&store);
    session.user_id = Some(99);
    session.peers.insert(
        -1000000000007,
        CachedPeer {
            kind: PeerKind::Channel,
            id: 7,
            access_hash: 123456789,
            min_hash: true,
        },
    );
    session.media_order.push("-1000000000007:42".into());
    session.media.insert(
        "-1000000000007:42".into(),
        MediaRef {
            file_size: Some(2048),
            kind: "video".into(),
            cache_key: "vid_7_42".into(),
            location: MediaLocation::Document {
                id: 555,
                access_hash: 777,
                file_reference: vec![1, 2, 3, 4],
                thumb_size: String::new(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            },
            thumb_cache_key: Some("th_7_42".into()),
            thumb_location: Some(MediaLocation::Inline {
                bytes: vec![9, 8],
                extension: "jpg".into(),
            }),
            display_cache_key: None,
            display_location: None,
            sticker_set_id: Some(10),
            sticker_set_access_hash: Some(20),
            source_url: Some("https://example.org".into()),
            refresh_source: Some(MediaRefreshSource::SavedGifs),
            webpage_id: Some(33),
            video_start_ms: Some(150),
            avatar_video_preview: Some(AvatarVideoPreview {
                file_size: 512,
                start_ms: Some(25),
            }),
        },
    );
    store.save(&session).unwrap();
    let (_, indexed) = store.load_indexed_with_migration(|_| Ok(())).unwrap().unwrap();
    let indexed = indexed.expect("binary store preserves numeric indexed media");
    assert_eq!(indexed.len(), 1);
    assert_eq!(indexed[0].0, (-1000000000007, 42));
    assert_eq!(indexed[0].1, session.media["-1000000000007:42"]);

    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.peers, session.peers);
    assert_eq!(loaded.media, session.media);
    assert_eq!(loaded.media_order, session.media_order);

    let mut plain = Vec::new();
    let borrowed = crate::binary::BorrowedClientSession {
        snapshot: &session.snapshot,
        user_id: session.user_id,
        peers: &session.peers,
        updates: session.updates.as_ref(),
        media: vec![(
            crate::binary::MediaKeyRef::Pair(-1000000000007, 42),
            std::borrow::Cow::Borrowed(&session.media["-1000000000007:42"]),
        )],
        channel_pts: &session.channel_pts,
        channel_recovery: &session.channel_recovery,
        channel_flood_until: &session.channel_flood_until,
        seen_messages: &session.seen_messages,
        session_dead: session.session_dead,
        logout_tokens: &session.logout_tokens,
        new_session: session.new_session.as_ref(),
        test_dc: session.test_dc,
        dc_auth_keys: &session.dc_auth_keys,
        journal: &session.journal,
    };
    crate::binary::encode_borrowed_into(&borrowed, &mut plain).unwrap();
    assert!(crate::binary::decode_session(&plain[..plain.len() - 1], true).is_err());
    assert!(crate::binary::decode_session(&plain[..12], true).is_err());
}

#[test]
fn split_hot_and_compressed_cold_cache_round_trip_and_migration() {
    use crate::media_types::{MediaLocation, MediaRef};
    use crate::peers::{CachedPeer, PeerKind};
    use crate::stripped_jpeg::expand_stripped_jpeg;

    let dir = TestDir::new();
    let store = dir.store();
    let key = crate::session_crypto::register(&store.path, &[0x3c; 32]).unwrap();
    let mut session = seed(&store);
    session.user_id = Some(99);
    // Derived user + channel + custom-id/zero-access_hash peer variants.
    session.peers.insert(
        42,
        CachedPeer {
            kind: PeerKind::User,
            id: 42,
            access_hash: 0,
            min_hash: true,
        },
    );
    session.peers.insert(
        -1_000_000_000_777,
        CachedPeer {
            kind: PeerKind::Channel,
            id: 777,
            access_hash: 987_654_321,
            min_hash: false,
        },
    );
    let stripped = expand_stripped_jpeg(&[1, 32, 32, 10, 20, 30, 40]).unwrap();
    session.media_order.push("42:0".into());
    session.media.insert(
        "42:0".into(),
        MediaRef {
            file_size: None,
            kind: "photo".into(),
            cache_key: "avatar:42".into(),
            location: MediaLocation::PeerPhoto {
                peer_kind: PeerKind::User,
                peer_id: 42,
                access_hash: 111,
                photo_id: 222,
                big: true,
                dc_id: 2,
            },
            thumb_cache_key: Some("avatar:42:thumb".into()),
            thumb_location: Some(MediaLocation::Inline {
                bytes: stripped,
                extension: "jpg".into(),
            }),
            display_cache_key: Some("avatar:42:small".into()),
            display_location: Some(MediaLocation::PeerPhoto {
                peer_kind: PeerKind::User,
                peer_id: 42,
                access_hash: 111,
                photo_id: 222,
                big: false,
                dc_id: 2,
            }),
            sticker_set_id: None,
            sticker_set_access_hash: None,
            source_url: None,
            refresh_source: None,
            webpage_id: None,
            video_start_ms: None,
            avatar_video_preview: None,
        },
    );
    session.media_order.push("-1000000000777:5".into());
    session.media.insert(
        "-1000000000777:5".into(),
        MediaRef {
            file_size: Some(4096),
            kind: "document".into(),
            cache_key: "doc:5".into(),
            location: MediaLocation::Document {
                id: 50,
                access_hash: 60,
                file_reference: vec![5; 64],
                thumb_size: String::new(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            },
            thumb_cache_key: Some("doc:5:thumb".into()),
            thumb_location: Some(MediaLocation::Document {
                id: 50,
                access_hash: 60,
                file_reference: vec![5; 64],
                thumb_size: "m".into(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            }),
            display_cache_key: Some("doc:5:display".into()),
            display_location: Some(MediaLocation::Document {
                id: 50,
                access_hash: 60,
                file_reference: vec![5; 64],
                thumb_size: "x".into(),
                dc_id: 2,
                mime_type: "video/mp4".into(),
            }),
            sticker_set_id: None,
            sticker_set_access_hash: None,
            source_url: None,
            refresh_source: None,
            webpage_id: None,
            video_start_ms: None,
            avatar_video_preview: None,
        },
    );

    // 1. Save legacy MPB1 first and verify migration detection on load.
    let mut mpb1_plain = Vec::new();
    let media_refs = vec![
        (
            crate::binary::MediaKeyRef::Pair(42, 0),
            std::borrow::Cow::Borrowed(&session.media["42:0"]),
        ),
        (
            crate::binary::MediaKeyRef::Pair(-1_000_000_000_777, 5),
            std::borrow::Cow::Borrowed(&session.media["-1000000000777:5"]),
        ),
    ];
    let borrowed_v1 = crate::binary::BorrowedClientSession {
        snapshot: &session.snapshot,
        user_id: session.user_id,
        peers: &session.peers,
        updates: session.updates.as_ref(),
        media: media_refs,
        channel_pts: &session.channel_pts,
        channel_recovery: &session.channel_recovery,
        channel_flood_until: &session.channel_flood_until,
        seen_messages: &session.seen_messages,
        session_dead: session.session_dead,
        logout_tokens: &session.logout_tokens,
        new_session: session.new_session.as_ref(),
        test_dc: session.test_dc,
        dc_auth_keys: &session.dc_auth_keys,
        journal: &session.journal,
    };
    crate::binary::encode_borrowed_into(&borrowed_v1, &mut mpb1_plain).unwrap();
    let mpb1_enc = crate::session_crypto::encrypt(&mpb1_plain, &key).unwrap();
    fs::write(&store.path, &mpb1_enc).unwrap();
    let legacy_loaded = store
        .load_split_with_migration(true, |_| Ok(()))
        .unwrap()
        .unwrap();
    assert!(legacy_loaded.needs_cache_migration);
    assert_eq!(legacy_loaded.indexed_media.as_ref().unwrap().len(), 2);

    // 2. Save in split MPB2 + MPC1 format and verify both files + round-trip.
    store.save(&session).unwrap();
    let cache_file = cache_path(&store.path);
    assert!(store.path.is_file());
    assert!(cache_file.is_file());
    assert!(fs::metadata(&store.path).unwrap().len() < mpb1_enc.len() as u64);

    let split_loaded = store
        .load_split_with_migration(true, |_| Ok(()))
        .unwrap()
        .unwrap();
    assert!(!split_loaded.needs_cache_migration);
    assert_eq!(split_loaded.session.peers, session.peers);
    let indexed = split_loaded.indexed_media.unwrap();
    assert_eq!(indexed.len(), 2);
    assert_eq!(indexed[0], ((42, 0), session.media["42:0"].clone()));
    assert_eq!(
        indexed[1],
        ((-1_000_000_000_777, 5), session.media["-1000000000777:5"].clone())
    );

    // 3. Corrupt cache file: hot session and login identity must still load cleanly.
    let mut bad_cache = fs::read(&cache_file).unwrap();
    let last = bad_cache.len() - 1;
    bad_cache[last] ^= 1;
    fs::write(&cache_file, &bad_cache).unwrap();
    let degraded = store.load().unwrap().unwrap();
    assert_eq!(degraded.user_id, Some(99));
    assert_eq!(degraded.snapshot.auth_key, session.snapshot.auth_key);
    assert!(degraded.peers.is_empty());
    assert!(degraded.media.is_empty());

    // 4. Account generation mismatch in encrypted cache is discarded gracefully.
    let mut wrong_gen_plain = Vec::new();
    let cold_wrong_gen = crate::binary::BorrowedColdCache {
        account_generation: session.journal.account_generation + 1,
        peers: &session.peers,
        media: Vec::new(),
    };
    crate::binary::encode_cold_cache_into(&cold_wrong_gen, &mut wrong_gen_plain).unwrap();
    fs::write(
        &cache_file,
        crate::session_crypto::encrypt(&wrong_gen_plain, &key).unwrap(),
    )
    .unwrap();
    let degraded = store.load().unwrap().unwrap();
    assert_eq!(degraded.user_id, Some(99));
    assert!(degraded.peers.is_empty());

    // 5. Clear deletes both hot and cache files.
    store.clear().unwrap();
    assert!(!store.path.exists());
    assert!(!cache_file.exists());
}

#[test]
fn sharded_cold_cache_supports_lazy_shard_decode_and_rejects_corrupt_shard() {
    let mut peers = HashMap::new();
    for id in 1_i64..=64 {
        peers.insert(
            id,
            crate::peers::CachedPeer {
                kind: crate::peers::PeerKind::User,
                id,
                access_hash: id * 17,
                min_hash: false,
            },
        );
    }
    let cold = crate::binary::BorrowedColdCache {
        account_generation: 77,
        peers: &peers,
        media: Vec::new(),
    };
    let mut encoded = Vec::new();
    crate::binary::encode_cold_cache_into(&cold, &mut encoded).unwrap();
    assert!(encoded.starts_with(crate::binary::CACHE_SHARDED_MAGIC));

    let dir = crate::binary::decode_cold_cache_directory(&encoded, 77).unwrap();
    assert_eq!(dir.shards.len(), crate::binary::CACHE_SHARD_COUNT);
    let shard_zero = crate::binary::decode_cold_cache_shard(&encoded, &dir, 0, false).unwrap();
    assert_eq!(shard_zero.peers.len(), 4);
    assert!(shard_zero.peers.contains_key(&16));

    // Flip one byte in shard 0 payload and verify CRC32 rejects that shard while
    // full cold-cache decode salvages the remaining 15 intact shards.
    let mut corrupted = encoded.clone();
    let byte_pos = dir.shards[0].offset;
    corrupted[byte_pos] ^= 0xFF;
    assert!(crate::binary::decode_cold_cache_shard(&corrupted, &dir, 0, false).is_err());
    let salvaged = crate::binary::decode_cold_cache(&corrupted, 77, false).unwrap();
    assert_eq!(salvaged.peers.len(), 60);

    let mut all_corrupted = encoded.clone();
    for entry in &dir.shards {
        all_corrupted[entry.offset] ^= 0xFF;
    }
    assert!(crate::binary::decode_cold_cache(&all_corrupted, 77, false).is_err());

    let full = crate::binary::decode_cold_cache(&encoded, 77, false).unwrap();
    assert_eq!(full.peers.len(), 64);
}
