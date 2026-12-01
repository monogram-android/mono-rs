use crate::HashMap;

use mono_proto::latest::api::{
    Chat as TlChat, InputUser, InputUserConstructor, MessagesChats, MessagesGetCommonChatsRequest,
};
use mono_proto_session::Snapshot;

use super::full::{first_username, index_chat_photo};
use crate::MtprotoError;
use crate::api_invoke;
use crate::media::MediaIndex;
use crate::peers::{
    self, CachedPeer, PeerKind, chat_id_for_channel, chat_id_for_chat, vector_items,
};

/// `messages.getCommonChats` — groups/channels shared with a user, as compact JSON
/// `{"chats":[{id,title,kind,username,avatar}],"next_max_id":...}`.
/// https://core.telegram.org/method/messages.getCommonChats
pub fn get_common_chats(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    user_id: i64,
    max_id: i64,
    limit: i32,
) -> Result<String, MtprotoError> {
    let cached = peers::require_usable_peer(peers, user_id)?;
    let limit = limit.clamp(1, 100);
    let response: MessagesChats = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetCommonChatsRequest {
            user_id: Box::new(InputUser::InputUser(InputUserConstructor {
                user_id: cached.id,
                access_hash: cached.access_hash,
            })),
            max_id,
            limit,
        },
    )?;
    let (chats, sliced) = match response {
        MessagesChats::MessagesChats(value) => (value.chats, false),
        MessagesChats::MessagesChatsSlice(value) => (value.chats, true),
    };
    let chats = vector_items(&chats);
    let next_max_id = if sliced || chats.len() == limit as usize {
        chats
            .last()
            .map(|chat| match chat.as_ref() {
                TlChat::Chat(value) => value.id,
                TlChat::Channel(value) => value.id,
                TlChat::ChatForbidden(value) => value.id,
                TlChat::ChannelForbidden(value) => value.id,
                TlChat::ChatEmpty(value) => value.id,
                TlChat::Community(value) => value.id,
                TlChat::CommunityForbidden(value) => value.id,
            })
            .filter(|&next| next > 0 && next != max_id)
    } else {
        None
    };
    let mut out = Vec::new();
    for chat in chats.iter().map(Box::as_ref) {
        let (raw_id, title, kind, username, photo, peer_kind, access_hash, min_hash) = match chat {
            TlChat::Chat(value) => (
                value.id,
                value.title.clone(),
                "group",
                None,
                Some(&value.photo),
                PeerKind::Chat,
                0,
                false,
            ),
            TlChat::Channel(value) => (
                value.id,
                value.title.clone(),
                if value.megagroup.is_some() {
                    "group"
                } else {
                    "channel"
                },
                first_username(&value.username, &value.usernames),
                Some(&value.photo),
                PeerKind::Channel,
                value.access_hash.unwrap_or(0),
                value.min.is_some(),
            ),
            _ => continue,
        };
        let peer_chat_id = if peer_kind == PeerKind::Channel {
            chat_id_for_channel(raw_id)
        } else {
            chat_id_for_chat(raw_id)
        };
        peers::upsert_cached_peer(
            peers,
            peer_chat_id,
            peer_kind,
            raw_id,
            access_hash,
            min_hash,
        );
        let avatar_cache_key = match photo {
            Some(photo) if !min_hash && (peer_kind == PeerKind::Chat || access_hash != 0) => {
                index_chat_photo(
                    media_index,
                    peer_chat_id,
                    peer_kind,
                    raw_id,
                    access_hash,
                    photo,
                )
            }
            _ => None,
        };
        let mut entry = serde_json::Map::new();
        entry.insert("id".into(), serde_json::Value::from(peer_chat_id));
        entry.insert("title".into(), serde_json::Value::from(title));
        entry.insert("kind".into(), serde_json::Value::from(kind));
        if let Some(username) = username {
            entry.insert("username".into(), serde_json::Value::from(username));
        }
        if let Some(key) = avatar_cache_key {
            entry.insert("avatar".into(), serde_json::Value::from(key));
        }
        out.push(serde_json::Value::Object(entry));
    }
    Ok(serde_json::json!({ "chats": out, "next_max_id": next_max_id }).to_string())
}
