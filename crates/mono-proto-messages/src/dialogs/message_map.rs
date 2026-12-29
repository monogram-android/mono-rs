use crate::{HashMap, HashMapExt};

use mono_proto::latest::api::{
    Chat as TlChat, ChatPhoto, Message, MessageFwdHeader, MessageMedia, MessageReplyHeader,
    MessageReplyHeaderConstructor, MessagesMessages, RichMessage, User, UserProfilePhoto,
};
#[cfg(test)]
use mono_proto::latest::api::{MessageEntity, RichText, Vector};

use super::peers::{cache_from_users_chats, display_name};
use crate::emoji_status::emoji_status_document_id;
use crate::media::{self, MediaIndex};
use crate::peers::{
    CachedPeer, chat_id_for_channel, chat_id_for_chat, chat_id_for_user, peer_chat_id,
    vector_boxed_items,
};
use crate::service_messages::service_action_text;
use crate::{MessageDto, MtprotoError, ReplyQuoteSource, ReplyTargetDto};

pub fn message_to_dto(msg: &Message, media_index: &mut MediaIndex) -> Option<MessageDto> {
    message_to_dto_named(
        msg,
        media_index,
        &HashMap::new(),
        &HashMap::new(),
        &HashMap::new(),
    )
}

pub(super) fn format_rich_message(rich: &RichMessage) -> Option<media::FormattedText> {
    let RichMessage::RichMessage(body) = rich;
    let photos: Vec<_> = vector_boxed_items(&body.photos).cloned().collect();
    let formatted = media::page_blocks_formatted_media(vector_boxed_items(&body.blocks), &photos);
    (!formatted.text.is_empty()).then_some(formatted)
}

pub fn message_to_dto_named(
    msg: &Message,
    media_index: &mut MediaIndex,
    titles: &HashMap<i64, crate::CompactString>,
    usernames: &HashMap<i64, crate::CompactString>,
    emoji_status: &HashMap<i64, i64>,
) -> Option<MessageDto> {
    match msg {
        Message::Message(m) => {
            let chat_id = peer_chat_id(&m.peer_id);
            let indexed = media::index_message_media(msg, media_index);
            let fallback = m
                .media
                .as_ref()
                .and_then(|media| media::media_fallback_text(media));
            let rich = m.rich_message.as_deref().and_then(format_rich_message);
            let text = if let Some(rich) = rich.as_ref() {
                Some(rich.text.clone())
            } else if !m.message.is_empty() {
                Some(m.message.clone())
            } else {
                match indexed.kind.as_deref() {
                    Some(
                        "sticker" | "sticker_animated" | "sticker_video" | "photo" | "video"
                        | "gif" | "voice" | "dice",
                    ) => None,
                    _ => fallback,
                }
            };
            if text.is_none()
                && indexed.kind.is_none()
                && m.fwd_from.is_none()
                && m.via_bot_id.is_none()
                && m.rich_message.is_none()
            {
                return None;
            }
            let media_kind = match (indexed.kind.as_deref(), text.as_ref()) {
                (Some("geo"), _)
                    if matches!(
                        m.media.as_deref(),
                        Some(MessageMedia::MessageMediaGeoLive(_))
                    ) =>
                {
                    Some("geo_live".into())
                }
                (Some("unsupported"), Some(_)) => None,
                _ => indexed.kind.clone(),
            };
            let reply = mapped_reply_meta(m.reply_to.as_deref(), chat_id);
            let sender_id = m.from_id.as_ref().map(|p| peer_chat_id(p));
            let (fwd_from_id, fwd_date) = fwd_origin(m.fwd_from.as_deref());
            let (replies_count, discussion_peer_id) =
                crate::message_reactions::replies_meta(m.replies.as_deref());
            Some(MessageDto {
                safe_to_retain: None,
                photo_candidate: None,
                photo_save_eligible: None,
                media_preview_restricted: media_preview_restricted(m.media.as_deref()).map(
                    |restricted| restricted || m.noforwards.is_some() || m.ttl_period.is_some(),
                ),
                media_spoiler: media_spoiler(m.media.as_deref()),
                media_ttl_seconds: media_ttl_seconds(m.media.as_deref()),
                chat_id,
                id: m.id,
                is_rich: Some(m.rich_message.is_some()),
                sender_id,
                text,
                date: i64::from(m.date),
                edit_date: if m.edit_hide.is_some() {
                    None
                } else {
                    m.edit_date.map(i64::from)
                },
                hidden_edit_date: m.edit_date.filter(|_| m.edit_hide.is_some()).map(i64::from),
                outgoing: m.out.is_some(),
                media_kind,
                media_cache_key: indexed.cache_key,
                thumb_cache_key: indexed.thumb_cache_key,
                media_duration: indexed.duration,
                media_width: indexed.width,
                media_height: indexed.height,
                reply_quote: reply.quote,
                reply_quote_entities_json: reply.entities_json,
                reply_quote_offset: reply.quote_offset,
                reply_quote_source: reply.quote_source,
                reply_target: reply.target,
                entities_json: match rich.as_ref() {
                    Some(formatted) => (!formatted.entities.is_empty())
                        .then(|| serde_json::to_string(&formatted.entities.as_slice()).ok())
                        .flatten(),
                    None => entities_to_json(m.entities.as_deref()),
                },
                noforwards: m.noforwards.is_some(),
                reply_to_msg_id: reply.local_id,
                reply_to_top_id: reply.top_id,
                fwd_from: fwd_from_label(m.fwd_from.as_deref(), titles),
                fwd_from_id,
                fwd_date,
                via_bot: via_bot_label(m.via_bot_id, usernames, titles),
                sender_name: sender_id
                    .and_then(|id| titles.get(&id).map(|name| name.to_string())),
                sender_emoji_status_document_id: sender_id
                    .and_then(|id| emoji_status.get(&id).copied()),
                grouped_id: m.grouped_id,
                file_name: indexed.file_name,
                file_size: indexed.file_size,
                supports_streaming: indexed.supports_streaming,
                reactions_json: crate::message_reactions::reactions_to_json(
                    m.reactions.as_ref().map(|r| r.as_ref()),
                ),
                replies_count,
                discussion_peer_id,
                reply_markup_json: crate::reply_markup::to_json(m.reply_markup.as_deref()),
                forum_topic: reply.forum_topic,
                sender_photo_cache_key: sender_photo_cache_key(media_index, sender_id),

                summary_from_language: m.summary_from_language.clone(),
                from_rank: m.from_rank.clone().filter(|s| !s.is_empty()),
                reply_sender_name: reply.reply_sender.or_else(|| {
                    fwd_from_label(
                        m.reply_to.as_deref().and_then(|r| match r {
                            MessageReplyHeader::MessageReplyHeader(h) => h.reply_from.as_deref(),
                            _ => None,
                        }),
                        titles,
                    )
                }),
                reply_media_kind: reply.reply_media_kind,
            })
        }
        Message::MessageService(m) => {
            let sender_id = m.from_id.as_ref().map(|p| peer_chat_id(p));
            let sender_name = sender_id.and_then(|id| titles.get(&id).map(|name| name.to_string()));
            let chat_id = peer_chat_id(&m.peer_id);
            let reply = mapped_reply_meta(m.reply_to.as_deref(), chat_id);
            Some(MessageDto {
                safe_to_retain: None,
                photo_candidate: None,
                photo_save_eligible: None,
                media_preview_restricted: None,
                media_spoiler: None,
                media_ttl_seconds: None,
                chat_id,
                id: m.id,
                sender_id,
                text: Some(service_action_text(
                    m.action.as_ref(),
                    sender_id,
                    sender_name.as_deref().unwrap_or(""),
                    titles,
                )),
                date: i64::from(m.date),
                edit_date: None,
                hidden_edit_date: None,
                outgoing: m.out.is_some(),
                media_kind: Some("service".into()),
                media_cache_key: None,
                thumb_cache_key: None,
                media_duration: None,
                media_width: None,
                media_height: None,
                reply_quote: reply.quote,
                reply_quote_entities_json: reply.entities_json,
                reply_quote_offset: reply.quote_offset,
                reply_quote_source: reply.quote_source,
                reply_target: reply.target,
                entities_json: None,
                is_rich: Some(false),
                noforwards: false,
                reply_to_msg_id: reply.local_id,
                reply_to_top_id: reply.top_id,
                fwd_from: None,
                fwd_from_id: None,
                fwd_date: None,
                via_bot: None,
                sender_name,
                sender_emoji_status_document_id: sender_id
                    .and_then(|id| emoji_status.get(&id).copied()),
                grouped_id: None,
                file_name: None,
                file_size: None,
                supports_streaming: false,
                reactions_json: None,
                replies_count: 0,
                discussion_peer_id: None,
                reply_markup_json: None,
                forum_topic: reply.forum_topic,
                sender_photo_cache_key: sender_photo_cache_key(media_index, sender_id),

                summary_from_language: None,
                from_rank: None,
                reply_sender_name: None,
                reply_media_kind: None,
            })
        }
        _ => None,
    }
}

fn media_spoiler(media: Option<&MessageMedia>) -> Option<bool> {
    match media {
        Some(MessageMedia::MessageMediaPhoto(photo)) => Some(photo.spoiler.is_some()),
        Some(MessageMedia::MessageMediaDocument(document)) => Some(document.spoiler.is_some()),
        _ => None,
    }
}

fn media_ttl_seconds(media: Option<&MessageMedia>) -> Option<i32> {
    match media {
        Some(MessageMedia::MessageMediaPhoto(photo)) => photo.ttl_seconds,
        Some(MessageMedia::MessageMediaDocument(document)) => document.ttl_seconds,
        _ => None,
    }
}

fn media_preview_restricted(media: Option<&MessageMedia>) -> Option<bool> {
    match media {
        Some(MessageMedia::MessageMediaPhoto(photo)) => {
            Some(photo.spoiler.is_some() || photo.ttl_seconds.is_some())
        }
        Some(MessageMedia::MessageMediaDocument(document)) => {
            Some(document.spoiler.is_some() || document.ttl_seconds.is_some())
        }
        _ => None,
    }
}

/// `(id, 0)` also stores stickers, GIFs, and documents. Only `avatar:` keys are sender photos.
fn sender_photo_cache_key(media_index: &MediaIndex, sender_id: Option<i64>) -> Option<String> {
    let sender_id = sender_id?;
    let key = media_index.get(&(sender_id, 0))?.cache_key.as_str();
    key.starts_with("avatar:").then(|| key.to_string())
}

#[cfg(test)]
#[path = "../../tests/unit/dialogs_sender_avatar_tests.rs"]
mod sender_avatar_tests;

pub fn reply_meta(
    header: Option<&MessageReplyHeader>,
) -> (
    Option<i32>,
    Option<i32>,
    Option<String>,
    Option<String>,
    bool,
) {
    let Some(header) = header else {
        return (None, None, None, None, false);
    };
    let MessageReplyHeader::MessageReplyHeader(h) = header else {
        return (None, None, None, None, false);
    };
    let (quote, entities_json) = quote_meta(h);
    (
        h.reply_to_msg_id,
        h.reply_to_top_id,
        quote,
        entities_json,
        h.forum_topic.is_some(),
    )
}

#[derive(Default)]
pub(crate) struct MappedReplyMeta {
    pub local_id: Option<i32>,
    pub top_id: Option<i32>,
    pub target: Option<ReplyTargetDto>,
    pub quote: Option<String>,
    pub entities_json: Option<String>,
    pub quote_source: Option<ReplyQuoteSource>,
    pub forum_topic: bool,
    pub quote_offset: Option<i32>,
    pub reply_sender: Option<String>,
    pub reply_media_kind: Option<String>,
}

pub(crate) fn mapped_reply_meta(
    header: Option<&MessageReplyHeader>,
    chat_id: i64,
) -> MappedReplyMeta {
    let Some(MessageReplyHeader::MessageReplyHeader(h)) = header else {
        return MappedReplyMeta::default();
    };
    let (id, top_id, quote, entities_json, forum_topic) = reply_meta(header);
    let id = id.filter(|id| *id > 0);
    let peer_id = match h.reply_to_peer_id.as_deref() {
        Some(peer) => Some(peer_chat_id(peer)).filter(|id| *id != 0),
        // External reply context without a target peer is not a local reply.
        None if h.reply_from.is_some() || h.reply_media.is_some() => None,
        None => Some(chat_id).filter(|id| *id != 0),
    };
    let same_peer = peer_id == Some(chat_id);
    // In a forum, the wire ID can be the topic marker rather than a direct reply.
    let topic_only = id.is_some()
        && ((forum_topic && top_id.is_none()) || ((same_peer || forum_topic) && top_id == id));
    let message_id = id.filter(|_| {
        !topic_only && h.reply_to_scheduled.is_none() && h.reply_to_ephemeral.is_none()
    });
    let reply_media_kind = h
        .reply_media
        .as_deref()
        .and_then(|m| media::media_fallback_text(m));
    MappedReplyMeta {
        local_id: message_id.filter(|_| same_peer),
        top_id: top_id.or(if same_peer && topic_only { id } else { None }),
        target: peer_id.map(|peer_id| ReplyTargetDto {
            peer_id,
            message_id,
        }),
        quote_source: quote.as_ref().map(|_| ReplyQuoteSource::Explicit),
        quote_offset: h.quote_offset.filter(|&offset| offset >= 0 && quote.is_some()),
        quote,
        entities_json,
        forum_topic,
        reply_sender: None,
        reply_media_kind,
    }
}

fn quote_meta(h: &MessageReplyHeaderConstructor) -> (Option<String>, Option<String>) {
    if let Some(text) = h.quote_text.clone().filter(|s| !s.is_empty()) {
        return (Some(text), entities_to_json(h.quote_entities.as_deref()));
    }
    let Some(rich) = h.quote_rich.as_deref() else {
        return (None, None);
    };
    let mut formatted = crate::media::FormattedText::default();
    for item in vector_boxed_items(rich) {
        let part = crate::media::rich_formatted(item);
        let offset = formatted.text.encode_utf16().count() as i32;
        formatted.text.push_str(&part.text);
        formatted
            .entities
            .extend(part.entities.into_iter().map(|mut entity| {
                entity.offset += offset;
                entity
            }));
    }
    let text = (!formatted.text.is_empty()).then_some(formatted.text);
    let entities = (!formatted.entities.is_empty())
        .then(|| serde_json::to_string(&formatted.entities.as_slice()).ok())
        .flatten();
    (text, entities)
}

pub fn fwd_origin(header: Option<&MessageFwdHeader>) -> (Option<i64>, Option<i64>) {
    match header {
        Some(MessageFwdHeader::MessageFwdHeader(h)) => (
            h.from_id.as_ref().map(|peer| peer_chat_id(peer)),
            Some(i64::from(h.date)),
        ),
        _ => (None, None),
    }
}

pub fn fwd_from_label(
    header: Option<&MessageFwdHeader>,
    titles: &HashMap<i64, crate::CompactString>,
) -> Option<String> {
    let MessageFwdHeader::MessageFwdHeader(h) = header?;
    if let Some(name) = h.from_name.as_ref().filter(|s| !s.is_empty()) {
        return Some(name.clone());
    }
    if let Some(author) = h.post_author.as_ref().filter(|s| !s.is_empty()) {
        return Some(author.clone());
    }
    h.from_id
        .as_ref()
        .and_then(|peer| titles.get(&peer_chat_id(peer)).map(|name| name.to_string()))
}

pub fn via_bot_label(
    via_bot_id: Option<i64>,
    usernames: &HashMap<i64, crate::CompactString>,
    titles: &HashMap<i64, crate::CompactString>,
) -> Option<String> {
    let id = via_bot_id?;
    usernames
        .get(&id)
        .or_else(|| titles.get(&id))
        .map(|name| name.to_string())
}

pub fn collect_peer_labels(
    users: impl Iterator<Item = User>,
    chats: impl Iterator<Item = TlChat>,
) -> (
    HashMap<i64, crate::CompactString>,
    HashMap<i64, crate::CompactString>,
    HashMap<i64, i64>,
) {
    let mut titles = HashMap::new();
    let mut usernames = HashMap::new();
    let mut emoji_status = HashMap::new();
    for user in users {
        match &user {
            User::User(u) => {
                let chat_id = chat_id_for_user(u.id);
                titles.insert(chat_id, display_name(&user));
                if let Some(name) = u.username.as_ref().filter(|s| !s.is_empty()) {
                    usernames.insert(u.id, crate::CompactString::from(name.as_str()));
                }
                if let Some(document_id) =
                    emoji_status_document_id(u.emoji_status.as_ref().map(|s| s.as_ref()))
                {
                    emoji_status.insert(chat_id, document_id);
                }
            }
            User::UserEmpty(u) => {
                titles.insert(
                    chat_id_for_user(u.id),
                    crate::CompactString::from(format!("User {}", u.id)),
                );
            }
        }
    }
    for chat in chats {
        match &chat {
            TlChat::Chat(c) => {
                titles.insert(
                    chat_id_for_chat(c.id),
                    crate::CompactString::from(c.title.clone()),
                );
            }
            TlChat::Channel(c) => {
                let chat_id = chat_id_for_channel(c.id);
                titles.insert(chat_id, crate::CompactString::from(c.title.clone()));
                if let Some(document_id) =
                    emoji_status_document_id(c.emoji_status.as_ref().map(|s| s.as_ref()))
                {
                    emoji_status.insert(chat_id, document_id);
                }
            }
            _ => {}
        }
    }
    (titles, usernames, emoji_status)
}

pub fn fill_missing_reply_quotes(dtos: &mut [MessageDto]) {
    let missing_parent = |dto: &MessageDto| {
        if dto.reply_quote_source.is_some()
            || dto.reply_quote.as_ref().is_some_and(|q| !q.is_empty())
        {
            return None;
        }
        // A bare ID in a legacy DTO does not establish the target peer.
        let target = dto.reply_target?;
        Some((target.peer_id, target.message_id?))
    };
    if !dtos.iter().any(|dto| missing_parent(dto).is_some()) {
        return;
    }

    let sources: HashMap<(i64, i32), usize> = dtos
        .iter()
        .enumerate()
        .filter(|(_, dto)| {
            dto.chat_id != 0
                && dto.id > 0
                && (dto.text.as_ref().is_some_and(|text| !text.is_empty())
                    || dto.media_kind.is_some())
        })
        .map(|(index, dto)| ((dto.chat_id, dto.id), index))
        .collect();
    for index in 0..dtos.len() {
        let target_key = dtos[index]
            .reply_target
            .and_then(|t| Some((t.peer_id, t.message_id?)));
        if let Some(key) = target_key
            && let Some(&source) = sources.get(&key)
            && source != index
        {
            if dtos[index].reply_sender_name.is_none() {
                dtos[index].reply_sender_name = dtos[source]
                    .sender_name
                    .clone()
                    .or_else(|| dtos[source].fwd_from.clone());
            }
            if dtos[index].reply_media_kind.is_none() {
                dtos[index].reply_media_kind = dtos[source].media_kind.clone();
            }
        }
        if let Some(key) = missing_parent(&dtos[index])
            && let Some(&source) = sources.get(&key)
            && source != index
        {
            dtos[index].reply_quote = dtos[source].text.clone();
            dtos[index].reply_quote_entities_json = dtos[source].entities_json.clone();
            dtos[index].reply_quote_source = Some(ReplyQuoteSource::Derived);
        }
    }
}

pub fn dtos_from_messages(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<Vec<MessageDto>, MtprotoError> {
    Ok(dtos_from_messages_page(response, peers, media_index)?.0)
}

/// Maps `messages.Messages` and returns `next_rate` from `messages.messagesSlice` (else 0).
/// https://core.telegram.org/api/offsets
pub fn dtos_from_messages_page(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<(Vec<MessageDto>, i32, i32), MtprotoError> {
    map_page(response, peers, media_index, PageEvidence::Search)
}

pub(crate) fn map_shared_media_page(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    peer: i64,
) -> Result<(Vec<MessageDto>, i32, i32), MtprotoError> {
    map_page(response, peers, media_index, PageEvidence::SharedMedia(peer))
}

pub(crate) enum PageEvidence {
    History,
    Search,
    SharedMedia(i64),
}

pub(super) fn map_page(
    response: MessagesMessages,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    evidence: PageEvidence,
) -> Result<(Vec<MessageDto>, i32, i32), MtprotoError> {
    let (messages, users, chats, next_rate, total_count) = match response {
        MessagesMessages::MessagesMessages(m) => {
            let count = vector_boxed_items(&m.messages).count() as i32;
            (m.messages, m.users, m.chats, 0, count)
        }
        MessagesMessages::MessagesMessagesSlice(m) => (
            m.messages,
            m.users,
            m.chats,
            m.next_rate.unwrap_or(0),
            m.count,
        ),
        MessagesMessages::MessagesChannelMessages(m) => (m.messages, m.users, m.chats, 0, m.count),
        MessagesMessages::MessagesMessagesNotModified(_) => return Ok((Vec::new(), 0, 0)),
    };
    let user_list = vector_boxed_items(&users).cloned().collect::<Vec<_>>();
    let chat_list = vector_boxed_items(&chats).cloned().collect::<Vec<_>>();
    let mut protected = HashMap::default();
    if !matches!(evidence, PageEvidence::Search) {
        for chat in &chat_list {
            match chat {
                TlChat::Chat(c) => protected.insert(chat_id_for_chat(c.id), c.noforwards.is_some()),
                TlChat::Channel(c) if c.min.is_none() => {
                    protected.insert(chat_id_for_channel(c.id), c.noforwards.is_some())
                }
                _ => continue,
            };
        }
    }
    cache_from_users_chats(
        peers,
        media_index,
        user_list.iter().cloned(),
        chat_list.iter().cloned(),
    );
    let (titles, usernames, emoji_status) =
        collect_peer_labels(user_list.iter().cloned(), chat_list.iter().cloned());
    let mut sender_posters = HashMap::default();
    let history = matches!(evidence, PageEvidence::History);
    if history {
        for user in &user_list {
            if let User::User(user) = user {
                let peer = chat_id_for_user(user.id);
                let key = match user.photo.as_deref() {
                    Some(UserProfilePhoto::UserProfilePhoto(photo))
                        if user.min.is_none()
                            && user.deleted.is_none()
                            && photo.dc_id > 0
                            && photo.photo_id != 0 =>
                    {
                        Some(media::avatar_cache_key(
                            peer,
                            photo.photo_id,
                            photo.has_video.is_some(),
                        ))
                    }
                    _ => None,
                };
                sender_posters.insert(peer, key);
            }
        }
        for chat in &chat_list {
            if let TlChat::Channel(channel) = chat {
                let peer = chat_id_for_channel(channel.id);
                let key = match channel.photo.as_ref() {
                    ChatPhoto::ChatPhoto(photo)
                        if channel.min.is_none() && photo.dc_id > 0 && photo.photo_id != 0 =>
                    {
                        Some(media::avatar_cache_key(
                            peer,
                            photo.photo_id,
                            photo.has_video.is_some(),
                        ))
                    }
                    _ => None,
                };
                sender_posters.insert(peer, key);
            }
        }
    }
    let mut dtos: Vec<MessageDto> = vector_boxed_items(&messages)
        .filter_map(|msg| {
            let mut dto =
                message_to_dto_named(msg, media_index, &titles, &usernames, &emoji_status)?;
            if history {
                // A generic media index entry can predate this response or originate in a min user.
                let fresh = dto.sender_id.and_then(|id| sender_posters.get(&id))
                    .and_then(Option::as_deref);
                if fresh != dto.sender_photo_cache_key.as_deref() {
                    dto.sender_photo_cache_key = None;
                }
            }
            let shared_media = matches!(evidence, PageEvidence::SharedMedia(peer) if peer == dto.chat_id)
                && matches!(dto.media_kind.as_deref(), Some("photo" | "video" | "gif"));
            if (history || shared_media) && let Message::Message(m) = msg {
                let policy = protected.get(&dto.chat_id).copied();
                if matches!(
                    dto.media_kind.as_deref(),
                    Some("video" | "video_note" | "gif" | "voice" | "audio")
                ) {
                    let response_allows = if dto.chat_id > 0 {
                        // Private dialogs have no chat-level forwarding flag.
                        crate::peers::require_usable_peer(peers, dto.chat_id).is_ok()
                    } else {
                        policy == Some(false)
                    };
                    dto.media_preview_restricted = Some(
                        !response_allows
                            || dto.media_preview_restricted != Some(false)
                            || m.restriction_reason.is_some()
                            || m.legacy.is_some()
                            || m.rich_message.is_some(),
                    );
                }
                dto.photo_save_eligible = (policy == Some(false)
                    && m.noforwards.is_none()
                    && m.ttl_period.is_none()
                    && m.restriction_reason.is_none()
                    && m.rich_message.is_none()
                    && m.legacy.is_none()
                    && matches!(m.media.as_deref(), Some(MessageMedia::MessageMediaPhoto(p))
                        if p.ttl_seconds.is_none() && p.spoiler.is_none()
                            && p.live_photo.is_none() && p.video.is_none()
                            && matches!(p.photo.as_deref(), Some(mono_proto::latest::api::Photo::Photo(photo)) if photo.video_sizes.is_none())))
                .then_some(true);
                if dto.photo_save_eligible == Some(true) && dto.id > 0
                    && let Some(file_size) = dto.file_size.filter(|n| *n > 0)
                    && let Some(item) = media_index.get(&(dto.chat_id, dto.id))
                    && let crate::media_location::MediaLocation::Photo { id, thumb_size, .. } = &item.location
                    && crate::media_thumbs::is_getfile_thumb_size(thumb_size)
                {
                    dto.photo_candidate = Some(crate::ExactPhotoCandidate { photo_id: *id, thumb_size: thumb_size.clone(), file_size });
                }
                let expires = match m.media.as_deref() {
                    Some(MessageMedia::MessageMediaPhoto(p)) => p.ttl_seconds.is_some(),
                    Some(MessageMedia::MessageMediaDocument(d)) => d.ttl_seconds.is_some(),
                    _ => false,
                };
                let can_retain_peer = if dto.chat_id > 0 {
                    crate::peers::require_usable_peer(peers, dto.chat_id).is_ok()
                } else {
                    policy == Some(false)
                };
                dto.safe_to_retain = if policy == Some(true)
                    || expires
                    || m.noforwards.is_some()
                    || m.ttl_period.is_some()
                    || m.restriction_reason.is_some()
                {
                    Some(false)
                } else if can_retain_peer && m.rich_message.is_none() && m.legacy.is_none() {
                    Some(true)
                } else {
                    None
                };
            }
            Some(dto)
        })
        .collect();
    fill_missing_reply_quotes(&mut dtos);
    Ok((dtos, next_rate, total_count))
}

pub use crate::message_entities::{entities_to_json, entity_json};
