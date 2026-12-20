use crate::{MessageDto, MtprotoError};

use crate::{
    access::{ensure_ready, with_client_mut, with_read_lane},
    media_download::with_peer_refresh,
    persist::persist,
    session::call_with_migrate,
    state::LastInlineQuery,
};
use mono_proto::latest::api::{Message, MessageMedia, Updates};

pub fn get_wallpapers(handle: u64, hash: i64) -> Result<crate::WallpaperCatalogDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let catalog = call_with_migrate(state, |state| {
            mono_proto_media::wallpaper::get_wallpapers(&mut state.snapshot, state.api_id, hash)
        })?;
        Ok(catalog)
    })
}

pub fn get_web_page(
    handle: u64,
    url: String,
    hash: i32,
) -> Result<crate::InstantViewDto, MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        let page = call_with_migrate(state, |state| {
            mono_proto_messages::instant_view::get_web_page(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                url.clone(),
                hash,
            )
        })?;
        Ok(page)
    })
}

pub fn get_web_page_preview(
    handle: u64,
    message: String,
) -> Result<crate::InstantViewDto, MtprotoError> {
    with_client_mut(handle, |state| {
        ensure_ready(state)?;
        let page = call_with_migrate(state, |state| {
            mono_proto_messages::instant_view::get_web_page_preview(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                message.clone(),
            )
        })?;
        Ok(page)
    })
}

pub fn send_location(
    handle: u64,
    chat_id: i64,
    latitude: f64,
    longitude: f64,
    live_period: i32,
    heading: i32,
    reply_to_msg_id: i32,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::send_location(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    latitude,
                    longitude,
                    live_period,
                    heading,
                    reply_to_msg_id,
                )
            })
        })
    })
}

pub fn edit_live_location(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    latitude: Option<f64>,
    longitude: Option<f64>,
    heading: Option<i32>,
    stopped: bool,
) -> Result<(), MtprotoError> {
    edit_live_location_guarded(
        handle,
        chat_id,
        message_id,
        latitude,
        longitude,
        heading,
        stopped,
        || true,
    )
}

pub fn stop_live_location(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    mono_proto_runtime::rpc::with_rpc_timeout_secs(4, || {
        edit_live_location_guarded(handle, chat_id, message_id, None, None, None, true, current)
    })
}

pub fn read_live_location_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    mono_proto_runtime::rpc::with_rpc_timeout_secs(4, || get_message(handle, chat_id, message_id))
}

#[allow(clippy::too_many_arguments)]
fn edit_live_location_guarded(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    latitude: Option<f64>,
    longitude: Option<f64>,
    heading: Option<i32>,
    stopped: bool,
    current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                if !current() {
                    return Err(MtprotoError::Message("live location view changed".into()));
                }
                let request = mono_proto_messages::extras_rpc::live_location_edit_request(
                    &state.peers,
                    chat_id,
                    message_id,
                    latitude,
                    longitude,
                    heading,
                    stopped,
                )?;
                let rows = mono_proto_messages::dialogs::fetch_message(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                )?;
                let mut messages = mono_proto_types::peers::vector_boxed_items(&rows);
                let Some(Message::Message(message)) = messages.next() else {
                    return Err(MtprotoError::Message("live location unavailable".into()));
                };
                if messages.next().is_some()
                    || message.id != message_id
                    || mono_proto_types::peers::peer_chat_id(&message.peer_id) != chat_id
                    || message.out.is_none()
                {
                    return Err(MtprotoError::Message("owned live location required".into()));
                }
                let Some(MessageMedia::MessageMediaGeoLive(media)) = message.media.as_deref()
                else {
                    return Err(MtprotoError::Message("live location unavailable".into()));
                };
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|_| MtprotoError::Message("clock unavailable".into()))?
                    .as_secs() as i64;
                if !stopped
                    && (media.period <= 0
                        || (media.period != i32::MAX
                            && i64::from(message.date) + i64::from(media.period) <= now))
                {
                    return Err(MtprotoError::Message("live location expired".into()));
                }
                if !current() {
                    return Err(MtprotoError::Message("live location view changed".into()));
                }
                let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    request,
                )?;
                crate::management::cache_response_peers(state, &response);
                crate::management::enqueue_response(state.snapshot.dc_id, &response)
            })
        })
    })
}

pub fn get_message_reactions_page(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    offset: Option<String>,
) -> Result<mono_proto_messages::extras_rpc::ReactionPeersDto, MtprotoError> {
    get_filtered_message_reactions_page(handle, chat_id, message_id, offset, None)
}

pub fn get_filtered_message_reactions_page(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    offset: Option<String>,
    filter: Option<&crate::ReactionChoiceDto>,
) -> Result<mono_proto_messages::extras_rpc::ReactionPeersDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_filtered_message_reactions_page(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    offset.as_deref(),
                    filter,
                )
            })
        })
    })
}

pub fn get_poll_votes_page(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    offset: Option<String>,
) -> Result<mono_proto_messages::extras_rpc::PollVotersDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_poll_votes_page(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    offset.as_deref(),
                )
            })
        })
    })
}

pub fn get_message_reactions_list(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<mono_proto_messages::extras_rpc::ReactionPeersDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_message_reactions_list(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn get_poll_votes(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<mono_proto_messages::extras_rpc::PollVotersDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_poll_votes(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn get_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::dialogs::get_message(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn get_history_photo(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::dialogs::get_history_photo(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub use mono_proto_messages::dialogs::MAX_HISTORY_MEDIA_LOOKUP;

pub fn get_history_media_batch(
    handle: u64,
    chat_id: i64,
    message_ids: &[i32],
) -> Result<Vec<crate::MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::dialogs::get_history_media_batch(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    message_ids,
                )
            })
        })
    })
}

pub fn get_playable_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::dialogs::get_playable_message(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn get_unread_playable_note(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<Option<crate::MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::dialogs::get_unread_playable_note(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn send_poll_vote(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    options: Vec<Vec<u8>>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::send_poll_vote(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    &options,
                )
            })
        })
    })
}

pub fn append_todo_items(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    first_id: i32,
    titles: Vec<String>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let updates = mono_proto_messages::extras_rpc::append_todo_items(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    first_id,
                    &titles,
                )?;
                crate::management::cache_response_peers(state, &updates);
                crate::management::enqueue_response(state.snapshot.dc_id, &updates)
            })
        })
    })
}

pub fn toggle_todo_completed(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    completed: Vec<i32>,
    incompleted: Vec<i32>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let updates = mono_proto_messages::extras_rpc::toggle_todo_completed(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    &completed,
                    &incompleted,
                )?;
                crate::management::cache_response_peers(state, &updates);
                crate::management::enqueue_response(state.snapshot.dc_id, &updates)
            })
        })?;
        Ok(())
    })
}

pub fn get_bot_callback_answer(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    data_hex: String,
) -> Result<crate::BotCallbackAnswerDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_bot_callback_answer(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    &data_hex,
                )
            })
        })?;
        Ok(dto)
    })
}

pub fn get_saved_gifs(handle: u64) -> Result<Vec<crate::SavedGifDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let (_hash, list) = call_with_migrate(state, |state| {
            mono_proto_messages::extras_rpc::get_saved_gifs(
                &mut state.snapshot,
                state.api_id,
                &mut state.media,
                0,
            )
        })?;
        Ok(list)
    })
}

pub fn resolve_username(
    handle: u64,
    username: String,
) -> Result<crate::ResolvedPeerDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            mono_proto_messages::messages::inline_rpc::resolve_username(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                &username,
            )
        })?;
        Ok(dto)
    })
}

pub fn get_inline_bot_results(
    handle: u64,
    chat_id: i64,
    bot_id: i64,
    query: String,
    offset: String,
) -> Result<crate::InlineBotResultsDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            mono_proto_messages::messages::inline_rpc::get_inline_bot_results(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                chat_id,
                bot_id,
                &query,
                &offset,
            )
        })?;
        state.last_inline = Some(LastInlineQuery {
            chat_id,
            bot_id,
            query: crate::CompactString::from(query),
            offset: crate::CompactString::from(offset),
            last_refresh: None,
        });
        Ok(dto)
    })
}

pub fn send_inline_bot_result(
    handle: u64,
    chat_id: i64,
    query_id: i64,
    result_id: String,
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<MessageDto, MtprotoError> {
    send_inline_bot_result_with_identity(
        handle,
        chat_id,
        query_id,
        result_id,
        reply_to_msg_id,
        top_msg_id,
        mono_proto_messages::messages::mapping::random_id(),
        true,
    )
}

#[derive(Clone, Copy)]
pub struct GifSearchBot {
    peer_id: i64,
    pub web_file_dc: i32,
}

pub fn search_gifs(
    handle: u64,
    chat_id: i64,
    cached_bot: Option<GifSearchBot>,
    query: &str,
    offset: &str,
) -> Result<(GifSearchBot, crate::InlineBotResultsDto), MtprotoError> {
    use mono_proto::latest::api::{Config, HelpGetConfigRequest};
    use mono_proto_messages::messages::inline_rpc;
    use mono_proto_runtime::{api_invoke::invoke_api, request_control, rpc::with_rpc_timeout_secs};

    with_rpc_timeout_secs(4, || {
        with_read_lane(handle, |state| {
            ensure_ready(state)?;
            let bot = match cached_bot {
                Some(bot) => bot,
                None => {
                    let Config::Config(config) =
                        invoke_api(&mut state.snapshot, state.api_id, HelpGetConfigRequest {})?;
                    let username = config
                        .gif_search_username
                        .filter(|username| !username.is_empty())
                        .ok_or_else(|| MtprotoError::Message("GIF search unavailable".into()))?;
                    let peer = inline_rpc::resolve_username(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        &username,
                    )?;
                    if !peer.is_bot {
                        return Err(MtprotoError::Message("GIF search bot unavailable".into()));
                    }
                    GifSearchBot {
                        peer_id: peer.peer_id,
                        web_file_dc: config.webfile_dc_id,
                    }
                }
            };
            request_control::check().map_err(|error| MtprotoError::Message(error.to_string()))?;
            inline_rpc::get_inline_bot_results(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                chat_id,
                bot.peer_id,
                query,
                offset,
            )
            .map(|page| (bot, page))
        })
    })
}

pub fn send_inline_bot_result_with_identity(
    handle: u64,
    chat_id: i64,
    query_id: i64,
    result_id: String,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    random_id: i64,
    clear_draft: bool,
) -> Result<MessageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::messages::inline_rpc::send_inline_bot_result(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    query_id,
                    &result_id,
                    reply_to_msg_id,
                    top_msg_id,
                    random_id,
                    clear_draft,
                )
            })
        })?;
        Ok(dto)
    })
}

pub fn send_saved_gif(
    handle: u64,
    chat_id: i64,
    document_id: i64,
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<MessageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::send_saved_gif(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    document_id,
                    reply_to_msg_id,
                    top_msg_id,
                )
            })
        })?;
        Ok(dto)
    })
}

pub fn send_sticker(
    handle: u64,
    chat_id: i64,
    pack: (i64, i64),
    document_id: i64,
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<MessageDto, MtprotoError> {
    send_sticker_with_random_id(
        handle,
        chat_id,
        pack,
        document_id,
        reply_to_msg_id,
        top_msg_id,
        mono_proto_messages::messages_mapping::random_id(),
    )
}

pub fn send_sticker_with_random_id(
    handle: u64,
    chat_id: i64,
    pack: (i64, i64),
    document_id: i64,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    random_id: i64,
) -> Result<MessageDto, MtprotoError> {
    if random_id == 0 {
        return Err(MtprotoError::Message(
            "sticker send requires a persisted random id".into(),
        ));
    }
    let (set_id, access_hash) = pack;
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                let refresh = |state: &mut crate::state::ClientState| {
                    state.media.shift_remove(&(document_id, 0));
                    mono_proto_messages::messages::sticker_rpc::get_sticker_set(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.media,
                        set_id,
                        access_hash,
                    )?;
                    Ok::<_, MtprotoError>(())
                };
                if !state.media.get(&(document_id, 0)).is_some_and(|media| {
                    mono_proto_messages::extras_rpc::is_catalog_sticker(media, document_id, set_id)
                }) {
                    refresh(state)?;
                }
                let send = |state: &mut crate::state::ClientState| {
                    mono_proto_messages::extras_rpc::send_catalog_document(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        &mut state.media,
                        chat_id,
                        document_id,
                        reply_to_msg_id,
                        top_msg_id,
                        Some(set_id),
                        random_id,
                    )
                };
                match send(state) {
                    Err(error) if mono_proto_media::media::is_file_reference_error(&error) => {
                        refresh(state)?;
                        send(state)
                    }
                    result => result,
                }
            })
        })
    })
}

pub fn send_reaction(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    emoticon: String,
    document_id: i64,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::send_reaction(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    emoticon.clone(),
                    document_id,
                )
            })
        })
    })
}

pub fn get_recent_reactions(handle: u64) -> Result<Vec<crate::ReactionChoiceDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::extras_rpc::get_recent_reactions(&mut state.snapshot, state.api_id)
        })
    })
}

pub fn animated_emoji_max(handle: u64) -> Result<i32, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::extras_rpc::animated_emoji_max(&mut state.snapshot, state.api_id)
        })
    })
}

pub fn custom_emoji_is_free(handle: u64, document_id: i64) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::extras_rpc::custom_emoji_is_free(
                &mut state.snapshot,
                state.api_id,
                document_id,
            )
        })
    })
}

pub fn get_discussion_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
) -> Result<crate::DiscussionDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::extras_rpc::get_discussion_message(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    chat_id,
                    message_id,
                )
            })
        })
    })
}

pub fn get_sticker_pack(
    handle: u64,
    document_id: i64,
) -> Result<crate::StickerPackDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            mono_proto_messages::messages::sticker_rpc::get_sticker_pack(
                &mut state.snapshot,
                state.api_id,
                &mut state.media,
                document_id,
            )
        })?;
        // Pack documents are the only file locations for stickers that have no message id.
        persist(state)?;
        Ok(dto)
    })
}

pub fn get_sticker_set(
    handle: u64,
    set_id: i64,
    access_hash: i64,
) -> Result<crate::StickerPackDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            mono_proto_messages::messages::sticker_rpc::get_sticker_set(
                &mut state.snapshot,
                state.api_id,
                &mut state.media,
                set_id,
                access_hash,
            )
        })?;
        persist(state)?;
        Ok(dto)
    })
}

pub fn get_all_stickers(handle: u64, hash: i64) -> Result<crate::StickerCatalogDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::messages::sticker_rpc::get_all_stickers(
                &mut state.snapshot,
                state.api_id,
                hash,
            )
        })
    })
}

pub fn get_emoji_stickers(
    handle: u64,
    hash: i64,
) -> Result<crate::StickerCatalogDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::messages::sticker_rpc::get_emoji_stickers(
                &mut state.snapshot,
                state.api_id,
                hash,
            )
        })
    })
}

pub fn get_stickers(
    handle: u64,
    emoticon: String,
    hash: i64,
) -> Result<crate::StickerListDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            mono_proto_messages::messages::sticker_rpc::get_stickers(
                &mut state.snapshot,
                state.api_id,
                &mut state.media,
                &emoticon,
                hash,
            )
        })?;
        Ok(dto)
    })
}

pub fn get_message_read_participants(
    handle: u64,
    chat_id: i64,
    msg_id: i32,
) -> Result<mono_proto_messages::messages::read_receipts_rpc::ReadParticipantsDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::messages::read_receipts_rpc::get_message_read_participants(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    msg_id,
                )
            })
        })
    })
}

pub fn get_outbox_read_date(
    handle: u64,
    chat_id: i64,
    msg_id: i32,
) -> Result<mono_proto_messages::messages::read_receipts_rpc::OutboxReadDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                mono_proto_messages::messages::read_receipts_rpc::get_outbox_read_date(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    msg_id,
                )
            })
        })
    })
}

pub fn get_read_receipt_config(
    handle: u64,
) -> Result<mono_proto_messages::messages::read_receipts_rpc::ReadReceiptConfigDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::messages::read_receipts_rpc::fetch_read_receipt_config(
                &mut state.snapshot,
                state.api_id,
            )
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/extras_sticker_tests.rs"]
mod sticker_tests;
