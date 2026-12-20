//! Saved GIFs, reactions, and channel discussion RPCs (UniFFI).
//! https://core.telegram.org/method/messages.getSavedGifs
//! https://core.telegram.org/api/reactions
//! https://core.telegram.org/method/messages.getDiscussionMessage

use crate::HashMap;
use mono_proto::latest::api::{InputGeoPointEmptyConstructor, MessagesEditMessageRequest};

use mono_proto::latest::api::{
    Chat as TlChat, Document, DocumentAttribute, HelpAppConfig, HelpGetAppConfigRequest,
    InputDocument, InputDocumentConstructor, InputGeoPoint, InputGeoPointConstructor, InputMedia,
    InputMediaDocumentConstructor, InputMediaGeoLiveConstructor, InputMediaGeoPointConstructor,
    JsonObjectValue, JsonValue, Message, MessagePeerReaction, MessagePeerVote, MessageReactions,
    MessagesAppendTodoListRequest, MessagesBotCallbackAnswer, MessagesDiscussionMessage,
    MessagesGetBotCallbackAnswerRequest, MessagesGetCustomEmojiDocumentsRequest,
    MessagesGetDiscussionMessageRequest, MessagesGetMessageReactionsListRequest,
    MessagesGetPollVotesRequest, MessagesGetRecentReactionsRequest, MessagesGetSavedGifsRequest,
    MessagesGetTopReactionsRequest, MessagesMessageReactionsList, MessagesReactions,
    MessagesSavedGifs, MessagesSendMediaRequest, MessagesSendReactionRequest,
    MessagesSendVoteRequest, MessagesToggleTodoCompletedRequest, MessagesVotesList, Reaction,
    ReactionCustomEmojiConstructor, ReactionEmojiConstructor, TextWithEntities,
    TextWithEntitiesConstructor, TodoItem, TodoItemConstructor, True, TrueConstructor, Updates,
    User, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::api_invoke;
use crate::media::{self, MediaIndex, MediaLocation};
use crate::messages_mapping as messages;
use crate::peers::{
    self, CachedPeer, input_peer_from_cached, peer_chat_id, vector_boxed_items, vector_items,
};
use crate::{
    BotCallbackAnswerDto, DiscussionDto, MessageDto, MtprotoError, ReactionChoiceDto, SavedGifDto,
};

pub use crate::message_reactions::{reactions_to_json, replies_meta};

pub fn get_saved_gifs(
    snapshot: &mut Snapshot,
    api_id: i32,
    media_index: &mut MediaIndex,
    hash: i64,
) -> Result<(i64, Vec<SavedGifDto>), MtprotoError> {
    let response: MessagesSavedGifs =
        api_invoke::invoke_api(snapshot, api_id, MessagesGetSavedGifsRequest { hash })?;
    match response {
        MessagesSavedGifs::MessagesSavedGifsNotModified(_) => Ok((hash, Vec::new())),
        MessagesSavedGifs::MessagesSavedGifs(body) => {
            let mut out = Vec::new();
            for doc in vector_boxed_items(&body.gifs) {
                let Document::Document(d) = doc else {
                    continue;
                };
                let mut media = media::media_ref_from_document(d);
                let metrics = media::document_metrics(d);
                media.refresh_source = Some(media::MediaRefreshSource::SavedGifs);
                let dto = SavedGifDto {
                    document_id: d.id,
                    cache_key: media.cache_key.clone(),
                    thumb_cache_key: media.thumb_cache_key.clone(),
                    width: metrics.width,
                    height: metrics.height,
                    size: media.file_size,
                };
                media::insert_media(media_index, (d.id, 0), media);
                out.push(dto);
            }
            Ok((body.hash, out))
        }
        _ => Ok((hash, Vec::new())),
    }
}

pub fn send_saved_gif(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    document_id: i64,
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<MessageDto, MtprotoError> {
    send_catalog_document(
        snapshot,
        api_id,
        peers,
        media_index,
        chat_id,
        document_id,
        reply_to_msg_id,
        top_msg_id,
        None,
        messages::random_id(),
    )
}

pub fn send_catalog_document(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    document_id: i64,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    sticker_set_id: Option<i64>,
    random_id: i64,
) -> Result<MessageDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let media = media_index
        .get(&(document_id, 0))
        .filter(|media| match sticker_set_id {
            Some(set) => is_catalog_sticker(media, document_id, set),
            None => media.refresh_source == Some(media::MediaRefreshSource::SavedGifs),
        })
        .cloned()
        .ok_or_else(|| {
            MtprotoError::Message("document is unavailable in the media catalog".into())
        })?;
    let MediaLocation::Document {
        id,
        access_hash,
        file_reference,
        ..
    } = media.location
    else {
        return Err(MtprotoError::Message(
            "catalog item is not a document".into(),
        ));
    };
    let input = InputMedia::InputMediaDocument(InputMediaDocumentConstructor {
        flags: 0,
        spoiler: None,
        id: Box::new(InputDocument::InputDocument(InputDocumentConstructor {
            id,
            access_hash,
            file_reference,
        })),
        video_cover: None,
        video_timestamp: None,
        ttl_seconds: None,
        query: None,
    });
    let (reply_flag, reply_to) = messages::input_reply_to_thread(reply_to_msg_id, top_msg_id);
    let request = MessagesSendMediaRequest {
        flags: reply_flag,
        silent: None,
        background: None,
        clear_draft: None,
        noforwards: None,
        update_stickersets_order: None,
        invert_media: None,
        allow_paid_floodskip: None,
        peer: Box::new(input_peer_from_cached(cached)),
        reply_to,
        media: Box::new(input),
        message: String::new(),
        random_id,
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
    };
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    if sticker_set_id.is_some() {
        use crate::event_types::OutgoingMessageResult;

        let short_sent = matches!(&updates, Updates::UpdateShortSentMessage(_));
        let result = crate::messages_send_result::send_result(
            updates, chat_id, "", random_id, peers, media_index,
        )?;
        let OutgoingMessageResult::Sent { mut message } = result else {
            return Err(MtprotoError::Message("unexpected scheduled sticker".into()));
        };
        if short_sent {
            message.media_kind = Some(media.kind);
            message.media_cache_key = Some(media.cache_key);
            message.thumb_cache_key = media.thumb_cache_key;
            message.reply_to_msg_id = (reply_to_msg_id > 0).then_some(reply_to_msg_id);
            message.reply_to_top_id = (top_msg_id > 0).then_some(top_msg_id);
            message.forum_topic = top_msg_id > 0;
        }
        return Ok(message);
    }
    Ok(messages::message_from_updates(
        updates,
        chat_id,
        "",
        media_index,
    ))
}

pub fn is_catalog_sticker(media: &media::MediaRef, document_id: i64, set_id: i64) -> bool {
    media.sticker_set_id == Some(set_id)
        && media.kind.starts_with("sticker")
        && matches!(media.location, MediaLocation::Document { id, .. } if id == document_id)
}

pub fn send_reaction(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    emoticon: String,
    document_id: i64,
) -> Result<(), MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let reaction = if !emoticon.is_empty() {
        Some(Box::new(Reaction::ReactionEmoji(
            ReactionEmojiConstructor { emoticon },
        )))
    } else if document_id != 0 {
        Some(Box::new(Reaction::ReactionCustomEmoji(
            ReactionCustomEmojiConstructor { document_id },
        )))
    } else {
        None
    };
    let items = reaction.into_iter().collect::<Vec<_>>();
    let flag = if items.is_empty() {
        0
    } else {
        MessagesSendReactionRequest::REACTION_FLAG | MessagesSendReactionRequest::ADD_TO_RECENT_FLAG
    };
    let request = MessagesSendReactionRequest {
        flags: flag,
        big: None,
        add_to_recent: if items.is_empty() {
            None
        } else {
            Some(Box::new(True::True(TrueConstructor {})))
        },
        peer: Box::new(input_peer_from_cached(cached)),
        msg_id: message_id,
        reaction: if items.is_empty() {
            None
        } else {
            Some(Box::new(Vector::Vector(VectorConstructor {
                field_0: items.len() as u32,
                field_1: items,
            })))
        },
    };
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    crate::rpc::enqueue_response(snapshot.dc_id, &updates)
}

pub fn get_discussion_message(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    chat_id: i64,
    message_id: i32,
) -> Result<DiscussionDto, MtprotoError> {
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let response: MessagesDiscussionMessage = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetDiscussionMessageRequest {
            peer: Box::new(input_peer_from_cached(cached)),
            msg_id: message_id,
        },
    )?;
    let MessagesDiscussionMessage::MessagesDiscussionMessage(body) = response else {
        return Err(MtprotoError::Message("unexpected discussionMessage".into()));
    };
    let users: Vec<User> = vector_boxed_items(&body.users).cloned().collect();
    let chats: Vec<TlChat> = vector_boxed_items(&body.chats).cloned().collect();
    crate::dialogs::cache_from_users_chats(
        peers,
        media_index,
        users.into_iter(),
        chats.into_iter(),
    );
    // Reverse chronological: last Message is the auto-forwarded channel post
    // that starts the comment thread.
    // https://core.telegram.org/api/discussion
    let mut thread: Option<(i64, i32)> = None;
    for msg in vector_boxed_items(&body.messages) {
        if let Message::Message(m) = msg {
            thread = Some((peer_chat_id(&m.peer_id), m.id));
        }
    }
    thread
        .map(|(chat_id, message_id)| DiscussionDto {
            chat_id,
            message_id,
            read_inbox_max_id: body.read_inbox_max_id,
        })
        .ok_or_else(|| MtprotoError::Message("no discussion thread".into()))
}

fn reaction_choices(reactions: &MessagesReactions) -> Vec<ReactionChoiceDto> {
    let MessagesReactions::MessagesReactions(body) = reactions else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in vector_boxed_items(&body.reactions) {
        match item {
            Reaction::ReactionEmoji(e) => out.push(ReactionChoiceDto {
                emoticon: e.emoticon.clone(),
                document_id: 0,
            }),
            Reaction::ReactionCustomEmoji(e) => out.push(ReactionChoiceDto {
                emoticon: String::new(),
                document_id: e.document_id,
            }),
            _ => {}
        }
    }
    out
}

pub fn get_recent_reactions(
    snapshot: &mut Snapshot,
    api_id: i32,
) -> Result<Vec<ReactionChoiceDto>, MtprotoError> {
    let mut out = Vec::new();
    let recent: MessagesReactions = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetRecentReactionsRequest { limit: 32, hash: 0 },
    )?;
    out.extend(reaction_choices(&recent));
    let top: MessagesReactions = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetTopReactionsRequest { limit: 16, hash: 0 },
    )?;
    for choice in reaction_choices(&top) {
        if !out.iter().any(|existing| {
            existing.document_id == choice.document_id && existing.emoticon == choice.emoticon
        }) {
            out.push(choice);
        }
    }
    Ok(out)
}

pub fn reaction_update_json(reactions: &MessageReactions) -> String {
    reactions_to_json(Some(reactions)).unwrap_or_else(|| "[]".into())
}

/// https://core.telegram.org/api/config#message-animated-emoji-max
pub fn animated_emoji_max(snapshot: &mut Snapshot, api_id: i32) -> Result<i32, MtprotoError> {
    let cfg: HelpAppConfig =
        api_invoke::invoke_api(snapshot, api_id, HelpGetAppConfigRequest { hash: 0 })?;
    let HelpAppConfig::HelpAppConfig(body) = cfg else {
        return Ok(0);
    };
    apply_transfer_config(body.config.as_ref());
    Ok(json_object_int(body.config.as_ref(), "message_animated_emoji_max").unwrap_or(0))
}

pub fn apply_transfer_config(config: &JsonValue) {
    let read = |keys: &[&str], fallback| {
        keys.iter()
            .find_map(|key| json_object_int(config, key))
            .unwrap_or(fallback)
            .clamp(1, 8) as usize
    };
    let small = read(
        &[
            "small_queue_active_operations_max",
            "small_queue_max_active_operations_count",
        ],
        5,
    );
    let large = read(
        &[
            "large_queue_active_operations_max",
            "large_queue_max_active_operations_count",
        ],
        crate::transfer_policy::PREMIUM_MEDIA_LANES as i32,
    );
    let policy = crate::transfer_policy::current();
    let upload_limits = (
        json_object_int(config, "upload_max_fileparts_default")
            .filter(|limit| *limit > 0)
            .unwrap_or(4_000),
        json_object_int(config, "upload_max_fileparts_premium")
            .filter(|limit| *limit > 0)
            .unwrap_or(8_000),
    );
    *policy.upload_parts.lock() = upload_limits;
    *crate::transfer_policy::current().queue_limits.lock() = (small, large);
}

fn json_object_int(value: &JsonValue, key: &str) -> Option<i32> {
    let JsonValue::JsonObject(obj) = value else {
        return None;
    };
    for item in vector_boxed_items(&obj.value) {
        let JsonObjectValue::JsonObjectValue(entry) = item else {
            continue;
        };
        if entry.key != key {
            continue;
        }
        return match entry.value.as_ref() {
            JsonValue::JsonNumber(n) => Some(n.value as i32),
            JsonValue::JsonString(s) => s.value.parse().ok(),
            _ => None,
        };
    }
    None
}

/// https://core.telegram.org/api/custom-emoji — the `free` flag on
/// `documentAttributeCustomEmoji`.
pub fn custom_emoji_is_free(
    snapshot: &mut Snapshot,
    api_id: i32,
    document_id: i64,
) -> Result<bool, MtprotoError> {
    let docs: Vector<Box<Document>> = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetCustomEmojiDocumentsRequest {
            document_id: Box::new(Vector::Vector(VectorConstructor {
                field_0: 1,
                field_1: vec![document_id],
            })),
        },
    )?;
    let Some(Document::Document(doc)) = vector_boxed_items(&docs).next() else {
        return Ok(false);
    };
    for attr in vector_boxed_items(&doc.attributes) {
        if let DocumentAttribute::DocumentAttributeCustomEmoji(emoji) = attr {
            // `free` is a flags.0 conditional field in the TL schema. Read the
            // wire flag directly so this remains compatible with generated
            // bindings that omit optional convenience fields.
            return Ok(emoji.flags & 1 != 0);
        }
    }
    Ok(false)
}

/// https://core.telegram.org/method/messages.getBotCallbackAnswer
/// https://core.telegram.org/api/bots/buttons
pub fn get_bot_callback_answer(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    data_hex: &str,
) -> Result<BotCallbackAnswerDto, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let data = crate::reply_markup::from_hex(data_hex)?;
    let response: MessagesBotCallbackAnswer = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetBotCallbackAnswerRequest {
            flags: MessagesGetBotCallbackAnswerRequest::DATA_FLAG,
            game: None,
            peer: Box::new(input_peer_from_cached(cached)),
            msg_id: message_id,
            data: Some(data),
            password: None,
        },
    )?;
    let MessagesBotCallbackAnswer::MessagesBotCallbackAnswer(body) = response;
    Ok(BotCallbackAnswerDto {
        alert: body.alert.is_some(),
        message: body.message.filter(|s| !s.is_empty()),
        url: body.url.filter(|s| !s.is_empty()),
        cache_time: body.cache_time,
    })
}

/// https://core.telegram.org/method/messages.toggleTodoCompleted
/// https://core.telegram.org/api/todo
pub fn toggle_todo_completed(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    completed: &[i32],
    incompleted: &[i32],
) -> Result<Updates, MtprotoError> {
    let request = todo_toggle_request(peers, chat_id, message_id, completed, incompleted)?;
    api_invoke::invoke_api(snapshot, api_id, request)
}

fn todo_toggle_request(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    completed: &[i32],
    incompleted: &[i32],
) -> Result<MessagesToggleTodoCompletedRequest, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let mut ids = crate::HashSet::default();
    if completed.is_empty() && incompleted.is_empty()
        || completed
            .iter()
            .chain(incompleted)
            .any(|id| !ids.insert(*id))
    {
        return Err(MtprotoError::Message(
            "checklist item selection invalid".into(),
        ));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    Ok(MessagesToggleTodoCompletedRequest {
        peer: Box::new(input_peer_from_cached(cached)),
        msg_id: message_id,
        completed: Box::new(Vector::Vector(VectorConstructor {
            field_0: completed.len() as u32,
            field_1: completed.to_vec(),
        })),
        incompleted: Box::new(Vector::Vector(VectorConstructor {
            field_0: incompleted.len() as u32,
            field_1: incompleted.to_vec(),
        })),
    })
}

/// https://core.telegram.org/method/messages.sendMedia
/// https://core.telegram.org/constructor/inputMediaGeoPoint
/// https://core.telegram.org/constructor/inputMediaGeoLive
pub fn send_location(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    latitude: f64,
    longitude: f64,
    live_period: i32,
    heading: i32,
    reply_to_msg_id: i32,
) -> Result<(), MtprotoError> {
    if !latitude.is_finite() || !longitude.is_finite() {
        return Err(MtprotoError::Message("location is not finite".into()));
    }
    if !(-90.0..=90.0).contains(&latitude) || !(-180.0..=180.0).contains(&longitude) {
        return Err(MtprotoError::Message("location out of range".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let point = InputGeoPoint::InputGeoPoint(InputGeoPointConstructor {
        flags: 0,
        lat: latitude,
        long: longitude,
        accuracy_radius: None,
    });
    let media = if live_period > 0 {
        let mut flags = InputMediaGeoLiveConstructor::PERIOD_FLAG;
        if heading > 0 {
            flags |= InputMediaGeoLiveConstructor::HEADING_FLAG;
        }
        InputMedia::InputMediaGeoLive(InputMediaGeoLiveConstructor {
            flags,
            stopped: None,
            geo_point: Box::new(point),
            heading: (heading > 0).then_some(heading),
            period: Some(live_period),
            proximity_notification_radius: None,
        })
    } else {
        InputMedia::InputMediaGeoPoint(InputMediaGeoPointConstructor {
            geo_point: Box::new(point),
        })
    };
    let (reply_flag, reply_to) = messages::input_reply_to_thread(reply_to_msg_id, 0);
    let request = MessagesSendMediaRequest {
        flags: reply_flag,
        silent: None,
        background: None,
        clear_draft: None,
        noforwards: None,
        update_stickersets_order: None,
        invert_media: None,
        allow_paid_floodskip: None,
        peer: Box::new(input_peer_from_cached(cached)),
        reply_to,
        media: Box::new(media),
        message: String::new(),
        random_id: messages::random_id(),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        send_as: None,
        quick_reply_shortcut: None,
        effect: None,
        allow_paid_stars: None,
        suggested_post: None,
    };
    let _updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    Ok(())
}

pub fn live_location_edit_request(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    latitude: Option<f64>,
    longitude: Option<f64>,
    heading: Option<i32>,
    stopped: bool,
) -> Result<MessagesEditMessageRequest, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message(
            "live location message required".into(),
        ));
    }
    let point = if stopped {
        if latitude.is_some() || longitude.is_some() || heading.is_some() {
            return Err(MtprotoError::Message(
                "stop must not include movement".into(),
            ));
        }
        InputGeoPoint::InputGeoPointEmpty(InputGeoPointEmptyConstructor {})
    } else {
        let (Some(lat), Some(long)) = (latitude, longitude) else {
            return Err(MtprotoError::Message("coordinates required".into()));
        };
        if !lat.is_finite()
            || !long.is_finite()
            || !(-90.0..=90.0).contains(&lat)
            || !(-180.0..=180.0).contains(&long)
            || heading.is_some_and(|h| !(1..=360).contains(&h))
        {
            return Err(MtprotoError::Message(
                "invalid live location movement".into(),
            ));
        }
        InputGeoPoint::InputGeoPoint(InputGeoPointConstructor {
            flags: 0,
            lat,
            long,
            accuracy_radius: None,
        })
    };
    let media = InputMediaGeoLiveConstructor {
        flags: if stopped {
            InputMediaGeoLiveConstructor::STOPPED_FLAG
        } else {
            if heading.is_some() {
                InputMediaGeoLiveConstructor::HEADING_FLAG
            } else {
                0
            }
        },
        stopped: stopped.then(|| Box::new(True::True(TrueConstructor {}))),
        geo_point: Box::new(point),
        heading,
        period: None,
        proximity_notification_radius: None,
    };
    Ok(MessagesEditMessageRequest {
        flags: MessagesEditMessageRequest::MEDIA_FLAG,
        no_webpage: None,
        invert_media: None,
        peer: Box::new(input_peer_from_cached(peers::require_usable_peer(
            peers, chat_id,
        )?)),
        id: message_id,
        message: None,
        media: Some(Box::new(InputMedia::InputMediaGeoLive(media))),
        reply_markup: None,
        entities: None,
        schedule_date: None,
        schedule_repeat_period: None,
        quick_reply_shortcut_id: None,
        rich_message: None,
    })
}

/// https://core.telegram.org/method/messages.sendVote
pub fn send_poll_vote(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    options: &[Vec<u8>],
) -> Result<(), MtprotoError> {
    let request = poll_vote_request(peers, chat_id, message_id, options)?;
    let updates: Updates = api_invoke::invoke_api(snapshot, api_id, request)?;
    let _ = crate::rpc::enqueue_response(snapshot.dc_id, &updates);
    Ok(())
}

fn poll_vote_request(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    options: &[Vec<u8>],
) -> Result<MessagesSendVoteRequest, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    Ok(MessagesSendVoteRequest {
        peer: Box::new(input_peer_from_cached(cached)),
        msg_id: message_id,
        options: Box::new(Vector::Vector(VectorConstructor {
            field_0: options.len() as u32,
            field_1: options.to_vec(),
        })),
    })
}

/// https://core.telegram.org/method/messages.appendTodoList
/// https://core.telegram.org/api/todo
pub fn append_todo_items(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    first_id: i32,
    titles: &[String],
) -> Result<Updates, MtprotoError> {
    let request = todo_append_request(peers, chat_id, message_id, first_id, titles)?;
    api_invoke::invoke_api(snapshot, api_id, request)
}

fn todo_append_request(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    first_id: i32,
    titles: &[String],
) -> Result<MessagesAppendTodoListRequest, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let cleaned: Vec<&String> = titles
        .iter()
        .filter(|title| !title.trim().is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err(MtprotoError::Message("no checklist items given".into()));
    }
    let last_offset = i32::try_from(cleaned.len() - 1)
        .map_err(|_| MtprotoError::Message("checklist item range invalid".into()))?;
    first_id
        .checked_add(last_offset)
        .ok_or_else(|| MtprotoError::Message("checklist item range invalid".into()))?;
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let items: Vec<Box<TodoItem>> = cleaned
        .iter()
        .enumerate()
        .map(|(offset, title)| {
            Box::new(TodoItem::TodoItem(TodoItemConstructor {
                id: first_id + offset as i32,
                title: Box::new(TextWithEntities::TextWithEntities(
                    TextWithEntitiesConstructor {
                        text: title.trim().to_owned(),
                        entities: Box::new(Vector::Vector(VectorConstructor {
                            field_0: 0,
                            field_1: Vec::new(),
                        })),
                    },
                )),
            }))
        })
        .collect();
    Ok(MessagesAppendTodoListRequest {
        peer: Box::new(input_peer_from_cached(cached)),
        msg_id: message_id,
        list: Box::new(Vector::Vector(VectorConstructor {
            field_0: items.len() as u32,
            field_1: items,
        })),
    })
}

#[derive(Debug, Clone)]
pub struct ReactionPeerDto {
    pub peer_id: i64,
    pub title: String,
    pub date: i32,
    pub emoticon: String,
    pub document_id: i64,
}

#[derive(Debug, Clone)]
pub struct ReactionPeersDto {
    pub next_offset: Option<String>,
    pub peers: Vec<ReactionPeerDto>,
    pub count: i32,
}

#[derive(Debug, Clone)]
pub struct PollVoterDto {
    pub peer_id: i64,
    pub title: String,
    pub date: i32,
    pub options: Vec<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct PollVotersDto {
    pub next_offset: Option<String>,
    pub voters: Vec<PollVoterDto>,
    pub count: i32,
}

fn user_title(user: &User) -> (i64, crate::CompactString) {
    match user {
        User::User(u) => {
            let name = [
                u.first_name.as_deref().unwrap_or(""),
                u.last_name.as_deref().unwrap_or(""),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<crate::SmallVec<[&str; 2]>>()
            .join(" ");
            (
                u.id,
                if name.is_empty() {
                    crate::CompactString::from(format!("User {}", u.id))
                } else {
                    crate::CompactString::from(name)
                },
            )
        }
        User::UserEmpty(u) => (u.id, crate::CompactString::from(format!("User {}", u.id))),
        _ => (0, crate::CompactString::from("User")),
    }
}

fn reaction_page_request(
    peer: mono_proto::latest::api::InputPeer,
    id: i32,
    offset: Option<&str>,
    filter: Option<&ReactionChoiceDto>,
) -> MessagesGetMessageReactionsListRequest {
    let reaction = filter.map(|filter| Box::new(if filter.document_id != 0 {
        Reaction::ReactionCustomEmoji(ReactionCustomEmojiConstructor {
            document_id: filter.document_id,
        })
    } else {
        Reaction::ReactionEmoji(ReactionEmojiConstructor {
            emoticon: filter.emoticon.clone(),
        })
    }));
    MessagesGetMessageReactionsListRequest {
        flags: (if offset.is_some() {
            MessagesGetMessageReactionsListRequest::OFFSET_FLAG
        } else {
            0
        }) | if reaction.is_some() { MessagesGetMessageReactionsListRequest::REACTION_FLAG } else { 0 },
        peer: Box::new(peer),
        id,
        reaction,
        offset: offset.map(str::to_owned),
        limit: 50,
    }
}

fn poll_page_request(
    peer: mono_proto::latest::api::InputPeer,
    id: i32,
    offset: Option<&str>,
) -> MessagesGetPollVotesRequest {
    MessagesGetPollVotesRequest {
        flags: if offset.is_some() {
            MessagesGetPollVotesRequest::OFFSET_FLAG
        } else {
            0
        },
        peer: Box::new(peer),
        id,
        option: None,
        offset: offset.map(str::to_owned),
        limit: 50,
    }
}

pub fn get_message_reactions_list(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<ReactionPeersDto, MtprotoError> {
    get_message_reactions_page(snapshot, api_id, peers, chat_id, message_id, None)
}

pub fn get_message_reactions_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    offset: Option<&str>,
) -> Result<ReactionPeersDto, MtprotoError> {
    get_filtered_message_reactions_page(snapshot, api_id, peers, chat_id, message_id, offset, None)
}

pub fn get_filtered_message_reactions_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    offset: Option<&str>,
    filter: Option<&ReactionChoiceDto>,
) -> Result<ReactionPeersDto, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let response: MessagesMessageReactionsList = api_invoke::invoke_api(
        snapshot,
        api_id,
        reaction_page_request(input_peer_from_cached(cached), message_id, offset, filter),
    )?;
    let MessagesMessageReactionsList::MessagesMessageReactionsList(body) = response else {
        return Err(MtprotoError::Message(
            "unexpected messageReactionsList".into(),
        ));
    };
    let mut titles: HashMap<i64, crate::CompactString> =
        vector_boxed_items(&body.users).map(user_title).collect();
    titles.extend(vector_boxed_items(&body.chats).filter_map(|chat| match chat {
        TlChat::Chat(chat) => Some((peers::chat_id_for_chat(chat.id), chat.title.as_str().into())),
        TlChat::Channel(chat) => Some((peers::chat_id_for_channel(chat.id), chat.title.as_str().into())),
        _ => None,
    }));
    let mut peers_out = Vec::new();
    for row in vector_boxed_items(&body.reactions) {
        let MessagePeerReaction::MessagePeerReaction(item) = row else {
            continue;
        };
        let peer_id = peers::peer_chat_id(&item.peer_id);
        let (emoticon, document_id) = match item.reaction.as_ref() {
            Reaction::ReactionEmoji(e) => (e.emoticon.clone(), 0),
            Reaction::ReactionCustomEmoji(e) => (String::new(), e.document_id),
            _ => (String::new(), 0),
        };
        peers_out.push(ReactionPeerDto {
            peer_id,
            title: titles
                .get(&peer_id)
                .map(|name| name.to_string())
                .unwrap_or_default(),
            date: item.date,
            emoticon,
            document_id,
        });
    }
    Ok(ReactionPeersDto {
        next_offset: body.next_offset,
        peers: peers_out,
        count: body.count,
    })
}

pub(crate) fn poll_vote_options(row: &MessagePeerVote) -> Vec<Vec<u8>> {
    match row {
        MessagePeerVote::MessagePeerVote(v) => vec![v.option.clone()],
        MessagePeerVote::MessagePeerVoteInputOption(_) => Vec::new(),
        MessagePeerVote::MessagePeerVoteMultiple(v) => vector_items(v.options.as_ref()).to_vec(),
    }
}

pub fn get_poll_votes(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
) -> Result<PollVotersDto, MtprotoError> {
    get_poll_votes_page(snapshot, api_id, peers, chat_id, message_id, None)
}

pub fn get_poll_votes_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    message_id: i32,
    offset: Option<&str>,
) -> Result<PollVotersDto, MtprotoError> {
    if message_id <= 0 {
        return Err(MtprotoError::Message("message id required".into()));
    }
    let cached = peers::require_usable_peer(peers, chat_id)?;
    let response: MessagesVotesList = api_invoke::invoke_api(
        snapshot,
        api_id,
        poll_page_request(input_peer_from_cached(cached), message_id, offset),
    )?;
    let MessagesVotesList::MessagesVotesList(body) = response else {
        return Err(MtprotoError::Message("unexpected votesList".into()));
    };
    let titles: HashMap<i64, crate::CompactString> =
        vector_boxed_items(&body.users).map(user_title).collect();
    let mut voters = Vec::new();
    for row in vector_boxed_items(&body.votes) {
        let (peer, date) = match row {
            MessagePeerVote::MessagePeerVote(v) => (*v.peer.clone(), v.date),
            MessagePeerVote::MessagePeerVoteInputOption(v) => (*v.peer.clone(), v.date),
            MessagePeerVote::MessagePeerVoteMultiple(v) => (*v.peer.clone(), v.date),
        };
        let options = poll_vote_options(row);
        let peer_id = peers::peer_chat_id(&peer);
        voters.push(PollVoterDto {
            peer_id,
            title: titles
                .get(&peer_id)
                .map(|name| name.to_string())
                .unwrap_or_default(),
            date,
            options,
        });
    }
    Ok(PollVotersDto {
        next_offset: body.next_offset,
        voters,
        count: body.count,
    })
}

#[cfg(test)]
#[path = "../tests/unit/extras_rpc_tests.rs"]
mod tests;
