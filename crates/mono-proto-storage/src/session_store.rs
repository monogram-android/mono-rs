use crate::binary::{
    BINARY_MAGIC, BorrowedClientSession, IndexedMediaVec, MediaKeyRef, decode_session,
    encode_borrowed_into,
};
use crate::client_session::ClientSession;
use crate::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use crate::media_types::MediaRef;
use mono_proto_session::{Error as SessionError, Snapshot};
use std::borrow::Cow;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;

pub struct FileSessionStore {
    path: PathBuf,
}

#[derive(Clone, Copy)]
pub enum SessionSaveOrigin {
    JournalSync,
    Worker,
    FloodWait,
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
            .load_internal(false, save)?
            .map(|(session, _)| session))
    }

    pub fn load_indexed_with_migration(
        &self,
        save: impl Fn(&ClientSession) -> Result<(), SessionError>,
    ) -> Result<Option<(ClientSession, Option<IndexedMediaVec>)>, SessionError> {
        self.load_internal(true, save)
    }

    fn load_internal(
        &self,
        preserve_indexed: bool,
        save: impl Fn(&ClientSession) -> Result<(), SessionError>,
    ) -> Result<Option<(ClientSession, Option<IndexedMediaVec>)>, SessionError> {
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
        if slice.starts_with(BINARY_MAGIC) {
            let (session, indexed) = decode_session(slice, preserve_indexed)?;
            session.snapshot.validate()?;
            if !encrypted && key.is_some() {
                save(&session)?;
            }
            return Ok(Some((session, indexed)));
        }
        if let Ok(session) = serde_json::from_slice::<ClientSession>(slice) {
            session.snapshot.validate()?;
            if !encrypted && key.is_some() {
                save(&session)?;
            }
            return Ok(Some((session, None)));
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
        Ok(Some((session, None)))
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
        let borrowed = BorrowedClientSession {
            snapshot: &session.snapshot,
            user_id: session.user_id,
            peers: &session.peers,
            updates: session.updates.as_ref(),
            media: collect_client_media(session),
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
        self.save_borrowed_with_origin(&borrowed, origin)
    }

    pub fn save_borrowed_with_origin(
        &self,
        session: &BorrowedClientSession<'_>,
        origin: Option<SessionSaveOrigin>,
    ) -> Result<(), SessionError> {
        session.snapshot.validate()?;
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| SessionError::Persistence(e.to_string()))?;
        }
        let key = crate::session_crypto::key_for(&self.path);
        let estimated_cap = 1024
            + session.peers.len() * 25
            + session.media.len() * 96
            + session.channel_pts.len() * 12
            + session.seen_messages.len() * 12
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
            encode_borrowed_into(session, &mut buf)?;
        }
        if let Some(key) = key {
            let _span = crate::perf::span("session_save.encrypt");
            let _attributed = attributed_span!(origin, "encrypt");
            crate::session_crypto::encrypt_prefixed_in_place(&mut buf, &key)?;
        }
        // Each writer owns its temporary file. Never truncate another writer's
        // snapshot, and flush its contents before the atomic replacement.
        let mut nonce = [0_u8; 16];
        mono_proto_crypto::fill_random(&mut nonce)
            .map_err(|e| SessionError::Persistence(e.to_string()))?;
        let suffix = u128::from_le_bytes(nonce);
        let tmp = self.path.with_extension(format!("{suffix:032x}.tmp"));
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
                let _span = crate::perf::span("session_save.write");
                let _attributed = attributed_span!(origin, "write");
                file.write_all(&buf)?;
            }
            {
                let _span = crate::perf::span("session_save.fsync");
                let _attributed = attributed_span!(origin, "fsync");
                file.sync_all()?;
            }
            drop(file);
            fs::rename(&tmp, &self.path)?;
            #[cfg(unix)]
            {
                let parent = self
                    .path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                let _span = crate::perf::span("session_save.directory_sync");
                let _attributed = attributed_span!(origin, "directory_sync");
                fs::File::open(parent)?.sync_all()?;
            }
            Ok::<_, std::io::Error>(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        } else {
            crate::perf::gauge("session_save.bytes", buf.len() as i64);
        }
        result.map_err(|e| SessionError::Persistence(e.to_string()))
    }

    pub fn clear(&self) -> Result<(), SessionError> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(SessionError::Persistence(error.to_string())),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/native_storage_workload.rs"]
mod native_storage_workload;

#[cfg(test)]
#[path = "../tests/unit/session_store_tests.rs"]
mod tests;
