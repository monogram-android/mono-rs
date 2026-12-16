use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(any(test, feature = "test-support"))]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};

use parking_lot::Mutex;

use mono_proto_media::media::{
    MediaIndex, bound_media_index, media_index_needs_bounding, persisted_media_entry_cow,
};
use mono_proto_media::perf;
use mono_proto_runtime::client_session::ChannelRecovery;
use mono_proto_storage::binary::{BorrowedColdCache, BorrowedHotSession, MediaKeyRef};
use mono_proto_storage::session_store::{
    FileSessionStore as StorageSessionStore, SessionSaveOrigin, cache_path,
};
use mono_proto_types::MtprotoError;
use mono_proto_types::collections::{
    HashMap as MonoHashMap, HashSet as MonoHashSet, HashSetExt as _,
};
use mono_proto_types::peers::{CachedPeer, PeerKind, has_usable_access_hash};
use std::collections::VecDeque;

use crate::client::Client;
use crate::registry::CLIENTS;
use crate::state::{ClientData, ClientState};

/// Orders session file writes without holding the home RPC lane, and remembers
/// the last committed save per session file. A process-wide counter is wrong:
/// another client's save would make this file look stale and skip its write.
static PERSIST_ORDER: LazyLock<Mutex<HashMap<PathBuf, Arc<AtomicU64>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
// Disk writes serialize independently from generation lookups. Snapshot capture
// holds the main lane and must never wait for another writer's fsync.
static PERSIST_WRITE: Mutex<()> = Mutex::new(());

fn persist_generation(path: &Path) -> Arc<AtomicU64> {
    PERSIST_ORDER
        .lock()
        .entry(path.to_path_buf())
        .or_insert_with(|| Arc::new(AtomicU64::new(0)))
        .clone()
}

fn bump_persist_clock(clock: &AtomicU64) {
    let _ = clock.try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
        Some(value.saturating_add(1))
    });
}

/// True when this capture must not be written. A generation change means a
/// direct `persist` committed while the copy was in flight. An epoch change
/// means a newer snapshot was committed and another persist owns it.
pub fn captured_session_is_stale(
    captured_generation: u64,
    current_generation: u64,
    captured_epoch: u64,
    current_epoch: u64,
) -> bool {
    captured_generation != current_generation || captured_epoch != current_epoch
}

thread_local! {
    pub static EXTRA_READ_LANE: Cell<bool> = const { Cell::new(false) };
}

pub fn durable_snapshot(state: &ClientState) -> mono_proto_session::Snapshot {
    let mut snapshot = state.permanent.as_ref().unwrap_or(&state.snapshot).clone();
    snapshot.time_offset_micros = state.snapshot.time_offset_micros;
    snapshot
}

pub fn journal_to_save(
    snapshot: mono_proto_storage::update_journal::UpdateJournal,
    live: Option<mono_proto_storage::update_journal::UpdateJournal>,
) -> mono_proto_storage::update_journal::UpdateJournal {
    let Some(live) = live else {
        return snapshot;
    };
    if live.account_generation == snapshot.account_generation
        && live.next_batch_id >= snapshot.next_batch_id
    {
        live
    } else {
        snapshot
    }
}

fn live_journal(path: &Path) -> Option<mono_proto_storage::update_journal::UpdateJournal> {
    let clients = CLIENTS.lock();
    for client in clients.values() {
        let data = client.data.lock();
        if data.session_path == path {
            return Some((*data.journal).clone());
        }
    }
    None
}

pub const MAX_PERSISTED_PEERS: usize = 25_000;

/// Cap persisted peer entries while preserving active account, channels,
/// recovery chats, and chats referenced by the persisted media index.
pub fn bound_peers(
    peers: &mut MonoHashMap<i64, CachedPeer>,
    user_id: Option<i64>,
    channel_pts: &MonoHashMap<i64, i32>,
    channel_recovery: &VecDeque<ChannelRecovery>,
    channel_flood_until: &MonoHashMap<i64, u64>,
    media: &MediaIndex,
) {
    let mut excess = peers.len().saturating_sub(MAX_PERSISTED_PEERS);
    if excess == 0 {
        return;
    }
    let recovery_ids: MonoHashSet<i64> = channel_recovery.iter().map(|r| r.chat_id).collect();
    let media_chat_ids: MonoHashSet<i64> = media.keys().map(|(chat_id, _)| *chat_id).collect();
    let is_protected = |chat_id: i64| -> bool {
        Some(chat_id) == user_id
            || channel_pts.contains_key(&chat_id)
            || channel_flood_until.contains_key(&chat_id)
            || recovery_ids.contains(&chat_id)
            || media_chat_ids.contains(&chat_id)
    };
    let mut drop_keys = Vec::with_capacity(excess.min(1024));
    for (&chat_id, peer) in peers.iter() {
        if excess == 0 {
            break;
        }
        if !is_protected(chat_id) && !has_usable_access_hash(peer) {
            drop_keys.push(chat_id);
            excess -= 1;
        }
    }
    for key in drop_keys.drain(..) {
        peers.remove(&key);
    }
    if excess > 0 {
        for (&chat_id, peer) in peers.iter() {
            if excess == 0 {
                break;
            }
            if !is_protected(chat_id) && peer.kind == PeerKind::User {
                drop_keys.push(chat_id);
                excess -= 1;
            }
        }
        for key in drop_keys.drain(..) {
            peers.remove(&key);
        }
    }
    if excess > 0 {
        for &chat_id in peers.keys() {
            if excess == 0 {
                break;
            }
            if !is_protected(chat_id) {
                drop_keys.push(chat_id);
                excess -= 1;
            }
        }
        for key in drop_keys {
            peers.remove(&key);
        }
    }
}

pub fn persist(state: &mut ClientState) -> Result<(), MtprotoError> {
    // Extra-lane snapshot_id must never replace the main session on disk.
    if EXTRA_READ_LANE.with(Cell::get) {
        return Ok(());
    }
    if media_index_needs_bounding(&state.media) {
        bound_media_index(&mut state.media);
    }
    let snapshot = durable_snapshot(state);
    let journal = journal_to_save((*state.journal).clone(), live_journal(&state.session_path));
    let empty_flood = Default::default();
    let channel_flood_until = if state.user_id.is_some() && state.user_id == state.flood_wait_owner
    {
        &state.channel_flood_until
    } else {
        &empty_flood
    };
    if state.peers.len() > MAX_PERSISTED_PEERS {
        bound_peers(
            &mut state.peers,
            state.user_id,
            &state.channel_pts,
            &state.channel_recovery,
            channel_flood_until,
            &state.media,
        );
    }
    let mut media = Vec::with_capacity(state.media.len());
    for (&(chat_id, msg_id), entry) in &*state.media {
        if let Some(cow) = persisted_media_entry_cow(msg_id, entry) {
            media.push((MediaKeyRef::Pair(chat_id, msg_id), cow));
        }
    }
    let hot = BorrowedHotSession {
        snapshot: &snapshot,
        user_id: state.user_id,
        updates: state.updates.as_ref(),
        channel_pts: &state.channel_pts,
        channel_recovery: &state.channel_recovery,
        channel_flood_until,
        seen_messages: &state.seen_messages,
        session_dead: state.session_dead,
        logout_tokens: &state.logout_tokens,
        new_session: state.new_session.as_ref(),
        test_dc: state.test_dc,
        dc_auth_keys: &state.dc_auth_keys,
        journal: &journal,
    };
    let cold = BorrowedColdCache {
        account_generation: journal.account_generation,
        peers: &state.peers,
        media,
    };
    let clock = persist_generation(&state.session_path);
    let cache_clock = persist_generation(&cache_path(&state.session_path));
    let _write = PERSIST_WRITE.lock();
    mono_proto_runtime::tcp::while_client_open(|| {
        StorageSessionStore::new(&state.session_path).save_split_borrowed_with_origin(
            &hot,
            Some(&cold),
            None,
        )
    })
    .map_err(|_| MtprotoError::Message("client closed".into()))?
    .map_err(|e| MtprotoError::Message(e.to_string()))?;
    bump_persist_clock(&clock);
    bump_persist_clock(&cache_clock);
    Ok(())
}

pub fn session_lease_valid(data: &ClientData, session_id: i64) -> bool {
    data.home_session_id == session_id && !data.session_dead
}

pub fn expired_session_lease() -> MtprotoError {
    MtprotoError::Message("request cancelled: session changed".into())
}

pub fn persist_updates_data(client: &Client, session_id: i64) -> Result<bool, MtprotoError> {
    persist_updates_data_inner(client, session_id, None)
}

macro_rules! persist_metric {
    ($origin:expr, $stage:literal, $record:path) => {
        $origin.map(|origin| {
            $record(match origin {
                SessionSaveOrigin::JournalSync => concat!("persist.journal_sync.", $stage),
                SessionSaveOrigin::Worker => concat!("persist.worker.", $stage),
                SessionSaveOrigin::FloodWait => concat!("persist.flood_wait.", $stage),
            })
        })
    };
}

fn persist_updates_data_attributed(
    client: &Client,
    session_id: i64,
    origin: Option<SessionSaveOrigin>,
) -> Result<bool, MtprotoError> {
    let attempt = persist_metric!(origin, "attempt", perf::span);
    let result = persist_updates_data_inner(client, session_id, origin);
    drop(attempt);
    match &result {
        Ok(true) => persist_metric!(origin, "saved", perf::count),
        Ok(false) => persist_metric!(origin, "superseded", perf::count),
        Err(_) => persist_metric!(origin, "failed", perf::count),
    };
    result
}

fn persist_updates_data_inner(
    client: &Client,
    session_id: i64,
    origin: Option<SessionSaveOrigin>,
) -> Result<bool, MtprotoError> {
    // Capture O(1) CowArc shares under `client.data`, avoiding blocking behind
    // active main-lane RPCs whenever `home_snapshot` is already synchronized.
    let (
        path,
        mut snapshot,
        user_id,
        peers,
        updates,
        media_cow,
        channel_pts,
        channel_recovery,
        channel_flood_until,
        seen_messages,
        logout_tokens,
        new_session,
        session_dead,
        test_dc,
        dc_auth_keys,
        journal,
        epoch,
        cache_epoch,
        save_hot,
        save_cache,
        generation,
        cache_generation,
        gap_scope,
    ) = {
        let _main_wait = persist_metric!(origin, "main_wait", perf::span);
        let (main, d) = {
            let main = client.main.try_lock();
            let data_wait = persist_metric!(origin, "data_wait", perf::span);
            let d = client.data.lock();
            drop(data_wait);
            let home_ok = d.home_auth_key.is_some()
                && d.home_snapshot.auth_key == d.home_auth_key
                && d.home_snapshot.session_id == d.home_session_id
                && d.home_snapshot.dc_id == d.home_dc;
            if main.is_none() && !home_ok {
                drop(d);
                let main = client.main.lock();
                let d = client.data.lock();
                (Some(main), d)
            } else {
                (main, d)
            }
        };
        let _snapshot = persist_metric!(origin, "snapshot", perf::span);
        if d.home_session_id != session_id {
            return Err(expired_session_lease());
        }
        let save_cache = !d.has_persisted_cache
            || (d.cache_epoch != d.persisted_cache_epoch
                && matches!(origin, None | Some(SessionSaveOrigin::Worker)));
        let save_hot = !d.has_persisted_cache
            || d.persist_epoch != d.persisted_epoch
            || !matches!(origin, Some(SessionSaveOrigin::Worker));
        if !save_hot && !save_cache {
            return Ok(true);
        }
        let home_ok = d.home_auth_key.is_some()
            && d.home_snapshot.auth_key == d.home_auth_key
            && d.home_snapshot.session_id == d.home_session_id
            && d.home_snapshot.dc_id == d.home_dc;
        let mut snapshot = match main {
            Some(ref main) if main.temp_expires_at == 0 && main.perm_key.is_none() => {
                main.snapshot.clone()
            }
            Some(_) => {
                if !home_ok {
                    return Err(MtprotoError::Message(
                        "permanent session identity unavailable".into(),
                    ));
                }
                d.home_snapshot.clone()
            }
            None => {
                let mut snap = d.home_snapshot.clone();
                snap.server_salt = d.home_salt;
                snap
            }
        };
        snapshot.time_offset_micros = d.home_time_offset;
        let path = d.session_path.clone();
        let epoch = d.persist_epoch;
        let cache_epoch = d.cache_epoch;
        let generation = persist_generation(&path).load(Ordering::Acquire);
        let cache_generation = persist_generation(&cache_path(&path)).load(Ordering::Acquire);
        (
            path,
            snapshot,
            d.user_id,
            save_cache.then(|| d.peers.share()),
            d.updates.clone(),
            save_cache.then(|| d.media.share()),
            d.channel_pts.share(),
            d.channel_recovery.share(),
            d.channel_flood_until.clone(),
            d.seen_messages.share(),
            d.logout_tokens.clone(),
            d.new_session.clone(),
            d.session_dead,
            d.test_dc,
            d.dc_auth_keys.share(),
            Arc::clone(&d.journal),
            epoch,
            cache_epoch,
            save_hot,
            save_cache,
            generation,
            cache_generation,
            d.global_gap_scope(),
        )
    };
    let _ = &mut snapshot;
    let prepared_cache = if save_cache {
        let mut peers = peers.expect("peers captured when save_cache");
        let mut media_cow = media_cow.expect("media captured when save_cache");
        if media_index_needs_bounding(&media_cow) {
            bound_media_index(media_cow.make_mut());
        }
        if peers.len() > MAX_PERSISTED_PEERS {
            bound_peers(
                peers.make_mut(),
                user_id,
                &channel_pts,
                &channel_recovery,
                &channel_flood_until,
                &media_cow,
            );
        }
        Some((peers, media_cow))
    } else {
        None
    };
    let media_entries = prepared_cache.as_ref().map(|(_, media_cow)| {
        let mut media = Vec::with_capacity(media_cow.len());
        for (&(chat_id, msg_id), entry) in &**media_cow {
            if let Some(cow) = persisted_media_entry_cow(msg_id, entry) {
                media.push((MediaKeyRef::Pair(chat_id, msg_id), cow));
            }
        }
        media
    });
    let cold = prepared_cache
        .as_ref()
        .zip(media_entries)
        .map(|((peers, _), media)| BorrowedColdCache {
            account_generation: journal.account_generation,
            peers,
            media,
        });
    let hot = BorrowedHotSession {
        snapshot: &snapshot,
        user_id,
        updates: updates.as_ref(),
        channel_pts: &channel_pts,
        channel_recovery: &channel_recovery,
        channel_flood_until: &channel_flood_until,
        seen_messages: &seen_messages,
        session_dead,
        logout_tokens: &logout_tokens,
        new_session: new_session.as_ref(),
        test_dc,
        dc_auth_keys: &dc_auth_keys,
        journal: &journal,
    };
    let clock = persist_generation(&path);
    let cache_clock = persist_generation(&cache_path(&path));
    let write_wait = persist_metric!(origin, "write_wait", perf::span);
    let _write = PERSIST_WRITE.lock();
    drop(write_wait);
    {
        let data_wait = persist_metric!(origin, "recheck_data_wait", perf::span);
        let d = client.data.lock();
        drop(data_wait);
        if d.home_session_id != session_id {
            return Err(expired_session_lease());
        }
        // A newer snapshot was committed while we copied. The persist loop
        // writes that one; do not replace it with this older capture.
        if (save_hot
            && captured_session_is_stale(
                generation,
                clock.load(Ordering::Acquire),
                epoch,
                d.persist_epoch,
            ))
            || (save_cache
                && captured_session_is_stale(
                    cache_generation,
                    cache_clock.load(Ordering::Acquire),
                    cache_epoch,
                    d.cache_epoch,
                ))
        {
            return Ok(false);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    if FORCE_STALE_SAVES
        .try_update(Ordering::AcqRel, Ordering::Acquire, |left| {
            left.checked_sub(1)
        })
        .is_ok()
    {
        return Ok(false);
    }
    let store = StorageSessionStore::new(&path);
    let mut connection_wait = persist_metric!(origin, "connection_wait", perf::span);
    let saved = client.connections.while_persisting(|| {
        drop(connection_wait.take());
        let _save = persist_metric!(origin, "save", perf::span);
        match (save_hot, cold.as_ref()) {
            (true, Some(cold)) => store.save_split_borrowed_with_origin(&hot, Some(cold), origin),
            (true, None) => store.save_hot_borrowed_with_origin(&hot, origin),
            (false, Some(cold)) => store.save_cold_cache_borrowed(cold),
            (false, None) => Ok(()),
        }
    });
    drop(connection_wait);
    saved
        .map_err(|e| MtprotoError::Message(e.to_string()))?
        .map_err(|e| MtprotoError::Message(e.to_string()))?;
    let saved_at = gap_scope.map(|_| std::time::Instant::now());
    if save_hot {
        bump_persist_clock(&clock);
    }
    if save_cache {
        bump_persist_clock(&cache_clock);
    }
    let data_wait = persist_metric!(origin, "finish_data_wait", perf::span);
    let mut d = client.data.lock();
    drop(data_wait);
    if d.home_session_id == session_id {
        if save_hot && d.persisted_epoch < epoch {
            d.persisted_epoch = epoch;
        }
        if save_cache {
            if d.persisted_cache_epoch < cache_epoch {
                d.persisted_cache_epoch = cache_epoch;
            }
            d.has_persisted_cache = true;
        }
    }
    if let Some(saved_at) = saved_at
        && let Some(trace) = d.global_gap_trace(gap_scope)
    {
        // A concurrent ack may be newer than the snapshot that reached disk.
        trace.saved(epoch, &journal, saved_at);
    }
    Ok(true)
}

#[cfg(any(test, feature = "test-support"))]
pub static FORCE_STALE_SAVES: AtomicU32 = AtomicU32::new(0);

pub fn persist_journal_sync(client: &Client, session_id: i64) -> Result<(), MtprotoError> {
    persist_journal_with_origin(client, session_id, None)
}

pub fn persist_update_journal_sync(client: &Client, session_id: i64) -> Result<(), MtprotoError> {
    persist_journal_with_origin(client, session_id, Some(SessionSaveOrigin::JournalSync))
}

pub fn persist_flood_wait_sync(client: &Client, session_id: i64) -> Result<(), MtprotoError> {
    persist_journal_with_origin(client, session_id, Some(SessionSaveOrigin::FloodWait))
}

fn persist_journal_with_origin(
    client: &Client,
    session_id: i64,
    origin: Option<SessionSaveOrigin>,
) -> Result<(), MtprotoError> {
    let mut last = None;
    for attempt in 0..JOURNAL_PERSIST_ATTEMPTS {
        match persist_updates_data_attributed(client, session_id, origin) {
            Ok(true) => {
                client.persist_exhausted.store(false, Ordering::Release);
                return Ok(());
            }
            Ok(false) => {
                mono_proto_media::perf::count("journal.persist_superseded");
                continue;
            }
            Err(error) if !session_lease_valid(&client.data.lock(), session_id) => {
                return Err(error);
            }
            Err(error) => {
                mono_proto_media::perf::count("journal.persist_retry");
                last = Some(error);
                if attempt + 1 < JOURNAL_PERSIST_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_millis(25 << attempt));
                }
            }
        }
    }
    mono_proto_media::perf::count("journal.persist_exhausted");
    client.persist_exhausted.store(true, Ordering::Release);
    Err(last.unwrap_or_else(|| MtprotoError::Message("journal persistence failed".into())))
}

const JOURNAL_PERSIST_ATTEMPTS: u32 = 4;

const PERSIST_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(150);

/// Coalesce session writes so getHistory/getChats can return before disk I/O.
/// In-memory state is already merged; this is crash recovery, not the RPC result.
pub fn schedule_persist(client: &Arc<Client>, session_id: i64) {
    let should_spawn = {
        let mut worker = client.persist_worker.lock();
        if worker.stopped {
            return;
        }
        worker.queued = true;
        worker.target_session_id = session_id;
        if !worker.flush_requested && worker.debounce_deadline.is_none() {
            worker.debounce_deadline = Some(std::time::Instant::now() + PERSIST_DEBOUNCE);
        }
        worker.running = true;
        client.persist_queued.store(true, Ordering::Release);
        client.persist_running.store(true, Ordering::Release);
        let spawn = !worker.worker_spawned;
        if spawn {
            worker.worker_spawned = true;
        }
        client.persist_wake.notify_all();
        spawn
    };
    if !should_spawn {
        return;
    }
    let worker_client = Arc::clone(client);
    let spawned = std::thread::Builder::new()
        .name("mtproto-persist".into())
        .spawn(move || {
            let client = worker_client;
            let mut failures = 0_u32;
            loop {
                let (session_id, was_flush) = {
                    let mut worker = client.persist_worker.lock();
                    loop {
                        if worker.stopped {
                            worker.running = false;
                            worker.queued = false;
                            worker.flush_requested = false;
                            worker.worker_spawned = false;
                            client.persist_queued.store(false, Ordering::Release);
                            client.persist_running.store(false, Ordering::Release);
                            client.persist_wake.notify_all();
                            return;
                        }
                        if !worker.queued {
                            worker.running = false;
                            worker.debounce_deadline = None;
                            client.persist_running.store(false, Ordering::Release);
                            client.persist_wake.notify_all();
                            client.persist_wake.wait(&mut worker);
                            continue;
                        }
                        if !worker.flush_requested
                            && let Some(deadline) = worker.debounce_deadline
                        {
                            let now = std::time::Instant::now();
                            if now < deadline {
                                let _ = client.persist_wake.wait_for(&mut worker, deadline - now);
                                continue;
                            }
                        }
                        break;
                    }
                    worker.queued = false;
                    worker.debounce_deadline = None;
                    let was_flush = worker.flush_requested;
                    worker.flush_requested = false;
                    worker.running = true;
                    client.persist_queued.store(false, Ordering::Release);
                    client.persist_running.store(true, Ordering::Release);
                    (worker.target_session_id, was_flush)
                };
                let skip = {
                    let d = client.data.lock();
                    d.persist_epoch == d.persisted_epoch
                        && d.cache_epoch == d.persisted_cache_epoch
                        && d.has_persisted_cache
                };
                if !skip {
                    let span = mono_proto_media::perf::span("persist_session");
                    let result = persist_updates_data_attributed(
                        &client,
                        session_id,
                        Some(SessionSaveOrigin::Worker),
                    );
                    drop(span);
                    if result.as_ref().ok() == Some(&true) {
                        client.persist_exhausted.store(false, Ordering::Release);
                        failures = 0;
                    } else if result.as_ref().ok() == Some(&false) {
                        let mut worker = client.persist_worker.lock();
                        worker.queued = true;
                        if was_flush {
                            worker.flush_requested = true;
                        }
                        client.persist_queued.store(true, Ordering::Release);
                    } else if result.is_err() {
                        mono_proto_media::perf::count("persist_session.failed");
                        failures += 1;
                        if failures >= 4 || !session_lease_valid(&client.data.lock(), session_id) {
                            client.persist_exhausted.store(true, Ordering::Release);
                            let mut worker = client.persist_worker.lock();
                            worker.queued = false;
                            worker.running = false;
                            worker.flush_requested = false;
                            client.persist_queued.store(false, Ordering::Release);
                            client.persist_running.store(false, Ordering::Release);
                            client.persist_wake.notify_all();
                            failures = 0;
                            continue;
                        }
                        let backoff = std::time::Duration::from_millis(100 * (1 << failures));
                        let deadline = std::time::Instant::now() + backoff;
                        let mut worker = client.persist_worker.lock();
                        worker.queued = true;
                        client.persist_queued.store(true, Ordering::Release);
                        while !worker.stopped && !worker.flush_requested {
                            let now = std::time::Instant::now();
                            if now >= deadline {
                                break;
                            }
                            let _ = client.persist_wake.wait_for(&mut worker, deadline - now);
                        }
                    }
                } else {
                    failures = 0;
                }
            }
        });
    if spawned.is_err() {
        mono_proto_media::perf::count("persist_session.spawn_failed");
        let mut worker = client.persist_worker.lock();
        worker.worker_spawned = false;
        worker.running = false;
        client.persist_running.store(false, Ordering::Release);
        client.persist_wake.notify_all();
    }
}

#[cfg(test)]
#[path = "../tests/unit/persist_tests.rs"]
mod tests;

pub fn flush_persist(client: &Arc<Client>) {
    let session_id = client.data.lock().home_session_id;
    {
        let mut worker = client.persist_worker.lock();
        if worker.stopped {
            return;
        }
        worker.flush_requested = true;
        worker.debounce_deadline = None;
    }
    schedule_persist(client, session_id);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut worker = client.persist_worker.lock();
    while (worker.running || worker.queued) && !worker.stopped {
        let now = std::time::Instant::now();
        if now >= deadline {
            break;
        }
        let _ = client.persist_wake.wait_for(&mut worker, deadline - now);
    }
}

pub(crate) fn stop_persist_worker(client: &Arc<Client>) {
    let mut worker = client.persist_worker.lock();
    worker.stopped = true;
    client.persist_wake.notify_all();
}
