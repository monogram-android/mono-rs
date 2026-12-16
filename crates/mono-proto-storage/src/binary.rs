//! Compact binary persistence encoding for `ClientSession`.
use crate::client_session::{ChannelRecovery, ClientSession, DcAuthKey, NewSessionMetadata};
use crate::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use crate::media_types::{AvatarVideoPreview, MediaLocation, MediaRef, MediaRefreshSource};
use crate::peers::{CachedPeer, PeerKind};
use crate::update_journal::UpdateJournal;
use crate::updates_state::UpdatesStateDto;
use mono_proto_session::{Error as SessionError, ReconnectState, Snapshot};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

pub const BINARY_MAGIC: &[u8] = b"\x00MPB\x01";

pub enum MediaKeyRef<'a> {
    Pair(i64, i32),
    Str(&'a str),
}

pub struct BorrowedClientSession<'a> {
    pub snapshot: &'a Snapshot,
    pub user_id: Option<i64>,
    pub peers: &'a HashMap<i64, CachedPeer>,
    pub updates: Option<&'a UpdatesStateDto>,
    pub media: Vec<(MediaKeyRef<'a>, Cow<'a, MediaRef>)>,
    pub channel_pts: &'a HashMap<i64, i32>,
    pub channel_recovery: &'a VecDeque<ChannelRecovery>,
    pub channel_flood_until: &'a HashMap<i64, u64>,
    pub seen_messages: &'a HashSet<(i64, i32)>,
    pub session_dead: bool,
    pub logout_tokens: &'a [Vec<u8>],
    pub new_session: Option<&'a NewSessionMetadata>,
    pub test_dc: bool,
    pub dc_auth_keys: &'a HashMap<i32, DcAuthKey>,
    pub journal: &'a UpdateJournal,
}

fn err(msg: &str) -> SessionError {
    SessionError::Persistence(msg.into())
}

pub fn encode_borrowed_into(
    session: &BorrowedClientSession<'_>,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    out.extend_from_slice(BINARY_MAGIC);
    encode_snapshot(session.snapshot, out)?;
    write_opt_i64(session.user_id, out);

    write_u32(session.peers.len(), out)?;
    for (&chat_id, peer) in session.peers {
        out.extend_from_slice(&chat_id.to_le_bytes());
        let kind_bits = match peer.kind {
            PeerKind::User => 0_u8,
            PeerKind::Chat => 1_u8,
            PeerKind::Channel => 2_u8,
        };
        out.push(kind_bits | ((peer.min_hash as u8) << 2));
        out.extend_from_slice(&peer.id.to_le_bytes());
        out.extend_from_slice(&peer.access_hash.to_le_bytes());
    }

    match session.updates {
        Some(u) => {
            out.push(1);
            out.extend_from_slice(&u.pts.to_le_bytes());
            out.extend_from_slice(&u.qts.to_le_bytes());
            out.extend_from_slice(&u.date.to_le_bytes());
            out.extend_from_slice(&u.seq.to_le_bytes());
        }
        None => out.push(0),
    }

    write_u32(session.media.len(), out)?;
    for (key, media) in &session.media {
        match key {
            MediaKeyRef::Pair(chat_id, msg_id) => {
                out.push(0);
                out.extend_from_slice(&chat_id.to_le_bytes());
                out.extend_from_slice(&msg_id.to_le_bytes());
            }
            MediaKeyRef::Str(raw) => {
                out.push(1);
                write_str(raw, out)?;
            }
        }
        encode_media_ref(media, out)?;
    }

    write_u32(session.channel_pts.len(), out)?;
    for (&chat_id, &pts) in session.channel_pts {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&pts.to_le_bytes());
    }

    write_u32(session.channel_recovery.len(), out)?;
    for item in session.channel_recovery {
        out.extend_from_slice(&item.chat_id.to_le_bytes());
        out.extend_from_slice(&item.due_at.to_le_bytes());
        out.push(u8::from(item.watching));
    }

    write_u32(session.channel_flood_until.len(), out)?;
    for (&chat_id, &until) in session.channel_flood_until {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&until.to_le_bytes());
    }

    write_u32(session.seen_messages.len(), out)?;
    for &(chat_id, msg_id) in session.seen_messages {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&msg_id.to_le_bytes());
    }

    out.push(u8::from(session.session_dead));
    write_u32(session.logout_tokens.len(), out)?;
    for tok in session.logout_tokens {
        write_bytes(tok, out)?;
    }

    match session.new_session {
        Some(meta) => {
            out.push(1);
            out.extend_from_slice(&meta.first_msg_id.to_le_bytes());
            out.extend_from_slice(&meta.unique_id.to_le_bytes());
            out.extend_from_slice(&meta.server_salt.to_le_bytes());
        }
        None => out.push(0),
    }

    out.push(u8::from(session.test_dc));

    write_u32(session.dc_auth_keys.len(), out)?;
    for (&dc_id, dc_key) in session.dc_auth_keys {
        out.extend_from_slice(&dc_id.to_le_bytes());
        write_bytes(&dc_key.key, out)?;
        out.extend_from_slice(&dc_key.salt.to_le_bytes());
    }

    let journal_bytes =
        serde_json::to_vec(session.journal).map_err(|_| err("journal encoding failed"))?;
    write_bytes(&journal_bytes, out)?;
    Ok(())
}

fn encode_snapshot(s: &Snapshot, out: &mut Vec<u8>) -> Result<(), SessionError> {
    out.extend_from_slice(&s.dc_id.to_le_bytes());
    match &s.auth_key {
        Some(key) => {
            out.push(1);
            write_bytes(key, out)?;
        }
        None => out.push(0),
    }
    out.extend_from_slice(&s.server_salt.to_le_bytes());
    out.extend_from_slice(&s.session_id.to_le_bytes());
    out.extend_from_slice(&s.last_message_id.to_le_bytes());
    out.extend_from_slice(&s.content_sequence.to_le_bytes());
    out.extend_from_slice(&s.time_offset_micros.to_le_bytes());
    write_u32(s.pending_acknowledgements.len(), out)?;
    for &id in &s.pending_acknowledgements {
        out.extend_from_slice(&id.to_le_bytes());
    }
    write_u32(s.received_message_ids.len(), out)?;
    for (&id, &ack) in &s.received_message_ids {
        out.extend_from_slice(&id.to_le_bytes());
        out.push(u8::from(ack));
    }
    out.extend_from_slice(&s.reconnect.attempts.to_le_bytes());
    write_opt_i64(s.reconnect.retry_at_micros, out);
    Ok(())
}

fn encode_media_ref(media: &MediaRef, out: &mut Vec<u8>) -> Result<(), SessionError> {
    let mut mask = 0_u16;
    if media.file_size.is_some() {
        mask |= 1 << 0;
    }
    if media.thumb_cache_key.is_some() {
        mask |= 1 << 1;
    }
    if media.thumb_location.is_some() {
        mask |= 1 << 2;
    }
    if media.display_cache_key.is_some() {
        mask |= 1 << 3;
    }
    if media.display_location.is_some() {
        mask |= 1 << 4;
    }
    if media.sticker_set_id.is_some() {
        mask |= 1 << 5;
    }
    if media.sticker_set_access_hash.is_some() {
        mask |= 1 << 6;
    }
    if media.source_url.is_some() {
        mask |= 1 << 7;
    }
    if media.refresh_source.is_some() {
        mask |= 1 << 8;
    }
    if media.webpage_id.is_some() {
        mask |= 1 << 9;
    }
    if media.video_start_ms.is_some() {
        mask |= 1 << 10;
    }
    if media.avatar_video_preview.is_some() {
        mask |= 1 << 11;
    }
    out.extend_from_slice(&mask.to_le_bytes());
    write_str(&media.kind, out)?;
    write_str(&media.cache_key, out)?;
    encode_location(&media.location, out)?;
    if let Some(size) = media.file_size {
        out.extend_from_slice(&size.to_le_bytes());
    }
    if let Some(s) = &media.thumb_cache_key {
        write_str(s, out)?;
    }
    if let Some(loc) = &media.thumb_location {
        encode_location(loc, out)?;
    }
    if let Some(s) = &media.display_cache_key {
        write_str(s, out)?;
    }
    if let Some(loc) = &media.display_location {
        encode_location(loc, out)?;
    }
    if let Some(v) = media.sticker_set_id {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(v) = media.sticker_set_access_hash {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(s) = &media.source_url {
        write_str(s, out)?;
    }
    if let Some(src) = &media.refresh_source {
        match src {
            MediaRefreshSource::InlineBot {
                chat_id,
                bot_id,
                query,
                offset,
            } => {
                out.push(0);
                out.extend_from_slice(&chat_id.to_le_bytes());
                out.extend_from_slice(&bot_id.to_le_bytes());
                write_str(query, out)?;
                write_str(offset, out)?;
            }
            MediaRefreshSource::SavedGifs => out.push(1),
            MediaRefreshSource::CustomEmoji => out.push(2),
        }
    }
    if let Some(v) = media.webpage_id {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(v) = media.video_start_ms {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(preview) = &media.avatar_video_preview {
        out.extend_from_slice(&preview.file_size.to_le_bytes());
        match preview.start_ms {
            Some(ms) => {
                out.push(1);
                out.extend_from_slice(&ms.to_le_bytes());
            }
            None => out.push(0),
        }
    }
    Ok(())
}

fn encode_location(loc: &MediaLocation, out: &mut Vec<u8>) -> Result<(), SessionError> {
    match loc {
        MediaLocation::Photo {
            id,
            access_hash,
            file_reference,
            thumb_size,
            dc_id,
        } => {
            out.push(0);
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&access_hash.to_le_bytes());
            write_bytes(file_reference, out)?;
            write_str(thumb_size, out)?;
            out.extend_from_slice(&dc_id.to_le_bytes());
        }
        MediaLocation::Document {
            id,
            access_hash,
            file_reference,
            thumb_size,
            dc_id,
            mime_type,
        } => {
            out.push(1);
            out.extend_from_slice(&id.to_le_bytes());
            out.extend_from_slice(&access_hash.to_le_bytes());
            write_bytes(file_reference, out)?;
            write_str(thumb_size, out)?;
            out.extend_from_slice(&dc_id.to_le_bytes());
            write_str(mime_type, out)?;
        }
        MediaLocation::PeerPhoto {
            peer_kind,
            peer_id,
            access_hash,
            photo_id,
            big,
            dc_id,
        } => {
            out.push(2);
            let kind = match peer_kind {
                PeerKind::User => 0_u8,
                PeerKind::Chat => 1_u8,
                PeerKind::Channel => 2_u8,
            };
            out.push(kind | ((u8::from(*big)) << 2));
            out.extend_from_slice(&peer_id.to_le_bytes());
            out.extend_from_slice(&access_hash.to_le_bytes());
            out.extend_from_slice(&photo_id.to_le_bytes());
            out.extend_from_slice(&dc_id.to_le_bytes());
        }
        MediaLocation::Inline { bytes, extension } => {
            out.push(3);
            write_bytes(bytes, out)?;
            write_str(extension, out)?;
        }
    }
    Ok(())
}

#[inline]
fn write_u32(val: usize, out: &mut Vec<u8>) -> Result<(), SessionError> {
    let v = u32::try_from(val).map_err(|_| err("session binary length overflow"))?;
    out.extend_from_slice(&v.to_le_bytes());
    Ok(())
}

#[inline]
fn write_bytes(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), SessionError> {
    write_u32(bytes.len(), out)?;
    out.extend_from_slice(bytes);
    Ok(())
}

#[inline]
fn write_str(s: &str, out: &mut Vec<u8>) -> Result<(), SessionError> {
    write_bytes(s.as_bytes(), out)
}

#[inline]
fn write_opt_i64(val: Option<i64>, out: &mut Vec<u8>) {
    match val {
        Some(v) => {
            out.push(1);
            out.extend_from_slice(&v.to_le_bytes());
        }
        None => out.push(0),
    }
}

struct Reader<'a> {
    buf: &'a [u8],
}

impl<'a> Reader<'a> {
    #[inline]
    fn take(&mut self, n: usize) -> Result<&'a [u8], SessionError> {
        if self.buf.len() < n {
            return Err(err("truncated binary session"));
        }
        let (head, tail) = self.buf.split_at(n);
        self.buf = tail;
        Ok(head)
    }

    #[inline]
    fn u8(&mut self) -> Result<u8, SessionError> {
        Ok(self.take(1)?[0])
    }

    #[inline]
    fn u16(&mut self) -> Result<u16, SessionError> {
        Ok(u16::from_le_bytes(
            self.take(2)?.try_into().expect("2 bytes"),
        ))
    }

    #[inline]
    fn u32(&mut self) -> Result<u32, SessionError> {
        Ok(u32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    #[inline]
    fn i32(&mut self) -> Result<i32, SessionError> {
        Ok(i32::from_le_bytes(
            self.take(4)?.try_into().expect("4 bytes"),
        ))
    }

    #[inline]
    fn i64(&mut self) -> Result<i64, SessionError> {
        Ok(i64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    #[inline]
    fn u64(&mut self) -> Result<u64, SessionError> {
        Ok(u64::from_le_bytes(
            self.take(8)?.try_into().expect("8 bytes"),
        ))
    }

    #[inline]
    fn count(&mut self, min_item_bytes: usize) -> Result<usize, SessionError> {
        let count = self.u32()? as usize;
        if min_item_bytes > 0 && count > self.buf.len() / min_item_bytes {
            return Err(err("corrupt binary session count"));
        }
        Ok(count)
    }

    #[inline]
    fn bytes(&mut self) -> Result<Vec<u8>, SessionError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    #[inline]
    fn str(&mut self) -> Result<String, SessionError> {
        let len = self.u32()? as usize;
        let raw = self.take(len)?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| err("invalid utf8 in binary session"))
    }

    #[inline]
    fn opt_i64(&mut self) -> Result<Option<i64>, SessionError> {
        match self.u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.i64()?)),
            _ => Err(err("invalid option tag in binary session")),
        }
    }
}

pub type IndexedMediaVec = Vec<((i64, i32), MediaRef)>;

pub fn decode_session(
    bytes: &[u8],
    preserve_indexed: bool,
) -> Result<(ClientSession, Option<IndexedMediaVec>), SessionError> {
    if !bytes.starts_with(BINARY_MAGIC) {
        return Err(err("missing binary session magic"));
    }
    let mut r = Reader {
        buf: &bytes[BINARY_MAGIC.len()..],
    };
    let snapshot = decode_snapshot(&mut r)?;
    let user_id = r.opt_i64()?;

    let peer_count = r.count(25)?;
    let mut peers = HashMap::with_capacity(peer_count);
    for _ in 0..peer_count {
        let chat_id = r.i64()?;
        let flags = r.u8()?;
        let kind = match flags & 0b11 {
            0 => PeerKind::User,
            1 => PeerKind::Chat,
            2 => PeerKind::Channel,
            _ => return Err(err("invalid peer kind in binary session")),
        };
        let min_hash = (flags & 0b100) != 0;
        let id = r.i64()?;
        let access_hash = r.i64()?;
        peers.insert(
            chat_id,
            CachedPeer {
                kind,
                id,
                access_hash,
                min_hash,
            },
        );
    }

    let updates = match r.u8()? {
        0 => None,
        1 => Some(UpdatesStateDto {
            pts: r.i32()?,
            qts: r.i32()?,
            date: r.i32()?,
            seq: r.i32()?,
        }),
        _ => return Err(err("invalid updates tag in binary session")),
    };

    let media_count = r.count(10)?;
    let mut media_indexed = if preserve_indexed {
        Some(Vec::with_capacity(media_count))
    } else {
        None
    };
    let mut media = if preserve_indexed {
        HashMap::new()
    } else {
        HashMap::with_capacity(media_count)
    };
    let mut media_order = if preserve_indexed {
        Vec::new()
    } else {
        Vec::with_capacity(media_count)
    };

    for _ in 0..media_count {
        match r.u8()? {
            0 => {
                let chat_id = r.i64()?;
                let msg_id = r.i32()?;
                let entry = decode_media_ref(&mut r)?;
                if let Some(indexed) = media_indexed.as_mut() {
                    indexed.push(((chat_id, msg_id), entry));
                } else {
                    let key = format!("{chat_id}:{msg_id}");
                    media_order.push(key.clone());
                    media.insert(key, entry);
                }
            }
            1 => {
                let key = r.str()?;
                let entry = decode_media_ref(&mut r)?;
                if let Some(indexed) = media_indexed.as_mut() {
                    let mut parts = key.splitn(2, ':');
                    if let (Some(c), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<i64>().ok()),
                        parts.next().and_then(|s| s.parse::<i32>().ok()),
                    ) {
                        indexed.push(((c, m), entry));
                    }
                } else {
                    media_order.push(key.clone());
                    media.insert(key, entry);
                }
            }
            _ => return Err(err("invalid media key tag in binary session")),
        }
    }

    let cpts_count = r.count(12)?;
    let mut channel_pts = HashMap::with_capacity(cpts_count);
    for _ in 0..cpts_count {
        let chat_id = r.i64()?;
        let pts = r.i32()?;
        channel_pts.insert(chat_id, pts);
    }

    let crec_count = r.count(17)?;
    let mut channel_recovery = VecDeque::with_capacity(crec_count);
    for _ in 0..crec_count {
        let chat_id = r.i64()?;
        let due_at = r.u64()?;
        let watching = r.u8()? != 0;
        channel_recovery.push_back(ChannelRecovery {
            chat_id,
            due_at,
            watching,
        });
    }

    let flood_count = r.count(16)?;
    let mut channel_flood_until = HashMap::with_capacity(flood_count);
    for _ in 0..flood_count {
        let chat_id = r.i64()?;
        let until = r.u64()?;
        channel_flood_until.insert(chat_id, until);
    }

    let seen_count = r.count(12)?;
    let mut seen_messages = HashSet::with_capacity(seen_count);
    for _ in 0..seen_count {
        let chat_id = r.i64()?;
        let msg_id = r.i32()?;
        seen_messages.insert((chat_id, msg_id));
    }

    let session_dead = r.u8()? != 0;
    let tok_count = r.count(4)?;
    let mut logout_tokens = Vec::with_capacity(tok_count);
    for _ in 0..tok_count {
        logout_tokens.push(r.bytes()?);
    }

    let new_session = match r.u8()? {
        0 => None,
        1 => Some(NewSessionMetadata {
            first_msg_id: r.i64()?,
            unique_id: r.i64()?,
            server_salt: r.i64()?,
        }),
        _ => return Err(err("invalid new_session tag in binary session")),
    };

    let test_dc = r.u8()? != 0;

    let dck_count = r.count(12)?;
    let mut dc_auth_keys = HashMap::with_capacity(dck_count);
    for _ in 0..dck_count {
        let dc_id = r.i32()?;
        let key = r.bytes()?;
        let salt = r.i64()?;
        dc_auth_keys.insert(dc_id, DcAuthKey { key, salt });
    }

    let journal_len = r.u32()? as usize;
    let journal_bytes = r.take(journal_len)?;
    let journal: UpdateJournal =
        serde_json::from_slice(journal_bytes).map_err(|_| err("invalid journal in binary session"))?;

    if !r.buf.is_empty() {
        return Err(err("trailing bytes in binary session"));
    }

    Ok((
        ClientSession {
            snapshot,
            user_id,
            peers,
            updates,
            media,
            media_order,
            channel_pts,
            channel_recovery,
            channel_flood_until,
            seen_messages,
            session_dead,
            logout_tokens,
            new_session,
            test_dc,
            dc_auth_keys,
            journal,
        },
        media_indexed,
    ))
}

fn decode_snapshot(r: &mut Reader<'_>) -> Result<Snapshot, SessionError> {
    let dc_id = r.i32()?;
    let auth_key = match r.u8()? {
        0 => None,
        1 => Some(r.bytes()?),
        _ => return Err(err("invalid auth_key tag in binary session")),
    };
    let server_salt = r.i64()?;
    let session_id = r.i64()?;
    let last_message_id = r.i64()?;
    let content_sequence = r.u32()?;
    let time_offset_micros = r.i64()?;
    let ack_count = r.count(8)?;
    let mut pending_acknowledgements = BTreeSet::new();
    for _ in 0..ack_count {
        pending_acknowledgements.insert(r.i64()?);
    }
    let rec_count = r.count(9)?;
    let mut received_message_ids = BTreeMap::new();
    for _ in 0..rec_count {
        let id = r.i64()?;
        let ack = r.u8()? != 0;
        received_message_ids.insert(id, ack);
    }
    let attempts = r.u32()?;
    let retry_at_micros = r.opt_i64()?;
    Ok(Snapshot {
        dc_id,
        auth_key,
        server_salt,
        session_id,
        last_message_id,
        content_sequence,
        time_offset_micros,
        pending_acknowledgements,
        received_message_ids,
        reconnect: ReconnectState {
            attempts,
            retry_at_micros,
        },
    })
}

fn decode_media_ref(r: &mut Reader<'_>) -> Result<MediaRef, SessionError> {
    let mask = r.u16()?;
    let kind = r.str()?;
    let cache_key = r.str()?;
    let location = decode_location(r)?;
    let file_size = (mask & (1 << 0) != 0).then(|| r.i64()).transpose()?;
    let thumb_cache_key = (mask & (1 << 1) != 0).then(|| r.str()).transpose()?;
    let thumb_location = (mask & (1 << 2) != 0)
        .then(|| decode_location(r))
        .transpose()?;
    let display_cache_key = (mask & (1 << 3) != 0).then(|| r.str()).transpose()?;
    let display_location = (mask & (1 << 4) != 0)
        .then(|| decode_location(r))
        .transpose()?;
    let sticker_set_id = (mask & (1 << 5) != 0).then(|| r.i64()).transpose()?;
    let sticker_set_access_hash = (mask & (1 << 6) != 0).then(|| r.i64()).transpose()?;
    let source_url = (mask & (1 << 7) != 0).then(|| r.str()).transpose()?;
    let refresh_source = if mask & (1 << 8) != 0 {
        Some(match r.u8()? {
            0 => MediaRefreshSource::InlineBot {
                chat_id: r.i64()?,
                bot_id: r.i64()?,
                query: r.str()?,
                offset: r.str()?,
            },
            1 => MediaRefreshSource::SavedGifs,
            2 => MediaRefreshSource::CustomEmoji,
            _ => return Err(err("invalid refresh_source tag in binary session")),
        })
    } else {
        None
    };
    let webpage_id = (mask & (1 << 9) != 0).then(|| r.i64()).transpose()?;
    let video_start_ms = (mask & (1 << 10) != 0).then(|| r.i32()).transpose()?;
    let avatar_video_preview = if mask & (1 << 11) != 0 {
        let file_size = r.i64()?;
        let start_ms = match r.u8()? {
            0 => None,
            1 => Some(r.i32()?),
            _ => return Err(err("invalid preview tag in binary session")),
        };
        Some(AvatarVideoPreview {
            file_size,
            start_ms,
        })
    } else {
        None
    };
    Ok(MediaRef {
        file_size,
        kind,
        cache_key,
        location,
        thumb_cache_key,
        thumb_location,
        display_cache_key,
        display_location,
        sticker_set_id,
        sticker_set_access_hash,
        source_url,
        refresh_source,
        webpage_id,
        video_start_ms,
        avatar_video_preview,
    })
}

fn decode_location(r: &mut Reader<'_>) -> Result<MediaLocation, SessionError> {
    match r.u8()? {
        0 => Ok(MediaLocation::Photo {
            id: r.i64()?,
            access_hash: r.i64()?,
            file_reference: r.bytes()?,
            thumb_size: r.str()?,
            dc_id: r.i32()?,
        }),
        1 => Ok(MediaLocation::Document {
            id: r.i64()?,
            access_hash: r.i64()?,
            file_reference: r.bytes()?,
            thumb_size: r.str()?,
            dc_id: r.i32()?,
            mime_type: r.str()?,
        }),
        2 => {
            let flags = r.u8()?;
            let peer_kind = match flags & 0b11 {
                0 => PeerKind::User,
                1 => PeerKind::Chat,
                2 => PeerKind::Channel,
                _ => return Err(err("invalid peer_photo kind in binary session")),
            };
            let big = (flags & 0b100) != 0;
            Ok(MediaLocation::PeerPhoto {
                peer_kind,
                peer_id: r.i64()?,
                access_hash: r.i64()?,
                photo_id: r.i64()?,
                big,
                dc_id: r.i32()?,
            })
        }
        3 => Ok(MediaLocation::Inline {
            bytes: r.bytes()?,
            extension: r.str()?,
        }),
        _ => Err(err("invalid media location tag in binary session")),
    }
}
