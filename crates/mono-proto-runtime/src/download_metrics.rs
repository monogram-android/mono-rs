//! Opt-in origin download measurements shared by the lanes of one logical download.

use std::cell::RefCell;
use crate::{HashMap, HashMapExt};
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::{Arc, Once};
use std::time::Instant;

use mono_proto::codec::{Decoder, Limits, TlDecode};
use mono_proto::latest::api::{
    InitConnectionRequest, InvokeWithLayerRequest, InvokeWithoutUpdatesRequest, UploadFile,
    UploadGetFileRequest,
};
use parking_lot::Mutex;

thread_local! {
    static CURRENT: RefCell<Option<Arc<Measurement>>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct Totals {
    current: u64,
    peak: u64,
    pending_by_connection: HashMap<u64, usize>,
    peak_sockets: u64,
}

impl Totals {
    fn release(&mut self, connection_id: u64, requests: usize, bytes: u64) {
        self.current = self.current.saturating_sub(bytes);
        if let Some(pending) = self.pending_by_connection.get_mut(&connection_id) {
            *pending = pending.saturating_sub(requests);
            if *pending == 0 {
                self.pending_by_connection.remove(&connection_id);
            }
        }
    }
}

pub struct Measurement {
    epoch: u64,
    totals: Mutex<Totals>,
    first_payload: Option<(Instant, Once)>,
}

impl Drop for Measurement {
    fn drop(&mut self) {
        let totals = self.totals.get_mut();
        if totals.peak_sockets > 0 {
            // These operation names give the existing `us` fields their units.
            crate::perf::record_for_epoch(
                self.epoch,
                "media.origin.peak_requested_payload_bytes",
                totals.peak,
            );
            crate::perf::record_for_epoch(
                self.epoch,
                "media.origin.peak_managed_sockets_with_pending_get_file",
                totals.peak_sockets,
            );
        }
    }
}

pub struct Binding {
    previous: Option<Arc<Measurement>>,
    _thread: PhantomData<Rc<()>>,
}

pub fn current() -> Option<Arc<Measurement>> {
    CURRENT.with(|current| current.borrow().clone())
}

pub fn bind(measurement: Option<Arc<Measurement>>) -> Binding {
    Binding {
        previous: CURRENT.with(|current| current.replace(measurement)),
        _thread: PhantomData,
    }
}

/// Nested entry points retain the outer transfer, including its retry peak.
pub fn scope() -> Binding {
    bind_scope(false)
}

/// Enable first origin payload timing at the outer persisted-file entry.
pub fn persisted_file_scope() -> Binding {
    bind_scope(true)
}

fn bind_scope(persisted_file: bool) -> Binding {
    bind(current().or_else(|| {
        crate::perf::recording_epoch().map(|epoch| {
            Arc::new(Measurement {
                epoch,
                totals: Mutex::new(Totals::default()),
                first_payload: persisted_file.then(|| (Instant::now(), Once::new())),
            })
        })
    }))
}

pub(crate) fn observe_origin_payload(request: &UploadGetFileRequest, response: &UploadFile) {
    if let UploadFile::UploadFile(file) = response
        && !file.bytes.is_empty()
        && usize::try_from(request.limit).is_ok_and(|limit| file.bytes.len() <= limit)
    {
        CURRENT.with(|current| {
            if let Some(measurement) = current.borrow().as_ref()
                && let Some((started, recorded)) = &measurement.first_payload
            {
                recorded.call_once(|| {
                    crate::perf::record_for_epoch(
                        measurement.epoch,
                        "media.origin.first_payload_us",
                        started.elapsed().as_micros() as u64,
                    );
                });
            }
        });
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        CURRENT.with(|current| current.replace(self.previous.take()));
    }
}

pub(crate) struct Attempt {
    measurement: Option<Arc<Measurement>>,
    connection_id: u64,
    pending: Vec<(i64, u64)>,
}

impl Attempt {
    pub(crate) fn new(connection_id: u64) -> Self {
        Self {
            measurement: current(),
            connection_id,
            pending: Vec::new(),
        }
    }

    pub(crate) fn sent(&mut self, id: i64, body: &[u8]) {
        let Some(measurement) = &self.measurement else {
            return;
        };
        if crate::perf::recording_epoch() != Some(measurement.epoch)
            || self.pending.iter().any(|(pending, _)| *pending == id)
        {
            return;
        }
        let Some(bytes) = requested_bytes(body) else {
            return;
        };
        self.pending.push((id, bytes));
        let mut totals = measurement.totals.lock();
        totals.current += bytes;
        totals.peak = totals.peak.max(totals.current);
        *totals
            .pending_by_connection
            .entry(self.connection_id)
            .or_default() += 1;
        totals.peak_sockets = totals
            .peak_sockets
            .max(totals.pending_by_connection.len() as u64);
    }

    pub(crate) fn completed(&mut self, id: i64) {
        if let Some(index) = self.pending.iter().position(|(pending, _)| *pending == id) {
            let (_, bytes) = self.pending.swap_remove(index);
            if let Some(measurement) = &self.measurement {
                measurement
                    .totals
                    .lock()
                    .release(self.connection_id, 1, bytes);
            }
        }
    }

    pub(crate) fn resent(&mut self, old: i64, new: i64) {
        if let Some((id, _)) = self.pending.iter_mut().find(|(id, _)| *id == old) {
            *id = new;
        }
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if !self.pending.is_empty()
            && let Some(measurement) = &self.measurement
        {
            measurement.totals.lock().release(
                self.connection_id,
                self.pending.len(),
                self.pending.iter().map(|(_, bytes)| bytes).sum(),
            );
        }
    }
}

struct RequestedBytes(u64);

impl TlDecode for RequestedBytes {
    fn decode(decoder: &mut Decoder<'_>) -> Result<Self, mono_proto::codec::Error> {
        let constructor = decoder.read_u32()?;
        decoder.nested(|decoder| match constructor {
            UploadGetFileRequest::ID => {
                let request = UploadGetFileRequest::decode(decoder)?;
                Ok(Self(request.limit.max(0) as u64))
            }
            InvokeWithoutUpdatesRequest::<Self>::ID => {
                InvokeWithoutUpdatesRequest::<Self>::decode(decoder).map(|request| request.query)
            }
            InvokeWithLayerRequest::<Self>::ID => {
                InvokeWithLayerRequest::<Self>::decode(decoder).map(|request| request.query)
            }
            InitConnectionRequest::<Self>::ID => {
                InitConnectionRequest::<Self>::decode(decoder).map(|request| request.query)
            }
            _ => Err(mono_proto::codec::Error::UnknownConstructor {
                constructor,
                offset: decoder.offset() - 4,
            }),
        })
    }
}

fn requested_bytes(body: &[u8]) -> Option<u64> {
    let mut decoder = Decoder::new(body, Limits::default()).ok()?;
    let bytes = RequestedBytes::decode(&mut decoder).ok()?.0;
    decoder.finish().ok()?;
    (bytes > 0).then_some(bytes)
}

#[cfg(test)]
#[path = "../tests/unit/download_metrics_tests.rs"]
mod tests;
