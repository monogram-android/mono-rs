use crate::client::Client;
use crate::lanes::{Lane, SessionIo};
use crate::registry::CLIENTS;
use crate::session::fork_session;
use crate::session_store::FileSessionStore;
use crate::state::ClientData;
use mono_proto_media::media::MediaIndex;
use mono_proto_media::persistence::media_into_index;
use mono_proto_runtime::{scheduler, tcp};
use mono_proto_session::{OsRandom, Snapshot};
use mono_proto_types::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

#[cfg(test)]
#[path = "../tests/unit/lifecycle_tests.rs"]
mod tests;

const DEFAULT_DC_ID: i32 = 2;

pub fn create_encrypted_client(
    api_id: i32,
    api_hash: String,
    session_path: String,
    key: Vec<u8>,
) -> Result<u64, mono_proto_types::MtprotoError> {
    let key = zeroize::Zeroizing::new(key);
    let guard =
        mono_proto_storage::session_crypto::register(std::path::Path::new(&session_path), &key)
            .map_err(|_| {
                mono_proto_types::MtprotoError::Message("session key unavailable".into())
            })?;
    let path = PathBuf::from(session_path);
    let loaded = FileSessionStore::new(&path)
        .load_indexed_split()
        .map_err(|_| mono_proto_types::MtprotoError::Message("session restore failed".into()))?;
    let handle = build_client(api_id, api_hash, path, loaded, false);
    drop(guard);
    Ok(handle)
}

pub fn create_client(api_id: i32, api_hash: String, session_path: String) -> u64 {
    let path = PathBuf::from(session_path);
    let store = FileSessionStore::new(&path);
    let (loaded, load_failed) = match store.load_indexed_split() {
        Ok(session) => (session, false),
        Err(_) => (None, true),
    };
    build_client(api_id, api_hash, path, loaded, load_failed)
}

fn build_client(
    api_id: i32,
    api_hash: String,
    path: PathBuf,
    loaded: Option<mono_proto_storage::session_store::LoadedSession>,
    load_failed: bool,
) -> u64 {
    let connections = Arc::new(tcp::ConnectionControl::default());
    let channel_flood_until = loaded
        .as_ref()
        .filter(|loaded| loaded.session.user_id.is_some())
        .map(|loaded| loaded.session.channel_flood_until.clone())
        .unwrap_or_default();
    let channel_recovery = loaded
        .as_ref()
        .map(|loaded| loaded.session.channel_recovery.clone())
        .unwrap_or_default();
    let needs_cache_migration = loaded
        .as_ref()
        .is_some_and(|loaded| loaded.needs_cache_migration);
    let (
        snapshot,
        user_id,
        mut peers,
        updates,
        media,
        channel_pts,
        seen_messages,
        logout_tokens,
        new_session,
        session_dead,
        test_dc,
        dc_auth_keys,
        journal,
    ) = match loaded {
        Some(loaded) => {
            let session = loaded.session;
            let mut media = match loaded.indexed_media {
                Some(entries) => entries.into_iter().collect::<MediaIndex>(),
                None => media_into_index(session.media, session.media_order),
            };
            if mono_proto_media::media::media_index_needs_bounding(&media) {
                mono_proto_media::media::bound_media_index(&mut media);
            }
            (
                session.snapshot,
                session.user_id,
                session.peers,
                session.updates,
                media,
                session.channel_pts,
                session.seen_messages,
                session.logout_tokens,
                session.new_session,
                session.session_dead,
                session.test_dc,
                session.dc_auth_keys,
                session.journal,
            )
        }
        None => (
            Snapshot::new(DEFAULT_DC_ID, &mut OsRandom).expect("snapshot"),
            None,
            HashMap::new(),
            None,
            MediaIndex::default(),
            HashMap::new(),
            HashSet::new(),
            Vec::new(),
            None,
            load_failed,
            false,
            HashMap::new(),
            Default::default(),
        ),
    };
    if peers.len() > crate::persist::MAX_PERSISTED_PEERS {
        crate::persist::bound_peers(
            &mut peers,
            user_id,
            &channel_pts,
            &channel_recovery,
            &channel_flood_until,
            &media,
        );
    }
    let home_session_id = snapshot.session_id;
    mono_proto_runtime::rpc::set_use_test_dc(test_dc);
    let media_snapshot = fork_session(&snapshot);
    let rpc_snapshot = fork_session(&snapshot);
    let rpc_snapshot_b = fork_session(&snapshot);
    let media_snapshots: Vec<Snapshot> = (0..scheduler::MAX_MEDIA_LANES)
        .map(|index| {
            if index == 0 {
                media_snapshot.clone()
            } else {
                fork_session(&snapshot)
            }
        })
        .collect();
    let upload_lanes = core::array::from_fn(|_| {
        Lane::new(SessionIo {
            pending_push: Default::default(),
            snapshot: fork_session(&snapshot),
            transport: None,
            mux: None,
            temp_expires_at: 0,
            perm_key: None,
        })
    });
    let media_gate = scheduler::LaneGate::new();
    let media_lanes: mono_proto_types::collections::SmallVec<[Lane; scheduler::MAX_MEDIA_LANES]> =
        media_snapshots
            .into_iter()
            .map(|snapshot| {
                let lane = Lane::new(SessionIo {
                    snapshot,
                    pending_push: Default::default(),
                    transport: None,
                    mux: None,
                    temp_expires_at: 0,
                    perm_key: None,
                });
                lane.gate.set_parent_gate(&media_gate);
                lane
            })
            .collect();
    let should_auto_migrate = needs_cache_migration && !load_failed && !path.as_os_str().is_empty();
    let handle = CLIENTS.next_handle();
    let client = Arc::new(Client {
            _session_key: mono_proto_storage::session_crypto::key_for(&path),
            connections,
            policy: mono_proto_runtime::transfer_policy::snapshot(),
            data: Mutex::new(ClientData {
                api_id,
                api_hash,
                session_path: path,
                user_id,
                peers: crate::state::CowArc::new(peers),
                updates,
                media: crate::state::CowArc::new(media),
                updates_started: false,
                difference_flood_wait: None,
                session_dead,
                session_dead_reason: None,
                last_history_chat_id: 0,
                explicit_update_dialog: false,
                channel_pts: crate::state::CowArc::new(channel_pts),
                channel_recovery: crate::state::CowArc::new(channel_recovery),
                channel_flood_until,
                channel_flood_waits: HashMap::default(),
                seen_messages: crate::state::CowArc::new(seen_messages),
                logout_tokens,
                new_session,
                home_snapshot: snapshot.clone(),
                home_dc: snapshot.dc_id,
                home_session_id,
                home_auth_key: snapshot.auth_key.clone(),
                home_salt: snapshot.server_salt,
                home_time_offset: snapshot.time_offset_micros,
                test_dc,
                last_inline: None,
                dc_auth_keys: crate::state::CowArc::new(dc_auth_keys),
                dc_temp_auth: HashMap::new(),
                persist_epoch: 0,
                persisted_epoch: 0,
                cache_epoch: u64::from(needs_cache_migration),
                persisted_cache_epoch: 0,
                has_persisted_cache: !needs_cache_migration,
                is_syncing: false,
                lazy_channel_updates: false,
                lazy_sync_exceptions: HashSet::new(),
                lazy_channel_recovery: HashSet::new(),
                lazy_retry_at: None,
                recovery_ages: Default::default(),
                global_gap_trace: Default::default(),
                channel_admission: Default::default(),
                channel_reservation_age: Default::default(),
                lazy_reservation_age: Default::default(),
                global_reservation_age: Default::default(),
                global_probe_healthy_at: None,
                journal: Arc::new(journal),
            }),
            main_gate: scheduler::LaneGate::new(),
            main: Mutex::new(SessionIo {
                pending_push: Default::default(),
                snapshot,
                transport: None,
                mux: None,
                temp_expires_at: 0,
                perm_key: None,
            }),
            rpc: [
                Lane::new(SessionIo {
                    pending_push: Default::default(),
                    snapshot: rpc_snapshot,
                    transport: None,
                    mux: None,
                    temp_expires_at: 0,
                    perm_key: None,
                }),
                Lane::new(SessionIo {
                    pending_push: Default::default(),
                    snapshot: rpc_snapshot_b,
                    transport: None,
                    mux: None,
                    temp_expires_at: 0,
                    perm_key: None,
                }),
            ],
            media: media_lanes,
            upload: upload_lanes,
            upload_wake: scheduler::WakeSignal::new(),
            file_cleanup_running: AtomicBool::new(false),
            media_open: std::sync::atomic::AtomicUsize::new(1),
            media_gate,
            persist_queued: AtomicBool::new(false),
            persist_running: AtomicBool::new(false),
            persist_exhausted: AtomicBool::new(false),
            persist_worker: Mutex::new(Default::default()),
            persist_wake: parking_lot::Condvar::new(),
            interactive_waiters: AtomicU64::new(0),
            active_update_request: Mutex::new(Default::default()),
        });
    CLIENTS.lock().insert(handle, Arc::clone(&client));
    if should_auto_migrate {
        crate::persist::schedule_persist(&client, home_session_id);
    }
    handle
}
