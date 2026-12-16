use crate::lanes::{Lane, SessionIo};
use crate::state::ClientData;
use mono_proto_runtime::{scheduler, tcp};
use mono_proto_types::collections::SmallVec;
use parking_lot::{Condvar, Mutex};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

#[derive(Default)]
pub(crate) struct PersistWorkerState {
    pub queued: bool,
    pub flush_requested: bool,
    pub running: bool,
    pub stopped: bool,
    pub worker_spawned: bool,
    pub target_session_id: i64,
    pub debounce_deadline: Option<std::time::Instant>,
}

pub struct Client {
    pub _session_key: Option<Arc<mono_proto_storage::session_crypto::SessionKey>>,
    pub connections: Arc<tcp::ConnectionControl>,
    pub policy: std::sync::Arc<mono_proto_runtime::transfer_policy::TransferPolicy>,
    pub data: Mutex<ClientData>,
    pub main_gate: scheduler::LaneGate,
    pub main: Mutex<SessionIo>,
    /// Overlapping reads; never the updates subscriber.
    pub rpc: [Lane; scheduler::READ_LANES],
    /// File RPCs on separate sessions.
    pub media: SmallVec<[Lane; scheduler::MAX_MEDIA_LANES]>,
    pub upload: [Lane; scheduler::UPLOAD_LANES],
    pub(crate) upload_wake: scheduler::WakeSignal,
    pub file_cleanup_running: AtomicBool,
    pub media_open: std::sync::atomic::AtomicUsize,
    pub media_gate: scheduler::LaneGate,
    pub persist_queued: AtomicBool,
    pub persist_running: AtomicBool,
    pub persist_exhausted: AtomicBool,
    pub(crate) persist_worker: Mutex<PersistWorkerState>,
    pub(crate) persist_wake: Condvar,
    pub interactive_waiters: AtomicU64,
    pub(crate) active_update_request: Mutex<ActiveUpdate>,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.persist_worker.lock().stopped = true;
        self.persist_wake.notify_all();
    }
}

#[derive(Default)]
pub(crate) struct ActiveUpdate {
    pub request: u64,
    pub protected: bool,
}
