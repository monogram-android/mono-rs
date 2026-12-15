use crate::HashMap;

use mono_proto::latest::api::{
    ChannelsGetMessagesRequest, InputChannel, InputChannelConstructor, InputMessage,
    InputMessageIdConstructor, Message, MessagesGetHistoryRequest, MessagesGetMessagesRequest,
    MessagesGetRepliesRequest, MessagesMessages, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use super::message_map::message_to_dto;
use crate::api_invoke;
use crate::media::MediaIndex;
use crate::peers::{
    self, CachedPeer, PeerKind, channel_id_from_chat_id, input_peer_from_cached, vector_boxed_items,
};
use crate::{MessageDto, MtprotoError};

#[derive(Debug, Clone)]
pub struct HistoryPageDto {
    pub messages: Vec<MessageDto>,
    pub raw_count: usize,
    pub next_offset_id: Option<i32>,
}

pub fn get_history(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
    user_id: Option<i64>,
) -> Result<Vec<MessageDto>, MtprotoError> {
    Ok(get_history_page(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        limit,
        offset_id,
        offset_date,
        add_offset,
        user_id,
    )?
    .messages)
}

pub fn get_history_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
    user_id: Option<i64>,
) -> Result<HistoryPageDto, MtprotoError> {
    load_history_page(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        limit,
        offset_id,
        offset_date,
        add_offset,
        user_id,
        false,
    )
}

pub fn get_newer_history_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    user_id: Option<i64>,
) -> Result<HistoryPageDto, MtprotoError> {
    let limit = limit.clamp(1, 100);
    load_history_page(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        limit,
        offset_id,
        0,
        -limit,
        user_id,
        true,
    )
}

fn load_history_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
    user_id: Option<i64>,
    newer: bool,
) -> Result<HistoryPageDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let request = MessagesGetHistoryRequest {
        peer: Box::new(input_peer_from_cached(cached)),
        offset_id,
        offset_date,
        add_offset,
        limit: limit.clamp(1, 100),
        max_id: 0,
        min_id: 0,
        hash: 0,
    };
    let response: MessagesMessages = api_invoke::invoke_api(snapshot, api_id, request)?;
    let partial = super::rich_rpc::partial_messages(&response);
    let mut page = if newer {
        page_from_response(
            response,
            peers,
            media_index,
            super::PageEvidence::History,
            true,
        )?
    } else {
        history_page_from_response(response, peers, media_index)?
    };
    super::rich_rpc::fill_rich_text(
        snapshot,
        api_id,
        peers,
        user_id,
        &partial,
        &mut page.messages,
    );
    Ok(page)
}

pub(super) fn history_page_from_response(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<HistoryPageDto, MtprotoError> {
    page_from_response(
        response,
        peers,
        media_index,
        super::PageEvidence::History,
        false,
    )
}

pub(super) fn page_from_response(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    evidence: super::PageEvidence,
    newer: bool,
) -> Result<HistoryPageDto, MtprotoError> {
    let mut raw_count = 0;
    let mut next_offset_id: Option<i32> = None;
    for row in message_rows(&response) {
        raw_count += 1;
        let id = match row {
            Message::Message(m) => m.id,
            Message::MessageService(m) => m.id,
            Message::MessageEmpty(m) => m.id,
        };
        next_offset_id =
            Some(next_offset_id.map_or(id, |edge| if newer { edge.max(id) } else { edge.min(id) }));
    }
    Ok(HistoryPageDto {
        messages: super::message_map::map_page(response, peers, media_index, evidence)?.0,
        raw_count,
        next_offset_id,
    })
}

pub(super) fn message_rows(response: &MessagesMessages) -> impl Iterator<Item = &Message> {
    let rows = match response {
        MessagesMessages::MessagesMessages(m) => Some(&m.messages),
        MessagesMessages::MessagesMessagesSlice(m) => Some(&m.messages),
        MessagesMessages::MessagesChannelMessages(m) => Some(&m.messages),
        MessagesMessages::MessagesMessagesNotModified(_) => None,
    };
    rows.into_iter().flat_map(|rows| vector_boxed_items(rows))
}

/// https://core.telegram.org/method/messages.getReplies
/// https://core.telegram.org/api/discussion
pub fn get_replies(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    msg_id: i32,
    limit: i32,
    offset_id: i32,
    add_offset: i32,
    user_id: Option<i64>,
) -> Result<Vec<MessageDto>, MtprotoError> {
    Ok(load_replies_page(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        msg_id,
        limit,
        offset_id,
        add_offset,
        user_id,
        false,
    )?
    .messages)
}

pub fn get_newer_replies_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    msg_id: i32,
    limit: i32,
    offset_id: i32,
    user_id: Option<i64>,
) -> Result<HistoryPageDto, MtprotoError> {
    let limit = limit.clamp(1, 100);
    load_replies_page(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        msg_id,
        limit,
        offset_id,
        -limit,
        user_id,
        true,
    )
}

fn load_replies_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    msg_id: i32,
    limit: i32,
    offset_id: i32,
    add_offset: i32,
    user_id: Option<i64>,
    newer: bool,
) -> Result<HistoryPageDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let request = MessagesGetRepliesRequest {
        peer: Box::new(input_peer_from_cached(cached)),
        msg_id,
        offset_id,
        offset_date: 0,
        add_offset,
        limit: limit.clamp(1, 100),
        max_id: 0,
        min_id: 0,
        hash: 0,
    };
    let response: MessagesMessages = api_invoke::invoke_api(snapshot, api_id, request)?;
    let partial = super::rich_rpc::partial_messages(&response);
    let mut page = page_from_response(
        response,
        peers,
        media_index,
        super::PageEvidence::Search,
        newer,
    )?;
    super::rich_rpc::fill_rich_text(
        snapshot,
        api_id,
        peers,
        user_id,
        &partial,
        &mut page.messages,
    );
    Ok(page)
}

/// https://core.telegram.org/method/messages.getForumTopics

pub fn input_message_ids(message_id: i32) -> Box<Vector<Box<InputMessage>>> {
    input_message_vector(&[message_id])
}

fn input_message_vector(message_ids: &[i32]) -> Box<Vector<Box<InputMessage>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: message_ids.len() as u32,
        field_1: message_ids
            .iter()
            .map(|&id| {
                Box::new(InputMessage::InputMessageId(InputMessageIdConstructor {
                    id,
                }))
            })
            .collect(),
    }))
}

pub fn messages_from_response(
    response: MessagesMessages,
) -> Result<Vector<Box<Message>>, MtprotoError> {
    match response {
        MessagesMessages::MessagesMessages(m) => Ok(*m.messages),
        MessagesMessages::MessagesMessagesSlice(m) => Ok(*m.messages),
        MessagesMessages::MessagesChannelMessages(m) => Ok(*m.messages),
        MessagesMessages::MessagesMessagesNotModified(_) => {
            Err(MtprotoError::Message("messages not modified".into()))
        }
        _ => Err(MtprotoError::Message("unexpected messages.messages".into())),
    }
}

/// Refetch one dialog message and re-index its `file_reference`.
/// https://core.telegram.org/api/file-references (`fileSourceMessage` / getMessageOp)
pub fn refresh_message_media(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
) -> Result<(), MtprotoError> {
    let messages = fetch_message(snapshot, api_id, peers, chat_id, message_id)?;
    let _ = vector_boxed_items(&messages)
        .filter_map(|msg| message_to_dto(msg, media_index))
        .count();
    Ok(())
}

pub fn get_message(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let messages = fetch_message(snapshot, api_id, peers, chat_id, message_id)?;
    select_message(&messages, media_index, chat_id, message_id)
}

fn select_message(
    messages: &Vector<Box<Message>>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    let mut rows = vector_boxed_items(messages);
    let Some(message) = rows.next() else {
        return Ok(None);
    };
    if rows.next().is_some() {
        return Err(MtprotoError::Message("unexpected message identity".into()));
    }
    if let Message::MessageEmpty(empty) = message {
        if empty.id != message_id
            || empty
                .peer_id
                .as_ref()
                .is_some_and(|peer| crate::peers::peer_chat_id(peer) != chat_id)
        {
            return Err(MtprotoError::Message("unexpected message identity".into()));
        }
        return Ok(None);
    }
    let mut staged = media_index.clone();
    let message = message_to_dto(message, &mut staged)
        .filter(|message| message.id == message_id && message.chat_id == chat_id)
        .ok_or_else(|| MtprotoError::Message("unexpected message identity".into()))?;
    *media_index = staged;
    Ok(Some(message))
}

/// Look up one photo using the same response-local policy as history pages.
pub fn get_history_photo(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<MessageDto>, MtprotoError> {
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    let mut media = MediaIndex::default();
    let page = history_page_from_response(response, &mut HashMap::default(), &mut media)?;
    let [message] = page.messages.as_slice() else {
        return Ok(None);
    };
    if page.raw_count != 1
        || message.chat_id != chat_id
        || message.id != message_id
        || message.media_preview_restricted != Some(false)
        || message.photo_save_eligible != Some(true)
        || message.photo_candidate.is_none()
    {
        return Ok(None);
    }
    let key = (chat_id, message_id);
    if let Some(photo) = media.swap_remove(&key) {
        crate::media::insert_media(media_index, key, photo);
    }
    Ok(page.messages.into_iter().next())
}

pub const MAX_HISTORY_MEDIA_LOOKUP: usize = 16;

/// Resolve a small set from one peer using response-local history policy.
pub fn get_history_media_batch(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_ids: &[i32],
) -> Result<Vec<MessageDto>, MtprotoError> {
    if message_ids.is_empty()
        || message_ids.len() > MAX_HISTORY_MEDIA_LOOKUP
        || message_ids.iter().any(|&id| id <= 0)
        || message_ids
            .iter()
            .enumerate()
            .any(|(i, id)| message_ids[..i].contains(id))
    {
        return Err(MtprotoError::Message("invalid exact media batch".into()));
    }
    let response = fetch_messages_raw(snapshot, api_id, peers, chat_id, message_ids)?;
    let mut media = MediaIndex::default();
    let page = history_page_from_response(response, &mut HashMap::default(), &mut media)?;
    if page.raw_count != message_ids.len()
        || page.messages.len() != message_ids.len()
        || !message_ids.iter().all(|id| {
            page.messages
                .iter()
                .filter(|message| message.id == *id && message.chat_id == chat_id)
                .count()
                == 1
        })
        || !page.messages.iter().all(|message| {
            if message.media_kind.is_none() {
                return message.safe_to_retain == Some(true) && !message.noforwards;
            }
            message.media_preview_restricted == Some(false)
                && match message.media_kind.as_deref() {
                    Some("photo") => {
                        message.photo_save_eligible == Some(true)
                            && message.photo_candidate.is_some()
                    }
                    Some(
                        "document" | "video" | "video_note" | "gif" | "voice" | "audio" | "sticker"
                        | "sticker_animated" | "sticker_video",
                    ) => message.safe_to_retain == Some(true),
                    _ => false,
                }
        })
    {
        return Ok(Vec::new());
    }
    for message in &page.messages {
        let key = (chat_id, message.id);
        let inline_preview = match message.media_kind.as_deref() {
            Some("photo" | "document") => true,
            Some("video" | "gif") => message.grouped_id.is_some_and(|id| id != 0),
            _ => false,
        };
        if inline_preview && let Some(item) = media.swap_remove(&key) {
            crate::media::insert_media(media_index, key, item);
        }
    }
    Ok(page.messages)
}

pub fn fetch_message(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<Vector<Box<Message>>, MtprotoError> {
    messages_from_response(fetch_message_raw(
        snapshot, api_id, peers, chat_id, message_id,
    )?)
}

/// Revalidate a playback source with response-local message and chat policy.
pub fn get_playable_message(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<MessageDto>, MtprotoError> {
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    playable_message_from_response(response, chat_id, message_id)
}

pub fn get_unread_playable_note(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<MessageDto>, MtprotoError> {
    if message_id <= 0 {
        return Ok(None);
    }
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    unread_note_from_response(response, chat_id, message_id)
}

fn unread_note_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<MessageDto>, MtprotoError> {
    let messages = match &response {
        MessagesMessages::MessagesMessages(m) => &m.messages,
        MessagesMessages::MessagesMessagesSlice(m) => &m.messages,
        MessagesMessages::MessagesChannelMessages(m) => &m.messages,
        _ => return Ok(None),
    };
    let eligible = {
        let mut items = vector_boxed_items(messages);
        matches!(items.next(), Some(Message::Message(m))
            if m.id == message_id && crate::peers::peer_chat_id(&m.peer_id) == chat_id
                && m.media_unread.is_some() && m.out.is_none())
            && items.next().is_none()
    };
    if !eligible {
        return Ok(None);
    }
    Ok(
        playable_message_from_response(response, chat_id, message_id)?.filter(|message| {
            matches!(message.media_kind.as_deref(), Some("voice" | "video_note"))
        }),
    )
}

fn playable_message_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<MessageDto>, MtprotoError> {
    let page = history_page_from_response(
        response,
        &mut HashMap::default(),
        &mut MediaIndex::default(),
    )?;
    let [message] = page.messages.as_slice() else {
        return Ok(None);
    };
    Ok((page.raw_count == 1
        && message.chat_id == chat_id
        && message.id == message_id
        && message.media_preview_restricted == Some(false)
        && matches!(
            message.media_kind.as_deref(),
            Some("video" | "video_note" | "gif" | "voice" | "audio")
        ))
    .then(|| message.clone()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentPosterRevision {
    pub document_id: i64,
    pub message_revision: i64,
}

pub fn fetch_document_poster(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    expected: DocumentPosterRevision,
) -> Result<Option<crate::media_location::MediaLocation>, MtprotoError> {
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    document_poster_from_response(response, chat_id, message_id, expected)
}

fn document_poster_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
    expected: DocumentPosterRevision,
) -> Result<Option<crate::media_location::MediaLocation>, MtprotoError> {
    use crate::media::{MediaDownloadKind, MediaLocation, media_for_download};

    let mut media = MediaIndex::default();
    let page = history_page_from_response(response, &mut HashMap::default(), &mut media)?;
    let [message] = page.messages.as_slice() else {
        return Ok(None);
    };
    if page.raw_count != 1
        || message.id != message_id
        || message.chat_id != chat_id
        || message.edit_revision().unwrap_or(message.date) != expected.message_revision
        || !matches!(
            message.media_kind.as_deref(),
            Some("video" | "gif" | "video_note")
        )
        || message.noforwards
        || message.safe_to_retain != Some(true)
        || message.media_preview_restricted != Some(false)
    {
        return Ok(None);
    }
    let Some(item) = media.get(&(chat_id, message_id)).filter(|item| {
        matches!(&item.location, MediaLocation::Document { id, .. } if *id == expected.document_id)
    }) else {
        return Ok(None);
    };
    // When a stripped preview was embedded, the separately indexed display
    // rendition can provide real pixels. Never fall back to the full document.
    Ok([MediaDownloadKind::Display, MediaDownloadKind::Thumb]
        .into_iter()
        .filter_map(|kind| media_for_download(item, kind).ok())
        .map(|candidate| candidate.location)
        .find(|location| matches!(location, MediaLocation::Document { id, thumb_size, .. }
            if *id == expected.document_id && crate::media_thumbs::is_getfile_thumb_size(thumb_size))))
}

// The transport location contains an access hash and file reference; do not derive Debug.
#[derive(PartialEq)]
pub struct EligiblePhoto {
    pub location: crate::media_location::MediaLocation,
    pub chat_id: i64,
    pub message_id: i32,
    pub photo_id: i64,
    pub thumb_size: String,
    pub file_size: i64,
}

pub fn fetch_exact_photo_eligibility(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    thumb_size: &str,
) -> Result<Option<EligiblePhoto>, MtprotoError> {
    if message_id <= 0 {
        return Ok(None);
    }
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    exact_photo_from_response(response, chat_id, message_id, photo_id, thumb_size)
}

pub fn fetch_inline_photo_eligibility(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    thumb_size: &str,
    cap: u64,
) -> Result<Option<EligiblePhoto>, MtprotoError> {
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    inline_photo_from_response(response, chat_id, message_id, photo_id, thumb_size, cap)
}

pub(super) fn inline_photo_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    thumb_size: &str,
    cap: u64,
) -> Result<Option<EligiblePhoto>, MtprotoError> {
    use mono_proto::latest::api::{MessageMedia, Photo, PhotoSize};

    let candidate = (|| {
        let messages = match &response {
            MessagesMessages::MessagesMessages(m) => &m.messages,
            MessagesMessages::MessagesMessagesSlice(m) => &m.messages,
            MessagesMessages::MessagesChannelMessages(m) => &m.messages,
            _ => return None,
        };
        let Some(Message::Message(message)) = vector_boxed_items(messages).next() else {
            return None;
        };
        let MessageMedia::MessageMediaPhoto(media) = message.media.as_deref()? else {
            return None;
        };
        let Photo::Photo(photo) = media.photo.as_deref()? else {
            return None;
        };
        if photo.id != photo_id {
            return None;
        }
        vector_boxed_items(&photo.sizes)
            .filter_map(|size| {
                let (ty, w, h, bytes) = match size {
                    PhotoSize::PhotoSize(s) => (&s.type_, s.w, s.h, s.size),
                    PhotoSize::PhotoSizeProgressive(s) => {
                        let stages = peers::vector_items(&s.sizes);
                        let bytes = *stages.last()?;
                        if stages[0] <= 0 || !stages.windows(2).all(|pair| pair[0] < pair[1]) {
                            return None;
                        }
                        (&s.type_, s.w, s.h, bytes)
                    }
                    _ => return None,
                };
                let area = w.saturating_mul(h);
                ((1..=cap).contains(&u64::try_from(bytes).ok()?)
                    && (1..=4096).contains(&w)
                    && (1..=4096).contains(&h)
                    && area <= 4_000_000
                    && crate::media_thumbs::is_getfile_thumb_size(ty))
                .then_some((w.max(h).min(768), area, bytes, ty))
            })
            .max_by_key(|(edge, area, bytes, _)| (*edge, std::cmp::Reverse(*bytes), *area))
            .map(|(_, _, bytes, ty)| {
                (
                    crate::media::photo_file_location(photo, ty.clone(), None),
                    i64::from(bytes),
                    ty.clone(),
                )
            })
    })();
    // Authorize against the same response and viewer identity before using a new rendition.
    let Some(mut eligible) =
        exact_photo_from_response(response, chat_id, message_id, photo_id, thumb_size)?
    else {
        return Ok(None);
    };
    let Some((location, bytes, ty)) = candidate else {
        return Ok(None);
    };
    eligible.location = location;
    eligible.file_size = bytes;
    eligible.thumb_size = ty;
    Ok(Some(eligible))
}

pub(super) fn exact_photo_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    thumb_size: &str,
) -> Result<Option<EligiblePhoto>, MtprotoError> {
    if message_id <= 0 || !crate::media_thumbs::is_getfile_thumb_size(thumb_size) {
        return Ok(None);
    }
    // Only response-local policy and media can authorize this request.
    let mut media = MediaIndex::default();
    let page = history_page_from_response(response, &mut HashMap::default(), &mut media)?;
    let [message] = page.messages.as_slice() else {
        return Ok(None);
    };
    if message.chat_id != chat_id
        || message.id != message_id
        || message.photo_save_eligible != Some(true)
    {
        return Ok(None);
    }
    let Some(item) = media.get(&(chat_id, message_id)) else {
        return Ok(None);
    };
    if !matches!(&item.location, crate::media_location::MediaLocation::Photo { id, thumb_size: ty, .. } if *id == photo_id && ty == thumb_size)
    {
        return Ok(None);
    }
    Ok(message
        .file_size
        .filter(|n| *n > 0)
        .map(|file_size| EligiblePhoto {
            location: item.location.clone(),
            chat_id,
            message_id,
            photo_id,
            thumb_size: thumb_size.to_owned(),
            file_size,
        }))
}

pub const MAX_TGS_BYTES: usize = 64 * 1024;

/// Identity of a TGS sticker as observed in live history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TgsRevision {
    pub document_id: i64,
    pub message_revision: i64,
    pub byte_size: usize,
}

impl TgsRevision {
    pub fn from_message(message: &MessageDto) -> Option<Self> {
        if message.media_kind.as_deref() != Some("sticker_animated")
            || message.media_preview_restricted != Some(false)
            || message.safe_to_retain != Some(true)
            || message.noforwards
        {
            return None;
        }
        let document_id = message
            .media_cache_key
            .as_deref()?
            .strip_prefix("doc:")?
            .parse()
            .ok()?;
        let byte_size = usize::try_from(message.file_size?).ok()?;
        (document_id != 0 && (1..=MAX_TGS_BYTES).contains(&byte_size)).then(|| Self {
            document_id,
            message_revision: message.edit_revision().unwrap_or(message.date),
            byte_size,
        })
    }
}

pub fn fetch_exact_tgs_location(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    expected: TgsRevision,
) -> Result<Option<crate::media_location::MediaLocation>, MtprotoError> {
    let response = fetch_message_raw(snapshot, api_id, peers, chat_id, message_id)?;
    exact_tgs_from_response(response, chat_id, message_id, expected)
}

pub(super) fn exact_tgs_from_response(
    response: MessagesMessages,
    chat_id: i64,
    message_id: i32,
    expected: TgsRevision,
) -> Result<Option<crate::media_location::MediaLocation>, MtprotoError> {
    // Stale shared peers and download locations cannot authorize sticker bytes.
    if chat_id < 0 {
        use mono_proto::latest::api::Chat;
        let chats = match &response {
            MessagesMessages::MessagesMessages(m) => &m.chats,
            MessagesMessages::MessagesMessagesSlice(m) => &m.chats,
            MessagesMessages::MessagesChannelMessages(m) => &m.chats,
            _ => return Ok(None),
        };
        let authorized = vector_boxed_items(chats).any(|chat| {
            let peer = match chat {
                Chat::Chat(c) if c.left.is_none() && c.deactivated.is_none() => {
                    peers::chat_id_for_chat(c.id)
                }
                Chat::Channel(c) if c.min.is_none() => peers::chat_id_for_channel(c.id),
                _ => return false,
            };
            peer == chat_id
                && super::chat_meta_from_tl(chat)
                    .is_some_and(|(_, meta)| meta.can_view && meta.can_forward)
        });
        if !authorized {
            return Ok(None);
        }
    }
    let mut observed_peers = HashMap::default();
    let mut media = MediaIndex::default();
    let page = history_page_from_response(response, &mut observed_peers, &mut media)?;
    let [message] = page.messages.as_slice() else {
        return Ok(None);
    };
    if page.raw_count != 1
        || peers::require_usable_peer(&observed_peers, chat_id).is_err()
        || message.chat_id != chat_id
        || message.id != message_id
        || TgsRevision::from_message(message) != Some(expected)
    {
        return Ok(None);
    }
    Ok(media.swap_remove(&(chat_id, message_id)).and_then(|item| {
        use crate::media_location::MediaLocation;
        matches!(&item.location, MediaLocation::Document { id, mime_type, thumb_size, dc_id, .. }
            if *id == expected.document_id && *dc_id > 0
                && mime_type == "application/x-tgsticker" && thumb_size.is_empty())
        .then_some(item.location)
    }))
}

fn fetch_message_raw(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<MessagesMessages, MtprotoError> {
    fetch_messages_raw(snapshot, api_id, peers, chat_id, &[message_id])
}

fn fetch_messages_raw(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_ids: &[i32],
) -> Result<MessagesMessages, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let ids = input_message_vector(message_ids);
    let response: MessagesMessages = if cached.kind == PeerKind::Channel {
        let channel_id = channel_id_from_chat_id(chat_id)
            .ok_or_else(|| MtprotoError::Message("not a channel".into()))?;
        api_invoke::invoke_api(
            snapshot,
            api_id,
            ChannelsGetMessagesRequest {
                channel: Box::new(InputChannel::InputChannel(InputChannelConstructor {
                    channel_id,
                    access_hash: cached.access_hash,
                })),
                id: ids,
            },
        )?
    } else {
        api_invoke::invoke_api(snapshot, api_id, MessagesGetMessagesRequest { id: ids })?
    };
    Ok(response)
}

#[cfg(test)]
#[path = "../../tests/unit/dialogs_message_lookup_tests.rs"]
mod message_lookup_tests;
