//! Live updates dispatching, push verification, and difference recovery engine.
//! https://core.telegram.org/api/updates
//! https://core.telegram.org/method/updates.getDifference
//! https://core.telegram.org/method/updates.getChannelDifference

use crate::HashMap;

use mono_proto::latest::api::{
    ChannelMessagesFilter, ChannelMessagesFilterEmptyConstructor, ChatParticipants, Dialog,
    DialogPeer, FolderPeer, ForumTopic, InputChannel, InputChannelConstructor, Message, Peer,
    Update, UpdatesChannelDifference, UpdatesDifference, UpdatesGetChannelDifferenceRequest,
    UpdatesGetDifferenceRequest, UpdatesGetStateRequest, UpdatesState, User, Vector,
};
use mono_proto_session::Snapshot;
use mono_proto_types::events::{ProtocolMetadataDto, STICKER_CATALOG_CHANGED};

use crate::api_invoke;
use crate::dialogs::{cache_from_users_chats, message_to_dto};
use crate::emoji_status::emoji_status_parts;
use crate::media::MediaIndex;
use crate::peers::{
    self, CachedPeer, PeerKind, channel_id_from_chat_id, chat_id_for_channel, chat_id_for_chat,
    chat_id_for_user, peer_chat_id, vector_boxed_items, vector_items,
};
use crate::presence::{action_kind, user_status_parts};
use crate::{MtprotoError, UpdateEventDto, UpdatesStateDto};

/// The global counter and predecessor required to apply a blocked packet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GlobalCursorGap {
    Pts(i32),
    Qts(i32),
    Seq(i32),
}

enum PushCheckError {
    CursorGap(GlobalCursorGap),
    RecoveryRequired,
    Invalid,
}

impl From<PushCheckError> for MtprotoError {
    fn from(error: PushCheckError) -> Self {
        Self::Message(match error {
            PushCheckError::CursorGap(_) | PushCheckError::RecoveryRequired => "updates gap".into(),
            PushCheckError::Invalid => "invalid updates constructor; reconnect required".into(),
        })
    }
}

/// Message-box continuity is independent of the outer Updates sequence.
/// https://core.telegram.org/api/updates#pts-checking-and-applying
pub fn advance_push_counter(
    local: &mut i32,
    remote: i32,
    count: i32,
) -> Result<bool, MtprotoError> {
    check_push_counter(local, remote, count, |_| PushCheckError::RecoveryRequired)
        .map_err(Into::into)
}

fn check_push_counter(
    local: &mut i32,
    remote: i32,
    count: i32,
    gap: impl FnOnce(i32) -> PushCheckError,
) -> Result<bool, PushCheckError> {
    if *local < 0 || remote < 0 || count < 0 {
        return Err(PushCheckError::RecoveryRequired);
    }
    let expected = local
        .checked_add(count)
        .ok_or(PushCheckError::RecoveryRequired)?;
    if expected < remote {
        return Err(gap(remote - count));
    }
    if expected > remote {
        return Ok(false);
    }
    *local = remote;
    Ok(true)
}

fn push_channel(message: &Message) -> Result<i64, PushCheckError> {
    let peer = match message {
        Message::Message(m) => &m.peer_id,
        Message::MessageService(m) => &m.peer_id,
        _ => return Err(PushCheckError::RecoveryRequired),
    };
    match peer.as_ref() {
        Peer::PeerChannel(p) => Ok(chat_id_for_channel(p.channel_id)),
        _ => Err(PushCheckError::RecoveryRequired),
    }
}

pub fn advance_push_update(
    update: &Update,
    cursor: &mut UpdatesStateDto,
    channels: &mut HashMap<i64, i32>,
    apply_unsequenced: bool,
    pending_channels: &mut Vec<i64>,
) -> Result<bool, MtprotoError> {
    check_push_update(
        update,
        cursor,
        channels,
        apply_unsequenced,
        pending_channels,
    )
    .map_err(Into::into)
}

fn check_push_update(
    update: &Update,
    cursor: &mut UpdatesStateDto,
    channels: &mut HashMap<i64, i32>,
    apply_unsequenced: bool,
    pending_channels: &mut Vec<i64>,
) -> Result<bool, PushCheckError> {
    let common = match update {
        Update::UpdateNewMessage(u) => Some((u.pts, u.pts_count)),
        Update::UpdateEditMessage(u) => Some((u.pts, u.pts_count)),
        Update::UpdateDeleteMessages(u) => Some((u.pts, u.pts_count)),
        Update::UpdateReadHistoryInbox(u) => Some((u.pts, u.pts_count)),
        Update::UpdateReadHistoryOutbox(u) => Some((u.pts, u.pts_count)),
        Update::UpdateReadMessagesContents(u) => Some((u.pts, u.pts_count)),
        Update::UpdateWebPage(u) => Some((u.pts, u.pts_count)),
        Update::UpdateFolderPeers(u) => Some((u.pts, u.pts_count)),
        Update::UpdatePinnedMessages(u) => Some((u.pts, u.pts_count)),
        _ => None,
    };
    if let Some((pts, count)) = common {
        return check_push_counter(&mut cursor.pts, pts, count, |missing| {
            PushCheckError::CursorGap(GlobalCursorGap::Pts(missing))
        });
    }
    let channel = match update {
        Update::UpdateNewChannelMessage(u) => Some((push_channel(&u.message)?, u.pts, u.pts_count)),
        Update::UpdateEditChannelMessage(u) => {
            Some((push_channel(&u.message)?, u.pts, u.pts_count))
        }
        Update::UpdateDeleteChannelMessages(u) => {
            Some((chat_id_for_channel(u.channel_id), u.pts, u.pts_count))
        }
        Update::UpdateChannelWebPage(u) => {
            Some((chat_id_for_channel(u.channel_id), u.pts, u.pts_count))
        }
        Update::UpdatePinnedChannelMessages(u) => {
            Some((chat_id_for_channel(u.channel_id), u.pts, u.pts_count))
        }
        Update::UpdateReadChannelInbox(u) => Some((chat_id_for_channel(u.channel_id), u.pts, 0)),
        _ => None,
    };
    if let Some((id, pts, count)) = channel {
        let result = channels
            .get_mut(&id)
            .ok_or(PushCheckError::RecoveryRequired)
            .and_then(|local| {
                check_push_counter(local, pts, count, |_| PushCheckError::RecoveryRequired)
            });
        if result.is_err() && !pending_channels.contains(&id) {
            pending_channels.push(id);
        }
        // Channel gaps are independent of the common pts/seq sequence.
        return Ok(result.unwrap_or(false));
    }
    let qts = match update {
        Update::UpdateNewEncryptedMessage(u) => Some(u.qts),
        Update::UpdateMessagePollVote(u) => Some(u.qts),
        Update::UpdateChatParticipant(u) => Some(u.qts),
        Update::UpdateChannelParticipant(u) => Some(u.qts),
        Update::UpdateBotStopped(u) => Some(u.qts),
        Update::UpdateBotChatInviteRequester(u) => Some(u.qts),
        Update::UpdateBotChatBoost(u) => Some(u.qts),
        Update::UpdateBotMessageReaction(u) => Some(u.qts),
        Update::UpdateBotMessageReactions(u) => Some(u.qts),
        Update::UpdateBotBusinessConnect(u) => Some(u.qts),
        Update::UpdateBotNewBusinessMessage(u) => Some(u.qts),
        Update::UpdateBotEditBusinessMessage(u) => Some(u.qts),
        Update::UpdateBotDeleteBusinessMessage(u) => Some(u.qts),
        Update::UpdateBotPurchasedPaidMedia(u) => Some(u.qts),
        Update::UpdateManagedBot(u) => Some(u.qts),
        Update::UpdateBotGuestChatQuery(u) => Some(u.qts),
        Update::UpdateBotStarsSubscription(u) => Some(u.qts),
        _ => None,
    };
    if let Some(qts) = qts {
        return check_push_counter(&mut cursor.qts, qts, 1, |missing| {
            PushCheckError::CursorGap(GlobalCursorGap::Qts(missing))
        });
    }
    // Keep this explicit: a new TL variant may add sequence metadata, and must
    // reach authoritative difference recovery until its contract is reviewed.
    match update {
        Update::UpdatePtsChanged(_) => Err(PushCheckError::RecoveryRequired),
        Update::UpdateChannelTooLong(_)
        | Update::UpdateMessageId(_)
        | Update::UpdateReadChannelDiscussionOutbox(_)
        | Update::UpdateRecentStickers(_)
        | Update::UpdateFavedStickers(_)
        | Update::UpdateReadFeaturedStickers(_)
        | Update::UpdateReadFeaturedEmojiStickers(_)
        | Update::UpdateRecentEmojiStatuses(_)
        | Update::UpdateRecentReactions(_)
        | Update::UpdateConfig(_)
        | Update::UpdateDcOptions(_)
        | Update::UpdateContactsReset(_)
        | Update::UpdateDraftMessage(_)
        | Update::UpdateNewScheduledMessage(_)
        | Update::UpdateDeleteScheduledMessages(_)
        | Update::UpdateAutoSaveSettings(_)
        | Update::UpdateDialogFilter(_)
        | Update::UpdateDialogFilterOrder(_)
        | Update::UpdateDialogFilters(_)
        | Update::UpdateDialogPinned(_)
        | Update::UpdatePinnedDialogs(_)
        | Update::UpdateChannel(_)
        | Update::UpdateChat(_)
        | Update::UpdateUser(_)
        | Update::UpdateUserName(_)
        | Update::UpdateUserPhone(_)
        | Update::UpdateChatParticipants(_)
        | Update::UpdateDialogUnreadMark(_)
        | Update::UpdatePeerSettings(_)
        | Update::UpdatePeerBlocked(_)
        | Update::UpdateNotifySettings(_)
        | Update::UpdateSavedGifs(_)
        | Update::UpdateStickerSets(_)
        | Update::UpdateStickerSetsOrder(_)
        | Update::UpdateMoveStickerSetToTop(_)
        | Update::UpdateNewStickerSet(_)
        | Update::UpdateChannelReadMessagesContents(_)
        | Update::UpdateReadChannelDiscussionInbox(_)
        | Update::UpdateMessagePoll(_)
        | Update::UpdateMessageReactions(_)
        | Update::UpdateUserTyping(_)
        | Update::UpdateChatUserTyping(_)
        | Update::UpdateChannelUserTyping(_)
        | Update::UpdateUserEmojiStatus(_)
        | Update::UpdateUserStatus(_)
        | Update::UpdatePhoneCall(_)
        | Update::UpdatePhoneCallSignalingData(_)
        | Update::UpdateEncryption(_)
        | Update::UpdateEncryptedChatTyping(_)
        | Update::UpdateEncryptedMessagesRead(_)
        | Update::UpdateBotProfileWidgetQuery(_)
        | Update::UpdateBotProfileWidgetData(_)
        | Update::UpdateBotProfileWidget(_)
        | Update::UpdateReadFeed(_)
        | Update::UpdateSimBindState(_)
        | Update::UpdateForYouSettings(_)
        | Update::UpdateReadChannelOutbox(_) => Ok(apply_unsequenced),
        _ => Err(PushCheckError::RecoveryRequired),
    }
}

/// Validates all sequence transitions before mutating caches or emitting events.
/// Unsupported compact forms recover through difference, preserving peer metadata.
pub fn apply_push(
    bytes: &[u8],
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    cursor: &mut UpdatesStateDto,
    channel_pts: &mut HashMap<i64, i32>,
    pending_channels: &mut Vec<i64>,
) -> Result<Vec<UpdateEventDto>, MtprotoError> {
    apply_push_observing_gap(
        bytes,
        peers,
        media,
        cursor,
        channel_pts,
        pending_channels,
        |_| {},
    )
}

/// Runs the observer only for a numeric discontinuity in the global cursor.
pub fn apply_push_observing_gap(
    bytes: &[u8],
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    cursor: &mut UpdatesStateDto,
    channel_pts: &mut HashMap<i64, i32>,
    pending_channels: &mut Vec<i64>,
    observe_gap: impl FnOnce(GlobalCursorGap),
) -> Result<Vec<UpdateEventDto>, MtprotoError> {
    check_push(bytes, peers, media, cursor, channel_pts, pending_channels).map_err(|error| {
        if let PushCheckError::CursorGap(gap) = error {
            observe_gap(gap);
        }
        error.into()
    })
}

fn check_push(
    bytes: &[u8],
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    cursor: &mut UpdatesStateDto,
    channel_pts: &mut HashMap<i64, i32>,
    pending_channels: &mut Vec<i64>,
) -> Result<Vec<UpdateEventDto>, PushCheckError> {
    use mono_proto::codec::{BoxedDecode, Decoder, Limits};
    use mono_proto::latest::api::Updates;
    if bytes.len() > 8 * 1024 * 1024 {
        return Err(PushCheckError::RecoveryRequired);
    }
    let limits = Limits {
        max_bytes: 8 * 1024 * 1024,
        max_vector_len: 4096,
        max_depth: 32,
        max_total_bytes: 8 * 1024 * 1024,
    };
    let mut decoder = Decoder::new(bytes, limits).map_err(|_| PushCheckError::RecoveryRequired)?;
    let decoded = Updates::decode_boxed(&mut decoder).map_err(|_| PushCheckError::Invalid)?;
    decoder.finish().map_err(|_| PushCheckError::Invalid)?;
    let (updates, users, chats, date, start, end) = match &decoded {
        Updates::Updates(u) => (
            vector_boxed_items(&u.updates).collect::<Vec<_>>(),
            Some(&u.users),
            Some(&u.chats),
            u.date,
            u.seq,
            u.seq,
        ),
        Updates::UpdatesCombined(u) => (
            vector_boxed_items(&u.updates).collect::<Vec<_>>(),
            Some(&u.users),
            Some(&u.chats),
            u.date,
            u.seq_start,
            u.seq,
        ),
        Updates::UpdateShort(u) => (vec![u.update.as_ref()], None, None, u.date, 0, 0),
        _ => return Err(PushCheckError::RecoveryRequired),
    };
    if start < 0 || end < start || date < 0 || updates.len() > 4096 {
        return Err(PushCheckError::RecoveryRequired);
    }
    let mut next = cursor.clone();
    let mut next_channels = channel_pts.clone();
    let apply_unsequenced = if start == 0 {
        if end != 0 {
            return Err(PushCheckError::RecoveryRequired);
        }
        true
    } else if cursor
        .seq
        .checked_add(1)
        .ok_or(PushCheckError::RecoveryRequired)?
        == start
    {
        next.seq = end;
        true
    } else if cursor.seq >= start {
        false
    } else {
        return Err(if cursor.seq >= 0 {
            PushCheckError::CursorGap(GlobalCursorGap::Seq(start - 1))
        } else {
            PushCheckError::RecoveryRequired
        });
    };
    let mut accepted = Vec::with_capacity(updates.len());
    for update in updates {
        if check_push_update(
            update,
            &mut next,
            &mut next_channels,
            apply_unsequenced,
            pending_channels,
        )? {
            accepted.push(update);
        }
    }
    if apply_unsequenced || !accepted.is_empty() {
        next.date = next.date.max(date);
    }
    if let (Some(users), Some(chats)) = (users, chats) {
        cache_from_users_chats(
            peers,
            media,
            vector_boxed_items(users).cloned(),
            vector_boxed_items(chats).cloned(),
        );
    }
    let mut events = Vec::new();
    collect_other_updates_with_users(
        accepted.into_iter(),
        users.map(Box::as_ref),
        media,
        pending_channels,
        &mut events,
    );
    *cursor = next;
    *channel_pts = next_channels;
    Ok(events)
}

pub fn get_updates_state(
    snapshot: &mut Snapshot,
    api_id: i32,
) -> Result<UpdatesStateDto, MtprotoError> {
    let state: UpdatesState =
        api_invoke::invoke_api_allow_updates(snapshot, api_id, UpdatesGetStateRequest {})?;
    let UpdatesState::UpdatesState(s) = state;
    Ok(UpdatesStateDto {
        pts: s.pts,
        qts: s.qts,
        date: s.date,
        seq: s.seq,
    })
}

fn update_is_silent(update: &Update) -> bool {
    matches!(
        update,
        Update::UpdateReadChannelDiscussionOutbox(_)
            | Update::UpdateRecentStickers(_)
            | Update::UpdateFavedStickers(_)
            | Update::UpdateReadFeaturedStickers(_)
            | Update::UpdateReadFeaturedEmojiStickers(_)
            | Update::UpdateRecentEmojiStatuses(_)
            | Update::UpdateRecentReactions(_)
            | Update::UpdateConfig(_)
            | Update::UpdatePtsChanged(_)
            | Update::UpdateDcOptions(_)
            | Update::UpdateContactsReset(_)
            | Update::UpdateDraftMessage(_)
            | Update::UpdateNewScheduledMessage(_)
            | Update::UpdateDeleteScheduledMessages(_)
            | Update::UpdateWebPage(_)
            | Update::UpdateChannelWebPage(_)
            | Update::UpdateAutoSaveSettings(_)
    )
}

fn message_mentioned(msg: &Message) -> bool {
    match msg {
        Message::Message(m) => m.mentioned.is_some() && m.out.is_none(),
        Message::MessageService(m) => m.mentioned.is_some() && m.out.is_none(),
        _ => false,
    }
}

fn push_mentioned(events: &mut Vec<UpdateEventDto>, msg: &Message) {
    if !message_mentioned(msg) {
        return;
    }
    let chat_id = match msg {
        Message::Message(m) => peer_chat_id(&m.peer_id),
        Message::MessageService(m) => peer_chat_id(&m.peer_id),
        _ => return,
    };
    events.push(UpdateEventDto::Ignored {
        kind: format!("unread_mentions_delta:{chat_id}:1"),
    });
}

fn push_peer_typing(
    events: &mut Vec<UpdateEventDto>,
    chat_id: i64,
    user_id: i64,
    thread_id: Option<i32>,
    action: &mono_proto::latest::api::SendMessageAction,
) {
    let kind = action_kind(action);
    if kind.is_none()
        && !matches!(
            action,
            mono_proto::latest::api::SendMessageAction::SendMessageCancelAction(_)
        )
    {
        return;
    }
    events.push(UpdateEventDto::PeerTyping {
        chat_id,
        user_id,
        thread_id,
        typing: kind.is_some(),
        action: kind.unwrap_or("").to_string(),
    });
}

pub fn collect_other_updates<'a>(
    updates: impl Iterator<Item = &'a Update>,
    media_index: &mut MediaIndex,
    pending_channels: &mut Vec<i64>,
    events: &mut Vec<UpdateEventDto>,
) {
    collect_other_updates_with_users(updates, None, media_index, pending_channels, events);
}

fn collect_other_updates_with_users<'a>(
    updates: impl Iterator<Item = &'a Update>,
    users: Option<&Vector<Box<User>>>,
    media_index: &mut MediaIndex,
    pending_channels: &mut Vec<i64>,
    events: &mut Vec<UpdateEventDto>,
) {
    for update in updates {
        match update {
            Update::UpdateNewScheduledMessage(update) => {
                match crate::scheduled_mapping::map_update(&update.message, media_index) {
                    Ok(message) => events.push(UpdateEventDto::ScheduledMessageChanged { message }),
                    Err(_) => events.push(UpdateEventDto::Ignored {
                        kind: "unsupported scheduled message".into(),
                    }),
                }
            }
            Update::UpdateDeleteScheduledMessages(update) => {
                let chat_id = peer_chat_id(&update.peer);
                let message_ids = vector_items(&update.messages).to_vec();
                for id in &message_ids {
                    if let Ok(media_id) = crate::media::scheduled_media_id(*id) {
                        media_index.shift_remove(&(chat_id, media_id));
                    }
                }
                events.push(UpdateEventDto::ScheduledMessagesDeleted {
                    chat_id,
                    message_ids,
                    sent_message_ids: update
                        .sent_messages
                        .as_deref()
                        .map(|ids| vector_items(ids).to_vec()),
                });
            }
            Update::UpdateDraftMessage(update) => {
                events.push(UpdateEventDto::DraftChanged {
                    draft: crate::drafts::draft_from_update(update, 0),
                });
            }
            Update::UpdateNewMessage(u) => {
                push_mentioned(events, &u.message);
                if let Some(dto) = message_to_dto(&u.message, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            Update::UpdateNewChannelMessage(u) => {
                push_mentioned(events, &u.message);
                if let Some(dto) = message_to_dto(&u.message, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            Update::UpdateEditMessage(u) => {
                if let Some(dto) = message_to_dto(&u.message, media_index) {
                    events.push(UpdateEventDto::MessageEdited { message: dto });
                }
            }
            Update::UpdateEditChannelMessage(u) => {
                if let Some(dto) = message_to_dto(&u.message, media_index) {
                    events.push(UpdateEventDto::MessageEdited { message: dto });
                }
            }
            Update::UpdateWebPage(update) => {
                for (chat_id, message_id) in
                    crate::media::update_webpage(media_index, &update.webpage, None)
                {
                    events.push(UpdateEventDto::MessageContentInvalidated {
                        chat_id,
                        message_id,
                    });
                }
            }
            Update::UpdateChannelWebPage(update) => {
                for (chat_id, message_id) in crate::media::update_webpage(
                    media_index,
                    &update.webpage,
                    Some(chat_id_for_channel(update.channel_id)),
                ) {
                    events.push(UpdateEventDto::MessageContentInvalidated {
                        chat_id,
                        message_id,
                    });
                }
            }
            Update::UpdateDeleteMessages(u) => {
                let ids = vector_items(&u.messages);
                media_index.retain(|(chat_id, message_id), _| {
                    *message_id <= 0
                        || crate::peers::is_channel_chat_id(*chat_id)
                        || !ids.contains(message_id)
                });
                events.push(UpdateEventDto::MessagesDeleted {
                    chat_id: None,
                    message_ids: vector_items(&u.messages).to_vec(),
                });
            }
            Update::UpdateDeleteChannelMessages(u) => {
                for id in vector_items(&u.messages) {
                    media_index.shift_remove(&(chat_id_for_channel(u.channel_id), *id));
                }
                events.push(UpdateEventDto::MessagesDeleted {
                    chat_id: Some(chat_id_for_channel(u.channel_id)),
                    message_ids: vector_items(&u.messages).to_vec(),
                });
            }
            Update::UpdateChannelTooLong(u) => {
                let chat_id = chat_id_for_channel(u.channel_id);
                pending_channels.push(chat_id);
                if u.pts.is_some() || u.last_msg_id.is_some() || u.last_message.is_some() {
                    push_protocol_metadata(
                        events,
                        ProtocolMetadataDto::ChannelTooLong {
                            chat_id,
                            hint: Box::new(u.clone()),
                        },
                    );
                }
            }
            Update::UpdateBotProfileWidgetQuery(_)
            | Update::UpdateBotProfileWidgetData(_)
            | Update::UpdateBotProfileWidget(_)
            | Update::UpdateReadFeed(_)
            | Update::UpdateSimBindState(_)
            | Update::UpdateForYouSettings(_) => {
                push_protocol_metadata(
                    events,
                    ProtocolMetadataDto::Unsequenced {
                        update: Box::new(update.clone()),
                    },
                );
            }
            Update::UpdateDialogFilter(update) => {
                let folder = update
                    .filter
                    .as_deref()
                    .and_then(|filter| crate::dialogs::folder_from_filter(filter, None));
                if update.id <= 0
                    || folder.as_ref().is_some_and(|folder| folder.id != update.id)
                    || (update.filter.is_some() && folder.is_none())
                {
                    events.push(UpdateEventDto::FoldersChanged);
                } else {
                    events.push(UpdateEventDto::FolderChanged {
                        id: update.id,
                        folder,
                    });
                }
            }
            Update::UpdateDialogFilterOrder(update) => {
                events.push(UpdateEventDto::FolderOrderChanged {
                    order: vector_items(&update.order).to_vec(),
                });
            }
            Update::UpdateDialogFilters(_) => events.push(UpdateEventDto::FoldersChanged),
            Update::UpdateFolderPeers(u) => {
                for folder_peer in vector_boxed_items(&u.folder_peers) {
                    let FolderPeer::FolderPeer(peer) = folder_peer;
                    let id = peer_chat_id(&peer.peer);
                    if ![0, chat_id_for_channel(0), i64::MIN].contains(&id) {
                        events.push(UpdateEventDto::Ignored {
                            kind: format!("dialog_refresh:{id}"),
                        });
                    }
                }
            }
            Update::UpdateDialogPinned(update) => events.push(UpdateEventDto::DialogPinsChanged {
                folder_id: update.folder_id.unwrap_or_default(),
            }),
            Update::UpdatePinnedDialogs(update) => events.push(UpdateEventDto::DialogPinsChanged {
                folder_id: update.folder_id.unwrap_or_default(),
            }),
            Update::UpdateChannel(u)
                if (1..=i64::MAX + chat_id_for_channel(0)).contains(&u.channel_id) =>
            {
                push_dialog_refresh(events, chat_id_for_channel(u.channel_id));
            }
            Update::UpdateChat(u) => push_basic_chat_dialog_refresh(events, u.chat_id),
            Update::UpdateUser(u) => push_user_dialog_refresh(events, u.user_id),
            Update::UpdateChatParticipants(u) => {
                let chat_id = match u.participants.as_ref() {
                    ChatParticipants::ChatParticipants(p) => p.chat_id,
                    ChatParticipants::ChatParticipantsForbidden(p) => p.chat_id,
                };
                push_basic_chat_dialog_refresh(events, chat_id);
            }
            Update::UpdatePeerSettings(u) => push_dialog_refresh(events, peer_chat_id(&u.peer)),
            Update::UpdatePeerBlocked(u) => push_dialog_refresh(events, peer_chat_id(&u.peer_id)),
            Update::UpdateUserName(u) => {
                if u.user_id <= 0 {
                    continue;
                }
                let non_contact = users
                    .into_iter()
                    .flat_map(vector_boxed_items)
                    .find(|user| match user {
                        User::User(user) => user.id == u.user_id,
                        User::UserEmpty(user) => user.id == u.user_id,
                    })
                    .is_some_and(|user| {
                        matches!(user, User::User(user) if user.min.is_none()
                            && user.contact.is_none() && user.mutual_contact.is_none()
                            && user.deleted.is_none() && user.self_.is_none())
                    });
                let title = non_contact
                    .then(|| {
                        u.first_name
                            .split_whitespace()
                            .chain(u.last_name.split_whitespace())
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .filter(|title| !title.is_empty() && title.len() <= 512);
                events.push(UpdateEventDto::PeerDisplayNameChanged {
                    user_id: u.user_id,
                    title,
                });
            }
            Update::UpdateUserPhone(u) => push_user_dialog_refresh(events, u.user_id),
            Update::UpdateDialogUnreadMark(u) => {
                if u.saved_peer_id.is_none()
                    && let DialogPeer::DialogPeer(peer) = u.peer.as_ref()
                {
                    let valid = match peer.peer.as_ref() {
                        Peer::PeerUser(user) => user.user_id > 0,
                        Peer::PeerChat(chat) => {
                            chat.chat_id > 0
                                && chat_id_for_chat(chat.chat_id) > chat_id_for_channel(0)
                        }
                        Peer::PeerChannel(channel) => {
                            channel.channel_id > 0
                                && channel
                                    .channel_id
                                    .checked_add(1_000_000_000_000)
                                    .is_some_and(|sum| -sum != i64::MIN)
                        }
                    };
                    if valid {
                        events.push(UpdateEventDto::Ignored {
                            kind: format!(
                                "dialog_unread_mark:{}:{}",
                                peer_chat_id(peer.peer.as_ref()),
                                u.unread.is_some() as u8
                            ),
                        });
                    }
                }
            }
            Update::UpdateNotifySettings(_) => {
                if let Some(ex) = crate::notifications::exception_from_update(update) {
                    events.push(UpdateEventDto::Ignored {
                        kind: format!(
                            "notify_settings:{}:{}:{}:{}:{}",
                            ex.peer_kind,
                            ex.chat_id,
                            ex.mute_until,
                            ex.topic_id.unwrap_or(0),
                            crate::notifications::update_mute_specified(update) as u8
                        ),
                    });
                }
            }
            Update::UpdatePinnedMessages(update) => {
                events.push(UpdateEventDto::MessagePinsChanged {
                    chat_id: peer_chat_id(&update.peer),
                });
            }
            Update::UpdatePinnedChannelMessages(update) => {
                events.push(UpdateEventDto::MessagePinsChanged {
                    chat_id: chat_id_for_channel(update.channel_id),
                });
            }
            Update::UpdateSavedGifs(_) => {
                events.push(crate::UpdateEventDto::SavedGifsChanged);
            }
            Update::UpdateStickerSets(update) => {
                if update.masks.is_none() && update.emojis.is_none() {
                    events.push(UpdateEventDto::Ignored {
                        kind: STICKER_CATALOG_CHANGED.into(),
                    });
                }
            }
            Update::UpdateStickerSetsOrder(update) => {
                if update.masks.is_none() && update.emojis.is_none() {
                    events.push(UpdateEventDto::Ignored {
                        kind: STICKER_CATALOG_CHANGED.into(),
                    });
                }
            }
            Update::UpdateMoveStickerSetToTop(update) => {
                if update.masks.is_none() && update.emojis.is_none() {
                    events.push(UpdateEventDto::Ignored {
                        kind: STICKER_CATALOG_CHANGED.into(),
                    });
                }
            }
            Update::UpdateNewStickerSet(update) => {
                use mono_proto::latest::api::{MessagesStickerSet, StickerSet};
                if let MessagesStickerSet::MessagesStickerSet(data) = update.stickerset.as_ref() {
                    let StickerSet::StickerSet(set) = data.set.as_ref();
                    if set.masks.is_none() && set.emojis.is_none() {
                        events.push(UpdateEventDto::Ignored {
                            kind: STICKER_CATALOG_CHANGED.into(),
                        });
                    }
                }
            }
            Update::UpdateReadChannelDiscussionInbox(u) => {
                events.push(crate::UpdateEventDto::DiscussionInbox {
                    channel_id: crate::peers::chat_id_for_channel(u.channel_id),
                    top_message_id: u.top_msg_id,
                    read_max_id: u.read_max_id,
                });
            }
            Update::UpdateMessagePoll(u) => {
                events.push(crate::UpdateEventDto::PollChanged { poll_id: u.poll_id });
            }
            Update::UpdateMessageReactions(u) => {
                // Consumers can reconcile both the message and its dialog counters
                // using the peer in this snapshot.
                events.push(crate::UpdateEventDto::MessageReactions {
                    chat_id: peer_chat_id(&u.peer),
                    message_id: u.msg_id,
                    reactions_json: crate::extras_rpc::reaction_update_json(u.reactions.as_ref()),
                });
            }
            u if update_is_silent(u) => {}
            Update::UpdateUserTyping(u) => {
                push_peer_typing(
                    events,
                    chat_id_for_user(u.user_id),
                    u.user_id,
                    u.top_msg_id,
                    &u.action,
                );
            }
            Update::UpdateChatUserTyping(u) => {
                push_peer_typing(
                    events,
                    chat_id_for_chat(u.chat_id),
                    peer_chat_id(&u.from_id),
                    None,
                    &u.action,
                );
            }
            Update::UpdateChannelUserTyping(u) => {
                push_peer_typing(
                    events,
                    chat_id_for_channel(u.channel_id),
                    peer_chat_id(&u.from_id),
                    u.top_msg_id,
                    &u.action,
                );
            }
            Update::UpdateUserEmojiStatus(u) => {
                let status = emoji_status_parts(Some(u.emoji_status.as_ref()));
                events.push(UpdateEventDto::PeerEmojiStatus {
                    user_id: u.user_id,
                    document_id: status.map(|(document_id, _)| document_id),
                    until: status.and_then(|(_, until)| until),
                });
            }
            Update::UpdateUserStatus(u) => {
                let (status, status_at) = user_status_parts(Some(u.status.as_ref()));
                events.push(UpdateEventDto::PeerStatus {
                    user_id: u.user_id,
                    status,
                    status_at,
                });
            }
            Update::UpdateReadHistoryInbox(u) => {
                events.push(UpdateEventDto::ReadInbox {
                    chat_id: peer_chat_id(&u.peer),
                    max_id: u.max_id,
                    still_unread: u.still_unread_count,
                });
            }
            // Shared message IDs carry no peer on the wire.
            Update::UpdateReadMessagesContents(u)
                if vector_items(&u.messages).iter().any(|id| *id > 0) =>
            {
                events.push(UpdateEventDto::Ignored {
                    kind: "dialog_counters_refresh".into(),
                });
            }
            Update::UpdateReadMessagesContents(_) => {}
            Update::UpdateChannelReadMessagesContents(u) if u.channel_id > 0 => {
                let id = chat_id_for_channel(u.channel_id);
                events.push(UpdateEventDto::Ignored {
                    kind: format!("dialog_refresh:{id}"),
                });
            }
            Update::UpdateChannelReadMessagesContents(_) => {}
            Update::UpdateReadChannelInbox(u) => {
                events.push(UpdateEventDto::ReadInbox {
                    chat_id: chat_id_for_channel(u.channel_id),
                    max_id: u.max_id,
                    still_unread: u.still_unread_count,
                });
            }
            Update::UpdateReadHistoryOutbox(u) => {
                events.push(UpdateEventDto::ReadOutbox {
                    chat_id: peer_chat_id(&u.peer),
                    max_id: u.max_id,
                });
            }
            Update::UpdateReadChannelOutbox(u) => {
                events.push(UpdateEventDto::ReadOutbox {
                    chat_id: chat_id_for_channel(u.channel_id),
                    max_id: u.max_id,
                });
            }
            Update::UpdateMessageId(u) => {
                events.push(UpdateEventDto::OutgoingMessageId {
                    random_id: u.random_id,
                    message_id: u.id,
                });
            }
            // Payloads carry key material; never format them into events or logs.
            Update::UpdatePhoneCall(_) => events.push(UpdateEventDto::Ignored {
                kind: "phone_call".into(),
            }),
            Update::UpdatePhoneCallSignalingData(_) => {
                events.push(UpdateEventDto::Ignored {
                    kind: "phone_call_signaling".into(),
                });
            }
            Update::UpdateEncryption(_) => events.push(UpdateEventDto::Ignored {
                kind: "secret_chat".into(),
            }),
            Update::UpdateEncryptedChatTyping(_) => {
                events.push(UpdateEventDto::Ignored {
                    kind: "secret_chat_typing".into(),
                });
            }
            Update::UpdateEncryptedMessagesRead(_) => {
                events.push(UpdateEventDto::Ignored {
                    kind: "secret_messages_read".into(),
                });
            }
            other => {
                let kind = format!("{other:?}");
                let kind = kind.split('(').next().unwrap_or("Update").to_string();
                eprintln!("mono-proto.updates ignored {kind}");
                events.push(UpdateEventDto::Ignored { kind });
            }
        }
    }
}

fn push_protocol_metadata(events: &mut Vec<UpdateEventDto>, update: ProtocolMetadataDto) {
    events.push(UpdateEventDto::ProtocolMetadata {
        update: Box::new(update),
    });
}

fn push_difference_topics(
    events: &mut Vec<UpdateEventDto>,
    channel_chat_id: Option<i64>,
    topics: Option<Box<Vector<Box<ForumTopic>>>>,
) {
    if let Some(topics) = topics {
        push_protocol_metadata(
            events,
            ProtocolMetadataDto::ForumTopics {
                channel_chat_id,
                topics,
            },
        );
    }
}

fn push_user_dialog_refresh(events: &mut Vec<UpdateEventDto>, user_id: i64) {
    if user_id > 0 {
        push_dialog_refresh(events, chat_id_for_user(user_id));
    }
}

fn push_basic_chat_dialog_refresh(events: &mut Vec<UpdateEventDto>, chat_id: i64) {
    if (1..-chat_id_for_channel(0)).contains(&chat_id) {
        push_dialog_refresh(events, chat_id_for_chat(chat_id));
    }
}

fn push_dialog_refresh(events: &mut Vec<UpdateEventDto>, peer: i64) {
    if ![0, chat_id_for_channel(0), i64::MIN].contains(&peer) {
        events.push(UpdateEventDto::Ignored {
            kind: format!("dialog_refresh:{peer}"),
        });
    }
}

fn apply_difference_too_long(
    cursor: &mut UpdatesStateDto,
    pts: i32,
    events: &mut Vec<UpdateEventDto>,
) {
    cursor.pts = pts;
    events.push(UpdateEventDto::Ignored {
        kind: "difference_too_long".into(),
    });
    events.push(UpdateEventDto::ChatsChanged);
}

pub fn drain_difference(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    cursor: &mut UpdatesStateDto,
    pending_channels: &mut Vec<i64>,
) -> Result<(Vec<UpdateEventDto>, bool), MtprotoError> {
    let request = UpdatesGetDifferenceRequest {
        flags: 0,
        pts: cursor.pts,
        pts_limit: None,
        pts_total_limit: None,
        date: cursor.date,
        qts: cursor.qts,
        qts_limit: None,
    };
    let response: UpdatesDifference =
        api_invoke::invoke_api_allow_updates(snapshot, api_id, request)?;
    Ok(apply_difference_response(
        peers,
        media_index,
        cursor,
        pending_channels,
        response,
    ))
}

fn apply_difference_response(
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    cursor: &mut UpdatesStateDto,
    pending_channels: &mut Vec<i64>,
    response: UpdatesDifference,
) -> (Vec<UpdateEventDto>, bool) {
    let has_more = matches!(&response, UpdatesDifference::UpdatesDifferenceSlice(_));
    let mut events = Vec::new();
    match response {
        UpdatesDifference::UpdatesDifferenceEmpty(e) => {
            cursor.date = e.date;
            cursor.seq = e.seq;
        }
        UpdatesDifference::UpdatesDifference(diff) => {
            cache_from_users_chats(
                peers,
                media_index,
                vector_boxed_items(&diff.users).cloned(),
                vector_boxed_items(&diff.chats).cloned(),
            );
            for msg in vector_boxed_items(&diff.new_messages) {
                if let Some(dto) = message_to_dto(msg, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            collect_other_updates_with_users(
                vector_boxed_items(&diff.other_updates),
                Some(&diff.users),
                media_index,
                pending_channels,
                &mut events,
            );
            push_difference_topics(&mut events, None, diff.topics);
            let UpdatesState::UpdatesState(s) = *diff.state;
            cursor.pts = s.pts;
            cursor.qts = s.qts;
            cursor.date = s.date;
            cursor.seq = s.seq;
        }
        UpdatesDifference::UpdatesDifferenceSlice(diff) => {
            cache_from_users_chats(
                peers,
                media_index,
                vector_boxed_items(&diff.users).cloned(),
                vector_boxed_items(&diff.chats).cloned(),
            );
            for msg in vector_boxed_items(&diff.new_messages) {
                if let Some(dto) = message_to_dto(msg, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            collect_other_updates_with_users(
                vector_boxed_items(&diff.other_updates),
                Some(&diff.users),
                media_index,
                pending_channels,
                &mut events,
            );
            push_difference_topics(&mut events, None, diff.topics);
            let UpdatesState::UpdatesState(s) = *diff.intermediate_state;
            cursor.pts = s.pts;
            cursor.qts = s.qts;
            cursor.date = s.date;
            cursor.seq = s.seq;
        }
        UpdatesDifference::UpdatesDifferenceTooLong(t) => {
            apply_difference_too_long(cursor, t.pts, &mut events);
        }
    }
    (events, has_more)
}

pub struct ChannelDifferencePage {
    pub events: Vec<UpdateEventDto>,
    pub pts: i32,
    pub final_page: bool,
    pub timeout: Option<i32>,
    pub pending_channels: Vec<i64>,
}

pub fn drain_channel_difference(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    pts: i32,
) -> Result<ChannelDifferencePage, MtprotoError> {
    let channel_id = channel_id_from_chat_id(chat_id)
        .ok_or_else(|| MtprotoError::Message("not a channel".into()))?;
    let access_hash = peers
        .get(&chat_id)
        .filter(|p| p.kind == PeerKind::Channel && peers::has_usable_access_hash(p))
        .map(|p| p.access_hash)
        .ok_or_else(|| {
            MtprotoError::Message(format!("unknown peer {chat_id}; refresh chats first"))
        })?;
    let request = UpdatesGetChannelDifferenceRequest {
        flags: 0,
        force: None,
        channel: Box::new(InputChannel::InputChannel(InputChannelConstructor {
            channel_id,
            access_hash,
        })),
        filter: Box::new(ChannelMessagesFilter::ChannelMessagesFilterEmpty(
            ChannelMessagesFilterEmptyConstructor {},
        )),
        pts: pts.max(1),
        limit: 100,
    };
    let response: UpdatesChannelDifference =
        api_invoke::invoke_api_allow_updates(snapshot, api_id, request)?;
    Ok(apply_channel_difference_response(
        peers,
        media_index,
        chat_id,
        pts,
        response,
    ))
}

fn apply_channel_difference_response(
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    pts: i32,
    response: UpdatesChannelDifference,
) -> ChannelDifferencePage {
    let mut events = Vec::new();
    let mut next_pts = pts.max(1);
    let final_page;
    let timeout;
    let mut pending_channels = Vec::new();
    match response {
        UpdatesChannelDifference::UpdatesChannelDifferenceEmpty(e) => {
            final_page = e.final_.is_some();
            timeout = e.timeout;
            next_pts = e.pts;
        }
        UpdatesChannelDifference::UpdatesChannelDifference(diff) => {
            final_page = diff.final_.is_some();
            timeout = diff.timeout;
            cache_from_users_chats(
                peers,
                media_index,
                vector_boxed_items(&diff.users).cloned(),
                vector_boxed_items(&diff.chats).cloned(),
            );
            for msg in vector_boxed_items(&diff.new_messages) {
                if let Some(dto) = message_to_dto(msg, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            collect_other_updates_with_users(
                vector_boxed_items(&diff.other_updates),
                Some(&diff.users),
                media_index,
                &mut pending_channels,
                &mut events,
            );
            push_difference_topics(&mut events, Some(chat_id), diff.topics);
            // The caller queues these channel gaps individually. This response
            // still accounts for the current channel's messages and cursor.
            next_pts = diff.pts;
        }
        UpdatesChannelDifference::UpdatesChannelDifferenceTooLong(t) => {
            final_page = t.final_.is_some();
            timeout = t.timeout;
            cache_from_users_chats(
                peers,
                media_index,
                vector_boxed_items(&t.users).cloned(),
                vector_boxed_items(&t.chats).cloned(),
            );
            if let Dialog::Dialog(d) = t.dialog.as_ref() {
                if let Some(p) = d.pts {
                    next_pts = p;
                }
            }
            next_pts = next_channel_pts_after_too_long(pts, next_pts, 0);
            events.push(UpdateEventDto::ChannelHistoryLost { chat_id });
            for msg in vector_boxed_items(&t.messages) {
                if let Some(dto) = message_to_dto(msg, media_index) {
                    events.push(UpdateEventDto::NewMessage { message: dto });
                }
            }
            push_difference_topics(&mut events, Some(chat_id), t.topics);
        }
    }
    ChannelDifferencePage {
        events,
        pts: next_pts,
        final_page,
        timeout,
        pending_channels,
    }
}

/// Message count is not a pts delta. Only server state can advance the cursor.
pub fn next_channel_pts_after_too_long(current: i32, dialog_pts: i32, _new_messages: i32) -> i32 {
    dialog_pts.max(current)
}

#[cfg(test)]
#[path = "../tests/unit/rpc_tests.rs"]
mod tests;

pub struct LazyChannelPage {
    pub chats: Vec<crate::ChatDto>,
    pub unresolved: Vec<i64>,
}

/// Dialog state for offscreen channels. Does not replace `getChannelDifference`.
/// https://core.telegram.org/method/messages.getPeerDialogs
pub fn drain_lazy_channels(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers_cache: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &HashMap<i64, i32>,
    lazy_batch: &[i64],
) -> Result<LazyChannelPage, MtprotoError> {
    use mono_proto::latest::api::{
        InputDialogPeer, InputDialogPeerConstructor, MessagesGetPeerDialogsRequest,
        MessagesPeerDialogs, Vector, VectorConstructor,
    };

    let mut input_peers = Vec::new();
    let mut unresolved = Vec::new();
    for &chat_id in lazy_batch {
        match crate::peers::require_usable_peer(peers_cache, chat_id) {
            Ok(cached) => input_peers.push(Box::new(InputDialogPeer::InputDialogPeer(
                InputDialogPeerConstructor {
                    peer: Box::new(crate::peers::input_peer_from_cached(cached)),
                },
            ))),
            Err(_) => unresolved.push(chat_id),
        }
    }
    if input_peers.is_empty() {
        return Ok(LazyChannelPage {
            chats: Vec::new(),
            unresolved,
        });
    }

    let request = MessagesGetPeerDialogsRequest {
        peers: Box::new(Vector::Vector(VectorConstructor {
            field_0: input_peers.len() as u32,
            field_1: input_peers,
        })),
    };
    let response: MessagesPeerDialogs = api_invoke::invoke_api(snapshot, api_id, request)?;
    let MessagesPeerDialogs::MessagesPeerDialogs(d) = response;
    // Dialog metadata is a preview, not application of the intervening updates.
    let mut dialog_pts = channel_pts.clone();
    let chats = crate::dialogs::map_peer_dialogs(
        peers_cache,
        media_index,
        &mut dialog_pts,
        d.dialogs,
        d.messages,
        d.chats,
        d.users,
    );
    Ok(LazyChannelPage { chats, unresolved })
}
