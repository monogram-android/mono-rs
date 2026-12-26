//! Stories backend (`stories.*`): feed, per-peer stories, read marker and
//! story reactions. DTOs are plain data for the desktop worker; media
//! download itself stays with the existing media lanes.

use mono_proto::latest::api::{
    Chat, Document, InputPeer, MessageMedia, PeerStories, Photo, Reaction,
    ReactionCustomEmojiConstructor, ReactionEmojiConstructor, ReactionEmptyConstructor,
    StoriesAllStories, StoriesGetAllStoriesRequest, StoriesGetPeerStoriesRequest,
    StoriesPeerStories, StoriesReadStoriesRequest, StoriesSendReactionRequest, StoriesStealthMode,
    StoryItem, True, TrueConstructor, Updates, User, Vector,
};
use mono_proto_types::peers::{
    input_peer_from_cached, peer_chat_id, require_usable_peer, vector_boxed_items, vector_items,
};
use mono_proto_types::MtprotoError;

use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;
use crate::ReactionChoiceDto;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoryMediaDto {
    Empty,
    Photo {
        photo_id: Option<i64>,
    },
    Document {
        document_id: Option<i64>,
        mime_type: Option<String>,
        size: Option<i64>,
    },
    Unsupported,
}

#[derive(Debug, Clone)]
pub struct StoryDto {
    pub id: i32,
    /// Unix seconds; absent for a deleted placeholder.
    pub date: Option<i32>,
    pub expire_date: Option<i32>,
    pub caption: Option<String>,
    pub pinned: bool,
    pub public: bool,
    pub close_friends: bool,
    pub out: bool,
    pub edited: bool,
    pub noforwards: bool,
    pub live: bool,
    pub deleted: bool,
    /// Server withheld the body (`storyItemSkipped`); fetch by id to expand.
    pub skipped: bool,
    pub from_chat_id: Option<i64>,
    pub media: StoryMediaDto,
    pub views_count: Option<i32>,
    pub reactions_count: Option<i32>,
    pub sent_reaction: Option<ReactionChoiceDto>,
}

#[derive(Debug, Clone)]
pub struct PeerStoriesDto {
    pub chat_id: i64,
    pub title: Option<String>,
    pub username: Option<String>,
    pub max_read_id: Option<i32>,
    pub stories: Vec<StoryDto>,
}

#[derive(Debug, Clone)]
pub struct AllStoriesDto {
    pub not_modified: bool,
    pub has_more: bool,
    pub count: i32,
    /// Pass back as `state` (with `next`) to page or to poll for changes.
    pub state: String,
    pub peers: Vec<PeerStoriesDto>,
    pub stealth_active_until: Option<i32>,
    pub stealth_cooldown_until: Option<i32>,
}

/// `stories.getAllStories`. First call: `state=None, next=false`.
/// Pagination: previous `state` with `next=true`. Polling: previous
/// `state` with `next=false` may answer `not_modified`.
pub fn get_all_stories(
    handle: u64,
    state: Option<&str>,
    next: bool,
    hidden: bool,
) -> Result<AllStoriesDto, MtprotoError> {
    let request = all_stories_request(state, next, hidden)?;
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            let response: StoriesAllStories = mono_proto_runtime::api_invoke::invoke_api(
                &mut client.snapshot,
                client.api_id,
                request.clone(),
            )?;
            if let StoriesAllStories::StoriesAllStories(body) = &response {
                cache_peers(client, &body.users, &body.chats);
            }
            Ok(parse_all_stories(&response))
        })
    })
}

/// `stories.getPeerStories` for one user/channel.
pub fn get_peer_stories(handle: u64, chat_id: i64) -> Result<PeerStoriesDto, MtprotoError> {
    if chat_id == 0 {
        return Err(MtprotoError::Message("a peer is required".into()));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: StoriesPeerStories = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesGetPeerStoriesRequest {
                        peer: Box::new(peer),
                    },
                )?;
                let StoriesPeerStories::StoriesPeerStories(body) = &response;
                cache_peers(client, &body.users, &body.chats);
                Ok(parse_peer_stories_page(&response))
            })
        })
    })
}

/// `stories.readStories`; returns the ids the server marked read.
pub fn read_stories(handle: u64, chat_id: i64, max_id: i32) -> Result<Vec<i32>, MtprotoError> {
    if chat_id == 0 || max_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Vector<i32> = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    StoriesReadStoriesRequest {
                        peer: Box::new(peer),
                        max_id,
                    },
                )?;
                Ok(vector_items(&response).to_vec())
            })
        })
    })
}

/// `stories.sendReaction`. An empty `reaction` (no emoticon, document 0)
/// sends `reactionEmpty`, clearing the previous reaction.
pub fn send_story_reaction(
    handle: u64,
    chat_id: i64,
    story_id: i32,
    reaction: &ReactionChoiceDto,
    add_to_recent: bool,
) -> Result<(), MtprotoError> {
    if chat_id == 0 || story_id <= 0 {
        return Err(MtprotoError::Message(
            "a peer and positive story id are required".into(),
        ));
    }
    let reaction = reaction.clone();
    with_client_mut(handle, |client| {
        call_with_migrate(client, |client| {
            with_peer_refresh(client, chat_id, |client| {
                let peer = input_peer_from_cached(require_usable_peer(&client.peers, chat_id)?);
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut client.snapshot,
                    client.api_id,
                    send_reaction_request(peer, story_id, &reaction, add_to_recent),
                )?;
                crate::management::cache_response_peers(client, &response);
                crate::management::enqueue_response(client.snapshot.dc_id, &response)
            })
        })
    })
}

fn cache_peers(
    client: &mut crate::state::ClientState,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) {
    mono_proto_messages::dialogs::cache_from_users_chats(
        &mut client.peers,
        &mut client.media,
        vector_boxed_items(users).cloned(),
        vector_boxed_items(chats).cloned(),
    );
}

fn all_stories_request(
    state: Option<&str>,
    next: bool,
    hidden: bool,
) -> Result<StoriesGetAllStoriesRequest, MtprotoError> {
    if state.is_some_and(str::is_empty) {
        return Err(MtprotoError::Message(
            "story state must not be empty".into(),
        ));
    }
    if next && state.is_none() {
        return Err(MtprotoError::Message(
            "paging stories requires the previous state".into(),
        ));
    }
    Ok(StoriesGetAllStoriesRequest {
        flags: (u32::from(state.is_some()) * StoriesGetAllStoriesRequest::STATE_FLAG)
            | (u32::from(next) * StoriesGetAllStoriesRequest::NEXT_FLAG)
            | (u32::from(hidden) * StoriesGetAllStoriesRequest::HIDDEN_FLAG),
        next: next.then(|| Box::new(True::True(TrueConstructor {}))),
        hidden: hidden.then(|| Box::new(True::True(TrueConstructor {}))),
        state: state.map(str::to_owned),
    })
}

fn send_reaction_request(
    peer: InputPeer,
    story_id: i32,
    reaction: &ReactionChoiceDto,
    add_to_recent: bool,
) -> StoriesSendReactionRequest {
    let reaction = if !reaction.emoticon.is_empty() {
        Reaction::ReactionEmoji(ReactionEmojiConstructor {
            emoticon: reaction.emoticon.clone(),
        })
    } else if reaction.document_id != 0 {
        Reaction::ReactionCustomEmoji(ReactionCustomEmojiConstructor {
            document_id: reaction.document_id,
        })
    } else {
        Reaction::ReactionEmpty(ReactionEmptyConstructor {})
    };
    StoriesSendReactionRequest {
        flags: u32::from(add_to_recent) * StoriesSendReactionRequest::ADD_TO_RECENT_FLAG,
        add_to_recent: add_to_recent.then(|| Box::new(True::True(TrueConstructor {}))),
        peer: Box::new(peer),
        story_id,
        reaction: Box::new(reaction),
    }
}

fn parse_all_stories(response: &StoriesAllStories) -> AllStoriesDto {
    match response {
        StoriesAllStories::StoriesAllStoriesNotModified(body) => {
            let (active, cooldown) = stealth(&body.stealth_mode);
            AllStoriesDto {
                not_modified: true,
                has_more: false,
                count: 0,
                state: body.state.clone(),
                peers: Vec::new(),
                stealth_active_until: active,
                stealth_cooldown_until: cooldown,
            }
        }
        StoriesAllStories::StoriesAllStories(body) => {
            let (active, cooldown) = stealth(&body.stealth_mode);
            AllStoriesDto {
                not_modified: false,
                has_more: body.has_more.is_some(),
                count: body.count,
                state: body.state.clone(),
                peers: vector_boxed_items(&body.peer_stories)
                    .map(|peer| parse_peer_stories(peer, &body.users, &body.chats))
                    .collect(),
                stealth_active_until: active,
                stealth_cooldown_until: cooldown,
            }
        }
    }
}

fn parse_peer_stories_page(response: &StoriesPeerStories) -> PeerStoriesDto {
    let StoriesPeerStories::StoriesPeerStories(body) = response;
    parse_peer_stories(&body.stories, &body.users, &body.chats)
}

fn parse_peer_stories(
    peer_stories: &PeerStories,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) -> PeerStoriesDto {
    let PeerStories::PeerStories(body) = peer_stories;
    let chat_id = peer_chat_id(&body.peer);
    let (title, username) = peer_title(chat_id, users, chats);
    PeerStoriesDto {
        chat_id,
        title,
        username,
        max_read_id: body.max_read_id,
        stories: vector_boxed_items(&body.stories).map(parse_story).collect(),
    }
}

fn parse_story(item: &StoryItem) -> StoryDto {
    match item {
        StoryItem::StoryItemDeleted(body) => StoryDto {
            id: body.id,
            date: None,
            expire_date: None,
            caption: None,
            pinned: false,
            public: false,
            close_friends: false,
            out: false,
            edited: false,
            noforwards: false,
            live: false,
            deleted: true,
            skipped: false,
            from_chat_id: None,
            media: StoryMediaDto::Empty,
            views_count: None,
            reactions_count: None,
            sent_reaction: None,
        },
        StoryItem::StoryItemSkipped(body) => StoryDto {
            id: body.id,
            date: Some(body.date),
            expire_date: Some(body.expire_date),
            caption: None,
            pinned: false,
            public: false,
            close_friends: body.close_friends.is_some(),
            out: false,
            edited: false,
            noforwards: false,
            live: body.live.is_some(),
            deleted: false,
            skipped: true,
            from_chat_id: None,
            media: StoryMediaDto::Empty,
            views_count: None,
            reactions_count: None,
            sent_reaction: None,
        },
        StoryItem::StoryItem(body) => {
            let views = body.views.as_deref().map(|views| {
                let mono_proto::latest::api::StoryViews::StoryViews(views) = views;
                (views.views_count, views.reactions_count)
            });
            StoryDto {
                id: body.id,
                date: Some(body.date),
                expire_date: Some(body.expire_date),
                caption: body.caption.clone(),
                pinned: body.pinned.is_some(),
                public: body.public.is_some(),
                close_friends: body.close_friends.is_some(),
                out: body.out.is_some(),
                edited: body.edited.is_some(),
                noforwards: body.noforwards.is_some(),
                live: false,
                deleted: false,
                skipped: false,
                from_chat_id: body.from_id.as_deref().map(peer_chat_id),
                media: parse_media(&body.media),
                views_count: views.map(|(count, _)| count),
                reactions_count: views.and_then(|(_, count)| count),
                sent_reaction: body.sent_reaction.as_deref().and_then(parse_reaction),
            }
        }
    }
}

fn parse_media(media: &MessageMedia) -> StoryMediaDto {
    match media {
        MessageMedia::MessageMediaEmpty(_) => StoryMediaDto::Empty,
        MessageMedia::MessageMediaPhoto(body) => StoryMediaDto::Photo {
            photo_id: body.photo.as_deref().and_then(|photo| match photo {
                Photo::Photo(photo) => Some(photo.id),
                Photo::PhotoEmpty(_) => None,
            }),
        },
        MessageMedia::MessageMediaDocument(body) => match body.document.as_deref() {
            Some(Document::Document(document)) => StoryMediaDto::Document {
                document_id: Some(document.id),
                mime_type: Some(document.mime_type.clone()),
                size: Some(document.size),
            },
            _ => StoryMediaDto::Document {
                document_id: None,
                mime_type: None,
                size: None,
            },
        },
        _ => StoryMediaDto::Unsupported,
    }
}

fn parse_reaction(reaction: &Reaction) -> Option<ReactionChoiceDto> {
    match reaction {
        Reaction::ReactionEmoji(body) => Some(ReactionChoiceDto {
            emoticon: body.emoticon.clone(),
            document_id: 0,
        }),
        Reaction::ReactionCustomEmoji(body) => Some(ReactionChoiceDto {
            emoticon: String::new(),
            document_id: body.document_id,
        }),
        Reaction::ReactionEmpty(_) | Reaction::ReactionPaid(_) => None,
    }
}

fn stealth(mode: &StoriesStealthMode) -> (Option<i32>, Option<i32>) {
    let StoriesStealthMode::StoriesStealthMode(body) = mode;
    (body.active_until_date, body.cooldown_until_date)
}

fn peer_title(
    chat_id: i64,
    users: &Vector<Box<User>>,
    chats: &Vector<Box<Chat>>,
) -> (Option<String>, Option<String>) {
    if chat_id > 0 {
        for user in vector_boxed_items(users) {
            if let User::User(user) = user {
                if user.id == chat_id {
                    let title = [user.first_name.as_deref(), user.last_name.as_deref()]
                        .into_iter()
                        .flatten()
                        .collect::<Vec<_>>()
                        .join(" ");
                    return ((!title.is_empty()).then_some(title), user.username.clone());
                }
            }
        }
    } else {
        for chat in vector_boxed_items(chats) {
            let (id, title, username) = match chat {
                Chat::Chat(chat) => (
                    mono_proto_types::peers::chat_id_for_chat(chat.id),
                    Some(chat.title.clone()),
                    None,
                ),
                Chat::ChatForbidden(chat) => (
                    mono_proto_types::peers::chat_id_for_chat(chat.id),
                    Some(chat.title.clone()),
                    None,
                ),
                Chat::Channel(chat) => (
                    mono_proto_types::peers::chat_id_for_channel(chat.id),
                    Some(chat.title.clone()),
                    chat.username.clone(),
                ),
                Chat::ChannelForbidden(chat) => (
                    mono_proto_types::peers::chat_id_for_channel(chat.id),
                    Some(chat.title.clone()),
                    None,
                ),
                _ => continue,
            };
            if id == chat_id {
                return (title, username);
            }
        }
    }
    (None, None)
}

#[cfg(test)]
#[path = "../tests/unit/stories_tests.rs"]
mod tests;
