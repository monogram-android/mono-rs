use crate::binary::{
    BINARY_MAGIC, BorrowedClientSession, BorrowedColdCache, BorrowedHotSession, HOT_BINARY_MAGIC,
    IndexedMediaVec, MediaKeyRef, decode_cold_cache, decode_hot_session, decode_session,
    encode_cold_cache_into, encode_hot_into,
};
use crate::client_session::ClientSession;
use crate::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use crate::media_types::MediaRef;
use crate::session_crypto::SessionKey;
use mono_proto_session::{Error as SessionError, Snapshot};
use std::borrow::Cow;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

pub struct FileSessionStore {
    path: PathBuf,
}

pub struct LoadedSession {
    pub session: ClientSession,
    pub indexed_media: Option<IndexedMediaVec>,
    pub needs_cache_migration: bool,
}

#[derive(Clone, Copy)]
pub enum SessionSaveOrigin {
    JournalSync,
    Worker,
    FloodWait,
}

pub fn cache_path(session_path: &Path) -> PathBuf {
    let mut out = session_path.as_os_str().to_os_string();
    out.push(".cache");
    PathBuf::from(out)
}

macro_rules! attributed_span {
    ($origin:expr, $stage:literal) => {
        $origin.map(|origin| {
            crate::perf::span(match origin {
                SessionSaveOrigin::JournalSync => concat!("session_save.journal_sync.", $stage),
                SessionSaveOrigin::Worker => concat!("session_save.worker.", $stage),
                SessionSaveOrigin::FloodWait => concat!("session_save.flood_wait.", $stage),
            })
        })
    };
}

fn is_canonical_int(s: &str) -> bool {
    if s == "0" {
        return true;
    }
    let digits = s.strip_prefix('-').unwrap_or(s);
    matches!(digits.as_bytes().first(), Some(b'1'..=b'9'))
}

fn parse_media_key_ref(key: &str) -> MediaKeyRef<'_> {
    if let Some((c_str, m_str)) = key.split_once(':')
        && is_canonical_int(c_str)
        && is_canonical_int(m_str)
        && let (Ok(chat_id), Ok(msg_id)) = (c_str.parse::<i64>(), m_str.parse::<i32>())
    {
        return MediaKeyRef::Pair(chat_id, msg_id);
    }
    MediaKeyRef::Str(key)
}

fn collect_client_media<'a>(
    session: &'a ClientSession,
) -> Vec<(MediaKeyRef<'a>, Cow<'a, MediaRef>)> {
    let mut out = Vec::with_capacity(session.media.len());
    let mut seen = HashSet::with_capacity(session.media.len());
    for key in &session.media_order {
        if let Some(media) = session.media.get(key)
            && seen.insert(key.as_str())
        {
            out.push((parse_media_key_ref(key), Cow::Borrowed(media)));
        }
    }
    for (key, media) in &session.media {
        if seen.insert(key.as_str()) {
            out.push((parse_media_key_ref(key), Cow::Borrowed(media)));
        }
    }
    out
}

fn load_cold_cache_file(
    path: &Path,
    key: Option<&SessionKey>,
    expected_generation: i64,
    preserve_indexed: bool,
) -> Option<crate::binary::DecodedColdCache> {
    let mut raw = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return None,
    };
    if raw.is_empty() {
        crate::perf::count("session_load.cache_discarded");
        return None;
    }
    let encrypted = crate::session_crypto::is_encrypted(&raw);
    if key.is_some() && !encrypted {
        crate::perf::count("session_load.cache_discarded");
        return None;
    }
    let slice = if encrypted {
        let Some(key_ref) = key else {
            crate::perf::count("session_load.cache_discarded");
            return None;
        };
        let Ok((start, len)) = crate::session_crypto::decrypt_in_place(&mut raw, key_ref) else {
            crate::perf::count("session_load.cache_discarded");
            return None;
        };
        &raw[start..start + len]
    } else {
        &raw[..]
    };
    match decode_cold_cache(slice, expected_generation, preserve_indexed) {
        Ok(cache) => Some(cache),
        Err(_) => {
            crate::perf::count("session_load.cache_discarded");
            None
        }
    }
}

fn write_atomic_file(
    target: &Path,
    buf: &[u8],
    origin: Option<SessionSaveOrigin>,
    is_cache: bool,
) -> Result<(), SessionError> {
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| SessionError::Persistence(e.to_string()))?;
    }
    // Each writer owns its temporary file. Never truncate another writer's
    // snapshot, and flush its contents before the atomic replacement.
    let mut nonce = [0_u8; 16];
    mono_proto_crypto::fill_random(&mut nonce)
        .map_err(|e| SessionError::Persistence(e.to_string()))?;
    let suffix = u128::from_le_bytes(nonce);
    let tmp = target.with_extension(format!("{suffix:032x}.tmp"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| SessionError::Persistence(e.to_string()))?;
    let result = (|| {
        {
            let _span = crate::perf::span(if is_cache {
                "session_cache.write"
            } else {
                "session_save.write"
            });
            let _attributed = if is_cache {
                None
            } else {
                attributed_span!(origin, "write")
            };
            file.write_all(buf)?;
        }
        {
            let _span = crate::perf::span(if is_cache {
                "session_cache.fsync"
            } else {
                "session_save.fsync"
            });
            let _attributed = if is_cache {
                None
            } else {
                attributed_span!(origin, "fsync")
            };
            file.sync_data()?;
        }
        drop(file);
        fs::rename(&tmp, target)?;
        #[cfg(unix)]
        {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let _span = crate::perf::span(if is_cache {
                "session_cache.directory_sync"
            } else {
                "session_save.directory_sync"
            });
            let _attributed = if is_cache {
                None
            } else {
                attributed_span!(origin, "directory_sync")
            };
            fs::File::open(parent)?.sync_all()?;
        }
        Ok::<_, std::io::Error>(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    } else if is_cache {
        crate::perf::gauge("session_cache.bytes", buf.len() as i64);
    } else {
        crate::perf::gauge("session_save.bytes", buf.len() as i64);
    }
    result.map_err(|e| SessionError::Persistence(e.to_string()))
}

impl FileSessionStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn load(&self) -> Result<Option<ClientSession>, SessionError> {
        self.load_with_migration(|session| self.save(session))
    }

    pub fn load_with_migration(
        &self,
        save: impl Fn(&ClientSession) -> Result<(), SessionError>,
    ) -> Result<Option<ClientSession>, SessionError> {
        Ok(self
            .load_split_with_migration(false, save)?
            .map(|loaded| loaded.session))
    }

    pub fn load_indexed_with_migration(
        &self,
        save: impl Fn(&ClientSession) -> Result<(), SessionError>,
    ) -> Result<Option<(ClientSession, Option<IndexedMediaVec>)>, SessionError> {
        Ok(self
            .load_split_with_migration(true, save)?
            .map(|loaded| (loaded.session, loaded.indexed_media)))
    }

    pub fn load_split_with_migration(
        &self,
        preserve_indexed: bool,
        save: impl Fn(&ClientSession) -> Result<(), SessionError>,
    ) -> Result<Option<LoadedSession>, SessionError> {
        let mut raw = match fs::read(&self.path) {
            Ok(bytes) => zeroize::Zeroizing::new(bytes),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(SessionError::Persistence(error.to_string())),
        };
        if raw.is_empty() {
            return Err(SessionError::Persistence("empty session file".into()));
        }
        let key = crate::session_crypto::key_for(&self.path);
        let encrypted = crate::session_crypto::is_encrypted(&raw);
        let slice = if encrypted {
            let key_ref = key
                .as_deref()
                .ok_or_else(|| SessionError::Persistence("session key unavailable".into()))?;
            let (start, len) = crate::session_crypto::decrypt_in_place(&mut raw, key_ref)?;
            &raw[start..start + len]
        } else {
            &raw[..]
        };
        if slice.starts_with(HOT_BINARY_MAGIC) {
            let mut session = decode_hot_session(slice)?;
            session.snapshot.validate()?;
            let mut indexed_media = None;
            if let Some(cache) = load_cold_cache_file(
                &cache_path(&self.path),
                key.as_deref(),
                session.journal.account_generation,
                preserve_indexed,
            ) {
                session.peers = cache.peers;
                session.media = cache.media;
                session.media_order = cache.media_order;
                indexed_media = cache.media_indexed;
            } else if preserve_indexed {
                indexed_media = Some(Vec::new());
            }
            if !encrypted && key.is_some() {
                save(&session)?;
            }
            return Ok(Some(LoadedSession {
                session,
                indexed_media,
                needs_cache_migration: false,
            }));
        }
        if slice.starts_with(BINARY_MAGIC) {
            let (session, indexed) = decode_session(slice, preserve_indexed)?;
            session.snapshot.validate()?;
            let needs_cache_migration = !session.peers.is_empty()
                || !session.media.is_empty()
                || indexed.as_ref().is_some_and(|v| !v.is_empty());
            if !encrypted && key.is_some() {
                save(&session)?;
            }
            return Ok(Some(LoadedSession {
                session,
                indexed_media: indexed,
                needs_cache_migration,
            }));
        }
        if let Ok(session) = serde_json::from_slice::<ClientSession>(slice) {
            session.snapshot.validate()?;
            let needs_cache_migration = !session.peers.is_empty() || !session.media.is_empty();
            if !encrypted && key.is_some() {
                save(&session)?;
            }
            return Ok(Some(LoadedSession {
                session,
                indexed_media: None,
                needs_cache_migration,
            }));
        }
        let snapshot: Snapshot =
            serde_json::from_slice(slice).map_err(|e| SessionError::Persistence(e.to_string()))?;
        snapshot.validate()?;
        let session = ClientSession {
            snapshot,
            user_id: None,
            peers: HashMap::new(),
            updates: None,
            media: HashMap::new(),
            media_order: Vec::new(),
            channel_pts: HashMap::new(),
            channel_recovery: Default::default(),
            channel_flood_until: Default::default(),
            seen_messages: HashSet::new(),
            session_dead: false,
            logout_tokens: Vec::new(),
            new_session: None,
            test_dc: false,
            dc_auth_keys: HashMap::new(),
            journal: Default::default(),
        };
        if !encrypted && key.is_some() {
            save(&session)?;
        }
        Ok(Some(LoadedSession {
            session,
            indexed_media: None,
            needs_cache_migration: false,
        }))
    }

    pub fn save(&self, session: &ClientSession) -> Result<(), SessionError> {
        self.save_open(session)
    }

    pub fn save_open(&self, session: &ClientSession) -> Result<(), SessionError> {
        self.save_open_with_origin(session, None)
    }

    pub fn save_open_with_origin(
        &self,
        session: &ClientSession,
        origin: Option<SessionSaveOrigin>,
    ) -> Result<(), SessionError> {
        let hot = BorrowedHotSession {
            snapshot: &session.snapshot,
            user_id: session.user_id,
            updates: session.updates.as_ref(),
            channel_pts: &session.channel_pts,
            channel_recovery: &session.channel_recovery,
            channel_flood_until: &session.channel_flood_until,
            seen_messages: &session.seen_messages,
            session_dead: session.session_dead,
            logout_tokens: &session.logout_tokens,
            new_session: session.new_session.as_ref(),
            test_dc: session.test_dc,
            dc_auth_keys: &session.dc_auth_keys,
            journal: &session.journal,
        };
        let cold = BorrowedColdCache {
            account_generation: session.journal.account_generation,
            peers: &session.peers,
            media: collect_client_media(session),
        };
        self.save_split_borrowed_with_origin(&hot, Some(&cold), origin)
    }

    pub fn save_borrowed_with_origin(
        &self,
        session: &BorrowedClientSession<'_>,
        origin: Option<SessionSaveOrigin>,
    ) -> Result<(), SessionError> {
        let hot = BorrowedHotSession {
            snapshot: session.snapshot,
            user_id: session.user_id,
            updates: session.updates,
            channel_pts: session.channel_pts,
            channel_recovery: session.channel_recovery,
            channel_flood_until: session.channel_flood_until,
            seen_messages: session.seen_messages,
            session_dead: session.session_dead,
            logout_tokens: session.logout_tokens,
            new_session: session.new_session,
            test_dc: session.test_dc,
            dc_auth_keys: session.dc_auth_keys,
            journal: session.journal,
        };
        session.snapshot.validate()?;
        let cold = BorrowedColdCache {
            account_generation: session.journal.account_generation,
            peers: session.peers,
            media: session
                .media
                .iter()
                .map(|(k, v)| {
                    let key = match k {
                        MediaKeyRef::Pair(c, m) => MediaKeyRef::Pair(*c, *m),
                        MediaKeyRef::Str(s) => MediaKeyRef::Str(s),
                    };
                    (key, Cow::Borrowed(v.as_ref()))
                })
                .collect(),
        };
        self.save_split_borrowed_with_origin(&hot, Some(&cold), origin)
    }

    pub fn save_hot_borrowed_with_origin(
        &self,
        hot: &BorrowedHotSession<'_>,
        origin: Option<SessionSaveOrigin>,
    ) -> Result<(), SessionError> {
        hot.snapshot.validate()?;
        let key = crate::session_crypto::key_for(&self.path);
        let estimated_cap = 1024
            + hot.channel_pts.len() * 12
            + hot.seen_messages.len() * 12
            + hot.journal.batches.len() * 128
            + if key.is_some() {
                crate::session_crypto::ENCRYPTED_HEADER_LEN + crate::session_crypto::GCM_TAG_LEN
            } else {
                0
            };
        let mut buf = zeroize::Zeroizing::new(Vec::with_capacity(estimated_cap));
        {
            let _span = crate::perf::span("session_save.encode");
            let _attributed = attributed_span!(origin, "encode");
            if key.is_some() {
                buf.resize(crate::session_crypto::ENCRYPTED_HEADER_LEN, 0);
            }
            encode_hot_into(hot, &mut buf)?;
        }
        if let Some(key) = key {
            let _span = crate::perf::span("session_save.encrypt");
            let _attributed = attributed_span!(origin, "encrypt");
            crate::session_crypto::encrypt_prefixed_in_place(&mut buf, &key)?;
        }
        write_atomic_file(&self.path, &buf, origin, false)
    }

    pub fn save_cold_cache_borrowed(&self, cold: &BorrowedColdCache<'_>) -> Result<(), SessionError> {
        let path = cache_path(&self.path);
        if cold.peers.is_empty() && cold.media.is_empty() {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(SessionError::Persistence(error.to_string())),
            }
            crate::perf::gauge("session_cache.bytes", 0);
            return Ok(());
        }
        let key = crate::session_crypto::key_for(&self.path);
        let estimated_cap = 256
            + cold.peers.len() * 8
            + cold.media.len() * 48
            + if key.is_some() {
                crate::session_crypto::ENCRYPTED_HEADER_LEN + crate::session_crypto::GCM_TAG_LEN
            } else {
                0
            };
        let mut buf = Vec::with_capacity(estimated_cap);
        {
            let _span = crate::perf::span("session_cache.encode");
            if key.is_some() {
                buf.resize(crate::session_crypto::ENCRYPTED_HEADER_LEN, 0);
            }
            encode_cold_cache_into(cold, &mut buf)?;
        }
        if let Some(key) = key {
            let _span = crate::perf::span("session_cache.encrypt");
            crate::session_crypto::encrypt_prefixed_in_place(&mut buf, &key)?;
        }
        write_atomic_file(&path, &buf, None, true)
    }

    pub fn save_split_borrowed_with_origin(
        &self,
        hot: &BorrowedHotSession<'_>,
        cold: Option<&BorrowedColdCache<'_>>,
        origin: Option<SessionSaveOrigin>,
    ) -> Result<(), SessionError> {
        hot.snapshot.validate()?;
        if let Some(cold) = cold {
            self.save_cold_cache_borrowed(cold)?;
        }
        self.save_hot_borrowed_with_origin(hot, origin)
    }

    pub fn clear(&self) -> Result<(), SessionError> {
        for path in [&self.path, &cache_path(&self.path)] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(SessionError::Persistence(error.to_string())),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../tests/unit/native_storage_workload.rs"]
mod native_storage_workload;

#[cfg(test)]
#[path = "../tests/unit/session_store_tests.rs"]
mod tests;
