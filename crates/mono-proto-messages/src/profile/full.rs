//! https://core.telegram.org/method/users.getFullUser
//! https://core.telegram.org/method/messages.getFullChat
//! https://core.telegram.org/method/channels.getFullChannel

use crate::HashMap;

use mono_proto::latest::api::{
    ChannelsGetFullChannelRequest, Chat as TlChat, ChatFull, ChatPhoto, ChatReactions, InputChannel,
    InputChannelConstructor, InputUser, InputUserConstructor, InputUserSelfConstructor,
    MessagesChatFull, MessagesGetFullChatRequest, Photo, User, UserFull, UserProfilePhoto,
    Reaction, Username, UsersGetFullUserRequest, UsersUserFull, Vector,
};
use mono_proto_types::dto_types::{PeerReactionPolicy, ReactionChoiceDto};
use mono_proto_session::Snapshot;
use serde_json::json;

use crate::api_invoke;
use crate::emoji_status::emoji_status_parts;
use crate::media::{self, MediaIndex};
use crate::media_thumbs::{photo_size_type, pick_getfile_preview};
use crate::peers::{
    self, CachedPeer, PeerKind, chat_id_for_channel, chat_id_for_chat, chat_id_for_user,
    vector_boxed_items,
};
use crate::presence::user_status_parts;
use crate::{MtprotoError, ProfileDto};

pub(crate) const CHANNEL_OFFSET: i64 = 1_000_000_000_000;

fn reaction_policy(full: &ChatFull) -> Option<PeerReactionPolicy> {
    let available = match full {
        ChatFull::ChatFull(chat) => chat.available_reactions.as_deref(),
        ChatFull::ChannelFull(chat) => chat.available_reactions.as_deref(),
        _ => return None,
    };
    Some(match available {
        Some(ChatReactions::ChatReactionsAll(all)) => PeerReactionPolicy::All {
            allow_custom: all.allow_custom.is_some(),
        },
        Some(ChatReactions::ChatReactionsSome(some)) => PeerReactionPolicy::Only(
            vector_boxed_items(&some.reactions)
                .filter_map(|reaction| match reaction {
                    Reaction::ReactionEmoji(emoji) => Some(ReactionChoiceDto {
                        emoticon: emoji.emoticon.clone(),
                        document_id: 0,
                    }),
                    Reaction::ReactionCustomEmoji(emoji) => Some(ReactionChoiceDto {
                        emoticon: String::new(),
                        document_id: emoji.document_id,
                    }),
                    _ => None,
                })
                .collect(),
        ),
        _ => PeerReactionPolicy::Only(Vec::new()),
    })
}

#[cfg(test)]
#[path = "../../tests/unit/full_chat_photo_tests.rs"]
mod tests;

pub(crate) fn first_username(
    username: &Option<String>,
    usernames: &Option<Box<Vector<Box<Username>>>>,
) -> Option<String> {
    username.clone().filter(|s| !s.is_empty()).or_else(|| {
        let names = usernames.as_ref()?;
        let mut fallback = None;
        for item in vector_boxed_items(names) {
            let Username::Username(n) = item else {
                continue;
            };
            if n.username.is_empty() {
                continue;
            }
            if n.active.is_some() {
                return Some(n.username.clone());
            }
            if fallback.is_none() {
                fallback = Some(n.username.clone());
            }
        }
        fallback
    })
}

pub(crate) fn display_user(user: &User) -> (String, Option<String>) {
    match user {
        User::User(u) => {
            let username = first_username(&u.username, &u.usernames);
            let first = u.first_name.clone().unwrap_or_default();
            let last = u.last_name.clone().unwrap_or_default();
            let title = format!("{first} {last}").trim().to_string();
            let title = if title.is_empty() {
                username.clone().unwrap_or_else(|| format!("User {}", u.id))
            } else {
                title
            };
            (title, username)
        }
        User::UserEmpty(u) => (format!("User {}", u.id), None),
        _ => ("User".into(), None),
    }
}

/// Public and editable handles may differ when a user owns collectible usernames.
pub fn self_usernames(user: &User) -> (String, String) {
    let User::User(user) = user else {
        return (String::new(), String::new());
    };
    let legacy = user.username.as_deref().unwrap_or_default();
    let Some(names) = user.usernames.as_ref() else {
        return (legacy.to_owned(), legacy.to_owned());
    };
    let mut active = None;
    let mut editable = None;
    for Username::Username(name) in vector_boxed_items(names) {
        if name.active.is_some() && !name.username.is_empty() && active.is_none() {
            active = Some(name.username.as_str());
        }
        if name.editable.is_some() {
            editable = Some(name.username.as_str());
        }
    }
    (
        active.unwrap_or_default().to_owned(),
        editable.unwrap_or_default().to_owned(),
    )
}

pub(crate) fn user_from_list(users: impl Iterator<Item = User>, id: i64) -> Option<User> {
    users.into_iter().find(|u| match u {
        User::User(x) => x.id == id,
        User::UserEmpty(x) => x.id == id,
        _ => false,
    })
}

pub(crate) fn index_user_avatar(
    media_index: &mut MediaIndex,
    peer_chat_id: i64,
    user: &User,
    profile_photo: Option<&Photo>,
    personal_photo: Option<&Photo>,
) -> Option<String> {
    if let Some(photo) = profile_photo.or(personal_photo)
        && let Photo::Photo(full_photo) = photo
        && let Some(mut entry) = media::media_ref_from_photo(
            photo,
            media::avatar_cache_key(peer_chat_id, full_photo.id, false),
        )
    {
        let still_key = media::avatar_cache_key(peer_chat_id, full_photo.id, false);
        if let Some(still) = media::media_ref_from_photo_with_thumbs(photo, still_key.clone()) {
            entry.thumb_cache_key = still.thumb_cache_key.or_else(|| Some(still.cache_key));
            entry.thumb_location = still.thumb_location.or(Some(still.location));
        }
        let still_sizes: Vec<_> = vector_boxed_items(&full_photo.sizes)
            .filter_map(photo_size_type)
            // Skip tiny thumbnails and sizes the bounded peer-poster cache rejects.
            .filter(|(_, _, _, width, height)| width.min(height) >= &96 && width.max(height) <= &512)
            .map(|(kind, area, bytes, _, _)| (kind, area, bytes))
            .collect();
        if let Some((kind, bytes)) = pick_getfile_preview(&still_sizes) {
            entry.display_cache_key = Some(format!("{still_key}:display"));
            entry.display_location = Some(media::photo_file_location(full_photo, kind, bytes));
        }
        return Some(media::index_avatar(media_index, peer_chat_id, entry));
    }
    if let User::User(u) = user
        && let Some(photo) = u.photo.as_ref()
        && let UserProfilePhoto::UserProfilePhoto(p) = photo.as_ref()
    {
        let access_hash = u.access_hash.unwrap_or(0);
        let has_video = p.has_video.is_some();
        let media = media::media_ref_peer_photo(
            PeerKind::User,
            u.id,
            access_hash,
            p.photo_id,
            p.dc_id,
            media::avatar_cache_key(peer_chat_id, p.photo_id, has_video),
            has_video,
            p.stripped_thumb.as_deref(),
        );
        return Some(media::index_avatar(media_index, peer_chat_id, media));
    }
    None
}

pub(crate) fn index_chat_photo(
    media_index: &mut MediaIndex,
    peer_chat_id: i64,
    kind: PeerKind,
    raw_id: i64,
    access_hash: i64,
    photo: &ChatPhoto,
) -> Option<String> {
    let ChatPhoto::ChatPhoto(p) = photo else {
        return None;
    };
    let has_video = p.has_video.is_some();
    let media = media::media_ref_peer_photo(
        kind,
        raw_id,
        access_hash,
        p.photo_id,
        p.dc_id,
        media::avatar_cache_key(peer_chat_id, p.photo_id, has_video),
        has_video,
        p.stripped_thumb.as_deref(),
    );
    Some(media::index_avatar(media_index, peer_chat_id, media))
}

pub(crate) fn index_full_chat_photo(
    media_index: &mut MediaIndex,
    peer_chat_id: i64,
    full: &ChatFull,
) -> Option<String> {
    let photo = match full {
        ChatFull::ChatFull(chat) => chat.chat_photo.as_deref(),
        ChatFull::ChannelFull(channel) => Some(channel.chat_photo.as_ref()),
        _ => None,
    }?;
    let Photo::Photo(full_photo) = photo else {
        return None;
    };
    let cache_key = media::avatar_cache_key(peer_chat_id, full_photo.id, false);
    let mut entry = media::media_ref_from_photo(photo, cache_key.clone())?;
    if let Some(still) = media::media_ref_from_photo_with_thumbs(photo, cache_key) {
        // Both static and video replacements must retain all download kinds.
        // With just one still size it also serves as the downloadable thumb.
        entry.thumb_cache_key = still
            .thumb_cache_key
            .or_else(|| Some(still.cache_key.clone()));
        entry.thumb_location = still
            .thumb_location
            .or_else(|| Some(still.location.clone()));
        entry.display_cache_key = Some(still.cache_key);
        entry.display_location = Some(still.location);
    } else if let Some(existing) = media_index.get(&(peer_chat_id, 0))
        && matches!((&existing.location, &entry.location),
            (media::MediaLocation::PeerPhoto { photo_id, .. }, media::MediaLocation::Photo { id, .. })
                | (media::MediaLocation::Photo { id: photo_id, .. }, media::MediaLocation::Photo { id, .. }) if photo_id == id)
    {
        // A full video can omit still sizes. Keep a matching cached photo's
        // projections, never an older/different profile picture.
        entry.display_cache_key = existing.display_cache_key.clone();
        entry.display_location = existing.display_location.clone();
        entry.thumb_cache_key = existing
            .thumb_cache_key
            .clone()
            .or_else(|| existing.display_cache_key.clone());
        entry.thumb_location = existing
            .thumb_location
            .clone()
            .or_else(|| existing.display_location.clone());
    }
    Some(media::index_avatar(media_index, peer_chat_id, entry))
}

pub(crate) fn fetch_user_full(
    snapshot: &mut Snapshot,
    api_id: i32,
    media_index: &mut MediaIndex,
    input: InputUser,
    is_self: bool,
    expected_id: Option<i64>,
) -> Result<ProfileDto, MtprotoError> {
    let response: UsersUserFull = api_invoke::invoke_api(
        snapshot,
        api_id,
        UsersGetFullUserRequest {
            id: Box::new(input),
        },
    )?;
    let UsersUserFull::UsersUserFull(full) = response else {
        return Err(MtprotoError::Message("unexpected users.userFull".into()));
    };
    let UserFull::UserFull(info) = *full.full_user else {
        return Err(MtprotoError::Message("unexpected userFull".into()));
    };
    let users: Vec<User> = vector_boxed_items(&full.users).cloned().collect();
    let user = expected_id
        .and_then(|id| user_from_list(users.iter().cloned(), id))
        .or_else(|| users.into_iter().next())
        .ok_or_else(|| MtprotoError::Message("userFull missing user".into()))?;
    let id = match &user {
        User::User(u) => u.id,
        User::UserEmpty(u) => u.id,
        _ => info.id,
    };
    let peer_id = chat_id_for_user(id);
    let (title, mut username) = display_user(&user);
    let editable_username = is_self.then(|| {
        let (public, editable) = self_usernames(&user);
        username = Some(public).filter(|name| !name.is_empty());
        editable
    });
    let (status, status_at) = match &user {
        User::User(u) => user_status_parts(u.status.as_ref().map(|s| s.as_ref())),
        _ => (None, None),
    };
    let avatar_cache_key = index_user_avatar(
        media_index,
        peer_id,
        &user,
        info.profile_photo.as_ref().map(|p| p.as_ref()),
        info.personal_photo.as_ref().map(|p| p.as_ref()),
    );
    let avatar_known =
        avatar_cache_key.is_some() || matches!(&user, User::User(user) if user.min.is_none());
    if avatar_known && avatar_cache_key.is_none() {
        media_index.shift_remove(&(peer_id, 0));
    }
    let (phone, is_bot, is_verified, warning, is_premium) = match &user {
        User::User(u) => (
            u.phone.clone().filter(|s| !s.is_empty()),
            u.bot.is_some(),
            u.verified.is_some(),
            profile_warning(u.scam.is_some(), u.fake.is_some()),
            u.premium.is_some(),
        ),
        _ => (None, false, false, None, false),
    };
    if is_self {
        crate::transfer_policy::current()
            .premium
            .store(is_premium, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(ProfileDto {
        id: peer_id,
        kind: if is_bot { "bot".into() } else { "user".into() },
        title,
        username,
        about: info.about,
        avatar_cache_key,
        avatar_known,
        is_self,
        status,
        status_at,
        reaction_policy: None,
        extra_json: profile_extra_json(
            None,
            None,
            Some(info.common_chats_count).filter(|n| *n > 0),
            phone.as_deref(),
            is_bot,
            is_verified,
            warning,
            match &user {
                User::User(u) => emoji_status_parts(u.emoji_status.as_ref().map(|s| s.as_ref())),
                _ => None,
            },
            is_premium,
            None,
            info.blocked.is_some(),
            match &user {
                User::User(u) if u.id == info.id && u.min.is_none() => {
                    let mut access = access_json(&crate::dialogs::user_chat_meta(""), false);
                    if u.deleted.is_none() {
                        access["contact"] = json!(u.contact.is_some());
                        access["first_name"] = json!(u.first_name);
                        access["last_name"] = json!(u.last_name);
                        if let Some(editable) = editable_username {
                            access["editable_username"] = json!(editable);
                        }
                    }
                    Some(access)
                }
                _ => None,
            },
        ),
    })
}

pub(crate) fn fetch_basic_chat(
    snapshot: &mut Snapshot,
    api_id: i32,
    media_index: &mut MediaIndex,
    chat_id: i64,
) -> Result<ProfileDto, MtprotoError> {
    let response: MessagesChatFull =
        api_invoke::invoke_api(snapshot, api_id, MessagesGetFullChatRequest { chat_id })?;
    let MessagesChatFull::MessagesChatFull(full) = response else {
        return Err(MtprotoError::Message("unexpected messages.chatFull".into()));
    };
    let about = match full.full_chat.as_ref() {
        ChatFull::ChatFull(c) => Some(c.about.clone()).filter(|s| !s.is_empty()),
        ChatFull::ChannelFull(c) => Some(c.about.clone()).filter(|s| !s.is_empty()),
        _ => None,
    };
    let peer_id = chat_id_for_chat(chat_id);
    let mut title = format!("Chat {chat_id}");
    let mut avatar_cache_key = None;
    let mut avatar_known = false;
    let mut members_count = None;
    let mut access = None;
    for chat in vector_boxed_items(&full.chats) {
        match chat {
            TlChat::Chat(c) if c.id == chat_id => {
                access = chat_access(chat);
                title = c.title.clone();
                members_count = Some(c.participants_count);
                avatar_known = true;
                avatar_cache_key =
                    index_chat_photo(media_index, peer_id, PeerKind::Chat, c.id, 0, &c.photo);
                break;
            }
            TlChat::ChatForbidden(c) if c.id == chat_id => {
                access = chat_access(chat);
                title = c.title.clone();
                break;
            }
            _ => {}
        }
    }
    avatar_cache_key =
        index_full_chat_photo(media_index, peer_id, &full.full_chat).or(avatar_cache_key);
    avatar_known |= avatar_cache_key.is_some();
    if avatar_known && avatar_cache_key.is_none() {
        media_index.shift_remove(&(peer_id, 0));
    }
    Ok(ProfileDto {
        id: peer_id,
        kind: "chat".into(),
        title,
        username: None,
        about,
        avatar_cache_key,
        avatar_known,
        is_self: false,
        status: None,
        status_at: None,
        reaction_policy: reaction_policy(&full.full_chat),
        extra_json: profile_extra_json(
            members_count,
            None,
            None,
            None,
            false,
            false,
            None,
            None,
            false,
            None,
            false,
            access,
        ),
    })
}

pub(crate) fn fetch_channel(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    peer_id: i64,
) -> Result<ProfileDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, peer_id)?;
    if cached.kind != PeerKind::Channel {
        return Err(MtprotoError::Message("peer is not a channel".into()));
    }
    let response: MessagesChatFull = api_invoke::invoke_api(
        snapshot,
        api_id,
        ChannelsGetFullChannelRequest {
            channel: Box::new(InputChannel::InputChannel(InputChannelConstructor {
                channel_id: cached.id,
                access_hash: cached.access_hash,
            })),
        },
    )?;
    let MessagesChatFull::MessagesChatFull(full) = response else {
        return Err(MtprotoError::Message(
            "unexpected channels.getFullChannel result".into(),
        ));
    };
    let (about, members_count, online_count, can_view_participants) = match full.full_chat.as_ref()
    {
        ChatFull::ChannelFull(c) => (
            Some(c.about.clone()).filter(|s| !s.is_empty()),
            c.participants_count,
            c.online_count,
            Some(c.can_view_participants.is_some()),
        ),
        ChatFull::ChatFull(c) => (
            Some(c.about.clone()).filter(|s| !s.is_empty()),
            None,
            None,
            None,
        ),
        _ => (None, None, None, None),
    };
    let mut title = format!("Channel {}", cached.id);
    let mut username = None;
    let mut avatar_cache_key = None;
    let mut avatar_known = false;
    let mut kind = String::new();
    let mut verified = false;
    let mut warning = None;
    let mut emoji_status = None;
    let mut access = None;
    for chat in vector_boxed_items(&full.chats) {
        match chat {
            TlChat::Channel(c) if c.id == cached.id => {
                access = chat_access(chat);
                title = c.title.clone();
                username = first_username(&c.username, &c.usernames);
                avatar_known = c.min.is_none();
                emoji_status = emoji_status_parts(c.emoji_status.as_ref().map(|s| s.as_ref()));
                kind = channel_kind(c.broadcast.is_some(), c.megagroup.is_some()).into();
                verified = c.verified.is_some();
                warning = profile_warning(c.scam.is_some(), c.fake.is_some());
                avatar_cache_key = index_chat_photo(
                    media_index,
                    peer_id,
                    PeerKind::Channel,
                    c.id,
                    c.access_hash.unwrap_or(cached.access_hash),
                    &c.photo,
                );
                break;
            }
            TlChat::ChannelForbidden(c) if c.id == cached.id => {
                access = chat_access(chat);
                title = c.title.clone();
                kind = channel_kind(c.broadcast.is_some(), c.megagroup.is_some()).into();
                break;
            }
            _ => {}
        }
    }
    avatar_cache_key =
        index_full_chat_photo(media_index, peer_id, &full.full_chat).or(avatar_cache_key);
    avatar_known |= avatar_cache_key.is_some();
    if avatar_known && avatar_cache_key.is_none() {
        media_index.shift_remove(&(peer_id, 0));
    }
    // Broadcast channels expose the subscriber list only when the server allows it;
    // megagroups are attempted anyway and hidden on failure.
    let participants_visible = if kind == "channel" {
        can_view_participants
    } else {
        None
    };
    Ok(ProfileDto {
        id: chat_id_for_channel(cached.id),
        kind,
        title,
        username,
        about,
        avatar_cache_key,
        avatar_known,
        is_self: false,
        status: None,
        status_at: None,
        reaction_policy: reaction_policy(&full.full_chat),
        extra_json: profile_extra_json(
            members_count,
            online_count,
            None,
            None,
            false,
            verified,
            warning,
            emoji_status,
            false,
            participants_visible,
            false,
            access,
        ),
    })
}

pub fn get_profile(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    self_user_id: Option<i64>,
    peer_id: i64,
) -> Result<ProfileDto, MtprotoError> {
    let is_self = peer_id == 0 || self_user_id == Some(peer_id);
    if is_self {
        return fetch_user_full(
            snapshot,
            api_id,
            media_index,
            InputUser::InputUserSelf(InputUserSelfConstructor {}),
            true,
            self_user_id,
        );
    }
    if peer_id > 0 {
        let cached = peers::require_usable_peer(peers, peer_id)?;
        return fetch_user_full(
            snapshot,
            api_id,
            media_index,
            InputUser::InputUser(InputUserConstructor {
                user_id: peer_id,
                access_hash: cached.access_hash,
            }),
            false,
            Some(peer_id),
        );
    }
    if peer_id > -CHANNEL_OFFSET {
        return fetch_basic_chat(snapshot, api_id, media_index, -peer_id);
    }
    fetch_channel(snapshot, api_id, peers, media_index, peer_id)
}

fn channel_kind(broadcast: bool, megagroup: bool) -> &'static str {
    if broadcast && !megagroup {
        "channel"
    } else {
        "group"
    }
}

fn chat_access(chat: &TlChat) -> Option<serde_json::Value> {
    let (_, meta) = crate::dialogs::chat_meta_from_tl(chat)?;
    if !meta.write_access_known {
        return None;
    }
    let mut access = access_json(&meta, crate::dialogs::chat_poll_permission(chat));
    let owner = match chat {
        TlChat::Chat(chat) => Some(chat.creator.is_some()),
        TlChat::Channel(chat) => Some(chat.creator.is_some()),
        _ => None,
    };
    if let Some(owner) = owner {
        access["creator"] = json!(owner);
    }
    Some(access)
}

fn access_json(meta: &crate::dialogs::ChatMeta, can_send_polls: bool) -> serde_json::Value {
    json!({
        "left": meta.left,
        "view": meta.can_view,
        "plain": meta.can_send_plain,
        "photos": meta.can_send_photos,
        "polls": can_send_polls,
        "forward": meta.can_forward,
        "delete_others": meta.can_delete_others,
        "manage_topics": meta.can_manage_topics,
    })
}

fn profile_warning(scam: bool, fake: bool) -> Option<&'static str> {
    match (scam, fake) {
        (true, _) => Some("scam"),
        (_, true) => Some("fake"),
        _ => None,
    }
}

pub(crate) fn profile_extra_json(
    members: Option<i32>,
    online: Option<i32>,
    common: Option<i32>,
    phone: Option<&str>,
    bot: bool,
    verified: bool,
    warning: Option<&str>,
    emoji: Option<(i64, Option<i64>)>,
    premium: bool,
    participants: Option<bool>,
    blocked: bool,
    access: Option<serde_json::Value>,
) -> Option<String> {
    if members.is_none()
        && online.is_none()
        && common.is_none()
        && phone.is_none()
        && !bot
        && !verified
        && warning.is_none()
        && emoji.is_none()
        && !premium
        && participants.is_none()
        && !blocked
        && access.is_none()
    {
        return None;
    }
    Some(
        json!({
            "members": members,
            "online": online,
            "common": common,
            "phone": phone,
            "bot": bot,
            "verified": verified,
            // Older consumers use this aggregate flag for both warnings.
            "scam": warning.is_some(),
            "peer_warning": warning,
            "emoji": emoji.map(|(document_id, _)| document_id),
            "emoji_until": emoji.and_then(|(_, until)| until),
            "premium": premium,
            "participants": participants,
            "blocked": blocked,
            "access": access,
        })
        .to_string(),
    )
}
