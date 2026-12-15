//! A validated push gap against an existing global pts, qts or seq starts the trace.
//! Each difference page with retained durable events contributes one journal batch sample.
//! Retirement is observed at the epoch-checked client snapshot save. Legacy direct saves
//! lack that epoch, so an earlier write through that path can precede the measured save.
//! Channel recovery, separate Room or delivery timing, and deadlines are outside this trace.

use super::ClientData;
use mono_proto_media::perf;
use mono_proto_storage::update_journal::{MAX_UNACKED_BATCHES, UpdateJournal};
use mono_proto_updates::rpc::GlobalCursorGap;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    recording: u64,
    user: i64,
    session: i64,
    generation: i64,
}

impl Scope {
    pub(super) fn count(self, name: &'static str) {
        perf::count_for_epoch(self.recording, name);
    }

    pub(super) fn record(self, name: &'static str, start: Instant, end: Instant) {
        let micros = end.saturating_duration_since(start).as_micros();
        perf::record_aggregate_for_epoch(self.recording, name, micros.min(u64::MAX as u128) as u64);
    }
}

#[derive(Default)]
pub(crate) struct GlobalGapTrace {
    scope: Option<Scope>,
    pub(super) observation: Option<(GlobalCursorGap, Instant)>,
    batches: Vec<TracedBatch>,
}

struct TracedBatch {
    id: i64,
    gap: Instant,
    admitted: Instant,
    ack: Option<(u64, Instant)>,
}

impl ClientData {
    pub(crate) fn global_gap_scope(&self) -> Option<Scope> {
        if self.session_dead {
            return None;
        }
        Some(Scope {
            recording: perf::recording_epoch()?,
            user: self.user_id?,
            session: self.home_session_id,
            generation: self.journal.account_generation,
        })
    }

    pub(crate) fn global_gap_trace(
        &mut self,
        expected: Option<Scope>,
    ) -> Option<&mut GlobalGapTrace> {
        let current = self.global_gap_scope();
        let trace = &mut self.global_gap_trace;
        if trace.scope != current {
            *trace = GlobalGapTrace {
                scope: current,
                ..Default::default()
            };
        }
        current
            .filter(|scope| Some(*scope) == expected)
            .map(|_| trace)
    }
}

impl GlobalGapTrace {
    #[cfg(test)]
    pub(super) fn tracked(&self, id: i64) -> Option<(Instant, Option<u64>)> {
        self.batches
            .iter()
            .find(|batch| batch.id == id)
            .map(|batch| (batch.gap, batch.ack.map(|ack| ack.0)))
    }

    pub(super) fn observe(&mut self, blocked: Option<(GlobalCursorGap, Instant)>) {
        let scope = self.scope.unwrap();
        if self.observation == blocked {
            return;
        }
        if self.observation.is_some() {
            scope.count("updates.global_gap.observation_discarded");
        }
        if blocked.is_some() {
            scope.count("updates.global_gap.observed");
        }
        self.observation = blocked;
    }

    pub(super) fn admit(&mut self, id: i64, gap: Instant, now: Instant) -> bool {
        let scope = self.scope.unwrap();
        if self.batches.len() >= MAX_UNACKED_BATCHES || id == i64::MAX {
            scope.count("updates.global_gap.tracking_full");
            return false;
        }
        self.batches.push(TracedBatch {
            id,
            gap,
            admitted: now,
            ack: None,
        });
        scope.record("updates.global_gap.to_journal_admission", gap, now);
        true
    }

    pub(super) fn acknowledge(&mut self, id: i64, epoch: u64) {
        if let Some(batch) = self
            .batches
            .iter_mut()
            .find(|batch| batch.id == id && batch.ack.is_none())
        {
            let now = Instant::now();
            batch.ack = Some((epoch, now));
            let scope = self.scope.unwrap();
            scope.record(
                "updates.global_gap.admission_to_ack_removal",
                batch.admitted,
                now,
            );
            scope.record("updates.global_gap.to_ack_removal", batch.gap, now);
        }
    }

    pub(crate) fn saved(&mut self, epoch: u64, journal: &UpdateJournal, now: Instant) {
        let scope = self.scope.unwrap();
        self.batches.retain(|batch| {
            let Some((ack_epoch, acked_at)) = batch.ack else {
                return true;
            };
            if epoch < ack_epoch
                || journal.next_batch_id <= batch.id
                || journal
                    .batches
                    .iter()
                    .any(|saved| saved.batch_id == batch.id)
            {
                return true;
            }
            scope.record("updates.global_gap.ack_to_retirement_save", acked_at, now);
            scope.record("updates.global_gap.to_retirement_save", batch.gap, now);
            false
        });
    }
}
