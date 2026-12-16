use mono_proto_runtime::scheduler;
use mono_proto_session::Snapshot;
use mono_proto_types::MtprotoError;
use parking_lot::Mutex;

/// Main RPCs and updates share one TCP and one sequence-number space.
/// Additional main sessions require explicit server permission (tmp_sessions).
pub struct SessionIo {
    pub pending_push: mono_proto_storage::update_buffer::PushBuffer,
    pub snapshot: Snapshot,
    pub transport: Option<mono_proto_runtime::rpc::LiveTransport>,
    pub mux: Option<mono_proto_runtime::rpc::SessionMux>,
    /// Unix time when this lane's temporary auth key expires. Zero means none.
    pub temp_expires_at: i32,
    /// Key this lane's temp key was bound from. Not the key on the wire.
    pub perm_key: Option<Vec<u8>>,
}

/// A session plus the gate that decides which request class gets it next.
pub struct Lane {
    pub gate: scheduler::LaneGate,
    pub io: Mutex<SessionIo>,
}

pub struct LaneLease<'a> {
    pub _gate: scheduler::LaneGuard<'a>,
    pub io: parking_lot::MutexGuard<'a, SessionIo>,
}

impl std::ops::Deref for LaneLease<'_> {
    type Target = SessionIo;
    fn deref(&self) -> &SessionIo {
        &self.io
    }
}

impl std::ops::DerefMut for LaneLease<'_> {
    fn deref_mut(&mut self) -> &mut SessionIo {
        &mut self.io
    }
}

impl Lane {
    pub fn new(io: SessionIo) -> Self {
        Self {
            gate: scheduler::LaneGate::new(),
            io: Mutex::new(io),
        }
    }

    pub fn try_lease(&self, class: scheduler::RequestClass) -> Option<LaneLease<'_>> {
        let gate = self.gate.try_acquire(class)?;
        Some(LaneLease {
            _gate: gate,
            io: self.io.lock(),
        })
    }

    pub fn lease(&self, class: scheduler::RequestClass) -> Result<LaneLease<'_>, MtprotoError> {
        let gate = self.gate.acquire(class)?;
        Ok(LaneLease {
            _gate: gate,
            io: self.io.lock(),
        })
    }
}

pub fn lock_request_lane<'a>(
    lane: &'a Mutex<SessionIo>,
    op: &'static str,
) -> Result<parking_lot::MutexGuard<'a, SessionIo>, MtprotoError> {
    let wait = mono_proto_media::perf::span(op);
    loop {
        mono_proto_runtime::request_control::check()
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        if let Some(guard) = lane.try_lock_for(std::time::Duration::from_millis(50)) {
            mono_proto_runtime::request_control::check()
                .map_err(|e| MtprotoError::Message(e.to_string()))?;
            drop(wait);
            return Ok(guard);
        }
    }
}

use crate::client::Client;
use mono_proto_transport::Connection;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Maximum in-session file pipeline; thumbnails and background work use less.
pub use mono_proto_runtime::transfer_policy::DEFAULT_PIPELINE_PARTS;

pub use mono_proto_runtime::transfer_policy::MAX_PIPELINE_PARTS;

pub fn pipeline_parts() -> usize {
    mono_proto_runtime::transfer_policy::current().pipeline_parts()
}

pub fn set_pipeline_parts(parts: usize) {
    let parts = parts.clamp(1, MAX_PIPELINE_PARTS);
    mono_proto_runtime::transfer_policy::default_policy().assign_pipeline_parts(parts);
    crate::registry::visit_policies(|policy| policy.follow_pipeline_parts(parts));
}

/// Read-lane lease; the class is resolved through `scheduler::family`.
pub fn acquire_read_lane(client: &Client) -> Result<LaneLease<'_>, MtprotoError> {
    let class = scheduler::current_class();
    debug_assert_eq!(scheduler::family(class), scheduler::LaneFamily::Read);
    match scheduler::family(class) {
        scheduler::LaneFamily::Read => acquire_lane_family(
            scheduler::read_lane_order(),
            class,
            "lane_wait.read",
            "read_lane_wait",
            |index| &client.rpc[index],
        ),
        scheduler::LaneFamily::Media => Err(MtprotoError::Message(
            "media class on the read family".into(),
        )),
    }
}

pub fn lock_media_lane(client: &Client) -> Result<LaneLease<'_>, MtprotoError> {
    let class = scheduler::current_class();
    match scheduler::family(class) {
        scheduler::LaneFamily::Media => {
            let cap = client.policy.account_media_lanes();
            let _request_wake = client.media_gate.register_request_wake();
            let waiter = client.media_gate.enqueue(class)?;
            loop {
                let generation = client.media_gate.generation();
                mono_proto_runtime::request_control::check()
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                if !waiter.is_next() {
                    waiter.wait_generation(generation);
                    continue;
                }
                let open = client.media_open.load(Ordering::Acquire).min(cap);
                for lane in client.media.iter().take(open) {
                    if let Some(lease) = lane.try_lease(class) {
                        return Ok(lease);
                    }
                }
                if open < cap {
                    let _ = client.media_open.compare_exchange(
                        open,
                        open + 1,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    continue;
                }
                waiter.wait_generation(generation);
            }
        }
        scheduler::LaneFamily::Read => Err(MtprotoError::Message(
            "read class on the media family".into(),
        )),
    }
}

pub fn close_idle_file_transports(client: &Client, now: std::time::Instant) -> bool {
    let mut pending = false;
    let mut close = |lane: &Mutex<SessionIo>| {
        let Some(mut io) = lane.try_lock() else {
            pending = true;
            return;
        };
        if let Some(transport) = io.transport.as_ref() {
            if now.saturating_duration_since(transport.last_io)
                >= mono_proto_runtime::transfer_window::DOWNLOAD_SESSION_IDLE
            {
                if let Some(mut transport) = io.transport.take() {
                    let _ = transport.conn.close();
                }
            } else {
                pending = true;
            }
        }
    };
    for lane in &client.media {
        close(&lane.io);
    }
    for lane in &client.upload {
        close(&lane.io);
    }
    if !pending {
        client.media_open.store(1, Ordering::Release);
    }
    pending
}

pub struct UploadLaneLease<'a> {
    guard: parking_lot::MutexGuard<'a, SessionIo>,
    wake: &'a scheduler::WakeSignal,
}

impl std::ops::Deref for UploadLaneLease<'_> {
    type Target = SessionIo;
    fn deref(&self) -> &SessionIo {
        &self.guard
    }
}

impl std::ops::DerefMut for UploadLaneLease<'_> {
    fn deref_mut(&mut self) -> &mut SessionIo {
        &mut self.guard
    }
}

impl Drop for UploadLaneLease<'_> {
    fn drop(&mut self) {
        self.wake.notify_all();
    }
}

#[cfg(test)]
pub fn lock_upload_lane(
    client: &Client,
    pfs: bool,
) -> Result<UploadLaneLease<'_>, MtprotoError> {
    lock_upload_lane_checked(client, pfs, || Ok(()))
}

pub fn lock_upload_lane_checked(
    client: &Client,
    pfs: bool,
    check: impl Fn() -> Result<(), MtprotoError>,
) -> Result<UploadLaneLease<'_>, MtprotoError> {
    let _request_wake = client.upload_wake.register_request_wake();
    loop {
        let generation = client.upload_wake.generation();
        check()?;
        mono_proto_runtime::request_control::check()
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        client
            .connections
            .wait(std::time::Duration::ZERO)
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        for lane in &client.upload {
            if let Some(guard) = lane.io.try_lock()
                && guard.perm_key.is_some()
                && crate::bind_temp::temp_key_valid(&guard.snapshot, guard.temp_expires_at)
            {
                mono_proto_runtime::request_control::check()
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                client
                    .connections
                    .wait(std::time::Duration::ZERO)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                return Ok(UploadLaneLease {
                    guard,
                    wake: &client.upload_wake,
                });
            }
        }
        for (index, lane) in client.upload.iter().enumerate() {
            if (pfs || index == 0)
                && let Some(guard) = lane.io.try_lock()
            {
                mono_proto_runtime::request_control::check()
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                client
                    .connections
                    .wait(std::time::Duration::ZERO)
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                return Ok(UploadLaneLease {
                    guard,
                    wake: &client.upload_wake,
                });
            }
        }
        client
            .upload_wake
            .wait_for(generation, std::time::Duration::from_millis(50));
    }
}

pub fn schedule_file_cleanup(client: &Arc<Client>) {
    if client.file_cleanup_running.swap(true, Ordering::AcqRel) {
        return;
    }
    let weak = Arc::downgrade(client);
    let spawned = std::thread::Builder::new()
        .name("mtproto-maintenance".into())
        .spawn(move || {
            let ack_due = std::time::Instant::now() + mono_proto_runtime::rpc::ACK_DELAY;
            loop {
                let Some(client) = weak.upgrade() else {
                    break;
                };
                if client
                    .connections
                    .wait(mono_proto_runtime::transfer_window::DOWNLOAD_SESSION_IDLE)
                    .is_err()
                {
                    client.file_cleanup_running.store(false, Ordering::Release);
                    break;
                }
                let now = std::time::Instant::now();
                let files_pending = close_idle_file_transports(&client, now);
                if flush_idle_main_acks(&client, now, ack_due) || files_pending {
                    continue;
                }
                client.file_cleanup_running.store(false, Ordering::Release);
                // A transfer may have finished while the worker cleared its flag.
                if (close_idle_file_transports(&client, std::time::Instant::now())
                    || flush_idle_main_acks(&client, std::time::Instant::now(), ack_due))
                    && !client.file_cleanup_running.swap(true, Ordering::AcqRel)
                {
                    continue;
                }
                break;
            }
        });
    if spawned.is_err() {
        client.file_cleanup_running.store(false, Ordering::Release);
    }
}

pub fn flush_idle_main_acks(
    client: &Client,
    now: std::time::Instant,
    due: std::time::Instant,
) -> bool {
    let Some(_gate) = client
        .main_gate
        .try_acquire(scheduler::RequestClass::BackgroundRead)
    else {
        return true;
    };
    let Some(mut io) = client.main.try_lock() else {
        return true;
    };
    if io.snapshot.pending_acknowledgements.is_empty() || io.transport.is_none() {
        return false;
    }
    if now < due {
        return true;
    }
    let mut transport = io.transport.take().unwrap();
    if mono_proto_runtime::tcp::with_connection_control(&client.connections, || {
        mono_proto_runtime::rpc::flush_pending_acks(&mut io.snapshot, &mut transport)
    })
    .is_ok()
    {
        io.transport = Some(transport);
    }
    false
}

/// Second file TCP if a lane is free. The held first lease makes that gate
/// busy, so this never returns the same lane. Caller must bind a separate temp key.
pub fn try_lock_second_media_lane(client: &Client) -> Option<LaneLease<'_>> {
    let class = scheduler::current_class();
    if scheduler::family(class) != scheduler::LaneFamily::Media {
        return None;
    }
    let _admission = client.media_gate.try_acquire(class)?;
    for index in 0..client.policy.account_media_lanes() {
        if let Some(lease) = client
            .media
            .get(index)
            .and_then(|lane| lane.try_lease(class))
        {
            return Some(lease);
        }
    }
    None
}

use mono_proto_runtime::transfer_policy::VISIBLE_TRANSFER_WAITERS;

pub fn visible_transfer_waiters() -> usize {
    VISIBLE_TRANSFER_WAITERS.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(any(test, feature = "test-support"))]
pub fn set_visible_transfer_waiters_for_test(count: usize) {
    VISIBLE_TRANSFER_WAITERS.store(count, std::sync::atomic::Ordering::Release);
}

struct VisibleWaitGuard(bool);

impl Drop for VisibleWaitGuard {
    fn drop(&mut self) {
        if self.0 {
            VISIBLE_TRANSFER_WAITERS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
}

pub fn acquire_lane_family<'a>(
    order: impl Iterator<Item = usize> + Clone,
    class: scheduler::RequestClass,
    span: &'static str,
    wait_counter: &'static str,
    lane_at: impl Fn(usize) -> &'a Lane,
) -> Result<LaneLease<'a>, MtprotoError> {
    let _visible = if class == scheduler::RequestClass::InteractiveMedia {
        VISIBLE_TRANSFER_WAITERS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        VisibleWaitGuard(true)
    } else {
        VisibleWaitGuard(false)
    };
    let wait = mono_proto_media::perf::span(span);
    let family_wait = scheduler::LaneFamilyWait::for_current_request();
    let mut waiters = Vec::new();
    for index in order.clone() {
        let lane = lane_at(index);
        waiters.push((lane, lane.gate.enqueue_for_family(class, &family_wait)?));
    }
    if waiters.is_empty() {
        return Err(MtprotoError::Message("no authorized request lane".into()));
    }
    let mut counted = false;
    loop {
        let generation = family_wait.generation();
        mono_proto_runtime::request_control::check()
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        if let Some(promoted) = mono_proto_runtime::request_control::promoted_class() {
            for (_, waiter) in &waiters {
                waiter.promote(promoted);
            }
        }
        for (lane, waiter) in &waiters {
            if let Some(gate) = waiter.try_acquire() {
                let lease = LaneLease {
                    _gate: gate,
                    io: lane.io.lock(),
                };
                drop(wait);
                return Ok(lease);
            }
        }
        if !counted {
            counted = true;
            mono_proto_media::perf::count(wait_counter);
        }
        let aging = waiters
            .iter()
            .filter_map(|(_, waiter)| waiter.next_aging_delay())
            .min();
        family_wait.wait_for_aging(generation, aging);
    }
}
