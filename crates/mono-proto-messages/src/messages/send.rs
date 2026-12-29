//! https://core.telegram.org/method/messages.sendMessage
//! https://core.telegram.org/method/messages.editMessage
//! https://core.telegram.org/method/messages.deleteMessages
//! https://core.telegram.org/method/messages.forwardMessages

use crate::HashMap;

use mono_proto::latest::api::{
    ChannelsDeleteMessagesRequest, InputChannel, InputChannelConstructor, InputMedia,
    InputMediaWebPageConstructor, MessagesAffectedMessages, MessagesDeleteMessagesRequest,
    MessagesEditMessageRequest, MessagesForwardMessagesRequest, MessagesSendMediaRequest, True,
    TrueConstructor, Update, UpdateDeleteChannelMessagesConstructor,
    UpdateDeleteMessagesConstructor, UpdateShortConstructor, Updates, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::api_invoke;
use crate::dialogs::message_to_dto;
use crate::media::MediaIndex;
use crate::message_entities::input_entities_from_json;
use crate::peers::{
    self, CachedPeer, PeerKind, channel_id_from_chat_id, input_peer_from_cached,
    is_channel_chat_id, vector_boxed_items,
};
use crate::{MessageDto, MtprotoError};

pub use crate::messages_mapping::{outgoing_random_id, random_id, send_message_request};

pub use crate::messages_mapping::{
    all_new_messages, first_new_message, input_reply_to, input_reply_to_thread,
    message_from_updates,
};

pub fn send_text(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    text: &str,
    reply_to_msg_id: i32,
    entities_json: Option<&str>,
    top_msg_id: i32,
    webpage_url: Option<&str>,
    client_random_id: i64,
) -> Result<MessageDto, MtprotoError> {
    match send_text_with_options(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        text,
        reply_to_msg_id,
        entities_json,
        top_msg_id,
        webpage_url,
        client_random_id,
        &crate::SendOptions::default(),
    )? {
        crate::OutgoingMessageResult::Sent { message } => Ok(message),
        crate::OutgoingMessageResult::Scheduled { .. } => Err(MtprotoError::Message(
            "unexpected scheduled result for immediate send".into(),
        )),
    }
}

pub fn send_text_with_options(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    text: &str,
    reply_to_msg_id: i32,
    entities_json: Option<&str>,
    top_msg_id: i32,
    webpage_url: Option<&str>,
    client_random_id: i64,
    options: &crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    options.validate(client_random_id)?;
    let outgoing_id = outgoing_random_id(client_random_id);
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let (reply_flag, reply_to) = input_reply_to_thread(reply_to_msg_id, top_msg_id);
    let (entities_flag, entities) = input_entities_from_json(entities_json, peers)?;
    let peer = Box::new(input_peer_from_cached(cached));
    let updates: Updates = if let Some(url) = webpage_url
        .filter(|_| !options.no_webpage)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut request = MessagesSendMediaRequest {
            flags: reply_flag | entities_flag,
            silent: None,
            background: None,
            clear_draft: None,
            noforwards: None,
            update_stickersets_order: None,
            invert_media: None,
            allow_paid_floodskip: None,
            peer,
            reply_to,
            media: Box::new(InputMedia::InputMediaWebPage(
                InputMediaWebPageConstructor {
                    flags: InputMediaWebPageConstructor::OPTIONAL_FLAG,
                    force_large_media: None,
                    force_small_media: None,
                    optional: Some(Box::new(True::True(TrueConstructor {}))),
                    url: url.to_string(),
                },
            )),
            message: text.to_string(),
            random_id: outgoing_id,
            reply_markup: None,
            entities,
            schedule_date: None,
            schedule_repeat_period: None,
            send_as: None,
            quick_reply_shortcut: None,
            effect: None,
            allow_paid_stars: None,
            suggested_post: None,
        };
        options.apply_media(&mut request);
        api_invoke::invoke_api(snapshot, api_id, request)?
    } else {
        let mut request = send_message_request(
            reply_flag | entities_flag,
            peer,
            reply_to,
            text.to_string(),
            outgoing_id,
            entities,
        );
        options.apply_text(&mut request);
        api_invoke::invoke_api(snapshot, api_id, request)?
    };
    let mut result = map_and_enqueue_send(
        snapshot.dc_id,
        updates,
        chat_id,
        text,
        outgoing_id,
        peers,
        media_index,
    )?;
    let dto = match &mut result {
        crate::OutgoingMessageResult::Sent { message } => message,
        crate::OutgoingMessageResult::Scheduled { message } => &mut message.message,
    };
    if dto.entities_json.is_none() {
        dto.entities_json = entities_json
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
    }
    Ok(result)
}

pub(super) fn map_and_enqueue_send(
    dc_id: i32,
    updates: Updates,
    chat_id: i64,
    fallback: &str,
    outgoing_id: i64,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let mapped = crate::messages_send_result::send_result(
        updates.clone(),
        chat_id,
        fallback,
        outgoing_id,
        peers,
        media_index,
    );
    if let Ok(ref result) = mapped
        && let Some(ack) = crate::messages_send_result::implicit_ack(&updates, result, outgoing_id)
    {
        crate::rpc::enqueue_response(dc_id, &ack)?;
    }
    crate::rpc::enqueue_response(dc_id, &updates)?;
    mapped
}

pub const PHOTO_PART: usize = crate::upload_limits::FILE_PART;
pub const PHOTO_MAX: u64 = crate::upload_limits::PHOTO_MAX;

pub fn edit_text(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
    text: &str,
    entities_json: Option<&str>,
) -> Result<MessageDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let (entities_flag, entities) = input_entities_from_json(entities_json, peers)?;
    let request = MessagesEditMessageRequest {
        flags: MessagesEditMessageRequest::MESSAGE_FLAG | entities_flag,
        no_webpage: None,
        invert_media: None,
        peer: Box::new(input_peer_from_cached(cached)),
        id: message_id,
        message: Some(text.to_string()),
        media: None,
        reply_markup: None,
        entities,
        schedule_date: None,
        schedule_repeat_period: None,
        quick_reply_shortcut_id: None,
        rich_message: None,
    };
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    // A successfully accepted edit must not be reported as failed if its
    // response cannot be buffered. Losing the live transport triggers recovery.
    let _ = crate::rpc::enqueue_response(snapshot.dc_id, &updates);
    Ok(message_from_updates(updates, chat_id, text, media_index))
}

pub fn delete_message(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    revoke: bool,
) -> Result<(), MtprotoError> {
    // The legacy single-message API treats every channel deletion as global.
    delete_message_ids(snapshot, api_id, peers, chat_id, vec![message_id], revoke)
}

/// Delete a nonempty, strictly ascending set of server-assigned message IDs.
pub fn delete_messages(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_ids: Vec<i32>,
    revoke: bool,
) -> Result<(), MtprotoError> {
    if message_ids.is_empty()
        || message_ids.iter().any(|id| *id <= 0)
        || message_ids.windows(2).any(|pair| pair[0] >= pair[1])
    {
        return Err(MtprotoError::Message(
            "ordered, unique message ids required".into(),
        ));
    }
    if !revoke && is_channel_chat_id(chat_id) {
        return Err(MtprotoError::Message(
            "channel deletion requires everyone".into(),
        ));
    }
    delete_message_ids(snapshot, api_id, peers, chat_id, message_ids, revoke)
}

fn delete_message_ids(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_ids: Vec<i32>,
    revoke: bool,
) -> Result<(), MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let ids = Box::new(Vector::Vector(VectorConstructor {
        field_0: message_ids.len() as u32,
        field_1: message_ids,
    }));
    let update = if cached.kind == PeerKind::Channel {
        let channel_id = channel_id_from_chat_id(chat_id)
            .ok_or_else(|| MtprotoError::Message("not a channel".into()))?;
        let MessagesAffectedMessages::MessagesAffectedMessages(affected) = api_invoke::invoke_api(
            snapshot,
            api_id,
            ChannelsDeleteMessagesRequest {
                channel: Box::new(InputChannel::InputChannel(InputChannelConstructor {
                    channel_id,
                    access_hash: cached.access_hash,
                })),
                id: ids.clone(),
            },
        )?;
        Update::UpdateDeleteChannelMessages(UpdateDeleteChannelMessagesConstructor {
            channel_id,
            messages: ids,
            pts: affected.pts,
            pts_count: affected.pts_count,
        })
    } else {
        let MessagesAffectedMessages::MessagesAffectedMessages(affected) = api_invoke::invoke_api(
            snapshot,
            api_id,
            MessagesDeleteMessagesRequest {
                flags: if revoke {
                    MessagesDeleteMessagesRequest::REVOKE_FLAG
                } else {
                    0
                },
                revoke: revoke.then(|| Box::new(True::True(TrueConstructor {}))),
                id: ids.clone(),
            },
        )?;
        Update::UpdateDeleteMessages(UpdateDeleteMessagesConstructor {
            messages: ids,
            pts: affected.pts,
            pts_count: affected.pts_count,
        })
    };
    // The RPC supplies a message-box counter but has no date or outer sequence.
    // A zero date leaves the current date unchanged during push replay.
    // The normal update path can deduplicate the push or recover a counter gap.
    let _ = crate::rpc::enqueue_response(
        snapshot.dc_id,
        &Updates::UpdateShort(UpdateShortConstructor {
            update: Box::new(update),
            date: 0,
        }),
    );
    Ok(())
}

/// https://core.telegram.org/method/messages.forwardMessages
pub fn forward_messages(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    from_chat_id: i64,
    message_ids: Vec<i32>,
    to_chat_id: i64,
    drop_author: bool,
    drop_media_captions: bool,
) -> Result<Vec<MessageDto>, MtprotoError> {
    if message_ids.is_empty() || message_ids.iter().any(|&message_id| message_id <= 0) {
        return Err(MtprotoError::Message("valid message ids required".into()));
    }
    let from = peers::require_usable_peer(peers, from_chat_id)?;
    let to = peers::require_usable_peer(peers, to_chat_id)?;
    let request = forward_messages_request(from, to, message_ids, drop_author, drop_media_captions);
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    Ok(messages_from_forward_updates(
        updates,
        to_chat_id,
        media_index,
    ))
}

fn forward_messages_request(
    from: &CachedPeer,
    to: &CachedPeer,
    message_ids: Vec<i32>,
    drop_author: bool,
    drop_media_captions: bool,
) -> MessagesForwardMessagesRequest {
    let message_count = message_ids.len() as u32;
    let ids = Box::new(Vector::Vector(VectorConstructor {
        field_0: message_count,
        field_1: message_ids,
    }));
    let random_ids = Box::new(Vector::Vector(VectorConstructor {
        field_0: message_count,
        field_1: (0..message_count).map(|_| random_id()).collect(),
    }));
    let mut flags = 0;
    if drop_author {
        flags |= MessagesForwardMessagesRequest::DROP_AUTHOR_FLAG;
    }
    if drop_media_captions {
        flags |= MessagesForwardMessagesRequest::DROP_MEDIA_CAPTIONS_FLAG;
    }
    MessagesForwardMessagesRequest {
        flags,
        silent: None,
        background: None,
        with_my_score: None,
        drop_author: drop_author.then(|| Box::new(True::True(TrueConstructor {}))),
        drop_media_captions: drop_media_captions.then(|| Box::new(True::True(TrueConstructor {}))),
        noforwards: None,
        allow_paid_floodskip: None,
        from_peer: Box::new(input_peer_from_cached(from)),
        id: ids,
        random_id: random_ids,
        to_peer: Box::new(input_peer_from_cached(to)),
        top_msg_id: None,
        reply_to: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        video_timestamp: None,
        allow_paid_stars: None,
        suggested_post: None,
        from_ephemeral: None,
    }
}

pub fn messages_from_forward_updates(
    updates: Updates,
    chat_id: i64,
    media_index: &mut MediaIndex,
) -> Vec<MessageDto> {
    match updates {
        Updates::Updates(u) => collect_new_messages(&u.updates, media_index),
        Updates::UpdatesCombined(u) => collect_new_messages(&u.updates, media_index),
        other => first_new_from_short(other, chat_id).into_iter().collect(),
    }
}

pub fn first_new_from_short(updates: Updates, chat_id: i64) -> Option<MessageDto> {
    match updates {
        Updates::UpdateShortSentMessage(s) => Some(MessageDto {
            safe_to_retain: None,
            photo_candidate: None,
            photo_save_eligible: None,
            media_preview_restricted: None,
            media_spoiler: None,
            media_ttl_seconds: None,
            chat_id,
            id: s.id,
            sender_id: None,
            text: None,
            date: i64::from(s.date),
            edit_date: None,
            hidden_edit_date: None,
            outgoing: true,
            media_kind: None,
            media_cache_key: None,
            thumb_cache_key: None,
            media_duration: None,
            media_width: None,
            media_height: None,
            reply_quote: None,
            reply_quote_entities_json: None,
            reply_quote_offset: None,
            reply_quote_source: None,
            reply_target: None,
            entities_json: None,
            noforwards: false,
            reply_to_msg_id: None,
            reply_to_top_id: None,
            fwd_from: None,
            fwd_from_id: None,
            fwd_date: None,
            via_bot: None,
            sender_name: None,
            sender_emoji_status_document_id: None,
            grouped_id: None,
            file_name: None,
            file_size: None,
            supports_streaming: false,
            reactions_json: None,
            replies_count: 0,
            discussion_peer_id: None,
            reply_markup_json: None,
            forum_topic: false,
            sender_photo_cache_key: None,
            summary_from_language: None,
            ..Default::default()
        }),
        _ => None,
    }
}

pub fn collect_new_messages(
    updates: &mono_proto::latest::api::Vector<Box<mono_proto::latest::api::Update>>,
    media_index: &mut MediaIndex,
) -> Vec<MessageDto> {
    use mono_proto::latest::api::Update;
    let mut out = Vec::new();
    for update in vector_boxed_items(updates) {
        let message = match update {
            Update::UpdateNewMessage(u) => message_to_dto(&u.message, media_index),
            Update::UpdateNewChannelMessage(u) => message_to_dto(&u.message, media_index),
            _ => None,
        };
        if let Some(dto) = message {
            out.push(dto);
        }
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/messages_forward_tests.rs"]
mod forward_tests;
