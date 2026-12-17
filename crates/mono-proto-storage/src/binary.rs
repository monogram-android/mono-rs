//! Compact binary persistence encoding for `ClientSession` (`MPB1`),
//! split hot session (`MPB2`), and compressed cold peer/media cache (`MPC1`).
use crate::client_session::{ChannelRecovery, ClientSession, DcAuthKey, NewSessionMetadata};
use crate::collections::{HashMap, HashMapExt, HashSet, HashSetExt};
use crate::media_types::{AvatarVideoPreview, MediaLocation, MediaRef, MediaRefreshSource};
use crate::peers::{
    CachedPeer, PeerKind, chat_id_for_channel, chat_id_for_chat, chat_id_for_user,
};
use crate::stripped_jpeg::{compact_stripped_jpeg, expand_stripped_jpeg_parts};
use crate::update_journal::UpdateJournal;
use crate::updates_state::UpdatesStateDto;
use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use mono_proto_session::{Error as SessionError, ReconnectState, Snapshot};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};

pub const BINARY_MAGIC: &[u8] = b"\x00MPB\x01";
pub const HOT_BINARY_MAGIC: &[u8] = b"\x00MPB\x02";
pub const CACHE_BINARY_MAGIC: &[u8] = b"\x00MPC\x01";
pub const CACHE_SHARDED_MAGIC: &[u8] = b"\x00MPC\x02";
pub const BINARY_JOURNAL_MAGIC: &[u8] = b"\x00MPJ\x01";
pub const CACHE_SHARD_COUNT: usize = 16;

const CACHE_FLAG_DEFLATE: u8 = 1 << 0;
const MAX_CACHE_UNCOMPRESSED_BYTES: usize = 128 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct ColdShardMeta {
    pub flags: u8,
    pub offset: usize,
    pub uncompressed_len: usize,
    pub compressed_len: usize,
    pub crc32: u32,
}

#[derive(Clone, Debug)]
pub struct ColdCacheDirectory {
    pub generation: i64,
    pub shards: Vec<ColdShardMeta>,
}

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

pub struct BorrowedHotSession<'a> {
    pub snapshot: &'a Snapshot,
    pub user_id: Option<i64>,
    pub updates: Option<&'a UpdatesStateDto>,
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

pub struct BorrowedColdCache<'a> {
    pub account_generation: i64,
    pub peers: &'a HashMap<i64, CachedPeer>,
    pub media: Vec<(MediaKeyRef<'a>, Cow<'a, MediaRef>)>,
}

pub struct DecodedColdCache {
    pub peers: HashMap<i64, CachedPeer>,
    pub media: HashMap<String, MediaRef>,
    pub media_order: Vec<String>,
    pub media_indexed: Option<IndexedMediaVec>,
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

    encode_updates(session.updates, out);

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

    encode_hot_tail(
        session.channel_pts,
        session.channel_recovery,
        session.channel_flood_until,
        session.seen_messages,
        session.session_dead,
        session.logout_tokens,
        session.new_session,
        session.test_dc,
        session.dc_auth_keys,
        session.journal,
        out,
    )
}

pub fn encode_hot_into(
    hot: &BorrowedHotSession<'_>,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    out.extend_from_slice(HOT_BINARY_MAGIC);
    encode_snapshot(hot.snapshot, out)?;
    write_opt_i64(hot.user_id, out);
    encode_updates(hot.updates, out);
    encode_hot_tail(
        hot.channel_pts,
        hot.channel_recovery,
        hot.channel_flood_until,
        hot.seen_messages,
        hot.session_dead,
        hot.logout_tokens,
        hot.new_session,
        hot.test_dc,
        hot.dc_auth_keys,
        hot.journal,
        out,
    )
}

fn encode_updates(updates: Option<&UpdatesStateDto>, out: &mut Vec<u8>) {
    match updates {
        Some(u) => {
            out.push(1);
            out.extend_from_slice(&u.pts.to_le_bytes());
            out.extend_from_slice(&u.qts.to_le_bytes());
            out.extend_from_slice(&u.date.to_le_bytes());
            out.extend_from_slice(&u.seq.to_le_bytes());
        }
        None => out.push(0),
    }
}

#[allow(clippy::too_many_arguments)]
fn encode_hot_tail(
    channel_pts: &HashMap<i64, i32>,
    channel_recovery: &VecDeque<ChannelRecovery>,
    channel_flood_until: &HashMap<i64, u64>,
    seen_messages: &HashSet<(i64, i32)>,
    session_dead: bool,
    logout_tokens: &[Vec<u8>],
    new_session: Option<&NewSessionMetadata>,
    test_dc: bool,
    dc_auth_keys: &HashMap<i32, DcAuthKey>,
    journal: &UpdateJournal,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    write_u32(channel_pts.len(), out)?;
    for (&chat_id, &pts) in channel_pts {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&pts.to_le_bytes());
    }

    write_u32(channel_recovery.len(), out)?;
    for item in channel_recovery {
        out.extend_from_slice(&item.chat_id.to_le_bytes());
        out.extend_from_slice(&item.due_at.to_le_bytes());
        out.push(u8::from(item.watching));
    }

    write_u32(channel_flood_until.len(), out)?;
    for (&chat_id, &until) in channel_flood_until {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&until.to_le_bytes());
    }

    write_u32(seen_messages.len(), out)?;
    for &(chat_id, msg_id) in seen_messages {
        out.extend_from_slice(&chat_id.to_le_bytes());
        out.extend_from_slice(&msg_id.to_le_bytes());
    }

    out.push(u8::from(session_dead));
    write_u32(logout_tokens.len(), out)?;
    for tok in logout_tokens {
        write_bytes(tok, out)?;
    }

    match new_session {
        Some(meta) => {
            out.push(1);
            out.extend_from_slice(&meta.first_msg_id.to_le_bytes());
            out.extend_from_slice(&meta.unique_id.to_le_bytes());
            out.extend_from_slice(&meta.server_salt.to_le_bytes());
        }
        None => out.push(0),
    }

    out.push(u8::from(test_dc));

    write_u32(dc_auth_keys.len(), out)?;
    for (&dc_id, dc_key) in dc_auth_keys {
        out.extend_from_slice(&dc_id.to_le_bytes());
        write_bytes(&dc_key.key, out)?;
        out.extend_from_slice(&dc_key.salt.to_le_bytes());
    }

    let mut journal_bytes = Vec::new();
    encode_journal_into(journal, &mut journal_bytes)?;
    write_bytes(&journal_bytes, out)?;
    Ok(())
}

fn encode_journal_into(
    journal: &UpdateJournal,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    out.extend_from_slice(BINARY_JOURNAL_MAGIC);
    out.extend_from_slice(&journal.account_generation.to_le_bytes());
    out.extend_from_slice(&journal.next_batch_id.to_le_bytes());
    write_u32(journal.batches.len(), out)?;
    for batch in &journal.batches {
        out.extend_from_slice(&batch.batch_id.to_le_bytes());
        write_u32(batch.approx_bytes, out)?;
        encode_updates(batch.cursor_after.as_ref(), out);
        write_u32(batch.channel_pts_after.len(), out)?;
        for &(chat_id, pts) in &batch.channel_pts_after {
            out.extend_from_slice(&chat_id.to_le_bytes());
            out.extend_from_slice(&pts.to_le_bytes());
        }
        let events_bytes =
            serde_json::to_vec(&batch.events).map_err(|_| err("journal encoding failed"))?;
        write_bytes(&events_bytes, out)?;
    }
    Ok(())
}

fn peer_shard(chat_id: i64) -> usize {
    (chat_id.unsigned_abs() as usize) % CACHE_SHARD_COUNT
}

fn media_shard(key: &MediaKeyRef<'_>) -> usize {
    match key {
        MediaKeyRef::Pair(chat_id, _) => peer_shard(*chat_id),
        MediaKeyRef::Str(raw) => {
            if let Some((c_str, _)) = raw.split_once(':')
                && let Ok(chat_id) = c_str.parse::<i64>()
            {
                return peer_shard(chat_id);
            }
            (crc32fast::hash(raw.as_bytes()) as usize) % CACHE_SHARD_COUNT
        }
    }
}

fn encode_cold_shard(
    peers: &[(i64, &CachedPeer)],
    media: &[(usize, &(MediaKeyRef<'_>, Cow<'_, MediaRef>))],
) -> Result<(u8, u32, Vec<u8>, u32), SessionError> {
    let raw_cap = 16 + peers.len() * 14 + media.len() * 72;
    let mut raw = Vec::with_capacity(raw_cap);
    write_varuint(peers.len() as u64, &mut raw);
    for &(chat_id, peer) in peers {
        let kind_bits = match peer.kind {
            PeerKind::User => 0_u8,
            PeerKind::Chat => 1_u8,
            PeerKind::Channel => 2_u8,
        };
        let derived_chat_id = match peer.kind {
            PeerKind::User => chat_id_for_user(peer.id),
            PeerKind::Chat => chat_id_for_chat(peer.id),
            PeerKind::Channel => chat_id_for_channel(peer.id),
        };
        let id_derived = derived_chat_id == chat_id;
        let zero_access_hash = peer.access_hash == 0;
        let flags = kind_bits
            | ((peer.min_hash as u8) << 2)
            | ((u8::from(id_derived)) << 3)
            | ((u8::from(zero_access_hash)) << 4);
        raw.extend_from_slice(&chat_id.to_le_bytes());
        raw.push(flags);
        if !id_derived {
            raw.extend_from_slice(&peer.id.to_le_bytes());
        }
        if !zero_access_hash {
            raw.extend_from_slice(&peer.access_hash.to_le_bytes());
        }
    }

    write_varuint(media.len() as u64, &mut raw);
    for &(orig_idx, (key, entry)) in media {
        write_varuint(orig_idx as u64, &mut raw);
        match key {
            MediaKeyRef::Pair(chat_id, msg_id) => {
                raw.push(0);
                raw.extend_from_slice(&chat_id.to_le_bytes());
                raw.extend_from_slice(&msg_id.to_le_bytes());
            }
            MediaKeyRef::Str(text) => {
                raw.push(1);
                write_str_v2(text, &mut raw)?;
            }
        }
        encode_media_ref_v2(entry, &mut raw)?;
    }

    if raw.len() > MAX_CACHE_UNCOMPRESSED_BYTES {
        return Err(err("cold cache shard exceeds maximum size"));
    }
    let uncompressed_len =
        u32::try_from(raw.len()).map_err(|_| err("cold cache length overflow"))?;
    let mut encoder = DeflateEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::fast());
    encoder
        .write_all(&raw)
        .map_err(|_| err("cold cache compression failed"))?;
    let compressed = encoder
        .finish()
        .map_err(|_| err("cold cache compression finish failed"))?;

    let (flags, payload) = if compressed.len() < raw.len() {
        (CACHE_FLAG_DEFLATE, compressed)
    } else {
        (0_u8, raw)
    };
    let crc = crc32fast::hash(&payload);
    Ok((flags, uncompressed_len, payload, crc))
}

pub fn encode_cold_cache_into(
    cold: &BorrowedColdCache<'_>,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    let mut peer_shards: [Vec<(i64, &CachedPeer)>; CACHE_SHARD_COUNT] = Default::default();
    for (&chat_id, peer) in cold.peers {
        peer_shards[peer_shard(chat_id)].push((chat_id, peer));
    }
    let mut media_shards: [Vec<(usize, &(MediaKeyRef<'_>, Cow<'_, MediaRef>))>; CACHE_SHARD_COUNT] =
        Default::default();
    for (idx, item) in cold.media.iter().enumerate() {
        media_shards[media_shard(&item.0)].push((idx, item));
    }

    let mut encoded_shards = Vec::with_capacity(CACHE_SHARD_COUNT);
    let mut total_payload_bytes = 0_usize;
    let mut total_uncompressed_bytes = 0_usize;
    for idx in 0..CACHE_SHARD_COUNT {
        let shard = encode_cold_shard(&peer_shards[idx], &media_shards[idx])?;
        total_uncompressed_bytes = total_uncompressed_bytes.saturating_add(shard.1 as usize);
        if total_uncompressed_bytes > MAX_CACHE_UNCOMPRESSED_BYTES {
            return Err(err("cold cache exceeds maximum size"));
        }
        total_payload_bytes = total_payload_bytes.saturating_add(shard.2.len());
        encoded_shards.push(shard);
    }

    out.reserve(CACHE_SHARDED_MAGIC.len() + 9 + CACHE_SHARD_COUNT * 13 + total_payload_bytes);
    out.extend_from_slice(CACHE_SHARDED_MAGIC);
    out.extend_from_slice(&cold.account_generation.to_le_bytes());
    out.push(CACHE_SHARD_COUNT as u8);
    for &(flags, uncompressed_len, ref payload, crc) in &encoded_shards {
        let compressed_len =
            u32::try_from(payload.len()).map_err(|_| err("cold cache shard length overflow"))?;
        out.push(flags);
        out.extend_from_slice(&uncompressed_len.to_le_bytes());
        out.extend_from_slice(&compressed_len.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
    }
    for (_, _, payload, _) in encoded_shards {
        out.extend_from_slice(&payload);
    }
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
    encode_media_optional_tail(media, out, false)
}

#[inline]
fn is_suffixed(base: &str, suffix: &str, candidate: &str) -> bool {
    candidate.len() == base.len() + suffix.len()
        && candidate.starts_with(base)
        && candidate.ends_with(suffix)
}

fn encode_media_ref_v2(media: &MediaRef, out: &mut Vec<u8>) -> Result<(), SessionError> {
    let thumb_same_key = media
        .thumb_cache_key
        .as_deref()
        .is_some_and(|k| is_suffixed(&media.cache_key, ":thumb", k));
    let display_small_key = media
        .display_cache_key
        .as_deref()
        .is_some_and(|k| is_suffixed(&media.cache_key, ":small", k));
    let display_disp_key = !display_small_key
        && media
            .display_cache_key
            .as_deref()
            .is_some_and(|k| is_suffixed(&media.cache_key, ":display", k));
    let display_small_peer_photo = matches!(
        (&media.location, &media.display_location),
        (
            MediaLocation::PeerPhoto {
                peer_kind: k1,
                peer_id: p1,
                access_hash: a1,
                photo_id: ph1,
                big: true,
                dc_id: d1,
            },
            Some(MediaLocation::PeerPhoto {
                peer_kind: k2,
                peer_id: p2,
                access_hash: a2,
                photo_id: ph2,
                big: false,
                dc_id: d2,
            }),
        ) if k1 == k2 && p1 == p2 && a1 == a2 && ph1 == ph2 && d1 == d2
    );

    let mut mask = 0_u16;
    if media.file_size.is_some() {
        mask |= 1 << 0;
    }
    if thumb_same_key {
        mask |= 1 << 12;
    } else if media.thumb_cache_key.is_some() {
        mask |= 1 << 1;
    }
    if media.thumb_location.is_some() {
        mask |= 1 << 2;
    }
    if display_small_key {
        mask |= 1 << 13;
    } else if display_disp_key {
        mask |= 1 << 14;
    } else if media.display_cache_key.is_some() {
        mask |= 1 << 3;
    }
    if display_small_peer_photo {
        mask |= 1 << 15;
    } else if media.display_location.is_some() {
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
    write_kind_v2(&media.kind, out)?;
    write_str_v2(&media.cache_key, out)?;
    encode_location_v2(&media.location, None, out)?;

    if let Some(size) = media.file_size {
        out.extend_from_slice(&size.to_le_bytes());
    }
    if (mask & (1 << 1)) != 0
        && let Some(s) = &media.thumb_cache_key
    {
        write_str_v2(s, out)?;
    }
    if let Some(loc) = &media.thumb_location {
        encode_location_v2(loc, Some(&media.location), out)?;
    }
    if (mask & (1 << 3)) != 0
        && let Some(s) = &media.display_cache_key
    {
        write_str_v2(s, out)?;
    }
    if (mask & (1 << 4)) != 0
        && let Some(loc) = &media.display_location
    {
        encode_location_v2(loc, Some(&media.location), out)?;
    }
    encode_media_optional_tail(media, out, true)
}

fn encode_media_optional_tail(
    media: &MediaRef,
    out: &mut Vec<u8>,
    v2: bool,
) -> Result<(), SessionError> {
    if let Some(v) = media.sticker_set_id {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(v) = media.sticker_set_access_hash {
        out.extend_from_slice(&v.to_le_bytes());
    }
    if let Some(s) = &media.source_url {
        if v2 {
            write_str_v2(s, out)?;
        } else {
            write_str(s, out)?;
        }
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
                if v2 {
                    write_str_v2(query, out)?;
                    write_str_v2(offset, out)?;
                } else {
                    write_str(query, out)?;
                    write_str(offset, out)?;
                }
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

fn encode_location_v2(
    loc: &MediaLocation,
    primary: Option<&MediaLocation>,
    out: &mut Vec<u8>,
) -> Result<(), SessionError> {
    if let Some(primary) = primary {
        match (primary, loc) {
            (
                MediaLocation::Photo {
                    id: id1,
                    access_hash: ah1,
                    file_reference: fr1,
                    dc_id: dc1,
                    ..
                },
                MediaLocation::Photo {
                    id: id2,
                    access_hash: ah2,
                    file_reference: fr2,
                    thumb_size,
                    dc_id: dc2,
                },
            ) if id1 == id2 && ah1 == ah2 && fr1 == fr2 && dc1 == dc2 => {
                out.push(7);
                write_str_v2(thumb_size, out)?;
                return Ok(());
            }
            (
                MediaLocation::Document {
                    id: id1,
                    access_hash: ah1,
                    file_reference: fr1,
                    dc_id: dc1,
                    mime_type: m1,
                    ..
                },
                MediaLocation::Document {
                    id: id2,
                    access_hash: ah2,
                    file_reference: fr2,
                    thumb_size,
                    dc_id: dc2,
                    mime_type: m2,
                },
            ) if id1 == id2 && ah1 == ah2 && fr1 == fr2 && dc1 == dc2 && m1 == m2 => {
                out.push(6);
                write_str_v2(thumb_size, out)?;
                return Ok(());
            }
            _ => {}
        }
    }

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
            write_bytes_v2(file_reference, out)?;
            write_str_v2(thumb_size, out)?;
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
            write_bytes_v2(file_reference, out)?;
            write_str_v2(thumb_size, out)?;
            out.extend_from_slice(&dc_id.to_le_bytes());
            write_mime_v2(mime_type, out)?;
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
            if extension == "jpg" {
                if let Some((height, width, scan)) = compact_stripped_jpeg(bytes) {
                    out.push(4);
                    out.push(height);
                    out.push(width);
                    write_bytes_v2(scan, out)?;
                } else {
                    out.push(5);
                    write_bytes_v2(bytes, out)?;
                }
            } else {
                out.push(3);
                write_bytes_v2(bytes, out)?;
                write_str_v2(extension, out)?;
            }
        }
    }
    Ok(())
}

#[inline]
fn write_kind_v2(kind: &str, out: &mut Vec<u8>) -> Result<(), SessionError> {
    let tag = match kind {
        "photo" => 1,
        "document" => 2,
        "video" => 3,
        "gif" => 4,
        "sticker" => 5,
        "sticker_animated" => 6,
        "sticker_video" => 7,
        "voice" => 8,
        "audio" => 9,
        "video_note" => 10,
        "video_avatar" => 11,
        "webpage" => 12,
        "webpage_owner" => 13,
        _ => {
            out.push(0);
            return write_str_v2(kind, out);
        }
    };
    out.push(tag);
    Ok(())
}

#[inline]
fn write_mime_v2(mime: &str, out: &mut Vec<u8>) -> Result<(), SessionError> {
    let tag = match mime {
        "" => 1,
        "image/webp" => 2,
        "application/x-tgsticker" => 3,
        "video/mp4" => 4,
        "video/webm" => 5,
        "audio/ogg" => 6,
        "audio/mpeg" => 7,
        "image/jpeg" => 8,
        "image/png" => 9,
        "application/octet-stream" => 10,
        _ => {
            out.push(0);
            return write_str_v2(mime, out);
        }
    };
    out.push(tag);
    Ok(())
}

#[inline]
fn write_varuint(mut val: u64, out: &mut Vec<u8>) {
    while val >= 0x80 {
        out.push((val as u8) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

#[inline]
fn write_bytes_v2(bytes: &[u8], out: &mut Vec<u8>) -> Result<(), SessionError> {
    if u32::try_from(bytes.len()).is_err() {
        return Err(err("session binary length overflow"));
    }
    write_varuint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
    Ok(())
}

#[inline]
fn write_str_v2(s: &str, out: &mut Vec<u8>) -> Result<(), SessionError> {
    write_bytes_v2(s.as_bytes(), out)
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
    fn varuint(&mut self) -> Result<usize, SessionError> {
        let mut out = 0_u64;
        let mut shift = 0_u32;
        for _ in 0..5 {
            let b = self.u8()?;
            out |= u64::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return usize::try_from(out)
                    .map_err(|_| err("varint length overflow in binary session"));
            }
            shift += 7;
        }
        Err(err("corrupt varint in binary session"))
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
    fn count_v2(&mut self, min_item_bytes: usize) -> Result<usize, SessionError> {
        let count = self.varuint()?;
        if min_item_bytes > 0 && count > self.buf.len() / min_item_bytes {
            return Err(err("corrupt binary cache count"));
        }
        Ok(count)
    }

    #[inline]
    fn bytes(&mut self) -> Result<Vec<u8>, SessionError> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }

    #[inline]
    fn bytes_v2(&mut self) -> Result<&'a [u8], SessionError> {
        let len = self.varuint()?;
        self.take(len)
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
    fn str_v2(&mut self) -> Result<String, SessionError> {
        let raw = self.bytes_v2()?;
        std::str::from_utf8(raw)
            .map(str::to_owned)
            .map_err(|_| err("invalid utf8 in binary cache"))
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

    let updates = decode_updates(&mut r)?;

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

    let tail = decode_hot_tail(&mut r)?;
    Ok((
        ClientSession {
            snapshot,
            user_id,
            peers,
            updates,
            media,
            media_order,
            channel_pts: tail.channel_pts,
            channel_recovery: tail.channel_recovery,
            channel_flood_until: tail.channel_flood_until,
            seen_messages: tail.seen_messages,
            session_dead: tail.session_dead,
            logout_tokens: tail.logout_tokens,
            new_session: tail.new_session,
            test_dc: tail.test_dc,
            dc_auth_keys: tail.dc_auth_keys,
            journal: tail.journal,
        },
        media_indexed,
    ))
}

pub fn decode_hot_session(bytes: &[u8]) -> Result<ClientSession, SessionError> {
    if !bytes.starts_with(HOT_BINARY_MAGIC) {
        return Err(err("missing hot binary session magic"));
    }
    let mut r = Reader {
        buf: &bytes[HOT_BINARY_MAGIC.len()..],
    };
    let snapshot = decode_snapshot(&mut r)?;
    let user_id = r.opt_i64()?;
    let updates = decode_updates(&mut r)?;
    let tail = decode_hot_tail(&mut r)?;
    Ok(ClientSession {
        snapshot,
        user_id,
        peers: HashMap::new(),
        updates,
        media: HashMap::new(),
        media_order: Vec::new(),
        channel_pts: tail.channel_pts,
        channel_recovery: tail.channel_recovery,
        channel_flood_until: tail.channel_flood_until,
        seen_messages: tail.seen_messages,
        session_dead: tail.session_dead,
        logout_tokens: tail.logout_tokens,
        new_session: tail.new_session,
        test_dc: tail.test_dc,
        dc_auth_keys: tail.dc_auth_keys,
        journal: tail.journal,
    })
}

pub fn decode_cold_cache_directory(
    bytes: &[u8],
    expected_account_generation: i64,
) -> Result<ColdCacheDirectory, SessionError> {
    if !bytes.starts_with(CACHE_SHARDED_MAGIC) {
        return Err(err("missing sharded binary cache magic"));
    }
    let mut r = Reader {
        buf: &bytes[CACHE_SHARDED_MAGIC.len()..],
    };
    let generation = r.i64()?;
    if generation != expected_account_generation {
        return Err(err("binary cache account generation mismatch"));
    }
    let shard_count = r.u8()? as usize;
    if shard_count == 0 || shard_count > 64 {
        return Err(err("invalid shard count in binary cache"));
    }
    let mut shards = Vec::with_capacity(shard_count);
    let mut offset = CACHE_SHARDED_MAGIC.len() + 9 + shard_count * 13;
    let mut total_uncompressed = 0_usize;
    for _ in 0..shard_count {
        let flags = r.u8()?;
        if (flags & !CACHE_FLAG_DEFLATE) != 0 {
            return Err(err("invalid binary cache flags"));
        }
        let uncompressed_len = r.u32()? as usize;
        let compressed_len = r.u32()? as usize;
        let crc32 = r.u32()?;
        total_uncompressed = total_uncompressed.saturating_add(uncompressed_len);
        if total_uncompressed > MAX_CACHE_UNCOMPRESSED_BYTES
            || offset.saturating_add(compressed_len) > bytes.len()
        {
            return Err(err("binary cache shard out of bounds"));
        }
        shards.push(ColdShardMeta {
            flags,
            offset,
            uncompressed_len,
            compressed_len,
            crc32,
        });
        offset += compressed_len;
    }
    if offset != bytes.len() {
        return Err(err("trailing bytes in sharded binary cache"));
    }
    Ok(ColdCacheDirectory { generation, shards })
}

pub fn decode_cold_cache_shard(
    bytes: &[u8],
    dir: &ColdCacheDirectory,
    shard_index: usize,
    preserve_indexed: bool,
) -> Result<DecodedColdCache, SessionError> {
    let mut ordered = decode_cold_cache_shard_ordered(bytes, dir, shard_index, preserve_indexed)?;
    if let Some(indexed) = ordered.media_indexed.as_mut() {
        indexed.sort_by_key(|(idx, _)| *idx);
    }
    ordered.media_order.sort_by_key(|(idx, _)| *idx);
    Ok(DecodedColdCache {
        peers: ordered.peers,
        media: ordered.media,
        media_order: ordered.media_order.into_iter().map(|(_, k)| k).collect(),
        media_indexed: ordered
            .media_indexed
            .map(|v| v.into_iter().map(|(_, item)| item).collect()),
    })
}

struct OrderedShardCache {
    peers: HashMap<i64, CachedPeer>,
    media: HashMap<String, MediaRef>,
    media_order: Vec<(usize, String)>,
    media_indexed: Option<Vec<(usize, ((i64, i32), MediaRef))>>,
}

fn decode_cold_cache_shard_ordered(
    bytes: &[u8],
    dir: &ColdCacheDirectory,
    shard_index: usize,
    preserve_indexed: bool,
) -> Result<OrderedShardCache, SessionError> {
    let meta = dir
        .shards
        .get(shard_index)
        .ok_or_else(|| err("shard index out of bounds"))?;
    let payload = &bytes[meta.offset..meta.offset + meta.compressed_len];
    if crc32fast::hash(payload) != meta.crc32 {
        return Err(err("binary cache shard checksum mismatch"));
    }
    decode_cold_payload(payload, meta.flags, meta.uncompressed_len, preserve_indexed, true)
}

pub fn decode_cold_cache(
    bytes: &[u8],
    expected_account_generation: i64,
    preserve_indexed: bool,
) -> Result<DecodedColdCache, SessionError> {
    if bytes.starts_with(CACHE_SHARDED_MAGIC) {
        let dir = decode_cold_cache_directory(bytes, expected_account_generation)?;
        let mut peers = HashMap::new();
        let mut media = HashMap::new();
        let mut media_order = Vec::new();
        let mut media_indexed = preserve_indexed.then(Vec::new);
        let mut intact_shards = 0_usize;
        for shard_idx in 0..dir.shards.len() {
            match decode_cold_cache_shard_ordered(bytes, &dir, shard_idx, preserve_indexed) {
                Ok(shard) => {
                    intact_shards += 1;
                    peers.extend(shard.peers);
                    media.extend(shard.media);
                    media_order.extend(shard.media_order);
                    if let (Some(dst), Some(src)) = (media_indexed.as_mut(), shard.media_indexed) {
                        dst.extend(src);
                    }
                }
                Err(_) => {
                    crate::perf::count("session_load.cache_shard_corrupt");
                }
            }
        }
        if intact_shards == 0 {
            return Err(err("all binary cache shards corrupt"));
        }
        media_order.sort_by_key(|(idx, _)| *idx);
        if let Some(indexed) = media_indexed.as_mut() {
            indexed.sort_by_key(|(idx, _)| *idx);
        }
        return Ok(DecodedColdCache {
            peers,
            media,
            media_order: media_order.into_iter().map(|(_, k)| k).collect(),
            media_indexed: media_indexed.map(|v| v.into_iter().map(|(_, item)| item).collect()),
        });
    }
    if !bytes.starts_with(CACHE_BINARY_MAGIC) {
        return Err(err("missing binary cache magic"));
    }
    let mut r = Reader {
        buf: &bytes[CACHE_BINARY_MAGIC.len()..],
    };
    let flags = r.u8()?;
    if (flags & !CACHE_FLAG_DEFLATE) != 0 {
        return Err(err("invalid binary cache flags"));
    }
    let generation = r.i64()?;
    if generation != expected_account_generation {
        return Err(err("binary cache account generation mismatch"));
    }
    let uncompressed_len = r.u32()? as usize;
    if uncompressed_len > MAX_CACHE_UNCOMPRESSED_BYTES {
        return Err(err("binary cache exceeds maximum uncompressed size"));
    }
    let ordered = decode_cold_payload(r.buf, flags, uncompressed_len, preserve_indexed, false)?;
    Ok(DecodedColdCache {
        peers: ordered.peers,
        media: ordered.media,
        media_order: ordered.media_order.into_iter().map(|(_, k)| k).collect(),
        media_indexed: ordered
            .media_indexed
            .map(|v| v.into_iter().map(|(_, item)| item).collect()),
    })
}

fn decode_cold_payload(
    payload: &[u8],
    flags: u8,
    uncompressed_len: usize,
    preserve_indexed: bool,
    sharded: bool,
) -> Result<OrderedShardCache, SessionError> {
    let decompressed_buf;
    let inner = if (flags & CACHE_FLAG_DEFLATE) != 0 {
        let mut decoder = DeflateDecoder::new(payload).take((uncompressed_len as u64) + 1);
        let mut out = Vec::with_capacity(uncompressed_len);
        decoder
            .read_to_end(&mut out)
            .map_err(|_| err("invalid deflated binary cache"))?;
        if out.len() != uncompressed_len {
            return Err(err("binary cache size mismatch"));
        }
        decompressed_buf = out;
        &decompressed_buf[..]
    } else {
        if payload.len() != uncompressed_len {
            return Err(err("binary cache raw size mismatch"));
        }
        payload
    };

    let mut cr = Reader { buf: inner };
    let peer_count = cr.count_v2(9)?;
    let mut peers = HashMap::with_capacity(peer_count);
    for _ in 0..peer_count {
        let chat_id = cr.i64()?;
        let pflags = cr.u8()?;
        let kind = match pflags & 0b11 {
            0 => PeerKind::User,
            1 => PeerKind::Chat,
            2 => PeerKind::Channel,
            _ => return Err(err("invalid peer kind in binary cache")),
        };
        let min_hash = (pflags & 0b100) != 0;
        let id_derived = (pflags & 0b1000) != 0;
        let zero_access_hash = (pflags & 0b1_0000) != 0;
        let id = if id_derived {
            match kind {
                PeerKind::User => chat_id,
                PeerKind::Chat => -chat_id,
                PeerKind::Channel => -chat_id - 1_000_000_000_000,
            }
        } else {
            cr.i64()?
        };
        let access_hash = if zero_access_hash { 0 } else { cr.i64()? };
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

    let media_count = cr.count_v2(8)?;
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

    for local_idx in 0..media_count {
        let orig_idx = if sharded {
            usize::try_from(cr.varuint()?).map_err(|_| err("media order overflow"))?
        } else {
            local_idx
        };
        match cr.u8()? {
            0 => {
                let chat_id = cr.i64()?;
                let msg_id = cr.i32()?;
                let entry = decode_media_ref_v2(&mut cr)?;
                if let Some(indexed) = media_indexed.as_mut() {
                    indexed.push((orig_idx, ((chat_id, msg_id), entry)));
                } else {
                    let key = format!("{chat_id}:{msg_id}");
                    media_order.push((orig_idx, key.clone()));
                    media.insert(key, entry);
                }
            }
            1 => {
                let key = cr.str_v2()?;
                let entry = decode_media_ref_v2(&mut cr)?;
                if let Some(indexed) = media_indexed.as_mut() {
                    let mut parts = key.splitn(2, ':');
                    if let (Some(c), Some(m)) = (
                        parts.next().and_then(|s| s.parse::<i64>().ok()),
                        parts.next().and_then(|s| s.parse::<i32>().ok()),
                    ) {
                        indexed.push((orig_idx, ((c, m), entry)));
                    }
                } else {
                    media_order.push((orig_idx, key.clone()));
                    media.insert(key, entry);
                }
            }
            _ => return Err(err("invalid media key tag in binary cache")),
        }
    }

    if !cr.buf.is_empty() {
        return Err(err("trailing bytes in binary cache"));
    }

    Ok(OrderedShardCache {
        peers,
        media,
        media_order,
        media_indexed,
    })
}

struct HotTail {
    channel_pts: HashMap<i64, i32>,
    channel_recovery: VecDeque<ChannelRecovery>,
    channel_flood_until: HashMap<i64, u64>,
    seen_messages: HashSet<(i64, i32)>,
    session_dead: bool,
    logout_tokens: Vec<Vec<u8>>,
    new_session: Option<NewSessionMetadata>,
    test_dc: bool,
    dc_auth_keys: HashMap<i32, DcAuthKey>,
    journal: UpdateJournal,
}

fn decode_updates(r: &mut Reader<'_>) -> Result<Option<UpdatesStateDto>, SessionError> {
    match r.u8()? {
        0 => Ok(None),
        1 => Ok(Some(UpdatesStateDto {
            pts: r.i32()?,
            qts: r.i32()?,
            date: r.i32()?,
            seq: r.i32()?,
        })),
        _ => Err(err("invalid updates tag in binary session")),
    }
}

fn decode_hot_tail(r: &mut Reader<'_>) -> Result<HotTail, SessionError> {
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
    let journal = decode_journal(journal_bytes)?;

    if !r.buf.is_empty() {
        return Err(err("trailing bytes in binary session"));
    }

    Ok(HotTail {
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
    })
}

fn decode_journal(bytes: &[u8]) -> Result<UpdateJournal, SessionError> {
    if !bytes.starts_with(BINARY_JOURNAL_MAGIC) {
        return serde_json::from_slice(bytes).map_err(|_| err("invalid journal in binary session"));
    }
    let mut r = Reader {
        buf: &bytes[BINARY_JOURNAL_MAGIC.len()..],
    };
    let account_generation = r.i64()?;
    let next_batch_id = r.i64()?;
    let count = r.count(17)?;
    let mut batches = VecDeque::with_capacity(count);
    for _ in 0..count {
        let batch_id = r.i64()?;
        let approx_bytes = r.u32()? as usize;
        let cursor_after = decode_updates(&mut r)?;
        let cpts_count = r.count(12)?;
        let mut channel_pts_after = Vec::with_capacity(cpts_count);
        for _ in 0..cpts_count {
            channel_pts_after.push((r.i64()?, r.i32()?));
        }
        let events_len = r.u32()? as usize;
        let events_bytes = r.take(events_len)?;
        let events = serde_json::from_slice(events_bytes)
            .map_err(|_| err("invalid journal batch events in binary session"))?;
        batches.push_back(crate::update_journal::DurableBatch {
            batch_id,
            events,
            cursor_after,
            channel_pts_after,
            approx_bytes,
        });
    }
    if !r.buf.is_empty() {
        return Err(err("trailing bytes in binary journal"));
    }
    let mut journal = UpdateJournal::default();
    journal.account_generation = account_generation;
    journal.next_batch_id = next_batch_id;
    journal.batches = batches;
    Ok(journal)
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
    decode_media_tail(
        r,
        mask,
        false,
        file_size,
        kind,
        cache_key,
        location,
        thumb_cache_key,
        thumb_location,
        display_cache_key,
        display_location,
    )
}

fn decode_media_ref_v2(r: &mut Reader<'_>) -> Result<MediaRef, SessionError> {
    let mask = r.u16()?;
    if (mask & ((1 << 1) | (1 << 12))).count_ones() > 1
        || (mask & ((1 << 3) | (1 << 13) | (1 << 14))).count_ones() > 1
        || (mask & ((1 << 4) | (1 << 15))).count_ones() > 1
    {
        return Err(err("conflicting media mask bits in binary cache"));
    }
    let kind = read_kind_v2(r)?;
    let cache_key = r.str_v2()?;
    let location = decode_location_v2(r, None)?;
    let file_size = (mask & (1 << 0) != 0).then(|| r.i64()).transpose()?;
    let thumb_cache_key = if (mask & (1 << 12)) != 0 {
        Some(format!("{cache_key}:thumb"))
    } else if (mask & (1 << 1)) != 0 {
        Some(r.str_v2()?)
    } else {
        None
    };
    let thumb_location = (mask & (1 << 2) != 0)
        .then(|| decode_location_v2(r, Some(&location)))
        .transpose()?;
    let display_cache_key = if (mask & (1 << 13)) != 0 {
        Some(format!("{cache_key}:small"))
    } else if (mask & (1 << 14)) != 0 {
        Some(format!("{cache_key}:display"))
    } else if (mask & (1 << 3)) != 0 {
        Some(r.str_v2()?)
    } else {
        None
    };
    let display_location = if (mask & (1 << 15)) != 0 {
        match &location {
            MediaLocation::PeerPhoto {
                peer_kind,
                peer_id,
                access_hash,
                photo_id,
                dc_id,
                ..
            } => Some(MediaLocation::PeerPhoto {
                peer_kind: *peer_kind,
                peer_id: *peer_id,
                access_hash: *access_hash,
                photo_id: *photo_id,
                big: false,
                dc_id: *dc_id,
            }),
            _ => return Err(err("invalid peer_photo display shortcut in binary cache")),
        }
    } else {
        (mask & (1 << 4) != 0)
            .then(|| decode_location_v2(r, Some(&location)))
            .transpose()?
    };
    decode_media_tail(
        r,
        mask,
        true,
        file_size,
        kind,
        cache_key,
        location,
        thumb_cache_key,
        thumb_location,
        display_cache_key,
        display_location,
    )
}

#[allow(clippy::too_many_arguments)]
fn decode_media_tail(
    r: &mut Reader<'_>,
    mask: u16,
    v2: bool,
    file_size: Option<i64>,
    kind: String,
    cache_key: String,
    location: MediaLocation,
    thumb_cache_key: Option<String>,
    thumb_location: Option<MediaLocation>,
    display_cache_key: Option<String>,
    display_location: Option<MediaLocation>,
) -> Result<MediaRef, SessionError> {
    let sticker_set_id = (mask & (1 << 5) != 0).then(|| r.i64()).transpose()?;
    let sticker_set_access_hash = (mask & (1 << 6) != 0).then(|| r.i64()).transpose()?;
    let source_url = (mask & (1 << 7) != 0)
        .then(|| if v2 { r.str_v2() } else { r.str() })
        .transpose()?;
    let refresh_source = if mask & (1 << 8) != 0 {
        Some(match r.u8()? {
            0 => MediaRefreshSource::InlineBot {
                chat_id: r.i64()?,
                bot_id: r.i64()?,
                query: if v2 { r.str_v2()? } else { r.str()? },
                offset: if v2 { r.str_v2()? } else { r.str()? },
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

fn read_kind_v2(r: &mut Reader<'_>) -> Result<String, SessionError> {
    let tag = r.u8()?;
    let s = match tag {
        0 => return r.str_v2(),
        1 => "photo",
        2 => "document",
        3 => "video",
        4 => "gif",
        5 => "sticker",
        6 => "sticker_animated",
        7 => "sticker_video",
        8 => "voice",
        9 => "audio",
        10 => "video_note",
        11 => "video_avatar",
        12 => "webpage",
        13 => "webpage_owner",
        _ => return Err(err("invalid media kind tag in binary cache")),
    };
    Ok(s.to_owned())
}

fn read_mime_v2(r: &mut Reader<'_>) -> Result<String, SessionError> {
    let tag = r.u8()?;
    let s = match tag {
        0 => return r.str_v2(),
        1 => "",
        2 => "image/webp",
        3 => "application/x-tgsticker",
        4 => "video/mp4",
        5 => "video/webm",
        6 => "audio/ogg",
        7 => "audio/mpeg",
        8 => "image/jpeg",
        9 => "image/png",
        10 => "application/octet-stream",
        _ => return Err(err("invalid document mime tag in binary cache")),
    };
    Ok(s.to_owned())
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

fn decode_location_v2(
    r: &mut Reader<'_>,
    primary: Option<&MediaLocation>,
) -> Result<MediaLocation, SessionError> {
    match r.u8()? {
        0 => Ok(MediaLocation::Photo {
            id: r.i64()?,
            access_hash: r.i64()?,
            file_reference: r.bytes_v2()?.to_vec(),
            thumb_size: r.str_v2()?,
            dc_id: r.i32()?,
        }),
        1 => Ok(MediaLocation::Document {
            id: r.i64()?,
            access_hash: r.i64()?,
            file_reference: r.bytes_v2()?.to_vec(),
            thumb_size: r.str_v2()?,
            dc_id: r.i32()?,
            mime_type: read_mime_v2(r)?,
        }),
        2 => {
            let flags = r.u8()?;
            let peer_kind = match flags & 0b11 {
                0 => PeerKind::User,
                1 => PeerKind::Chat,
                2 => PeerKind::Channel,
                _ => return Err(err("invalid peer_photo kind in binary cache")),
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
            bytes: r.bytes_v2()?.to_vec(),
            extension: r.str_v2()?,
        }),
        4 => {
            let height = r.u8()?;
            let width = r.u8()?;
            let scan = r.bytes_v2()?;
            Ok(MediaLocation::Inline {
                bytes: expand_stripped_jpeg_parts(height, width, scan),
                extension: "jpg".to_owned(),
            })
        }
        5 => Ok(MediaLocation::Inline {
            bytes: r.bytes_v2()?.to_vec(),
            extension: "jpg".to_owned(),
        }),
        6 => {
            let thumb_size = r.str_v2()?;
            let Some(MediaLocation::Document {
                id,
                access_hash,
                file_reference,
                dc_id,
                mime_type,
                ..
            }) = primary
            else {
                return Err(err("invalid document thumb shortcut in binary cache"));
            };
            Ok(MediaLocation::Document {
                id: *id,
                access_hash: *access_hash,
                file_reference: file_reference.clone(),
                thumb_size,
                dc_id: *dc_id,
                mime_type: mime_type.clone(),
            })
        }
        7 => {
            let thumb_size = r.str_v2()?;
            let Some(MediaLocation::Photo {
                id,
                access_hash,
                file_reference,
                dc_id,
                ..
            }) = primary
            else {
                return Err(err("invalid photo thumb shortcut in binary cache"));
            };
            Ok(MediaLocation::Photo {
                id: *id,
                access_hash: *access_hash,
                file_reference: file_reference.clone(),
                thumb_size,
                dc_id: *dc_id,
            })
        }
        _ => Err(err("invalid media location tag in binary cache")),
    }
}
