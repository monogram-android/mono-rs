//! Channel / megagroup admin log (`channels.getAdminLog`): recent admin
//! actions, newest first, paged by event id.

use std::collections::HashMap;

use mono_proto::latest::api::{
    Bool, ChannelAdminLogEvent, ChannelAdminLogEventAction, ChannelLocation, ChannelParticipant,
    ChannelsAdminLogResults, ChannelsGetAdminLogRequest, Chat, ExportedChatInvite, ForumTopic,
    GroupCallParticipant, InputChannel, InputChannelConstructor, Message, Peer, User,
};
use mono_proto_messages::peers::{require_usable_peer, vector_boxed_items, vector_items};
use mono_proto_runtime::api_invoke;
use mono_proto_types::MtprotoError;
use mono_proto_types::peers::PeerKind;

use crate::access::with_client_mut;
use crate::media_download::with_peer_refresh;
use crate::session::call_with_migrate;

/// One admin-log entry. `kind` is a stable machine name the UI localizes;
/// `detail` carries the plain values (old/new title, target name, link…)
/// and is empty when the kind alone says it all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminLogEventDto {
    pub id: i64,
    pub date: i32,
    pub user_id: i64,
    /// Actor display name from the response user list, when present.
    pub actor: Option<String>,
    pub kind: &'static str,
    pub detail: String,
    /// Message the action refers to, when it has one.
    pub message_id: Option<i32>,
}

pub fn build_get_admin_log_request(
    channel_id: i64,
    access_hash: i64,
    query: &str,
    max_id: i64,
    limit: i32,
) -> ChannelsGetAdminLogRequest {
    ChannelsGetAdminLogRequest {
        flags: 0,
        channel: Box::new(InputChannel::InputChannel(InputChannelConstructor {
            channel_id,
            access_hash,
        })),
        q: query.to_owned(),
        events_filter: None,
        admins: None,
        max_id: max_id.max(0),
        min_id: 0,
        limit: limit.clamp(1, 100),
    }
}

fn user_name(user: &User) -> Option<(i64, String)> {
    let User::User(user) = user else {
        return None;
    };
    let name = [user.first_name.as_deref(), user.last_name.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let name = if name.is_empty() {
        user.username.clone().unwrap_or_default()
    } else {
        name
    };
    (!name.is_empty()).then_some((user.id, name))
}

fn peer_user_id(peer: &Peer) -> Option<i64> {
    match peer {
        Peer::PeerUser(body) => Some(body.user_id),
        _ => None,
    }
}

fn participant_user_id(participant: &ChannelParticipant) -> Option<i64> {
    match participant {
        ChannelParticipant::ChannelParticipant(body) => Some(body.user_id),
        ChannelParticipant::ChannelParticipantSelf(body) => Some(body.user_id),
        ChannelParticipant::ChannelParticipantCreator(body) => Some(body.user_id),
        ChannelParticipant::ChannelParticipantAdmin(body) => Some(body.user_id),
        ChannelParticipant::ChannelParticipantBanned(body) => peer_user_id(&body.peer),
        ChannelParticipant::ChannelParticipantLeft(body) => peer_user_id(&body.peer),
    }
}

fn call_participant_user_id(participant: &GroupCallParticipant) -> Option<i64> {
    let GroupCallParticipant::GroupCallParticipant(body) = participant;
    peer_user_id(&body.peer)
}

fn message_parts(message: &Message) -> (Option<i32>, String) {
    match message {
        Message::Message(body) => (Some(body.id), body.message.clone()),
        Message::MessageService(body) => (Some(body.id), String::new()),
        Message::MessageEmpty(body) => (Some(body.id), String::new()),
    }
}

fn topic_title(topic: &ForumTopic) -> String {
    match topic {
        ForumTopic::ForumTopic(body) => body.title.clone(),
        ForumTopic::ForumTopicDeleted(_) => String::new(),
    }
}

fn invite_link(invite: &ExportedChatInvite) -> String {
    match invite {
        ExportedChatInvite::ChatInviteExported(body) => body.link.clone(),
        ExportedChatInvite::ChatInvitePublicJoinRequests(_) => String::new(),
    }
}

fn on_off(value: &Bool) -> &'static str {
    match value {
        Bool::BoolTrue(_) => "on",
        Bool::BoolFalse(_) => "off",
    }
}

fn change(prev: &str, new: &str) -> String {
    if prev.is_empty() {
        new.to_owned()
    } else if new.is_empty() || prev == new {
        prev.to_owned()
    } else {
        format!("{prev} → {new}")
    }
}

/// Map one action to its stable kind, plain detail and message id.
/// `name` resolves a user id to a display name when the response has it.
fn map_action(
    action: &ChannelAdminLogEventAction,
    name: &dyn Fn(i64) -> String,
) -> (&'static str, String, Option<i32>) {
    use ChannelAdminLogEventAction as A;
    let participant =
        |p: &ChannelParticipant| participant_user_id(p).map_or_else(String::new, |id| name(id));
    match action {
        A::ChannelAdminLogEventActionChangeTitle(b) => {
            ("change_title", change(&b.prev_value, &b.new_value), None)
        }
        A::ChannelAdminLogEventActionChangeAbout(b) => {
            ("change_about", change(&b.prev_value, &b.new_value), None)
        }
        A::ChannelAdminLogEventActionChangeUsername(b) => {
            ("change_username", change(&b.prev_value, &b.new_value), None)
        }
        A::ChannelAdminLogEventActionChangePhoto(_) => ("change_photo", String::new(), None),
        A::ChannelAdminLogEventActionToggleInvites(b) => {
            ("toggle_invites", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionToggleSignatures(b) => {
            ("toggle_signatures", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionUpdatePinned(b) => {
            let (id, text) = message_parts(&b.message);
            ("update_pinned", text, id)
        }
        A::ChannelAdminLogEventActionEditMessage(b) => {
            let (id, text) = message_parts(&b.new_message);
            ("edit_message", text, id)
        }
        A::ChannelAdminLogEventActionDeleteMessage(b) => {
            let (id, text) = message_parts(&b.message);
            ("delete_message", text, id)
        }
        A::ChannelAdminLogEventActionParticipantJoin(_) => {
            ("participant_join", String::new(), None)
        }
        A::ChannelAdminLogEventActionParticipantLeave(_) => {
            ("participant_leave", String::new(), None)
        }
        A::ChannelAdminLogEventActionParticipantInvite(b) => {
            ("participant_invite", participant(&b.participant), None)
        }
        A::ChannelAdminLogEventActionParticipantToggleBan(b) => (
            "participant_toggle_ban",
            participant(&b.new_participant),
            None,
        ),
        A::ChannelAdminLogEventActionParticipantToggleAdmin(b) => (
            "participant_toggle_admin",
            participant(&b.new_participant),
            None,
        ),
        A::ChannelAdminLogEventActionChangeStickerSet(_) => {
            ("change_sticker_set", String::new(), None)
        }
        A::ChannelAdminLogEventActionTogglePreHistoryHidden(b) => (
            "toggle_pre_history_hidden",
            on_off(&b.new_value).into(),
            None,
        ),
        A::ChannelAdminLogEventActionDefaultBannedRights(_) => {
            ("default_banned_rights", String::new(), None)
        }
        A::ChannelAdminLogEventActionStopPoll(b) => {
            let (id, text) = message_parts(&b.message);
            ("stop_poll", text, id)
        }
        A::ChannelAdminLogEventActionChangeLinkedChat(b) => (
            "change_linked_chat",
            change(&b.prev_value.to_string(), &b.new_value.to_string()),
            None,
        ),
        A::ChannelAdminLogEventActionChangeLocation(b) => {
            let address = match b.new_value.as_ref() {
                ChannelLocation::ChannelLocation(body) => body.address.clone(),
                ChannelLocation::ChannelLocationEmpty(_) => String::new(),
            };
            ("change_location", address, None)
        }
        A::ChannelAdminLogEventActionToggleSlowMode(b) => (
            "toggle_slow_mode",
            change(&b.prev_value.to_string(), &b.new_value.to_string()),
            None,
        ),
        A::ChannelAdminLogEventActionStartGroupCall(_) => ("start_group_call", String::new(), None),
        A::ChannelAdminLogEventActionDiscardGroupCall(_) => {
            ("discard_group_call", String::new(), None)
        }
        A::ChannelAdminLogEventActionParticipantMute(b) => (
            "participant_mute",
            call_participant_user_id(&b.participant).map_or_else(String::new, |id| name(id)),
            None,
        ),
        A::ChannelAdminLogEventActionParticipantUnmute(b) => (
            "participant_unmute",
            call_participant_user_id(&b.participant).map_or_else(String::new, |id| name(id)),
            None,
        ),
        A::ChannelAdminLogEventActionToggleGroupCallSetting(b) => (
            "toggle_group_call_setting",
            on_off(&b.join_muted).into(),
            None,
        ),
        A::ChannelAdminLogEventActionParticipantJoinByInvite(b) => {
            ("participant_join_by_invite", invite_link(&b.invite), None)
        }
        A::ChannelAdminLogEventActionExportedInviteDelete(b) => {
            ("exported_invite_delete", invite_link(&b.invite), None)
        }
        A::ChannelAdminLogEventActionExportedInviteRevoke(b) => {
            ("exported_invite_revoke", invite_link(&b.invite), None)
        }
        A::ChannelAdminLogEventActionExportedInviteEdit(b) => {
            ("exported_invite_edit", invite_link(&b.new_invite), None)
        }
        A::ChannelAdminLogEventActionParticipantVolume(b) => (
            "participant_volume",
            call_participant_user_id(&b.participant).map_or_else(String::new, |id| name(id)),
            None,
        ),
        A::ChannelAdminLogEventActionChangeHistoryTtl(b) => (
            "change_history_ttl",
            change(&b.prev_value.to_string(), &b.new_value.to_string()),
            None,
        ),
        A::ChannelAdminLogEventActionParticipantJoinByRequest(b) => {
            ("participant_join_by_request", invite_link(&b.invite), None)
        }
        A::ChannelAdminLogEventActionToggleNoForwards(b) => {
            ("toggle_no_forwards", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionSendMessage(b) => {
            let (id, text) = message_parts(&b.message);
            ("send_message", text, id)
        }
        A::ChannelAdminLogEventActionChangeAvailableReactions(_) => {
            ("change_available_reactions", String::new(), None)
        }
        A::ChannelAdminLogEventActionChangeUsernames(b) => (
            "change_usernames",
            change(
                &vector_items(&b.prev_value)
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
                &vector_items(&b.new_value)
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", "),
            ),
            None,
        ),
        A::ChannelAdminLogEventActionToggleForum(b) => {
            ("toggle_forum", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionCreateTopic(b) => {
            ("create_topic", topic_title(&b.topic), None)
        }
        A::ChannelAdminLogEventActionEditTopic(b) => (
            "edit_topic",
            change(&topic_title(&b.prev_topic), &topic_title(&b.new_topic)),
            None,
        ),
        A::ChannelAdminLogEventActionDeleteTopic(b) => {
            ("delete_topic", topic_title(&b.topic), None)
        }
        A::ChannelAdminLogEventActionPinTopic(b) => (
            "pin_topic",
            b.new_topic.as_deref().map_or_else(String::new, topic_title),
            None,
        ),
        A::ChannelAdminLogEventActionToggleAntiSpam(b) => {
            ("toggle_anti_spam", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionChangePeerColor(_) => {
            ("change_peer_color", String::new(), None)
        }
        A::ChannelAdminLogEventActionChangeProfilePeerColor(_) => {
            ("change_profile_peer_color", String::new(), None)
        }
        A::ChannelAdminLogEventActionChangeWallpaper(_) => {
            ("change_wallpaper", String::new(), None)
        }
        A::ChannelAdminLogEventActionChangeEmojiStatus(_) => {
            ("change_emoji_status", String::new(), None)
        }
        A::ChannelAdminLogEventActionChangeEmojiStickerSet(_) => {
            ("change_emoji_sticker_set", String::new(), None)
        }
        A::ChannelAdminLogEventActionToggleSignatureProfiles(b) => (
            "toggle_signature_profiles",
            on_off(&b.new_value).into(),
            None,
        ),
        A::ChannelAdminLogEventActionParticipantSubExtend(b) => (
            "participant_sub_extend",
            participant(&b.new_participant),
            None,
        ),
        A::ChannelAdminLogEventActionToggleAutotranslation(b) => {
            ("toggle_autotranslation", on_off(&b.new_value).into(), None)
        }
        A::ChannelAdminLogEventActionParticipantEditRank(b) => (
            "participant_edit_rank",
            change(
                &format!("{} {}", name(b.user_id), b.prev_rank)
                    .trim()
                    .to_owned(),
                &b.new_rank,
            ),
            None,
        ),
    }
}

pub fn map_admin_log_response(response: &ChannelsAdminLogResults) -> Vec<AdminLogEventDto> {
    let ChannelsAdminLogResults::ChannelsAdminLogResults(body) = response;
    let names: HashMap<i64, String> = vector_boxed_items(&body.users)
        .filter_map(user_name)
        .collect();
    let name = |id: i64| names.get(&id).cloned().unwrap_or_default();
    vector_boxed_items(&body.events)
        .map(|event| {
            let ChannelAdminLogEvent::ChannelAdminLogEvent(event) = event;
            let (kind, detail, message_id) = map_action(&event.action, &name);
            AdminLogEventDto {
                id: event.id,
                date: event.date,
                user_id: event.user_id,
                actor: names.get(&event.user_id).cloned(),
                kind,
                detail,
                message_id,
            }
        })
        .collect()
}

/// One page of the admin log. `max_id` pages backwards: pass the oldest
/// loaded event id (0 starts at the newest). Channels and megagroups only;
/// basic groups have no admin log.
pub fn get_admin_log(
    handle: u64,
    chat_id: i64,
    query: &str,
    max_id: i64,
    limit: i32,
) -> Result<Vec<AdminLogEventDto>, MtprotoError> {
    if chat_id == 0 {
        return Err(MtprotoError::Message("a channel is required".into()));
    }
    let query = query.to_owned();
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let peer = require_usable_peer(&state.peers, chat_id)?;
                if peer.kind != PeerKind::Channel {
                    return Err(MtprotoError::Message(
                        "a channel or megagroup is required".into(),
                    ));
                }
                let req =
                    build_get_admin_log_request(peer.id, peer.access_hash, &query, max_id, limit);
                let resp: ChannelsAdminLogResults =
                    api_invoke::invoke_api(&mut state.snapshot, state.api_id, req)?;
                let ChannelsAdminLogResults::ChannelsAdminLogResults(body) = &resp;
                cache_response_peers(state, &body.users, &body.chats);
                Ok(map_admin_log_response(&resp))
            })
        })
    })
}

fn cache_response_peers(
    state: &mut crate::state::ClientState,
    users: &mono_proto::latest::api::Vector<Box<User>>,
    chats: &mono_proto::latest::api::Vector<Box<Chat>>,
) {
    // Same peer-cache fill the stories wrappers do for their responses.
    mono_proto_messages::dialogs::cache_from_users_chats(
        &mut state.peers,
        &mut state.media,
        vector_boxed_items(users).cloned(),
        vector_boxed_items(chats).cloned(),
    );
}

#[cfg(test)]
#[path = "../tests/unit/admin_log_tests.rs"]
mod tests;
