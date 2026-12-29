use crate::{HashMap, HashMapExt};

use mono_proto::latest::api::{
    Bool, BoolFalseConstructor, BoolTrueConstructor, ForumTopic, InputPeer, Message,
    MessagesEditForumTopicRequest, MessagesForumTopics, MessagesGetForumTopicsByIdRequest,
    MessagesGetForumTopicsRequest, Updates, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use super::peers::cache_from_users_chats;
use crate::api_invoke;
use crate::media::MediaIndex;
use crate::peers::{self, CachedPeer, input_peer_from_cached, vector_boxed_items};
use crate::{ForumTopicDto, ForumTopicsPageDto, MtprotoError};

/// Forum topics paging: first page 20, later pages 500.
pub const FORUM_TOPICS_FIRST_PAGE: i32 = 20;
pub const FORUM_TOPICS_PAGE: i32 = 500;

/// Optional server-side filters for `messages.getForumTopics`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForumTopicFilter {
    pub query: Option<String>,
    pub icon_emoji_id: Option<i64>,
    /// `None` includes both open and closed topics; `Some(false)` selects open topics.
    pub closed: Option<bool>,
}

/// A forum topics page with optional top icon emoji IDs.
#[derive(Clone, Debug)]
pub struct ForumTopicsPageWithMetadata {
    pub page: ForumTopicsPageDto,
    /// Preserves server order and distinguishes missing metadata from an empty list.
    pub top_icons: Option<Vec<i64>>,
}

pub fn get_forum_topics(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
) -> Result<ForumTopicsPageDto, MtprotoError> {
    Ok(get_forum_topics_filtered(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        offset_date,
        offset_id,
        offset_topic,
        limit,
        ForumTopicFilter::default(),
    )?
    .page)
}

/// Fetch topics with optional filters and return the server's top icon metadata.
pub fn get_forum_topics_filtered(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
    filter: ForumTopicFilter,
) -> Result<ForumTopicsPageWithMetadata, MtprotoError> {
    let peer = input_peer_from_cached(peers::require_usable_peer(peers, chat_id)?);
    let request = forum_topics_request(peer, offset_date, offset_id, offset_topic, limit, filter);
    let response: MessagesForumTopics = api_invoke::invoke_api(snapshot, api_id, request)?;
    page_from_forum_topics_with_metadata(response, peers, media_index)
}

pub(super) fn forum_topics_request(
    peer: InputPeer,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
    filter: ForumTopicFilter,
) -> MessagesGetForumTopicsRequest {
    let mut flags = 0;
    if filter.query.is_some() {
        flags |= MessagesGetForumTopicsRequest::Q_FLAG;
    }
    if filter.icon_emoji_id.is_some() {
        flags |= MessagesGetForumTopicsRequest::ICON_EMOJI_ID_FLAG;
    }
    if filter.closed.is_some() {
        flags |= MessagesGetForumTopicsRequest::CLOSED_FLAG;
    }
    MessagesGetForumTopicsRequest {
        flags,
        peer: Box::new(peer),
        q: filter.query,
        icon_emoji_id: filter.icon_emoji_id,
        closed: filter.closed.map(tl_bool),
        offset_date,
        offset_id,
        offset_topic,
        limit: limit.clamp(1, FORUM_TOPICS_PAGE),
    }
}

/// https://core.telegram.org/method/messages.getForumTopicsByID
pub fn get_forum_topics_by_id(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    topic_ids: &[i32],
) -> Result<ForumTopicsPageDto, MtprotoError> {
    Ok(get_forum_topics_by_id_with_metadata(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        topic_ids,
    )?
    .page)
}

/// Fetch topics by ID without discarding top icon metadata if the server sends it.
pub fn get_forum_topics_by_id_with_metadata(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    topic_ids: &[i32],
) -> Result<ForumTopicsPageWithMetadata, MtprotoError> {
    if topic_ids.is_empty() {
        return Ok(ForumTopicsPageWithMetadata {
            page: ForumTopicsPageDto {
                count: 0,
                topics: Vec::new(),
            },
            top_icons: None,
        });
    }
    let peer = Box::new(input_peer_from_cached(peers::require_usable_peer(
        peers, chat_id,
    )?));
    let request = MessagesGetForumTopicsByIdRequest {
        peer,
        topics: Box::new(Vector::Vector(VectorConstructor {
            field_0: topic_ids.len() as u32,
            field_1: topic_ids.to_vec(),
        })),
    };
    let response: MessagesForumTopics = api_invoke::invoke_api(snapshot, api_id, request)?;
    page_from_forum_topics_with_metadata(response, peers, media_index)
}

pub fn page_from_forum_topics(
    response: MessagesForumTopics,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<ForumTopicsPageDto, MtprotoError> {
    Ok(page_from_forum_topics_with_metadata(response, peers, media_index)?.page)
}

pub fn page_from_forum_topics_with_metadata(
    response: MessagesForumTopics,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<ForumTopicsPageWithMetadata, MtprotoError> {
    let MessagesForumTopics::MessagesForumTopics(page) = response;
    cache_from_users_chats(
        peers,
        media_index,
        vector_boxed_items(&page.users).cloned(),
        vector_boxed_items(&page.chats).cloned(),
    );
    let mut previews = HashMap::new();
    let mut top_dates = HashMap::new();
    for msg in vector_boxed_items(&page.messages) {
        let (id, date) = match msg {
            Message::Message(m) => (m.id, m.date),
            Message::MessageService(m) => (m.id, m.date),
            Message::MessageEmpty(m) => (m.id, 0),
        };
        if date > 0 {
            top_dates.insert(id, date);
        }
        if let Message::Message(m) = msg
            && !m.message.is_empty()
        {
            previews.insert(m.id, m.message.clone());
        }
    }
    let topics = vector_boxed_items(&page.topics)
        .map(|topic| {
            let top_id = topic_top_message_id(topic);
            let preview = top_id.and_then(|id| previews.get(&id).cloned());
            let mut dto = map_forum_topic(topic, preview);
            dto.top_message_date = top_id
                .and_then(|id| top_dates.get(&id).copied())
                .unwrap_or(0);
            dto
        })
        .collect();
    let top_icons = page.top_icons.map(|icons| {
        let Vector::Vector(icons) = *icons;
        icons.field_1
    });
    Ok(ForumTopicsPageWithMetadata {
        page: ForumTopicsPageDto {
            count: page.count,
            topics,
        },
        top_icons,
    })
}

pub fn topic_top_message_id(topic: &ForumTopic) -> Option<i32> {
    match topic {
        ForumTopic::ForumTopic(t) => Some(t.top_message).filter(|&id| id > 0),
        _ => None,
    }
}

pub fn map_forum_topic(topic: &ForumTopic, preview: Option<String>) -> ForumTopicDto {
    match topic {
        ForumTopic::ForumTopicDeleted(deleted) => ForumTopicDto {
            id: deleted.id,
            title: String::new(),
            icon_color: 0,
            icon_emoji_id: None,
            top_message: 0,
            top_message_date: 0,
            date: 0,
            unread_count: 0,
            unread_mentions_count: 0,
            unread_reactions_count: 0,
            read_inbox_max_id: 0,
            pinned: false,
            closed: false,
            hidden: false,
            short: false,
            deleted: true,
            mute_until: None,
            show_notification_previews: None,
            last_message_preview: None,
        },
        ForumTopic::ForumTopic(topic) => {
            let mono_proto::latest::api::PeerNotifySettings::PeerNotifySettings(notify) =
                topic.notify_settings.as_ref();
            ForumTopicDto {
                id: topic.id,
                title: topic.title.clone(),
                icon_color: topic.icon_color,
                icon_emoji_id: topic.icon_emoji_id,
                top_message: topic.top_message,
                top_message_date: 0,
                date: topic.date,
                unread_count: topic.unread_count,
                unread_mentions_count: topic.unread_mentions_count,
                unread_reactions_count: topic.unread_reactions_count,
                read_inbox_max_id: topic.read_inbox_max_id,
                pinned: topic.pinned.is_some(),
                closed: topic.closed.is_some(),
                hidden: topic.hidden.is_some(),
                short: topic.short.is_some(),
                deleted: false,
                mute_until: topic.short.is_none().then_some(notify.mute_until),
                show_notification_previews: notify
                    .show_previews
                    .as_deref()
                    .filter(|_| topic.short.is_none())
                    .map(|flag| matches!(flag, Bool::BoolTrue(_))),
                last_message_preview: preview,
            }
        }
    }
}

/// Hide or unhide General (`messages.editForumTopic` hidden flag).
/// https://core.telegram.org/method/messages.editForumTopic
pub fn edit_forum_topic_hidden(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    topic_id: i32,
    hidden: bool,
) -> Result<(), MtprotoError> {
    let peer = Box::new(input_peer_from_cached(peers::require_usable_peer(
        peers, chat_id,
    )?));
    let request = MessagesEditForumTopicRequest {
        flags: MessagesEditForumTopicRequest::HIDDEN_FLAG,
        peer,
        topic_id,
        title: None,
        icon_emoji_id: None,
        closed: None,
        hidden: Some(tl_bool(hidden)),
    };
    let _: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    Ok(())
}

fn tl_bool(value: bool) -> Box<Bool> {
    if value {
        Box::new(Bool::BoolTrue(BoolTrueConstructor {}))
    } else {
        Box::new(Bool::BoolFalse(BoolFalseConstructor {}))
    }
}
