//! Dispatch policy: which lane family serves a request class, and in what order a
//! freed lane is handed out. The updates lane stays FIFO (it owns `seq`/`pts`).
//! https://core.telegram.org/api/invoking

use std::collections::VecDeque;
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};

use crate::MtprotoError;

pub use crate::request_class::{
    LaneFamily, RequestClass, current_class, family, set_current_class, with_class,
};

/// Home-DC forks (`invokeWithoutUpdates`) so one read never blocks another.
/// Only used when the server grants extra main sessions; see
/// [`extra_main_sessions`].
pub const READ_LANES: usize = 2;

pub const UPLOAD_LANES: usize = 4;

/// Most parallel main sessions we will ever open on one non-media DC.
pub const MAX_MAIN_SESSIONS: i32 = 8;

/// Serializes tests that change unbound policy defaults.
#[cfg(any(test, feature = "test-support"))]
pub static ALLOWANCE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Records the server's permission for parallel main sessions.
///
/// A non-media DC detects parallel requests from two TCP connections of the same
/// authorization and answers `406 AUTH_KEY_DUPLICATED`, which **invalidates** the
/// authorization. `tmp_sessions` absent or ≤1 therefore means: a single main
/// session. Dedicated file-transfer sessions on media DCs are exempt.
/// <https://core.telegram.org/api/errors#406-not-acceptable>
pub fn set_main_session_allowance(tmp_sessions: Option<i32>) -> i32 {
    let allowance = tmp_sessions.unwrap_or(1).clamp(1, MAX_MAIN_SESSIONS);
    crate::transfer_policy::current()
        .main_session_allowance
        .store(allowance, std::sync::atomic::Ordering::Relaxed);
    allowance
}

/// Parallel main sessions the server allows; unknown counts as the safe single one.
pub fn main_session_allowance() -> i32 {
    match crate::transfer_policy::current()
        .main_session_allowance
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        known if known >= 1 => known,
        _ => 1,
    }
}

pub fn main_session_allowance_known() -> bool {
    crate::transfer_policy::current()
        .main_session_allowance
        .load(std::sync::atomic::Ordering::Relaxed)
        >= 1
}

/// Records how many extra home sessions have a bound temporary key.
///
/// A server allowance alone does not authorize reusing the permanent key.
/// https://core.telegram.org/api/datacenter#parallel-sessions
pub fn set_bound_extra_sessions(count: usize) {
    crate::transfer_policy::current()
        .bound_extra_sessions
        .store(count.min(READ_LANES), std::sync::atomic::Ordering::Relaxed);
}

/// Extra main sessions that may be used. Stays zero until a temp key is bound.
pub fn extra_main_sessions() -> usize {
    let bound = crate::transfer_policy::current()
        .bound_extra_sessions
        .load(std::sync::atomic::Ordering::Relaxed);
    if bound == 0 {
        return 0;
    }
    let extras = usize::try_from(main_session_allowance().saturating_sub(1)).unwrap_or(0);
    bound.min(extras).min(READ_LANES)
}

/// Home-DC read lanes the current allowance pays for.
pub fn read_lanes() -> usize {
    READ_LANES.min(extra_main_sessions())
}

/// Lanes are allocated up front; only `active_media_lanes()` are used.
pub use crate::transfer_policy::{DEFAULT_MEDIA_LANES, MAX_MEDIA_LANES};

pub fn active_media_lanes() -> usize {
    crate::transfer_policy::current().media_lanes()
}

/// Runtime knob for the "Faster downloads" setting; applies to the next acquisition.
pub fn set_active_media_lanes(lanes: usize) {
    let lanes = lanes.clamp(1, MAX_MEDIA_LANES);
    crate::transfer_policy::default_policy().assign_media_lanes(lanes);
}

/// Read-lane acquisition order (sibling last). Concrete type so callers can clone it.
pub fn read_lane_order() -> std::iter::Rev<std::ops::Range<usize>> {
    (0..read_lanes()).rev()
}

/// Media-lane acquisition order over the *active* lanes. The gate decides who gets a
/// freed lane.
pub fn media_lane_order() -> std::ops::Range<usize> {
    0..active_media_lanes()
}

/// Priority gate for one lane, used by the read and media families.
///
/// Waiters are admitted by class priority, FIFO inside a class.
pub struct LaneGate {
    queue: Arc<GateQueue>,
    clock: Arc<dyn SchedulerClock>,
}

#[derive(Default)]
pub(crate) struct GateQueue {
    state: Mutex<GateState>,
    wake: Condvar,
}

impl GateQueue {
    pub(crate) fn request_changed(&self) {
        // Synchronize with the check immediately before sleeping.
        let mut state = self.state.lock();
        state.request_generation = state.request_generation.wrapping_add(1);
        self.wake.notify_all();
    }
}

/// Reusable condvar signal integrated with `request_control` cancellations.
#[derive(Default)]
pub struct WakeSignal {
    queue: Arc<GateQueue>,
}

impl WakeSignal {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn generation(&self) -> u64 {
        self.queue.state.lock().request_generation
    }

    pub fn notify_all(&self) {
        self.queue.request_changed();
    }

    pub fn wait_for(&self, generation: u64, timeout: Duration) -> bool {
        !self
            .queue
            .wake
            .wait_while_for(
                &mut self.queue.state.lock(),
                |state| state.request_generation == generation,
                timeout,
            )
            .timed_out()
    }

    pub fn register_request_wake(&self) -> Option<crate::request_control::GateWakeRegistration> {
        crate::request_control::wake_gate_on_request_change(&self.queue)
    }
}

/// Shared wake for one acquisition that can use any of several lane gates.
pub struct LaneFamilyWait {
    signal: Arc<GateQueue>,
    _request_wake: Option<crate::request_control::GateWakeRegistration>,
}

impl LaneFamilyWait {
    pub fn for_current_request() -> Self {
        let signal = Arc::new(GateQueue::default());
        let request_wake = crate::request_control::wake_gate_on_request_change(&signal);
        Self {
            signal,
            _request_wake: request_wake,
        }
    }

    /// Read before checking request state and probing the lanes.
    pub fn generation(&self) -> u64 {
        self.signal.state.lock().request_generation
    }

    pub fn wait(&self, generation: u64) {
        self.wait_for_aging(generation, Some(Duration::from_millis(AGING_INTERVAL_MS)));
    }

    #[cfg(test)]
    fn wait_for(&self, generation: u64, timeout: Duration) -> bool {
        !self
            .signal
            .wake
            .wait_while_for(
                &mut self.signal.state.lock(),
                |state| state.request_generation == generation,
                timeout,
            )
            .timed_out()
    }

    pub fn wait_for_aging(&self, generation: u64, aging_timeout: Option<Duration>) {
        let mut state = self.signal.state.lock();
        if state.request_generation != generation {
            return;
        }
        if let Some(timeout) = aging_timeout {
            let _ = self.signal.wake.wait_while_for(
                &mut state,
                |s| s.request_generation == generation,
                timeout.max(Duration::from_millis(1)),
            );
        } else {
            self.signal
                .wake
                .wait_while(&mut state, |s| s.request_generation == generation);
        }
    }
}

pub trait SchedulerClock: Send + Sync {
    fn now_ms(&self) -> u64;
}

pub struct SystemSchedulerClock {
    origin: std::time::Instant,
}

impl Default for SystemSchedulerClock {
    fn default() -> Self {
        Self {
            origin: std::time::Instant::now(),
        }
    }
}

impl SchedulerClock for SystemSchedulerClock {
    fn now_ms(&self) -> u64 {
        self.origin.elapsed().as_millis() as u64
    }
}

pub const MAX_LANE_WAITERS: usize = 256;

const AGING_INTERVAL_MS: u64 = 5_000;

#[derive(Default)]
struct GateState {
    busy: bool,
    waiters: VecDeque<Waiter>,
    next_ticket: u64,
    request_generation: u64,
    parent: Option<Weak<GateQueue>>,
}

impl GateState {
    fn notify_families(&self) {
        // Family probes never hold their signal lock while taking a lane lock.
        for signal in self
            .waiters
            .iter()
            .filter_map(|waiter| waiter.family.as_ref().and_then(Weak::upgrade))
        {
            signal.request_changed();
        }
    }

    fn next_aging_delay(&self, now: u64) -> Option<Duration> {
        let mut earliest_ms: Option<u64> = None;
        for waiter in &self.waiters {
            let max_steps = if waiter.recovery {
                waiter.priority.min(4)
            } else if waiter.priority > 2 {
                waiter.priority.saturating_sub(1).min(4)
            } else {
                0
            };
            if max_steps == 0 {
                continue;
            }
            let elapsed = now.saturating_sub(waiter.queued_at);
            if elapsed >= u64::from(max_steps) * AGING_INTERVAL_MS {
                continue;
            }
            let rem = (AGING_INTERVAL_MS - (elapsed % AGING_INTERVAL_MS)).max(1);
            earliest_ms = Some(match earliest_ms {
                Some(current) => current.min(rem),
                None => rem,
            });
        }
        earliest_ms.map(Duration::from_millis)
    }
}

struct Waiter {
    ticket: u64,
    priority: u8,
    queued_at: u64,
    family: Option<Weak<GateQueue>>,
    recovery: bool,
}

impl Waiter {
    fn order_at(&self, now: u64) -> (u8, u64) {
        let promotion = (now.saturating_sub(self.queued_at) / AGING_INTERVAL_MS).min(4) as u8;
        let priority = if self.recovery {
            self.priority.saturating_sub(promotion)
        } else if self.priority > 2 {
            self.priority.saturating_sub(promotion).max(1)
        } else {
            self.priority
        };
        (priority, self.ticket)
    }
}

/// Holds a lane; releases it (and wakes the best waiter) on drop.
pub struct LaneGuard<'a> {
    gate: &'a LaneGate,
}

pub struct LaneWaiter<'a> {
    gate: &'a LaneGate,
    ticket: u64,
}

impl<'a> LaneWaiter<'a> {
    pub fn try_acquire(&self) -> Option<LaneGuard<'a>> {
        let mut state = self.gate.queue.state.lock();
        let now = self.gate.clock.now_ms();
        let best = state
            .waiters
            .iter()
            .min_by_key(|waiter| waiter.order_at(now));
        if state.busy || !best.is_some_and(|waiter| waiter.ticket == self.ticket) {
            return None;
        }
        state.busy = true;
        state.waiters.retain(|waiter| waiter.ticket != self.ticket);
        Some(LaneGuard { gate: self.gate })
    }

    pub fn is_next(&self) -> bool {
        self.gate
            .queue
            .state
            .lock()
            .waiters
            .iter()
            .min_by_key(|waiter| waiter.order_at(self.gate.clock.now_ms()))
            .is_some_and(|waiter| waiter.ticket == self.ticket)
    }

    pub fn promote(&self, class: RequestClass) {
        self.gate.promote(self.ticket, class);
    }

    pub fn next_aging_delay(&self) -> Option<Duration> {
        let state = self.gate.queue.state.lock();
        state.next_aging_delay(self.gate.clock.now_ms())
    }

    pub fn wait(&self) {
        let generation = self.gate.generation();
        self.wait_generation(generation);
    }

    pub fn wait_generation(&self, generation: u64) {
        let mut state = self.gate.queue.state.lock();
        if state.request_generation != generation {
            return;
        }
        if let Some(timeout) = state.next_aging_delay(self.gate.clock.now_ms()) {
            let _ = self.gate.queue.wake.wait_while_for(
                &mut state,
                |s| s.request_generation == generation,
                timeout,
            );
        } else {
            self.gate
                .queue
                .wake
                .wait_while(&mut state, |s| s.request_generation == generation);
        }
    }

    fn wait_single_lane(&self, request_generation: u64) {
        let mut state = self.gate.queue.state.lock();
        let now = self.gate.clock.now_ms();
        let next = state
            .waiters
            .iter()
            .min_by_key(|waiter| waiter.order_at(now));
        if state.request_generation == request_generation
            && (state.busy || !next.is_some_and(|waiter| waiter.ticket == self.ticket))
        {
            if let Some(timeout) = state.next_aging_delay(now) {
                let _ = self.gate.queue.wake.wait_while_for(
                    &mut state,
                    |s| s.request_generation == request_generation,
                    timeout,
                );
            } else {
                self.gate
                    .queue
                    .wake
                    .wait_while(&mut state, |s| s.request_generation == request_generation);
            }
        }
    }
}

impl Drop for LaneWaiter<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.queue.state.lock();
        let before = state.waiters.len();
        state.waiters.retain(|waiter| waiter.ticket != self.ticket);
        if state.waiters.len() != before {
            state.request_generation = state.request_generation.wrapping_add(1);
            if !state.busy {
                state.notify_families();
            }
        }
        self.gate.queue.wake.notify_all();
    }
}

impl Default for LaneGate {
    fn default() -> Self {
        Self {
            queue: Arc::new(GateQueue::default()),
            clock: Arc::new(SystemSchedulerClock::default()),
        }
    }
}

impl LaneGate {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_parent_gate(&self, parent: &LaneGate) {
        self.queue.state.lock().parent = Some(Arc::downgrade(&parent.queue));
    }

    pub fn generation(&self) -> u64 {
        self.queue.state.lock().request_generation
    }

    pub fn register_request_wake(&self) -> Option<crate::request_control::GateWakeRegistration> {
        crate::request_control::wake_gate_on_request_change(&self.queue)
    }

    pub fn notify(&self) {
        self.queue.request_changed();
    }

    pub fn with_clock(clock: Arc<dyn SchedulerClock>) -> Self {
        Self {
            queue: Arc::new(GateQueue::default()),
            clock,
        }
    }

    pub fn promote(&self, ticket: u64, class: RequestClass) {
        let mut state = self.queue.state.lock();
        if let Some(waiter) = state.waiters.iter_mut().find(|w| w.ticket == ticket)
            && class.priority() < waiter.priority
        {
            waiter.priority = class.priority();
            state.request_generation = state.request_generation.wrapping_add(1);
            if !state.busy {
                state.notify_families();
            }
            self.queue.wake.notify_all();
        }
    }

    pub fn enqueue(&self, class: RequestClass) -> Result<LaneWaiter<'_>, MtprotoError> {
        self.enqueue_with_signal(class, None, false)
    }

    pub fn enqueue_for_family(
        &self,
        class: RequestClass,
        family: &LaneFamilyWait,
    ) -> Result<LaneWaiter<'_>, MtprotoError> {
        self.enqueue_with_signal(class, Some(Arc::downgrade(&family.signal)), false)
    }

    fn enqueue_with_signal(
        &self,
        class: RequestClass,
        family: Option<Weak<GateQueue>>,
        recovery: bool,
    ) -> Result<LaneWaiter<'_>, MtprotoError> {
        let mut state = self.queue.state.lock();
        if state.waiters.len() >= MAX_LANE_WAITERS {
            return Err(MtprotoError::Message(
                "request queue capacity exceeded".into(),
            ));
        }
        let ticket = state.next_ticket;
        state.next_ticket = ticket
            .checked_add(1)
            .ok_or_else(|| MtprotoError::Message("request queue ticket exhausted".into()))?;
        state.waiters.push_back(Waiter {
            ticket,
            priority: class.priority(),
            queued_at: self.clock.now_ms(),
            family,
            recovery,
        });
        self.queue.wake.notify_all();
        Ok(LaneWaiter { gate: self, ticket })
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn waiter_count(&self) -> usize {
        self.queue.state.lock().waiters.len()
    }

    /// Non-blocking admission. Fails when the lane is busy *or* when a higher-priority
    /// waiter is already queued, so a fast path can never jump the queue.
    pub fn try_acquire(&self, class: RequestClass) -> Option<LaneGuard<'_>> {
        let priority = class.priority();
        let mut state = self.queue.state.lock();
        if state.busy
            || state
                .waiters
                .iter()
                .any(|waiter| waiter.order_at(self.clock.now_ms()).0 <= priority)
        {
            return None;
        }
        state.busy = true;
        Some(LaneGuard { gate: self })
    }

    /// Blocks until this request's class holds the lane.
    pub fn acquire(&self, class: RequestClass) -> Result<LaneGuard<'_>, MtprotoError> {
        let waiter = self.enqueue(class)?;
        self.wait_for_admission(waiter, true)
    }

    /// One cancellable recovery turn. It starts at background priority and ages
    /// to write priority after 15 seconds, retaining its original FIFO ticket.
    pub fn acquire_recovery(&self) -> Result<LaneGuard<'_>, MtprotoError> {
        let waiter = self.enqueue_with_signal(RequestClass::BackgroundRead, None, true)?;
        self.wait_for_admission(waiter, false)
    }

    fn wait_for_admission<'a>(
        &'a self,
        waiter: LaneWaiter<'a>,
        allow_promotion: bool,
    ) -> Result<LaneGuard<'a>, MtprotoError> {
        let _request_wake = crate::request_control::wake_gate_on_request_change(&self.queue);
        loop {
            let request_generation = self.queue.state.lock().request_generation;
            crate::request_control::check().map_err(|e| MtprotoError::Message(e.to_string()))?;
            if let Some(promoted) =
                crate::request_control::promoted_class().filter(|_| allow_promotion)
            {
                waiter.promote(promoted);
            }
            if let Some(guard) = waiter.try_acquire() {
                crate::request_control::check()
                    .map_err(|e| MtprotoError::Message(e.to_string()))?;
                return Ok(guard);
            }
            waiter.wait_single_lane(request_generation);
        }
    }
}

impl Drop for LaneGuard<'_> {
    fn drop(&mut self) {
        let parent = {
            let mut state = self.gate.queue.state.lock();
            state.busy = false;
            state.request_generation = state.request_generation.wrapping_add(1);
            state.notify_families();
            state.parent.as_ref().and_then(Weak::upgrade)
        };
        self.gate.queue.wake.notify_all();
        if let Some(parent) = parent {
            parent.request_changed();
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/scheduler_tests.rs"]
mod tests;
