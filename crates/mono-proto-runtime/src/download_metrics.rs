//! Opt-in origin request capacity, shared by the lanes of one logical download.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::Arc;

use mono_proto::codec::{Decoder, Limits, TlDecode};
use mono_proto::latest::api::{
    InitConnectionRequest, InvokeWithLayerRequest, InvokeWithoutUpdatesRequest,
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
}

pub struct Measurement {
    epoch: u64,
    totals: Mutex<Totals>,
}

impl Drop for Measurement {
    fn drop(&mut self) {
        let peak = self.totals.get_mut().peak;
        if peak > 0 {
            // The existing sample schema says `us`; this fixed metric carries bytes.
            crate::perf::record_for_epoch(
                self.epoch,
                "media.origin.peak_requested_payload_bytes",
                peak,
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
    bind(current().or_else(|| {
        crate::perf::recording_epoch().map(|epoch| {
            Arc::new(Measurement {
                epoch,
                totals: Mutex::new(Totals::default()),
            })
        })
    }))
}

impl Drop for Binding {
    fn drop(&mut self) {
        CURRENT.with(|current| current.replace(self.previous.take()));
    }
}

pub(crate) struct Attempt {
    measurement: Option<Arc<Measurement>>,
    pending: Vec<(i64, u64)>,
}

impl Attempt {
    pub(crate) fn new() -> Self {
        Self {
            measurement: current(),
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
    }

    pub(crate) fn completed(&mut self, id: i64) {
        if let Some(index) = self.pending.iter().position(|(pending, _)| *pending == id) {
            let (_, bytes) = self.pending.swap_remove(index);
            if let Some(measurement) = &self.measurement {
                measurement.totals.lock().current -= bytes;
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
        if let Some(measurement) = &self.measurement {
            measurement.totals.lock().current -=
                self.pending.iter().map(|(_, bytes)| bytes).sum::<u64>();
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
