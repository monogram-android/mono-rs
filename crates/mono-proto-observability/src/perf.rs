//! Opt-in netcode timing spans: op names and durations only, never payloads.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use parking_lot::Mutex;
use serde::Serialize;

/// Ring size per op.
const MAX_SAMPLES: usize = 64;

static RECORDING: AtomicU64 = AtomicU64::new(0);

fn epoch() -> &'static Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now)
}

#[derive(Serialize, Clone, Copy)]
pub struct PerfSample {
    pub at_us: u64,
    pub us: u64,
}

#[derive(Serialize, Clone)]
pub struct PerfOp {
    pub op: String,
    pub count: u64,
    pub sum_us: u64,
    pub max_us: u64,
    pub samples: Vec<PerfSample>,
}

static OPS: Mutex<Vec<PerfOp>> = Mutex::new(Vec::new());
static COUNTERS: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
static GAUGES: Mutex<Vec<(&'static str, i64)>> = Mutex::new(Vec::new());

pub fn set_enabled(enabled: bool) {
    let _ops = OPS.lock();
    let _ = RECORDING.try_update(Ordering::Relaxed, Ordering::Relaxed, |state| {
        ((state & 1 != 0) != enabled).then(|| state.wrapping_add(1))
    });
}

pub fn enabled() -> bool {
    recording_epoch().is_some()
}

pub fn recording_epoch() -> Option<u64> {
    let state = RECORDING.load(Ordering::Relaxed);
    (state & 1 != 0).then_some(state)
}

pub fn span(op: &'static str) -> Span {
    if !enabled() {
        return Span {
            op: None,
            start: None,
        };
    }
    Span {
        op: Some(std::borrow::Cow::Borrowed(op)),
        start: Some(Instant::now()),
    }
}

pub fn span_dyn(op: impl FnOnce() -> String) -> Span {
    if !enabled() {
        return Span {
            op: None,
            start: None,
        };
    }
    Span {
        op: Some(std::borrow::Cow::Owned(op())),
        start: Some(Instant::now()),
    }
}

pub fn count(op: &'static str) {
    if !enabled() {
        return;
    }
    bump(op);
}

pub fn count_for_epoch(recording: u64, op: &'static str) {
    let _ops = OPS.lock();
    if recording_epoch() == Some(recording) {
        bump(op);
    }
}

fn bump(op: &str) {
    let mut counters = COUNTERS.lock();
    match counters.iter_mut().find(|(name, _)| name == op) {
        Some((_, value)) => *value += 1,
        None => counters.push((op.to_owned(), 1)),
    }
}

pub fn gauge(op: &'static str, value: i64) {
    if !enabled() {
        return;
    }
    let mut gauges = GAUGES.lock();
    match gauges.iter_mut().find(|(name, _)| *name == op) {
        Some((_, current)) => *current = value,
        None => gauges.push((op, value)),
    }
}

pub fn record(op: &str, micros: u64) {
    let at_us = epoch().elapsed().as_micros() as u64;
    let mut ops = OPS.lock();
    record_into(&mut ops, op, micros, Some(at_us));
}

pub fn record_for_epoch(recording: u64, op: &str, micros: u64) {
    let mut ops = OPS.lock();
    if recording_epoch() != Some(recording) {
        return;
    }
    let at_us = epoch().elapsed().as_micros() as u64;
    record_into(&mut ops, op, micros, Some(at_us));
}

pub fn record_aggregate_for_epoch(recording: u64, op: &str, micros: u64) {
    let mut ops = OPS.lock();
    if recording_epoch() == Some(recording) {
        record_into(&mut ops, op, micros, None);
    }
}

fn record_into(ops: &mut Vec<PerfOp>, op: &str, micros: u64, at_us: Option<u64>) {
    let entry = match ops.iter_mut().find(|entry| entry.op == op) {
        Some(entry) => entry,
        None => {
            ops.push(PerfOp {
                op: op.to_owned(),
                count: 0,
                sum_us: 0,
                max_us: 0,
                samples: Vec::new(),
            });
            ops.last_mut().expect("just pushed")
        }
    };
    entry.count += 1;
    entry.sum_us += micros;
    if micros > entry.max_us {
        entry.max_us = micros;
    }
    if let Some(at_us) = at_us {
        if entry.samples.len() == MAX_SAMPLES {
            entry.samples.remove(0);
        }
        entry.samples.push(PerfSample { at_us, us: micros });
    }
}

#[derive(Serialize)]
struct Snapshot<'a> {
    at_us: u64,
    ops: &'a [PerfOp],
    counters: &'a [(String, u64)],
    gauges: &'a [(&'static str, i64)],
}

/// `reset` clears the table so one dump describes one measurement window.
pub fn snapshot_json(reset: bool) -> String {
    let now_us = epoch().elapsed().as_micros() as u64;
    let ops = std::mem::take(&mut *OPS.lock());
    let counters = std::mem::take(&mut *COUNTERS.lock());
    let gauges = {
        let mut guard = GAUGES.lock();
        if reset {
            std::mem::take(&mut *guard)
        } else {
            guard.clone()
        }
    };
    let snapshot = Snapshot {
        at_us: now_us,
        ops: &ops,
        counters: &counters,
        gauges: &gauges,
    };
    let json = serde_json::to_string(&snapshot).unwrap_or_else(|_| "{}".into());
    if !reset {
        let mut guard = OPS.lock();
        for op in ops {
            match guard.iter_mut().find(|entry| entry.op == op.op) {
                Some(entry) => {
                    entry.count += op.count;
                    entry.sum_us += op.sum_us;
                    if op.max_us > entry.max_us {
                        entry.max_us = op.max_us;
                    }
                    for sample in op.samples {
                        if entry.samples.len() == MAX_SAMPLES {
                            entry.samples.remove(0);
                        }
                        entry.samples.push(sample);
                    }
                }
                None => guard.push(op),
            }
        }
        drop(guard);
        let mut counter_guard = COUNTERS.lock();
        for (name, value) in counters {
            match counter_guard.iter_mut().find(|(name_, _)| *name_ == name) {
                Some((_, existing)) => *existing += value,
                None => counter_guard.push((name, value)),
            }
        }
    }
    json
}

#[cfg(test)]
#[path = "../tests/unit/perf_tests.rs"]
mod tests;

pub struct Span {
    op: Option<std::borrow::Cow<'static, str>>,
    start: Option<Instant>,
}

impl Span {
    pub fn with<T>(self, body: impl FnOnce() -> T) -> T {
        let value = body();
        drop(self);
        value
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        let (Some(op), Some(start)) = (self.op.as_deref(), self.start) else {
            return;
        };
        record(op, start.elapsed().as_micros() as u64);
    }
}
