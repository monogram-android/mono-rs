use mono_proto_media::media::MediaIndex;
use mono_proto_runtime::client_session::{ChannelRecovery, DcAuthKey, NewSessionMetadata};
use mono_proto_session::Snapshot;
use mono_proto_storage::update_journal::UpdateJournal;
use mono_proto_types::collections::{CompactString, HashMap, HashSet};
use mono_proto_types::peers::CachedPeer;
use mono_proto_types::updates_state::UpdatesStateDto;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Default, Eq, PartialEq)]
pub struct CowArc<T>(pub Arc<T>);

impl<T> CowArc<T> {
    pub fn new(value: T) -> Self {
        Self(Arc::new(value))
    }

    pub fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    pub fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: Clone> CowArc<T> {
    pub fn make_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }

    pub fn into_owned(self) -> T {
        Arc::try_unwrap(self.0).unwrap_or_else(|arc| (*arc).clone())
    }
}

impl<T: Clone> Clone for CowArc<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> From<T> for CowArc<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> std::ops::Deref for CowArc<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: Clone> std::ops::DerefMut for CowArc<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

pub struct ClientData {
    pub api_id: i32,
    pub api_hash: String,
    pub session_path: PathBuf,
    pub user_id: Option<i64>,
    pub peers: CowArc<HashMap<i64, CachedPeer>>,
    pub updates: Option<UpdatesStateDto>,
    pub media: CowArc<MediaIndex>,
    pub updates_started: bool,
    pub difference_flood_wait: Option<(std::time::Instant, std::time::Duration)>,
    pub session_dead: bool,
    /// Catalog token of the error that killed the session (`AUTH_KEY_DUPLICATED`).
    pub session_dead_reason: Option<String>,
    pub last_history_chat_id: i64,
    pub explicit_update_dialog: bool,
    pub channel_pts: CowArc<HashMap<i64, i32>>,
    pub channel_recovery: CowArc<VecDeque<ChannelRecovery>>,
    // Independent of queue entries, which can be promoted, dropped, or recreated.
    pub channel_flood_until: HashMap<i64, u64>,
    pub channel_flood_waits: HashMap<i64, (Instant, Duration)>,
    pub seen_messages: CowArc<HashSet<(i64, i32)>>,
    pub logout_tokens: Vec<Vec<u8>>,
    pub new_session: Option<NewSessionMetadata>,
    pub home_snapshot: Snapshot,
    pub home_dc: i32,
    pub home_session_id: i64,
    pub home_auth_key: Option<Vec<u8>>,
    pub home_salt: i64,
    pub home_time_offset: i64,
    pub test_dc: bool,
    pub last_inline: Option<LastInlineQuery>,
    /// Imported foreign-DC master keys. Not a temporary PFS cache.
    pub dc_auth_keys: CowArc<HashMap<i32, DcAuthKey>>,
    /// Bound temporary keys for media lanes. Process-local; never persisted.
    pub dc_temp_auth: HashMap<i32, DcTempAuth>,
    pub persist_epoch: u64,
    pub persisted_epoch: u64,
    pub cache_epoch: u64,
    pub persisted_cache_epoch: u64,
    pub has_persisted_cache: bool,
    /// In-memory catch-up edge. Not written into the session file.
    pub is_syncing: bool,
    pub lazy_channel_updates: bool,
    pub lazy_sync_exceptions: HashSet<i64>,
    /// Optional metadata previews; gaps remain durable in `channel_recovery`.
    pub lazy_channel_recovery: HashSet<i64>,
    pub lazy_retry_at: Option<(Instant, Duration)>,
    pub(crate) recovery_ages: crate::updates::RecoveryAges,
    pub(crate) global_gap_trace: crate::updates::GlobalGapTrace,
    pub(crate) channel_admission: crate::updates::ChannelAdmissionAge,
    pub(crate) channel_reservation_age: crate::updates::ChannelReservationAge,
    pub(crate) lazy_reservation_age: crate::updates::ChannelReservationAge,
    pub(crate) global_reservation_age: crate::updates::ChannelReservationAge,
    pub(crate) global_probe_healthy_at: Option<(i64, Instant)>,
    pub journal: Arc<UpdateJournal>,
}

#[derive(Clone)]
pub struct LastInlineQuery {
    pub chat_id: i64,
    pub bot_id: i64,
    pub query: CompactString,
    pub offset: CompactString,
    pub last_refresh: Option<std::time::Instant>,
}

/// Combined view for existing RPC closures. Snapshot lives on the main lane;
/// `data` is copied in/out so the data mutex is not held across TCP.
pub struct ClientState {
    pub api_id: i32,
    pub api_hash: String,
    pub session_path: PathBuf,
    pub snapshot: Snapshot,
    pub user_id: Option<i64>,
    pub peers: CowArc<HashMap<i64, CachedPeer>>,
    pub updates: Option<UpdatesStateDto>,
    pub media: CowArc<MediaIndex>,
    pub updates_started: bool,
    pub channel_pts: CowArc<HashMap<i64, i32>>,
    pub channel_recovery: CowArc<VecDeque<ChannelRecovery>>,
    pub seen_messages: CowArc<HashSet<(i64, i32)>>,
    pub logout_tokens: Vec<Vec<u8>>,
    pub new_session: Option<NewSessionMetadata>,
    /// Account at capture, since an auth RPC can persist a new user before merging.
    pub flood_wait_owner: Option<i64>,
    pub channel_flood_until: HashMap<i64, u64>,
    /// Home auth key is dead (401 AUTH_KEY_* / SESSION_*). Fail RPCs without more network.
    pub session_dead: bool,
    pub session_dead_reason: Option<String>,
    pub test_dc: bool,
    pub last_inline: Option<LastInlineQuery>,
    /// Set while the live snapshot uses a PFS temp key. Disk writes keep this key.
    pub permanent: Option<Snapshot>,
    pub temp_expires_at: i32,
    pub dc_auth_keys: CowArc<HashMap<i32, DcAuthKey>>,
    pub journal: Arc<UpdateJournal>,
}

/// In-memory bound temporary key. Deliberately not `Debug`: it holds key material.
#[derive(Clone)]
pub struct DcTempAuth {
    pub snapshot: Snapshot,
    pub temp_expires_at: i32,
    pub perm_key: Vec<u8>,
}
