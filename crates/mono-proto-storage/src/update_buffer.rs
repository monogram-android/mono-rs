//! Bounded reordering window. A restart recovers from the persisted cursor.
use mono_proto_types::events::{UpdatePacket, UpdatePacketOrigin};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct PushBuffer {
    packets: Vec<UpdatePacket>,
    bytes: usize,
    gap_since: Option<Instant>,
    overflow: bool,
}

impl PushBuffer {
    /// Deadline for a detected gap, or immediate recovery after buffer overflow.
    /// `None` also covers packets which have not yet been examined for gaps.
    pub fn recovery_due(&self, now: Instant) -> bool {
        self.overflow
            || self.gap_since.is_some_and(|started| {
                now.saturating_duration_since(started) >= Duration::from_millis(500)
            })
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty() && !self.overflow
    }

    pub fn append(&mut self, packets: Vec<Vec<u8>>) {
        self.append_packets(packets.into_iter().map(|body| UpdatePacket {
            body,
            origin: UpdatePacketOrigin::Unspecified,
        }));
    }

    pub fn append_packets(&mut self, packets: impl IntoIterator<Item = UpdatePacket>) {
        for packet in packets {
            if self.packets.len() >= 256
                || self.bytes.saturating_add(packet.body.len()) > 8 * 1024 * 1024
            {
                self.overflow = true;
                break;
            }
            self.bytes += packet.body.len();
            self.packets.push(packet);
        }
    }

    /// `apply` returns false only for a gap; success includes discarded duplicates.
    /// Revisit blocked packets after any progress, preserving arrival order among
    /// independent streams. Returns true when authoritative recovery is required.
    pub fn resolve<E>(
        &mut self,
        now: Instant,
        mut apply: impl FnMut(&[u8]) -> Result<bool, E>,
    ) -> Result<bool, E> {
        self.resolve_packets(now, |packet| apply(&packet.body))
    }

    pub fn resolve_packets<E>(
        &mut self,
        now: Instant,
        mut apply: impl FnMut(&UpdatePacket) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if self.overflow {
            *self = Self::default();
            return Ok(true);
        }
        loop {
            let mut progress = false;
            let mut index = 0;
            while index < self.packets.len() {
                if apply(&self.packets[index])? {
                    self.bytes -= self.packets.remove(index).body.len();
                    progress = true;
                } else {
                    index += 1;
                }
            }
            if !progress {
                break;
            }
        }
        if self.packets.is_empty() {
            self.gap_since = None;
            return Ok(false);
        }
        self.gap_since.get_or_insert(now);
        if self.recovery_due(now) {
            *self = Self::default();
            return Ok(true);
        }
        Ok(false)
    }
}

#[cfg(test)]
#[path = "../tests/unit/update_buffer_tests.rs"]
mod tests;
