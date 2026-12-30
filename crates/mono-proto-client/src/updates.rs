#[cfg(test)]
#[path = "../tests/unit/outgoing_receipts_tests.rs"]
mod outgoing_receipts_tests;
#[cfg(test)]
#[path = "../tests/unit/update_journal_tests.rs"]
mod update_journal_tests;
#[cfg(test)]
#[path = "../tests/unit/update_lane_admission_tests.rs"]
mod update_lane_admission_tests;

mod global_gap_trace;
#[path = "update_settlement.rs"]
mod settlement;
pub(crate) use global_gap_trace::GlobalGapTrace;
pub use settlement::{
    background_update_settled_age_ms, request_background_update_difference,
    suspend_settled_background_updates,
};

use crate::access::{interactive_request_pending, with_client_transport, with_read_lane};
use crate::client::Client;
use crate::lanes::{SessionIo, schedule_file_cleanup};
use crate::merge::{merge_changed_entries, prefer_newer_cursor};
use crate::persist::{
    expired_session_lease, persist_flood_wait_sync, persist_journal_sync,
    persist_update_journal_sync, persist_updates_data, schedule_persist, session_lease_valid,
};
use crate::registry::get_client;
use crate::session::{
    apply_home_auth, call_with_migrate, ensure_auth_key_on, expire_temporary_lane,
    is_unrecoverable_session, mark_lane_session_dead, temporary_key_retry_error,
};
use crate::state::{ClientData, ClientState};
use mono_proto_runtime::{request_control, scheduler, tcp};
use mono_proto_storage::client_session::ChannelRecovery;
use mono_proto_storage::update_journal::{DurableBatch, is_durable};
use mono_proto_types::MtprotoError;
use mono_proto_types::collections::{HashMap, HashSet};
use mono_proto_types::dto::{
    AdmittedPushMessageDto, AdmittedPushTiming, ChannelCursorDto, UpdateBatchDto, UpdateDrainDto,
};
use mono_proto_types::events::{
    OutgoingMessageResult, UpdateEventDto, UpdatePacket, UpdatePacketOrigin,
};
use mono_proto_types::peers::{channel_id_from_chat_id, chat_id_for_channel};
use mono_proto_types::updates_state::UpdatesStateDto;
use mono_proto_updates::{recovery::*, rpc as updates_rpc};
use std::collections::VecDeque;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

#[derive(Default)]
pub(crate) struct ChannelAdmissionAge {
    epoch: Option<u64>,
    candidate: Option<(i64, i64, Instant)>,
}

#[derive(Default)]
pub(crate) struct ChannelReservationAge {
    candidate: Option<(i64, i64, Instant)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReservedRecovery {
    Channel,
    Lazy,
    Global,
}

fn oldest_recovery(
    interactive: bool,
    candidates: [(Option<(i64, i64)>, Option<Duration>, ReservedRecovery); 3],
) -> Option<((i64, i64), ReservedRecovery)> {
    candidates
        .into_iter()
        .filter_map(|(candidate, age, kind)| {
            let age = age?;
            (interactive && age >= Duration::from_secs(5)).then_some((candidate?, kind, age))
        })
        .max_by_key(|(_, _, age)| *age)
        .map(|(candidate, kind, _)| (candidate, kind))
}

fn global_difference_due(io: &SessionIo, now: Instant) -> bool {
    io.pending_push.recovery_due(now)
        || io
            .transport
            .as_ref()
            .and_then(|transport| transport.updates_caught_up_at)
            .is_none_or(|last| now.saturating_duration_since(last) >= Duration::from_secs(60))
}

fn global_admission_allowed(data: &ClientData, now: Instant) -> bool {
    data.user_id.is_some()
        && data.updates_started
        && !data.session_dead
        && data.updates.is_some()
        && data.journal.admission_open()
        && !data.journal.has_undelivered()
        && data
            .difference_flood_wait
            .is_none_or(|(start, wait)| now.saturating_duration_since(start) >= wait)
}

impl ChannelReservationAge {
    fn observe(&mut self, candidate: Option<(i64, i64)>, now: Instant) -> Option<Duration> {
        let Some((session, chat)) = candidate else {
            self.candidate = None;
            return None;
        };
        let entry = self.candidate.get_or_insert((session, chat, now));
        if (entry.0, entry.1) != (session, chat) {
            *entry = (session, chat, now);
        }
        Some(now.saturating_duration_since(entry.2))
    }
}

impl ChannelAdmissionAge {
    fn observe(
        &mut self,
        epoch: u64,
        candidate: Option<(i64, i64)>,
        now: Instant,
    ) -> Option<Duration> {
        if self.epoch != Some(epoch) {
            self.epoch = Some(epoch);
            self.candidate = None;
        }
        let Some((session, chat)) = candidate else {
            self.candidate = None;
            return None;
        };
        let entry = self.candidate.get_or_insert((session, chat, now));
        if (entry.0, entry.1) != (session, chat) {
            *entry = (session, chat, now);
        }
        Some(now.saturating_duration_since(entry.2))
    }
}

#[derive(Default)]
pub(crate) struct RecoveryAges {
    owner: Option<(Option<i64>, i64)>,
    epoch: Option<u64>,
    global: Option<Instant>,
    channel: HashMap<i64, Instant>,
    lazy: HashMap<i64, Instant>,
}

impl RecoveryAges {
    fn configure(&mut self, epoch: Option<u64>, user: Option<i64>, session: i64) {
        let owner = epoch.map(|_| (user, session));
        if self.owner != owner || self.epoch != epoch {
            *self = Self {
                owner,
                epoch,
                ..Default::default()
            };
        }
    }

    fn start_global(&mut self, now: Instant) {
        if self.global.is_none() {
            self.global = Some(now);
            mono_proto_media::perf::count("updates.recovery.global.detected");
        }
    }

    fn start(map: &mut HashMap<i64, Instant>, id: i64, now: Instant) -> bool {
        if map.len() < 4096 && !map.contains_key(&id) {
            map.insert(id, now);
            true
        } else {
            false
        }
    }

    fn schedule_channels(&mut self, ids: &[i64], lazy: &HashSet<i64>, now: Instant) {
        for &id in ids {
            if channel_id_from_chat_id(id).is_some() {
                if Self::start(&mut self.channel, id, now) {
                    mono_proto_media::perf::count("updates.recovery.channel.detected");
                }
                if lazy.contains(&id) && Self::start(&mut self.lazy, id, now) {
                    mono_proto_media::perf::count("updates.recovery.lazy.detected");
                }
            }
        }
    }

    fn finish(
        epoch: Option<u64>,
        started: Option<Instant>,
        now: impl FnOnce() -> Instant,
        name: &'static str,
    ) {
        if let (Some(epoch), Some(started)) = (epoch, started) {
            mono_proto_media::perf::record_for_epoch(
                epoch,
                name,
                now()
                    .saturating_duration_since(started)
                    .as_micros()
                    .min(u64::MAX as u128) as u64,
            );
        }
    }
}

struct ActiveUpdateRequest<'a>(&'a Client);

impl<'a> ActiveUpdateRequest<'a> {
    fn register(client: &'a Client, reserved: bool) -> Self {
        *client.active_update_request.lock() = crate::client::ActiveUpdate {
            request: request_control::current_id(),
            protected: reserved,
        };
        Self(client)
    }
}

struct ProtectedRecovery<'a>(&'a Client);

impl<'a> ProtectedRecovery<'a> {
    fn grant_inner(client: &'a Client, reserved: bool) -> Result<Option<Self>, MtprotoError> {
        let mut active = client.active_update_request.lock();
        request_control::check().map_err(|error| MtprotoError::Message(error.to_string()))?;
        if !reserved && interactive_request_pending(client) {
            return Ok(None);
        }
        active.protected = true;
        Ok(Some(Self(client)))
    }
}

impl Drop for ProtectedRecovery<'_> {
    fn drop(&mut self) {
        self.0.active_update_request.lock().protected = false;
    }
}

impl Drop for ActiveUpdateRequest<'_> {
    fn drop(&mut self) {
        *self.0.active_update_request.lock() = Default::default();
    }
}

#[cfg(any(test, feature = "test-support"))]
std::thread_local! {
    static UPDATE_CACHE_CLONES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-support"))]
pub fn take_update_cache_clones() -> u64 {
    UPDATE_CACHE_CLONES.with(|cell| cell.replace(0))
}

fn note_update_cache_clone() {
    mono_proto_media::perf::count("updates.cache_clone");
    #[cfg(any(test, feature = "test-support"))]
    UPDATE_CACHE_CLONES.with(|cell| cell.set(cell.get() + 1));
}

#[derive(Default)]
struct DrainSync {
    started: bool,
}

impl DrainSync {
    fn start(&mut self, already_syncing: bool, events: &mut Vec<UpdateEventDto>) {
        if !already_syncing && !self.started {
            self.started = true;
            events.push(UpdateEventDto::SyncState { is_syncing: true });
        }
    }

    fn finish(self, committed: &mut bool, next: bool) -> Option<UpdateEventDto> {
        let emit = sync_edge(*committed || self.started, next);
        *committed = next;
        emit.then_some(UpdateEventDto::SyncState { is_syncing: next })
    }
}

struct AppliedDrain {
    sync: DrainSync,
    peers: crate::state::CowArc<HashMap<i64, mono_proto_types::peers::CachedPeer>>,
    before_peers: crate::state::CowArc<HashMap<i64, mono_proto_types::peers::CachedPeer>>,
    media: crate::state::CowArc<mono_proto_media::media::MediaIndex>,
    before_media: crate::state::CowArc<mono_proto_media::media::MediaIndex>,
    channel_pts: crate::state::CowArc<HashMap<i64, i32>>,
    before_channel_pts: crate::state::CowArc<HashMap<i64, i32>>,
    recovery: crate::state::CowArc<VecDeque<ChannelRecovery>>,
    before_recovery: crate::state::CowArc<VecDeque<ChannelRecovery>>,
    seen_messages: crate::state::CowArc<HashSet<(i64, i32)>>,
    before_seen_messages: crate::state::CowArc<HashSet<(i64, i32)>>,
    admitted_push_messages: Vec<AdmittedPush>,
    lazy_queue: HashSet<i64>,
    lazy_retry_at: Option<(Instant, Duration)>,
    stopped_channel: Option<i64>,
    cursor: Option<UpdatesStateDto>,
    gap_page: Option<GapPage>,
}

struct GapPage {
    events: std::ops::Range<usize>,
    terminal_at: Option<Instant>,
    contributes: bool,
}

struct AdmittedPush {
    chat_id: i64,
    message_id: i32,
    forum_topic_hint: Option<i32>,
    first_observed_at: Option<Instant>,
    sent_at_unix_seconds: i64,
}

pub fn start_updates(handle: u64) -> Result<(), MtprotoError> {
    let client = get_client(handle)?;
    {
        let mut data = client.data.lock();
        if data.session_dead {
            return Err(MtprotoError::Message(format!(
                "session invalidated: {}",
                data.session_dead_reason.as_deref().unwrap_or("UNKNOWN"),
            )));
        }
        data.updates_started = true;
    }
    Ok(())
}

/// Reports work ready on the home lane or a due recovery gap.
/// Only the normal drain consumes packets and advances the journal.
pub fn updates_ready(handle: u64, open_chat: Option<i64>) -> bool {
    let Ok(client) = get_client(handle) else {
        return false;
    };
    if interactive_request_pending(&client) {
        return false;
    }
    let Some(io) = client.main.try_lock() else {
        return false;
    };
    let buffered = io
        .transport
        .as_ref()
        .is_some_and(|transport| !transport.updates.is_empty())
        || io
            .mux
            .as_ref()
            .is_some_and(|mux| mux.has_buffered_updates());
    let global_due = io.pending_push.recovery_due(Instant::now());
    if !buffered && !global_due && open_chat.and_then(channel_id_from_chat_id).is_none() {
        return false;
    }
    let Some(data) = client.data.try_lock() else {
        return false;
    };
    update_wake_allowed(&data)
        && (buffered
            || global_due
            || (open_chat == Some(data.last_history_chat_id)
                && open_channel_gap_due(&data, recovery_now(), Instant::now())))
}

/// Borrows the authenticated home connection for OS readiness monitoring.
/// The caller must leave reads, writes and socket options with the transport.
pub fn update_readiness_socket(handle: u64) -> Option<std::sync::Arc<std::net::TcpStream>> {
    let client = get_client(handle).ok()?;
    if interactive_request_pending(&client) {
        return None;
    }
    let io = client.main.try_lock()?;
    let data = client.data.try_lock()?;
    if !update_wake_allowed(&data) || data.journal.has_undelivered() {
        return None;
    }
    io.transport
        .as_ref()
        .and_then(|transport| transport.conn.update_readiness_socket())
        .or_else(|| {
            io.mux
                .as_ref()
                .filter(|mux| !mux.is_dead())
                .map(|mux| mux.readiness_socket())
        })
}

/// The current authenticated connection's settled recovery boundary.
/// Contention, catch-up and pending replay all make the boundary unavailable.
pub fn notification_recovery_boundary(handle: u64) -> Option<Instant> {
    let client = get_client(handle).ok()?;
    if interactive_request_pending(&client) {
        return None;
    }
    let io = client.main.try_lock()?;
    let boundary = io
        .transport
        .as_ref()
        .and_then(|transport| transport.updates_caught_up_at)
        .or_else(|| io.mux.as_ref().and_then(|mux| mux.updates_caught_up_at()))?;
    let data = client.data.try_lock()?;
    (update_wake_allowed(&data)
        && !data.is_syncing
        && !data.journal.has_undelivered()
        && io.pending_push.is_empty()
        && boundary.elapsed() < Duration::from_secs(60))
    .then_some(boundary)
}

fn update_wake_allowed(data: &ClientData) -> bool {
    data.user_id.is_some()
        && data.updates_started
        && !data.session_dead
        && data.journal.admission_open()
        && data
            .difference_flood_wait
            .is_none_or(|(start, wait)| start.elapsed() >= wait)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateHealth {
    Current,
    CatchingUp,
    Delayed,
}

/// Snapshot of account recovery from the update pump. Reading it does not
/// poll the socket or acquire the foreground transport.
pub fn update_health(handle: u64) -> Option<UpdateHealth> {
    let client = get_client(handle).ok()?;
    let data = client.data.try_lock()?;
    if data.user_id.is_none() || !data.updates_started {
        return None;
    }
    Some(
        if data.session_dead
            || data
                .difference_flood_wait
                .is_some_and(|(started, wait)| started.elapsed() < wait)
        {
            UpdateHealth::Delayed
        } else if data.is_syncing {
            UpdateHealth::CatchingUp
        } else {
            UpdateHealth::Current
        },
    )
}

fn open_channel_gap_due(data: &ClientData, wall_now: u64, monotonic_now: Instant) -> bool {
    let chat_id = data.last_history_chat_id;
    if channel_id_from_chat_id(chat_id).is_none() {
        return false;
    }
    let eligible = data.channel_flood_waits.get(&chat_id).map_or_else(
        || {
            data.channel_flood_until
                .get(&chat_id)
                .is_none_or(|&until| until <= wall_now)
        },
        |(start, wait)| monotonic_now.saturating_duration_since(*start) >= *wait,
    );
    eligible
        && match data
            .channel_recovery
            .iter()
            .find(|entry| entry.chat_id == chat_id)
        {
            Some(entry) if !entry.watching => entry.due_at <= wall_now,
            _ => data.lazy_channel_recovery.contains(&chat_id),
        }
}

fn due_open_channel_gap(data: &ClientData, wall: u64, now: Instant) -> Option<(i64, i64)> {
    if data.user_id.is_none()
        || !data.updates_started
        || data.session_dead
        || !data.journal.admission_open()
        || data
            .difference_flood_wait
            .is_some_and(|(start, wait)| now.saturating_duration_since(start) < wait)
        || data.journal.has_undelivered()
        || !data.channel_recovery.iter().any(|entry| {
            entry.chat_id == data.last_history_chat_id && !entry.watching && entry.due_at <= wall
        })
        || !open_channel_gap_due(data, wall, now)
    {
        return None;
    }
    Some((data.home_session_id, data.last_history_chat_id))
}

fn due_lazy_candidate(data: &ClientData, now: Instant) -> Option<(i64, i64)> {
    if data.user_id.is_none()
        || !data.updates_started
        || data.session_dead
        || data.updates.is_none()
        || !data.journal.admission_open()
        || data.journal.has_undelivered()
        || data
            .difference_flood_wait
            .is_some_and(|(start, wait)| now.saturating_duration_since(start) < wait)
        || !data.lazy_channel_updates
        || !lazy_retry_due(data.lazy_retry_at, now)
    {
        return None;
    }
    if !data.lazy_channel_recovery.iter().any(|id| {
        *id != data.last_history_chat_id
            && !data.lazy_sync_exceptions.contains(id)
            && mono_proto_types::peers::usable_cached_peer(&data.peers, *id).is_some()
    }) {
        return None;
    }
    Some((data.home_session_id, 0))
}

/// A cursor becomes durable only after `getDifference` applies it. Fetching
/// `updates.getState` is used solely as the in-memory bootstrap cursor in
/// `drain_updates`; persisting that server head could skip a crash-window gap.
pub fn begin_updates(state: &mut ClientState) {
    state.updates_started = true;
}

/// The caller owns the visible conversation. History reads on other lanes
/// must not change its channel recovery priority.
pub fn set_visible_update_dialog(handle: u64, peer: Option<i64>) {
    if let Ok(client) = get_client(handle) {
        let mut data = client.data.lock();
        data.explicit_update_dialog = true;
        data.last_history_chat_id = peer
            .filter(|&id| channel_id_from_chat_id(id).is_some())
            .unwrap_or_default();
        let selected = data.last_history_chat_id;
        data.channel_recovery
            .retain(|entry| !entry.watching || entry.chat_id == selected);
    }
}

pub(crate) fn observe_history_dialog(handle: u64, peer: i64) {
    if let Ok(client) = get_client(handle) {
        let mut data = client.data.lock();
        if !data.explicit_update_dialog {
            data.last_history_chat_id = peer;
        }
    }
}

pub fn clear_active_dialog(handle: u64) -> Result<(), MtprotoError> {
    let client = get_client(handle)?;
    let session_id = {
        let mut data = client.data.lock();
        data.last_history_chat_id = 0;
        // Keep server-driven recovery hints, but discard the periodic watcher
        // that existed only while this dialog was open.
        data.channel_recovery.retain(|entry| !entry.watching);
        data.home_session_id
    };
    persist_updates_data(&client, session_id).map(|_| ())
}

pub fn lock_updates_lane(
    client: &Client,
) -> Result<
    Option<(
        scheduler::LaneGuard<'_>,
        parking_lot::MutexGuard<'_, SessionIo>,
    )>,
    MtprotoError,
> {
    lock_updates_lane_with(client, || {})
}

fn lock_updates_lane_with(
    client: &Client,
    after_pending_check: impl FnOnce(),
) -> Result<
    Option<(
        scheduler::LaneGuard<'_>,
        parking_lot::MutexGuard<'_, SessionIo>,
    )>,
    MtprotoError,
> {
    // Background recovery must not wait ahead of interactive reads. If the lane is busy or an
    // interactive waiter is queued, the next loop retries after the request gets service.
    if interactive_request_pending(client) {
        return Ok(None);
    }
    after_pending_check();
    let Some(gate) = client
        .main_gate
        .try_acquire(scheduler::RequestClass::BackgroundRead)
    else {
        return Ok(None);
    };
    if interactive_request_pending(client) {
        drop(gate);
        return Ok(None);
    }
    let Some(io) = client.main.try_lock() else {
        drop(gate);
        return Ok(None);
    };
    Ok(Some((gate, io)))
}

fn batch_dto(generation: i64, batch: &DurableBatch) -> UpdateBatchDto {
    UpdateBatchDto {
        account_generation: generation,
        batch_id: batch.batch_id,
        events: batch.events.clone(),
        cursor_after: batch.cursor_after.clone(),
        channel_pts_after: batch
            .channel_pts_after
            .iter()
            .map(|(chat_id, pts)| ChannelCursorDto {
                chat_id: *chat_id,
                pts: *pts,
            })
            .collect(),
    }
}

pub fn stage_outgoing_result(
    client: &Client,
    expected_generation: i64,
    random_id: i64,
    result: OutgoingMessageResult,
) -> Result<i64, MtprotoError> {
    stage_outgoing_results(client, expected_generation, vec![(random_id, result)])
}

pub fn stage_outgoing_results(
    client: &Client,
    expected_generation: i64,
    results: Vec<(i64, OutgoingMessageResult)>,
) -> Result<i64, MtprotoError> {
    let mut data = client.data.lock();
    let session_id = data.home_session_id;
    if data.journal.account_generation != expected_generation
        || !session_lease_valid(&data, session_id)
    {
        return Err(expired_session_lease());
    }
    let ids = results
        .iter()
        .map(|(id, _)| *id)
        .collect::<std::collections::HashSet<_>>();
    if results.is_empty() || results.len() > 10 || ids.len() != results.len() || ids.contains(&0) {
        return Err(MtprotoError::Message(
            "outgoing receipts require distinct persisted random ids".into(),
        ));
    }
    let events = results
        .into_iter()
        .map(
            |(random_id, result)| UpdateEventDto::OutgoingMessageAcknowledged { random_id, result },
        )
        .collect();
    std::sync::Arc::make_mut(&mut data.journal).push(events, None, Vec::new());
    data.persist_epoch = data.persist_epoch.saturating_add(1);
    Ok(session_id)
}

pub fn pending_update_batches(handle: u64) -> Result<Vec<UpdateBatchDto>, MtprotoError> {
    let client = get_client(handle)?;
    pending_update_batches_with(&client, || {})
}

fn pending_update_batches_with(
    client: &Client,
    after_save: impl FnOnce(),
) -> Result<Vec<UpdateBatchDto>, MtprotoError> {
    // Later arrivals are not necessarily in the completed save and must stay pending.
    let (session_id, generation, captured, dirty) = {
        let d = client.data.lock();
        if d.journal.batches.is_empty() {
            return Ok(Vec::new());
        }
        (
            d.home_session_id,
            d.journal.account_generation,
            d.journal.pending(),
            d.persist_epoch != d.persisted_epoch,
        )
    };
    if dirty {
        persist_journal_sync(client, session_id)?;
        after_save();
    }
    let mut d = client.data.lock();
    if !session_lease_valid(&d, session_id) {
        return Err(expired_session_lease());
    }
    if d.journal.account_generation != generation {
        return Ok(Vec::new());
    }
    let current_ids: HashSet<_> = d
        .journal
        .batches
        .iter()
        .map(|batch| batch.batch_id)
        .collect();
    let batches: Vec<_> = captured
        .iter()
        .filter(|batch| current_ids.contains(&batch.batch_id))
        .map(|batch| batch_dto(generation, batch))
        .collect();
    if let Some(last) = batches.last() {
        std::sync::Arc::make_mut(&mut d.journal).mark_delivered(last.batch_id);
    }
    Ok(batches)
}

pub fn acknowledge_update_batch(
    handle: u64,
    account_generation: i64,
    batch_id: i64,
) -> Result<(), MtprotoError> {
    let client = get_client(handle)?;
    let (removed, session_id) = {
        let mut d = client.data.lock();
        let removed =
            std::sync::Arc::make_mut(&mut d.journal).acknowledge(account_generation, batch_id);
        if removed {
            d.persist_epoch = d.persist_epoch.saturating_add(1);
            let epoch = d.persist_epoch;
            let scope = d.global_gap_scope();
            if let Some(trace) = d.global_gap_trace(scope) {
                trace.acknowledge(batch_id, epoch);
            }
        }
        (removed, d.home_session_id)
    };
    if removed {
        mono_proto_media::perf::count("updates.journal.acknowledged");
        schedule_persist(&client, session_id);
    }
    Ok(())
}

fn filter_update_events(
    events: &mut Vec<UpdateEventDto>,
    seen_messages: &mut HashSet<(i64, i32)>,
    origin_at: impl Fn(usize) -> UpdatePacketOrigin,
    mut retained: impl FnMut(usize, &UpdateEventDto),
) -> Vec<AdmittedPush> {
    let mut admitted_push_messages = Vec::new();
    let mut event_index = 0;
    let mut saw_chats = false;
    if seen_messages.len() > 4_000 {
        seen_messages.clear();
    }
    events.retain(|event| {
        let index = event_index;
        let origin = origin_at(index);
        event_index += 1;
        let keep = match event {
            UpdateEventDto::ChannelHistoryLost { chat_id } => {
                seen_messages.retain(|(peer, _)| peer != chat_id);
                true
            }
            UpdateEventDto::ChatsChanged if saw_chats => false,
            UpdateEventDto::ChatsChanged => {
                saw_chats = true;
                true
            }
            UpdateEventDto::NewMessage { message } => {
                let key = (message.chat_id, message.id);
                let keep = seen_messages.insert(key);
                // NewMessage is always durable. Record the retained occurrence,
                // not an intersection of keys that recovery could also produce.
                if keep
                    && let UpdatePacketOrigin::AuthenticatedUnsolicited {
                        first_observed_at, ..
                    } = origin
                    && !message.outgoing
                    && message.media_kind.as_deref() != Some("service")
                    && message.id > 0
                    && ![0, chat_id_for_channel(0), i64::MIN].contains(&message.chat_id)
                {
                    admitted_push_messages.push(AdmittedPush {
                        chat_id: message.chat_id,
                        message_id: message.id,
                        forum_topic_hint: if message.forum_topic {
                            message
                                .reply_to_top_id
                                .filter(|&id| id > 0 && id < message.id)
                        } else {
                            Some(0)
                        },
                        first_observed_at,
                        sent_at_unix_seconds: message.date,
                    });
                }
                keep
            }
            UpdateEventDto::MessageEdited { message } => {
                seen_messages.insert((message.chat_id, message.id));
                true
            }
            UpdateEventDto::MessagesDeleted {
                chat_id,
                message_ids,
            } => {
                let inferred_chat = *chat_id;
                for message_id in message_ids {
                    if let Some(chat) = inferred_chat {
                        seen_messages.remove(&(chat, *message_id));
                    } else {
                        seen_messages.retain(|(_, id)| id != message_id);
                    }
                }
                true
            }
            UpdateEventDto::Ignored { kind } if kind == "difference_too_long" => {
                seen_messages.clear();
                true
            }
            UpdateEventDto::Ignored { kind } => {
                if let Some(chat_id) = kind
                    .strip_prefix("channel_difference_too_long:")
                    .and_then(|value| value.parse::<i64>().ok())
                {
                    seen_messages.retain(|(chat, _)| *chat != chat_id);
                }
                true
            }
            _ => true,
        };
        if keep {
            retained(index, event);
        }
        keep
    });
    admitted_push_messages
}

fn lazy_retry_due(deadline: Option<(Instant, Duration)>, now: Instant) -> bool {
    deadline.is_none_or(|(received, wait)| now.saturating_duration_since(received) >= wait)
}

fn lazy_retry_deadline(received: Instant, error: Option<&MtprotoError>) -> (Instant, Duration) {
    (
        received,
        Duration::from_secs(error.map_or(5, recovery_wait_secs)),
    )
}

fn trace_update_stage<T>(stage: &str, run: impl FnOnce() -> T) -> T {
    static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*TRACE
        .get_or_init(|| std::env::var_os("MONOGRAM_STARTUP_TRACE").as_deref() == Some("1".as_ref()))
    {
        return run();
    }
    let started = Instant::now();
    let result = run();
    let elapsed = started.elapsed().as_millis();
    if elapsed >= 250 {
        eprintln!("monogram.updates {stage} elapsed_ms={elapsed}");
    }
    result
}

pub fn drain_updates(handle: u64) -> Result<UpdateDrainDto, MtprotoError> {
    mono_proto_media::perf::count("updates.drain_calls");
    drain_updates_with(
        handle,
        recovery_now,
        Instant::now,
        |snapshot, needs_difference| {
            if needs_difference {
                Ok(None)
            } else if let Some(mux) = mono_proto_runtime::rpc::current_session_mux()
                && !mux.is_dead()
                && mux.dc_id() == snapshot.dc_id
                && mux.auth_key() == snapshot.auth_key.as_deref()
            {
                let _span = mono_proto_media::perf::span("updates.receive");
                let (packets, next_snap) = mux.take_updates(Duration::ZERO)?;
                *snapshot = next_snap;
                Ok(Some(packets))
            } else {
                let _span = mono_proto_media::perf::span("updates.receive");
                mono_proto_runtime::rpc::receive_update_packets(snapshot).map(Some)
            }
        },
        updates_rpc::get_updates_state,
        updates_rpc::drain_difference,
        updates_rpc::drain_channel_difference,
    )
}

fn drain_updates_with(
    handle: u64,
    wall_now: impl Fn() -> u64,
    monotonic_now: impl Fn() -> Instant,
    // None takes the difference path; Some supplies raw live-lane packets.
    receive_pushes: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        bool,
    ) -> Result<Option<Vec<UpdatePacket>>, MtprotoError>,
    get_updates_state: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        i32,
    ) -> Result<UpdatesStateDto, MtprotoError>,
    drain_difference: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        i32,
        &mut HashMap<i64, mono_proto_types::peers::CachedPeer>,
        &mut mono_proto_media::media::MediaIndex,
        &mut UpdatesStateDto,
        &mut Vec<i64>,
    ) -> Result<(Vec<UpdateEventDto>, bool), MtprotoError>,
    mut drain_channel_difference: impl FnMut(
        &mut mono_proto_session::Snapshot,
        i32,
        &mut HashMap<i64, mono_proto_types::peers::CachedPeer>,
        &mut mono_proto_media::media::MediaIndex,
        i64,
        i32,
    )
        -> Result<updates_rpc::ChannelDifferencePage, MtprotoError>,
) -> Result<UpdateDrainDto, MtprotoError> {
    drain_updates_with_lazy(
        handle,
        wall_now,
        monotonic_now,
        receive_pushes,
        get_updates_state,
        drain_difference,
        &mut drain_channel_difference,
        updates_rpc::drain_lazy_channels,
    )
}

fn drain_updates_with_lazy(
    handle: u64,
    wall_now: impl Fn() -> u64,
    monotonic_now: impl Fn() -> Instant,
    receive_pushes: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        bool,
    ) -> Result<Option<Vec<UpdatePacket>>, MtprotoError>,
    get_updates_state: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        i32,
    ) -> Result<UpdatesStateDto, MtprotoError>,
    drain_difference: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        i32,
        &mut HashMap<i64, mono_proto_types::peers::CachedPeer>,
        &mut mono_proto_media::media::MediaIndex,
        &mut UpdatesStateDto,
        &mut Vec<i64>,
    ) -> Result<(Vec<UpdateEventDto>, bool), MtprotoError>,
    mut drain_channel_difference: impl FnMut(
        &mut mono_proto_session::Snapshot,
        i32,
        &mut HashMap<i64, mono_proto_types::peers::CachedPeer>,
        &mut mono_proto_media::media::MediaIndex,
        i64,
        i32,
    )
        -> Result<updates_rpc::ChannelDifferencePage, MtprotoError>,
    drain_lazy: impl FnOnce(
        &mut mono_proto_session::Snapshot,
        i32,
        &mut HashMap<i64, mono_proto_types::peers::CachedPeer>,
        &mut mono_proto_media::media::MediaIndex,
        &HashMap<i64, i32>,
        &[i64],
    ) -> Result<updates_rpc::LazyChannelPage, MtprotoError>,
) -> Result<UpdateDrainDto, MtprotoError> {
    let client = get_client(handle)?;
    let recording = mono_proto_media::perf::recording_epoch();
    let global_due = client
        .main
        .try_lock()
        .map(|io| global_difference_due(&io, monotonic_now()));
    let reserved_candidate = {
        let mut d = client.data.lock();
        let interactive = interactive_request_pending(&client);
        let now = monotonic_now();
        let eligible = due_open_channel_gap(&d, wall_now(), now);
        let age = d.channel_reservation_age.observe(eligible, now);
        let lazy_eligible = due_lazy_candidate(&d, now);
        let lazy_age = d.lazy_reservation_age.observe(lazy_eligible, now);
        let global_eligible = if !global_admission_allowed(&d, now) {
            None
        } else if global_due.unwrap_or_else(|| {
            d.global_reservation_age.candidate.is_some()
                || d.global_probe_healthy_at.is_none_or(|(session, checked)| {
                    session != d.home_session_id
                        || now.saturating_duration_since(checked) >= Duration::from_secs(60)
                })
        }) {
            Some((d.home_session_id, 0))
        } else {
            None
        };
        let global_age = d.global_reservation_age.observe(global_eligible, now);
        let reserved = oldest_recovery(
            interactive,
            [
                (
                    eligible.filter(|_| d.updates.is_some()),
                    age,
                    ReservedRecovery::Channel,
                ),
                (lazy_eligible, lazy_age, ReservedRecovery::Lazy),
                (global_eligible, global_age, ReservedRecovery::Global),
            ],
        );
        let identity = (
            d.user_id,
            d.home_dc,
            d.home_auth_key.clone(),
            d.journal.account_generation,
        );
        let contention_sample = if let Some(epoch) = recording {
            let candidate = interactive.then_some(eligible).flatten();
            d.channel_admission
                .observe(epoch, candidate, now)
                .map(|age| (epoch, age))
        } else {
            None
        };
        if interactive && reserved.is_none() {
            drop(d);
            if let Some((epoch, age)) = contention_sample {
                mono_proto_media::perf::record_for_epoch(
                    epoch,
                    "updates.recovery.channel.interactive_wait_age",
                    age.as_micros().min(u64::MAX as u128) as u64,
                );
            }
            return Ok(UpdateDrainDto::default());
        }
        let owner = (d.user_id, d.home_session_id);
        d.recovery_ages.configure(recording, owner.0, owner.1);
        if d.journal.has_undelivered() {
            return Ok(UpdateDrainDto {
                replay_required: true,
                ..Default::default()
            });
        }
        if !d.journal.admission_open() {
            mono_proto_media::perf::count("journal.admission_closed");
            return Ok(UpdateDrainDto::default());
        }
        reserved.map(|candidate| (candidate, identity))
    };
    if client
        .persist_exhausted
        .load(std::sync::atomic::Ordering::Acquire)
    {
        let session_id = client.data.lock().home_session_id;
        schedule_persist(&client, session_id);
    }
    let (gate, mut io) = if reserved_candidate.is_some() {
        let gate = client.main_gate.acquire_recovery()?;
        let Some(io) = client.main.try_lock() else {
            return Ok(UpdateDrainDto::default());
        };
        (gate, io)
    } else {
        let Some(pair) = lock_updates_lane(&client)? else {
            return Ok(UpdateDrainDto::default());
        };
        pair
    };
    if let Some(((candidate, kind), ref identity)) = reserved_candidate {
        let mut d = client.data.lock();
        if kind == ReservedRecovery::Global
            && global_admission_allowed(&d, monotonic_now())
            && candidate.0 == d.home_session_id
            && (
                d.user_id,
                d.home_dc,
                &d.home_auth_key,
                d.journal.account_generation,
            ) == (identity.0, identity.1, &identity.2, identity.3)
            && !global_difference_due(&io, monotonic_now())
        {
            let now = monotonic_now();
            d.global_reservation_age.observe(None, now);
            d.global_probe_healthy_at = Some((d.home_session_id, now));
            return Ok(UpdateDrainDto::default());
        }
        if (match kind {
            ReservedRecovery::Lazy => due_lazy_candidate(&d, monotonic_now()),
            ReservedRecovery::Channel => due_open_channel_gap(&d, wall_now(), monotonic_now()),
            ReservedRecovery::Global => (global_admission_allowed(&d, monotonic_now())
                && global_difference_due(&io, monotonic_now()))
            .then_some((d.home_session_id, 0)),
        }) != Some(candidate)
            || d.updates.is_none()
            || (
                d.user_id,
                d.home_dc,
                &d.home_auth_key,
                d.journal.account_generation,
            ) != (identity.0, identity.1, &identity.2, identity.3)
        {
            return Ok(UpdateDrainDto::default());
        }
    }
    let _active_request = ActiveUpdateRequest::register(&client, reserved_candidate.is_some());
    let expire_channel_flood_waits = |d: &mut ClientData| {
        let now = monotonic_now();
        let before = d.channel_flood_until.len();
        d.channel_flood_until.retain(|chat_id, until| {
            // On first use after restore, translate the wall deadline once.
            let (received, wait) = d
                .channel_flood_waits
                .entry(*chat_id)
                .or_insert_with(|| (now, Duration::from_secs(until.saturating_sub(wall_now()))));
            if now.saturating_duration_since(*received) < *wait {
                true
            } else {
                d.channel_flood_waits.remove(chat_id);
                false
            }
        });
        if before != d.channel_flood_until.len() {
            d.persist_epoch = d.persist_epoch.saturating_add(1);
            schedule_persist(&client, d.home_session_id);
        }
    };
    let now = wall_now();
    let (
        api_id,
        previous,
        home_dc,
        home_auth,
        home_salt,
        home_off,
        open_chat,
        user_id,
        session_id,
        due_recovery,
        lazy_pending,
        gap_scope,
    ) = {
        let mut d = client.data.lock();
        if d.session_dead {
            return Err(MtprotoError::Message(format!(
                "session invalidated: {}",
                d.session_dead_reason.as_deref().unwrap_or("UNKNOWN")
            )));
        }
        if d.user_id.is_none() || !d.updates_started {
            return Ok(UpdateDrainDto::default());
        }
        if let Some((started, wait)) = d.difference_flood_wait {
            if monotonic_now().saturating_duration_since(started) < wait {
                return Ok(UpdateDrainDto::default());
            }
            d.difference_flood_wait = None;
        }
        if recording.is_some() {
            let owner = (d.user_id, d.home_session_id);
            d.recovery_ages.configure(recording, owner.0, owner.1);
        }
        let gap_scope = d.global_gap_scope();
        d.global_gap_trace(gap_scope);
        expire_channel_flood_waits(&mut d);
        (
            d.api_id,
            d.updates.clone(),
            d.home_dc,
            d.home_auth_key.clone(),
            d.home_salt,
            d.home_time_offset,
            d.last_history_chat_id,
            d.user_id,
            d.home_session_id,
            next_channel_recovery(
                &d.channel_recovery,
                d.last_history_chat_id,
                &d.lazy_sync_exceptions,
                d.lazy_channel_updates,
                now,
                |chat_id| !d.channel_flood_waits.contains_key(&chat_id),
            )
            .is_some()
                || open_channel_gap_due(&d, now, monotonic_now())
                || (channel_id_from_chat_id(d.last_history_chat_id).is_some()
                    && !d.channel_flood_waits.contains_key(&d.last_history_chat_id)
                    && !d
                        .channel_recovery
                        .iter()
                        .any(|entry| entry.chat_id == d.last_history_chat_id)),
            d.lazy_channel_updates
                && !d.lazy_channel_recovery.is_empty()
                && lazy_retry_due(d.lazy_retry_at, monotonic_now()),
            gap_scope.filter(|_| d.updates.is_some()),
        )
    };
    trace_update_stage("temporary key", || {
        crate::bind_temp::ensure_main_temp(&client, &mut io, false)
    })?;
    if io.temp_expires_at == 0 && io.perm_key.is_none() {
        apply_home_auth(
            &mut io.snapshot,
            home_dc,
            home_auth.clone(),
            home_salt,
            home_off,
        );
    }
    if io.mux.as_ref().is_some_and(|mux| {
        mux.is_dead()
            || mux.dc_id() != io.snapshot.dc_id
            || mux.auth_key() != io.snapshot.auth_key.as_deref()
    }) && let Some(old) = io.mux.take()
    {
        old.shutdown();
    }
    if io.mux.is_some() {
        io.transport = None;
    }
    let previous_catch_up = io
        .transport
        .as_ref()
        .and_then(|transport| transport.updates_caught_up_at)
        .or_else(|| io.mux.as_ref().and_then(|mux| mux.updates_caught_up_at()));
    let mut needs_difference =
        previous_catch_up.is_none_or(|last| last.elapsed() >= std::time::Duration::from_secs(60));
    let mux_handle = io.mux.clone();
    let record_flood_wait = |io: &mut SessionIo, error: &MtprotoError| {
        if let Some(wait) = mono_proto_media::download::flood_wait_secs(error) {
            client.data.lock().difference_flood_wait =
                Some((monotonic_now(), Duration::from_secs(wait)));
            // An interactive RPC can reopen the transport before the next drain.
            mono_proto_runtime::rpc::set_update_catch_up(io.snapshot.dc_id, None);
            if let Some(mux) = io.mux.as_ref() {
                mux.set_updates_caught_up_at(None);
            }
        }
    };
    let mut slot = io.transport.take();
    mono_proto_runtime::rpc::clear_new_session_metadata();
    let mut received_channel_wait = false;
    let drained = mono_proto_runtime::rpc::with_session_mux(mux_handle.as_ref(), || {
        with_client_transport(&client, &mut slot, || {
            // Receive stays on the idle budget; recovery RPCs use their own 8s scope
            // so a waiting interactive caller can take the lane between pages.
            trace_update_stage("ensure home auth", || ensure_auth_key_on(&mut io.snapshot))?;
            if needs_difference && reserved_candidate.is_none() {
                mono_proto_runtime::rpc::set_update_catch_up(io.snapshot.dc_id, None);
                if let Some(mux) = mux_handle.as_ref() {
                    mux.set_updates_caught_up_at(None);
                }
            }
            let cursor = match previous.clone() {
                Some(cursor) => cursor,
                None => trace_update_stage("initial cursor", || {
                    get_updates_state(&mut io.snapshot, api_id)
                })
                .inspect_err(|error| record_flood_wait(&mut io, error))?,
            };
            let pushes = if reserved_candidate.is_some() {
                Some(Vec::new())
            } else {
                trace_update_stage("socket receive", || {
                    receive_pushes(&mut io.snapshot, needs_difference)
                })?
            };
            let global_reserved = reserved_candidate
                .as_ref()
                .is_some_and(|((_, kind), _)| *kind == ReservedRecovery::Global);
            needs_difference =
                global_reserved || (reserved_candidate.is_none() && pushes.is_none());
            if needs_difference && recording.is_some() {
                client
                    .data
                    .lock()
                    .recovery_ages
                    .start_global(monotonic_now());
            }
            if let Some(pushes) = pushes {
                io.pending_push.append_packets(pushes);
            }
            let has_work =
                needs_difference || !io.pending_push.is_empty() || due_recovery || lazy_pending;
            if !has_work {
                mono_proto_media::perf::count("updates.empty_fast_path");
                return Ok((Vec::new(), None));
            }
            note_update_cache_clone();
            let mut recovery;
            let mut peers;
            let mut media;
            let mut channel_pts;
            let mut seen_messages;
            let before_channel_pts;
            let before_recovery;
            let before_seen_messages;
            let mut lazy_queue;
            let mut lazy_retry_at;
            let lazy_enabled;
            let lazy_exceptions;
            let previous_gap;
            {
                let d = client.data.lock();
                if d.session_dead {
                    return Err(MtprotoError::Message(format!(
                        "session invalidated: {}",
                        d.session_dead_reason.as_deref().unwrap_or("UNKNOWN")
                    )));
                }
                if d.home_dc != home_dc
                    || d.home_auth_key != home_auth
                    || !session_lease_valid(&d, session_id)
                {
                    return Err(expired_session_lease());
                }
                recovery = d.channel_recovery.share();
                peers = d.peers.share();
                media = d.media.share();
                channel_pts = d.channel_pts.share();
                seen_messages = d.seen_messages.share();
                before_channel_pts = channel_pts.share();
                before_recovery = recovery.share();
                before_seen_messages = seen_messages.share();
                lazy_queue = d.lazy_channel_recovery.clone();
                lazy_retry_at = d.lazy_retry_at;
                lazy_enabled = d.lazy_channel_updates;
                lazy_exceptions = d.lazy_sync_exceptions.clone();
                previous_gap = gap_scope.and(d.global_gap_trace.observation);
            }
            let before_peers = peers.share();
            let before_media = media.share();
            let mut live = cursor;
            let mut pending_channels = Vec::new();
            let mut stopped_channel = None;
            let mut events = Vec::new();
            let mut gap_page = None;
            let mut sync = DrainSync::default();
            let already_syncing = client.data.lock().is_syncing;
            if !already_syncing
                && catch_up_active(
                    !needs_difference,
                    visible_gap_recovery_pending(
                        &recovery,
                        open_chat,
                        &lazy_exceptions,
                        lazy_enabled,
                    ),
                    false,
                )
            {
                sync.start(already_syncing, &mut events);
            }
            let mut unsolicited_messages = HashMap::default();
            if !needs_difference && reserved_candidate.is_none() {
                let _span = mono_proto_media::perf::span("updates.apply");
                let mut first_gap = None;
                let mut blocked = None;
                let resolve = io
                    .pending_push
                    .resolve_packets(std::time::Instant::now(), |push| {
                        match updates_rpc::apply_push_observing_gap(
                            &push.body,
                            &mut peers,
                            &mut media,
                            &mut live,
                            &mut channel_pts,
                            &mut pending_channels,
                            |gap| {
                                if gap_scope.is_some() {
                                    if let Some(prior) =
                                        previous_gap.filter(|(prior, _)| *prior == gap)
                                    {
                                        blocked = Some(prior);
                                    } else {
                                        blocked.get_or_insert_with(|| {
                                            let first = *first_gap
                                                .get_or_insert_with(|| (gap, monotonic_now()));
                                            if first.0 == gap {
                                                first
                                            } else {
                                                (gap, monotonic_now())
                                            }
                                        });
                                    }
                                }
                            },
                        ) {
                            Ok(applied) => {
                                // After any progress the buffer revisits all remaining packets.
                                // Confirm the same missing cursor in the last pass before
                                // carrying its age into difference or the next drain.
                                blocked = None;
                                if matches!(
                                    push.origin,
                                    UpdatePacketOrigin::AuthenticatedUnsolicited { .. }
                                ) {
                                    unsolicited_messages.extend(
                                        applied.iter().enumerate().filter_map(|(index, event)| {
                                            matches!(event, UpdateEventDto::NewMessage { .. })
                                                .then_some((events.len() + index, push.origin))
                                        }),
                                    );
                                }
                                events.extend(applied);
                                Ok(true)
                            }
                            Err(MtprotoError::Message(message)) if message == "updates gap" => {
                                if recording.is_some() {
                                    client
                                        .data
                                        .lock()
                                        .recovery_ages
                                        .start_global(monotonic_now());
                                }
                                Ok(false)
                            }
                            Err(error) => Err(error),
                        }
                    });
                if gap_scope.is_some()
                    && let Some(trace) = client.data.lock().global_gap_trace(gap_scope)
                {
                    trace.observe(resolve.is_ok().then_some(blocked).flatten());
                }
                match resolve {
                    Ok(recovery_required) => {
                        needs_difference = recovery_required;
                        if recovery_required {
                            if recording.is_some() {
                                client
                                    .data
                                    .lock()
                                    .recovery_ages
                                    .start_global(monotonic_now());
                            }
                            mono_proto_runtime::rpc::set_update_catch_up(io.snapshot.dc_id, None);
                            if let Some(mux) = mux_handle.as_ref() {
                                mux.set_updates_caught_up_at(None);
                            }
                        } else if recording.is_some() && io.pending_push.is_empty() {
                            let started = client.data.lock().recovery_ages.global.take();
                            RecoveryAges::finish(
                                recording,
                                started,
                                &monotonic_now,
                                "updates.recovery.global.reordered_age",
                            );
                        }
                    }
                    Err(error) => {
                        // An invalid constructor or malformed packet cannot be
                        // retried from the reordering queue. Drop it and recover
                        // from the last committed cursor on a fresh connection.
                        io.pending_push = Default::default();
                        mono_proto_runtime::rpc::drop_live_transport();
                        needs_difference = true;
                        if recording.is_some() {
                            client
                                .data
                                .lock()
                                .recovery_ages
                                .start_global(monotonic_now());
                        }
                        tcp::wait_reconnect(std::time::Duration::from_millis(50))
                            .map_err(|e| MtprotoError::Message(e.to_string()))?;
                        let _ = error;
                    }
                }
            }
            if needs_difference {
                // Let a waiting interactive RPC take the home lane between
                // update recovery requests. Keep the cursor unchanged so the
                // next drain resumes recovery safely.
                if !global_reserved && interactive_request_pending(&client) {
                    mono_proto_media::perf::count("updates.defer_difference");
                    needs_difference = false;
                }
            }
            if needs_difference {
                if let Some(((candidate, ReservedRecovery::Global), ref identity)) =
                    reserved_candidate
                {
                    let d = client.data.lock();
                    if !global_admission_allowed(&d, monotonic_now())
                        || candidate.0 != d.home_session_id
                        || (
                            d.user_id,
                            d.home_dc,
                            &d.home_auth_key,
                            d.journal.account_generation,
                        ) != (identity.0, identity.1, &identity.2, identity.3)
                    {
                        return Err(expired_session_lease());
                    }
                }
                sync.start(client.data.lock().is_syncing, &mut events);
                let _span = mono_proto_media::perf::span("updates.difference");
                let (page, has_more) = {
                    let _protected = if global_reserved {
                        ProtectedRecovery::grant_inner(&client, true)?
                    } else {
                        None
                    };
                    if global_reserved {
                        client
                            .data
                            .lock()
                            .global_reservation_age
                            .observe(None, monotonic_now());
                    }
                    trace_update_stage("account difference", || {
                        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
                            drain_difference(
                                &mut io.snapshot,
                                api_id,
                                &mut peers,
                                &mut media,
                                &mut live,
                                &mut pending_channels,
                            )
                        })
                    })
                }
                .inspect_err(|error| record_flood_wait(&mut io, error))?;
                // The difference is authoritative for the cursor. Discard
                // packets retained behind the gap before using the new state.
                io.pending_push = Default::default();
                if gap_scope.is_some()
                    && client
                        .data
                        .lock()
                        .global_gap_trace(gap_scope)
                        .is_some_and(|trace| trace.observation.is_some())
                {
                    gap_page = Some(GapPage {
                        events: events.len()..events.len() + page.len(),
                        terminal_at: (!has_more).then(&monotonic_now),
                        contributes: false,
                    });
                }
                events.extend(page);
                if recording.is_some() && !has_more {
                    let started = client.data.lock().recovery_ages.global.take();
                    RecoveryAges::finish(
                        recording,
                        started,
                        &monotonic_now,
                        "updates.recovery.global.completed_age",
                    );
                }
                let caught_up_val = (!has_more).then(&monotonic_now);
                mono_proto_runtime::rpc::set_update_catch_up(io.snapshot.dc_id, caught_up_val);
                if let Some(mux) = mux_handle.as_ref() {
                    mux.set_updates_caught_up_at(caught_up_val);
                }
            }
            let now = wall_now();
            let pending_channels = route_lazy_channels(
                pending_channels,
                open_chat,
                &lazy_exceptions,
                lazy_enabled,
                &mut lazy_queue,
            );
            if recording.is_some() && !pending_channels.is_empty() {
                client.data.lock().recovery_ages.schedule_channels(
                    &pending_channels,
                    &lazy_queue,
                    monotonic_now(),
                );
            }
            pull_priority_channels(
                &mut lazy_queue,
                &mut recovery,
                open_chat,
                &lazy_exceptions,
                now,
            );
            prepare_channel_recovery(&mut recovery, pending_channels, open_chat, now);
            // Round robin pages, bounded per poll; a failed channel cannot
            // prevent the common cursor or another channel from progressing.
            let recovery_budget = std::time::Instant::now() + std::time::Duration::from_secs(8);
            for _ in 0..1 {
                if reserved_candidate
                    .as_ref()
                    .is_some_and(|((_, kind), _)| *kind != ReservedRecovery::Channel)
                    || (reserved_candidate.is_none() && interactive_request_pending(&client))
                    || Instant::now() >= recovery_budget
                {
                    break;
                }
                let index = {
                    let mut d = client.data.lock();
                    expire_channel_flood_waits(&mut d);
                    let current_open = d.last_history_chat_id;
                    recovery.retain(|entry| !entry.watching || entry.chat_id == current_open);
                    if let Some(((candidate, _), ref identity)) = reserved_candidate {
                        if due_open_channel_gap(&d, wall_now(), monotonic_now()) != Some(candidate)
                        {
                            None
                        } else if (
                            d.user_id,
                            d.home_dc,
                            &d.home_auth_key,
                            d.journal.account_generation,
                        ) != (identity.0, identity.1, &identity.2, identity.3)
                        {
                            None
                        } else {
                            recovery.iter().position(|entry| {
                                entry.chat_id == candidate.1
                                    && !entry.watching
                                    && entry.due_at <= wall_now()
                            })
                        }
                    } else {
                        next_channel_recovery(
                            &recovery,
                            current_open,
                            &lazy_exceptions,
                            lazy_enabled,
                            now,
                            |chat_id| !d.channel_flood_waits.contains_key(&chat_id),
                        )
                    }
                };
                let Some(index) = index else {
                    break;
                };
                let mut entry = recovery.remove(index).unwrap();
                if !entry.watching {
                    sync.start(client.data.lock().is_syncing, &mut events);
                }
                let protected = if entry.watching {
                    None
                } else {
                    match ProtectedRecovery::grant_inner(&client, reserved_candidate.is_some())? {
                        Some(grant) => Some(grant),
                        None => {
                            recovery.push_front(entry);
                            break;
                        }
                    }
                };
                if reserved_candidate.is_some() {
                    client
                        .data
                        .lock()
                        .channel_reservation_age
                        .observe(None, monotonic_now());
                }
                let chat_id = entry.chat_id;
                if let Some(((candidate, _), ref identity)) = reserved_candidate {
                    let d = client.data.lock();
                    if due_open_channel_gap(&d, wall_now(), monotonic_now()) != Some(candidate)
                        || (
                            d.user_id,
                            d.home_dc,
                            &d.home_auth_key,
                            d.journal.account_generation,
                        ) != (identity.0, identity.1, &identity.2, identity.3)
                    {
                        return Err(expired_session_lease());
                    }
                }
                let pts = channel_pts.get(&chat_id).copied().unwrap_or(1);
                let _span = mono_proto_media::perf::span("updates.channel_diff");
                let page = {
                    let _protected = protected;
                    trace_update_stage("channel difference", || {
                        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
                            drain_channel_difference(
                                &mut io.snapshot,
                                api_id,
                                &mut peers,
                                &mut media,
                                chat_id,
                                pts,
                            )
                        })
                    })
                };
                match page {
                    Ok(page) => {
                        if recording.is_some() && page.final_page && !entry.watching {
                            let started = client.data.lock().recovery_ages.channel.remove(&chat_id);
                            RecoveryAges::finish(
                                recording,
                                started,
                                &monotonic_now,
                                "updates.recovery.channel.completed_age",
                            );
                        }
                        channel_pts.insert(chat_id, page.pts.max(pts));
                        events.extend(page.events);
                        finish_channel_recovery(
                            &mut recovery,
                            entry,
                            page.final_page,
                            page.timeout,
                            open_chat,
                            now,
                        );
                        let page_pending = route_lazy_channels(
                            page.pending_channels,
                            open_chat,
                            &lazy_exceptions,
                            lazy_enabled,
                            &mut lazy_queue,
                        );
                        if recording.is_some() && !page_pending.is_empty() {
                            client.data.lock().recovery_ages.schedule_channels(
                                &page_pending,
                                &lazy_queue,
                                monotonic_now(),
                            );
                        }
                        prepare_channel_recovery(&mut recovery, page_pending, open_chat, now);
                    }
                    Err(err) => {
                        if is_unrecoverable_session(&err) {
                            return Err(err);
                        }
                        if !terminal_channel_error(&err) {
                            if let Some(wait) = mono_proto_media::download::flood_wait_secs(&err) {
                                let received = monotonic_now();
                                let wait = wait.max(5);
                                let mut d = client.data.lock();
                                if d.user_id != user_id || !session_lease_valid(&d, session_id) {
                                    return Err(expired_session_lease());
                                }
                                d.channel_flood_waits
                                    .insert(chat_id, (received, Duration::from_secs(wait)));
                                d.channel_flood_until
                                    .insert(chat_id, wall_now().saturating_add(wait));
                                d.persist_epoch = d.persist_epoch.saturating_add(1);
                                received_channel_wait = true;
                                // Only the monotonic gate controls flood retry eligibility.
                                entry.due_at = 0;
                            } else {
                                entry.due_at = wall_now().saturating_add(recovery_wait_secs(&err));
                            }
                            recovery.push_back(entry);
                        } else {
                            if recording.is_some() {
                                let mut d = client.data.lock();
                                let channel = d.recovery_ages.channel.remove(&chat_id);
                                let lazy = d.recovery_ages.lazy.remove(&chat_id);
                                drop(d);
                                RecoveryAges::finish(
                                    recording,
                                    channel,
                                    &monotonic_now,
                                    "updates.recovery.channel.terminal_age",
                                );
                                RecoveryAges::finish(
                                    recording,
                                    lazy,
                                    &monotonic_now,
                                    "updates.recovery.lazy.terminal_age",
                                );
                            }
                            lazy_queue.remove(&chat_id);
                            if chat_id == open_chat {
                                stopped_channel = Some(chat_id);
                            }
                        }
                        mono_proto_runtime::rpc::drop_live_transport();
                        break;
                    }
                }
            }
            pull_priority_channels(
                &mut lazy_queue,
                &mut recovery,
                if stopped_channel.is_some() {
                    0
                } else {
                    open_chat
                },
                &lazy_exceptions,
                wall_now(),
            );
            let lazy_reserved = reserved_candidate
                .as_ref()
                .is_some_and(|((_, kind), _)| *kind == ReservedRecovery::Lazy);
            let lazy_batch = if (reserved_candidate.is_none() || lazy_reserved)
                && lazy_retry_due(lazy_retry_at, monotonic_now())
                && (lazy_reserved || !interactive_request_pending(&client))
                && !needs_difference
            {
                take_lazy_batch(
                    &mut lazy_queue,
                    |chat_id| {
                        mono_proto_types::peers::usable_cached_peer(&peers, chat_id).is_some()
                    },
                    LAZY_CHANNEL_BATCH,
                )
            } else {
                Vec::new()
            };
            if !lazy_batch.is_empty() {
                if let Some(((candidate, ReservedRecovery::Lazy), ref identity)) =
                    reserved_candidate
                {
                    let d = client.data.lock();
                    if due_lazy_candidate(&d, monotonic_now()) != Some(candidate)
                        || (
                            d.user_id,
                            d.home_dc,
                            &d.home_auth_key,
                            d.journal.account_generation,
                        ) != (identity.0, identity.1, &identity.2, identity.3)
                    {
                        return Err(expired_session_lease());
                    }
                    if lazy_batch.iter().any(|id| {
                        !d.lazy_channel_recovery.contains(id)
                            || *id == d.last_history_chat_id
                            || d.lazy_sync_exceptions.contains(id)
                            || mono_proto_types::peers::usable_cached_peer(&d.peers, *id).is_none()
                    }) {
                        return Err(expired_session_lease());
                    }
                }
                let _span = mono_proto_media::perf::span("updates.lazy_channels");
                let result = {
                    let _protected = if lazy_reserved {
                        ProtectedRecovery::grant_inner(&client, true)?
                    } else {
                        None
                    };
                    if lazy_reserved {
                        client
                            .data
                            .lock()
                            .lazy_reservation_age
                            .observe(None, monotonic_now());
                    }
                    trace_update_stage("channel dialog previews", || {
                        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
                            drain_lazy(
                                &mut io.snapshot,
                                api_id,
                                &mut peers,
                                &mut media,
                                &channel_pts,
                                &lazy_batch,
                            )
                        })
                    })
                };
                match result {
                    Ok(page) => {
                        if recording.is_some() {
                            for id in lazy_batch.iter().filter(|id| !page.unresolved.contains(id)) {
                                let started = client.data.lock().recovery_ages.lazy.remove(id);
                                RecoveryAges::finish(
                                    recording,
                                    started,
                                    &monotonic_now,
                                    "updates.recovery.lazy.completed_age",
                                );
                            }
                        }
                        lazy_retry_at = Some(lazy_retry_deadline(monotonic_now(), None));
                        restore_lazy_batch(&mut lazy_queue, &page.unresolved);
                        events.extend(lazy_dialog_events(page.chats));
                    }
                    Err(err) => {
                        let plan = plan_lazy_failure(is_unrecoverable_session(&err));
                        if !plan.restore {
                            return Err(err);
                        }
                        if !terminal_channel_error(&err) {
                            restore_lazy_batch(&mut lazy_queue, &lazy_batch);
                        } else if recording.is_some() {
                            for id in &lazy_batch {
                                let started = client.data.lock().recovery_ages.lazy.remove(id);
                                RecoveryAges::finish(
                                    recording,
                                    started,
                                    &monotonic_now,
                                    "updates.recovery.lazy.terminal_age",
                                );
                            }
                        }
                        lazy_retry_at = Some(lazy_retry_deadline(monotonic_now(), Some(&err)));
                        if plan.drop_transport {
                            mono_proto_runtime::rpc::drop_live_transport();
                        }
                    }
                }
            }
            let admitted_push_messages = filter_update_events(
                &mut events,
                &mut seen_messages,
                |index| {
                    unsolicited_messages
                        .get(&index)
                        .copied()
                        .unwrap_or(UpdatePacketOrigin::Unspecified)
                },
                |index, event| {
                    if let Some(page) = &mut gap_page
                        && page.events.contains(&index)
                        && is_durable(event)
                    {
                        page.contributes = true;
                    }
                },
            );
            Ok((
                events,
                Some(AppliedDrain {
                    sync,
                    peers,
                    before_peers,
                    media,
                    before_media,
                    channel_pts,
                    before_channel_pts,
                    recovery,
                    before_recovery,
                    seen_messages,
                    before_seen_messages,
                    admitted_push_messages,
                    lazy_queue,
                    lazy_retry_at,
                    stopped_channel,
                    cursor: Some(live),
                    gap_page,
                }),
            ))
        })
    });
    let (mut events, applied) = match drained {
        Ok(pair) => {
            if io.mux.as_ref().is_some_and(|mux| mux.is_dead())
                && let Some(dead_mux) = io.mux.take()
            {
                dead_mux.shutdown();
            }
            if io.mux.is_none() {
                if let Some(t) = slot {
                    if user_id.is_some()
                        && !t.endpoint.starts_with("127.0.0.1:")
                        && !t.endpoint.starts_with("[::1]:")
                    {
                        match mono_proto_runtime::rpc::SessionMux::try_from_live(t, &io.snapshot) {
                            Ok(mux) => io.mux = Some(mux),
                            Err(restored) => io.transport = *restored,
                        }
                    } else {
                        io.transport = Some(t);
                    }
                }
            }
            pair
        }
        Err(err) => {
            let temporary = expire_temporary_lane(&client, &mut io, &err);
            io.transport = None;
            if (io.mux.as_ref().is_some_and(|m| m.is_dead())
                || mono_proto_runtime::rpc::is_transport_error(&err))
                && let Some(dead_mux) = io.mux.take()
            {
                dead_mux.shutdown();
            }
            drop(io);
            drop(gate);
            if received_channel_wait {
                persist_flood_wait_sync(&client, session_id)?;
            }
            if temporary {
                return Err(temporary_key_retry_error());
            }
            if mark_lane_session_dead(&client, session_id, &err) {
                let _ = persist_updates_data(&client, session_id);
            }
            return Err(err);
        }
    };
    let new_session = mono_proto_runtime::rpc::take_new_session_metadata();
    let Some(mut applied) = applied else {
        drop(io);
        drop(gate);
        if let Some(metadata) = new_session {
            {
                let mut d = client.data.lock();
                if d.home_dc == home_dc
                    && d.home_auth_key == home_auth
                    && session_lease_valid(&d, session_id)
                {
                    d.new_session = Some(metadata);
                    d.persist_epoch = d.persist_epoch.saturating_add(1);
                }
            }
            schedule_persist(&client, session_id);
        }
        return Ok(UpdateDrainDto {
            live_events: events,
            ..Default::default()
        });
    };
    let persist_needed;
    let cache_dirty;
    let mut journal_batch = None;
    let mut journal_generation = 0;
    let mut traced_admission = None;
    let sync_event;
    let catch_up_completed_at;
    {
        let mut d = client.data.lock();
        // A completed old-account poll must not repopulate state after logout
        // or authorization migration on the main lane.
        if d.user_id != user_id
            || d.home_dc != home_dc
            || d.home_auth_key != home_auth
            || !session_lease_valid(&d, session_id)
        {
            io.transport = None;
            return Err(expired_session_lease());
        }
        if applied
            .recovery
            .iter()
            .any(|entry| entry.watching && entry.chat_id != d.last_history_chat_id)
        {
            applied
                .recovery
                .retain(|entry| !entry.watching || entry.chat_id == d.last_history_chat_id);
        }
        let current_catch_up = io
            .transport
            .as_ref()
            .and_then(|transport| transport.updates_caught_up_at)
            .or_else(|| io.mux.as_ref().and_then(|mux| mux.updates_caught_up_at()));
        let is_syncing_now = catch_up_active(
            current_catch_up.is_some(),
            visible_gap_recovery_pending(
                &applied.recovery,
                d.last_history_chat_id,
                &d.lazy_sync_exceptions,
                d.lazy_channel_updates,
            ),
            false,
        );
        catch_up_completed_at = current_catch_up.filter(|&completed_at| {
            previous_catch_up == Some(completed_at)
                && previous.is_some()
                && new_session.is_none()
                && !d.is_syncing
                && !applied.sync.started
                && !is_syncing_now
                && io.pending_push.is_empty()
        });
        let peers_changed = crate::access::commit_cow_field(
            &mut d.peers,
            &applied.before_peers,
            applied.peers,
            merge_changed_entries,
        );
        let media_changed = crate::access::commit_cow_field(
            &mut d.media,
            &applied.before_media,
            applied.media,
            merge_changed_entries,
        );
        let next_cursor = prefer_newer_cursor(d.updates.clone(), applied.cursor);
        sync_event = applied.sync.finish(&mut d.is_syncing, is_syncing_now);
        let durable_events: Vec<UpdateEventDto>;
        (durable_events, events) = std::mem::take(&mut events)
            .into_iter()
            .partition(is_durable);
        if !durable_events.is_empty() {
            let channel_pts_after: Vec<(i64, i32)> = applied
                .channel_pts
                .iter()
                .filter(|(chat, pts)| d.channel_pts.get(*chat) != Some(*pts))
                .map(|(chat, pts)| (*chat, *pts))
                .collect();
            let journal = std::sync::Arc::make_mut(&mut d.journal);
            journal_generation = journal.account_generation;
            journal_batch =
                Some(journal.push(durable_events, next_cursor.clone(), channel_pts_after));
        }
        if let (Some(page), Some(scope)) = (applied.gap_page, gap_scope)
            && let Some(trace) = d.global_gap_trace(Some(scope))
            && let Some((_, started)) = trace.observation
        {
            if let Some(terminal_at) = page.terminal_at {
                scope.record(
                    "updates.global_gap.to_terminal_difference",
                    started,
                    terminal_at,
                );
                trace.observation = None;
            }
            if let Some(batch) = journal_batch.as_ref().filter(|_| page.contributes) {
                if trace.admit(batch.batch_id, started, monotonic_now()) {
                    traced_admission = Some(scope);
                }
            } else if page.events.is_empty() {
                scope.count("updates.global_gap.empty_page");
            } else {
                scope.count("updates.global_gap.page_without_durable_events");
            }
        }
        let channel_pts_changed = !applied.channel_pts.ptr_eq(&applied.before_channel_pts)
            && d.channel_pts != applied.channel_pts;
        let recovery_changed = !applied.recovery.ptr_eq(&applied.before_recovery)
            && d.channel_recovery != applied.recovery;
        let seen_changed = !applied.seen_messages.ptr_eq(&applied.before_seen_messages)
            && d.seen_messages != applied.seen_messages;
        persist_needed = journal_batch.is_some()
            || new_session.is_some()
            || peers_changed
            || media_changed
            || channel_pts_changed
            || recovery_changed
            || seen_changed
            || next_cursor != d.updates;
        if persist_needed {
            d.persist_epoch = d.persist_epoch.saturating_add(1);
        }
        if peers_changed || media_changed {
            d.cache_epoch = d.cache_epoch.saturating_add(1);
        }
        cache_dirty = d.cache_epoch != d.persisted_cache_epoch || !d.has_persisted_cache;
        d.updates = next_cursor;
        if channel_pts_changed {
            d.channel_pts = applied.channel_pts;
        }
        if !d.recovery_ages.channel.is_empty() {
            let pending: HashSet<_> = applied
                .recovery
                .iter()
                .filter(|entry| !entry.watching)
                .map(|entry| entry.chat_id)
                .collect();
            d.recovery_ages.channel.retain(|id, _| pending.contains(id));
        }
        if !d.recovery_ages.lazy.is_empty() {
            d.recovery_ages
                .lazy
                .retain(|id, _| applied.lazy_queue.contains(id));
        }
        if recovery_changed {
            d.channel_recovery = applied.recovery;
        }
        if seen_changed {
            d.seen_messages = applied.seen_messages;
        }
        d.lazy_channel_recovery = applied.lazy_queue;
        d.lazy_retry_at = applied.lazy_retry_at;
        if applied.stopped_channel == Some(d.last_history_chat_id) {
            d.last_history_chat_id = 0;
        }
        if new_session.is_some() {
            d.new_session = new_session.clone();
        }
        d.updates_started = true;
        // The updates lane can receive a fresher server salt/time correction.
        // Feed it back to the home lane on the next RPC instead of repeatedly
        // restoring stale values from the previous main-lane snapshot.
        if io.snapshot.dc_id == d.home_dc && io.snapshot.auth_key == d.home_auth_key {
            d.home_salt = io.snapshot.server_salt;
            d.home_time_offset = io.snapshot.time_offset_micros;
            if io.temp_expires_at == 0 && io.perm_key.is_none() {
                d.home_snapshot = io.snapshot.clone();
            } else {
                d.home_snapshot.server_salt = io.snapshot.server_salt;
                d.home_snapshot.time_offset_micros = io.snapshot.time_offset_micros;
            }
        }
    }
    drop(io);
    drop(gate);
    schedule_file_cleanup(&client);
    if let Some(event) = sync_event {
        events.push(event);
    }
    let Some(batch) = journal_batch else {
        if received_channel_wait {
            mono_proto_media::perf::span("updates.flood_wait.persist")
                .with(|| persist_flood_wait_sync(&client, session_id))?;
        } else if persist_needed {
            mono_proto_media::perf::count("updates.persist");
            schedule_persist(&client, session_id);
        }
        return Ok(UpdateDrainDto {
            live_events: events,
            ..Default::default()
        });
    };
    mono_proto_media::perf::count("updates.persist");
    mono_proto_media::perf::span("updates.journal.persist")
        .with(|| {
            trace_update_stage("persist update journal", || {
                persist_update_journal_sync(&client, session_id)
            })
        })
        .inspect_err(|_| {
            if let Some(scope) = traced_admission
                && client.data.lock().global_gap_scope() == Some(scope)
            {
                scope.count("updates.global_gap.admission_save_failed");
            }
        })?;
    if cache_dirty {
        schedule_persist(&client, session_id);
    }
    let (admitted_push_messages, admitted_push_timing) = {
        let mut d = client.data.lock();
        let mut evidence = Vec::new();
        let mut timing = Vec::new();
        // An account reset or concurrent acknowledgement can retire this
        // batch before the synchronous save. Do not attest to a retired batch.
        if !applied.admitted_push_messages.is_empty()
            && d.journal.account_generation == journal_generation
            && session_lease_valid(&d, session_id)
            && d.journal
                .batches
                .iter()
                .any(|b| b.batch_id == batch.batch_id)
        {
            for push in applied.admitted_push_messages {
                let message = AdmittedPushMessageDto {
                    account_generation: journal_generation,
                    batch_id: batch.batch_id,
                    chat_id: push.chat_id,
                    message_id: push.message_id,
                };
                evidence.push(message);
                if let Some(first_observed_at) = push.first_observed_at {
                    timing.push(AdmittedPushTiming {
                        message,
                        forum_topic_hint: push.forum_topic_hint,
                        first_observed_at,
                        sent_at_unix_seconds: push.sent_at_unix_seconds,
                    });
                }
            }
        }
        std::sync::Arc::make_mut(&mut d.journal).mark_delivered(batch.batch_id);
        (evidence, timing)
    };
    Ok(UpdateDrainDto {
        batches: vec![batch_dto(journal_generation, &batch)],
        live_events: events,
        replay_required: false,
        admitted_push_messages,
        admitted_push_timing,
        catch_up_completed_at,
    })
}

/// Refresh the exact channel dialog previews used by lazy update recovery.
/// A preview does not advance the applied channel checkpoints.
pub fn refresh_channel_dialogs(
    handle: u64,
    peers: &[i64],
) -> Result<Vec<crate::ChatDto>, MtprotoError> {
    let requested: Vec<_> = peers
        .iter()
        .copied()
        .filter(|id| *id < chat_id_for_channel(0) && *id != i64::MIN)
        .collect();
    refresh_dialog_rows(handle, &requested)
}

/// Re-read only the requested catalog rows without advancing update checkpoints.
pub fn refresh_dialog_rows(
    handle: u64,
    peers: &[i64],
) -> Result<Vec<crate::ChatDto>, MtprotoError> {
    let requested: Vec<_> = peers
        .iter()
        .copied()
        .filter(|id| ![0, chat_id_for_channel(0), i64::MIN].contains(id))
        .collect();
    if requested.is_empty() {
        return Ok(Vec::new());
    }
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                updates_rpc::drain_lazy_channels(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    &state.channel_pts,
                    &requested,
                )
                .map(|mut page| {
                    page.chats.retain(|chat| requested.contains(&chat.id));
                    page.chats
                })
            })
        })
    })
}

pub fn get_updates_state(handle: u64) -> Result<UpdatesStateDto, MtprotoError> {
    with_read_lane(handle, |state| {
        let cursor = call_with_migrate(state, |state| {
            updates_rpc::get_updates_state(&mut state.snapshot, state.api_id)
        })?;
        // Reading the server head is not applying its updates. Advancing the
        // recovery cursor here would skip messages on the next getDifference.
        Ok(cursor)
    })
}
