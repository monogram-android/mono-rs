use crate::{
    ChatDto, DialogsPageDto, FolderDto, ForumTopicsPageDto, JoinChatDto, MessageDto, MtprotoError,
    NotifyExceptionDto, NotifySettingsDto, PinnedDialogsDto, ProfileDto, SavedDialogsPageDto,
};
use mono_proto_messages::dialogs::{self, PinnedDialogs};
pub use mono_proto_messages::dialogs::{
    DIALOGS_FIRST_PAGE, DIALOGS_PAGE, FORUM_TOPICS_FIRST_PAGE, FORUM_TOPICS_PAGE,
    SAVED_DIALOGS_FIRST_PAGE, SAVED_DIALOGS_PAGE,
};
use mono_proto_messages::upload_rpc::UploadStaging;
use mono_proto_runtime::scheduler;

use crate::access::*;
use crate::client::Client;
use crate::lanes::*;
use crate::media_download::*;
use crate::persist::*;
use crate::registry::get_client;
use crate::session::*;
use crate::state::ClientState;
use std::sync::Arc;

pub fn get_chats(handle: u64) -> Result<Vec<ChatDto>, MtprotoError> {
    first_chats_page(handle, 0, PinnedDialogs::BestEffort).map(|page| page.chats)
}

pub fn get_chats_page(handle: u64) -> Result<DialogsPageDto, MtprotoError> {
    first_chats_page(handle, 0, PinnedDialogs::Required)
}

pub fn get_unpinned_dialog_head(
    handle: u64,
    archived: bool,
) -> Result<DialogsPageDto, MtprotoError> {
    first_chats_page(handle, i32::from(archived), PinnedDialogs::Deferred)
}

/// Unread archived chats from the main list's `dialogFolder` entry.
/// `Ok(None)` when the server response carried no archive entry.
pub fn get_archive_unread_chats(handle: u64) -> Result<Option<i32>, MtprotoError> {
    get_pinned_chats_with_summary(handle, false).map(|pinned| pinned.archive_unread_chats)
}

pub fn get_pinned_chats(handle: u64, archived: bool) -> Result<Vec<ChatDto>, MtprotoError> {
    get_pinned_chats_with_summary(handle, archived).map(|pinned| pinned.chats)
}

pub fn get_pinned_chats_with_summary(
    handle: u64,
    archived: bool,
) -> Result<PinnedDialogsDto, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                dialogs::fetch_pinned_dialogs_with_summary(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    &mut state.channel_pts,
                    i32::from(archived),
                )
            })
        })
    })
}

fn first_chats_page(
    handle: u64,
    folder_id: i32,
    pins: PinnedDialogs,
) -> Result<DialogsPageDto, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                dialogs::get_dialogs_page_with_pins(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    &mut state.channel_pts,
                    0,
                    0,
                    0,
                    Some(folder_id),
                    dialogs::DIALOGS_FIRST_PAGE,
                    pins,
                )
            })
        })
    })
}

pub fn update_folder(handle: u64, folder: FolderDto) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            dialogs::update_folder(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                state.user_id,
                &folder,
            )
        })?;
        Ok(())
    })
}

pub fn delete_folder(handle: u64, id: i32) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            dialogs::delete_folder(&mut state.snapshot, state.api_id, id)
        })?;
        Ok(())
    })
}

pub fn update_folder_order(handle: u64, order: Vec<i32>) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            dialogs::update_folder_order(&mut state.snapshot, state.api_id, &order)
        })?;
        Ok(())
    })
}

pub fn get_folders(handle: u64) -> Result<Vec<FolderDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        let folders = mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                dialogs::get_folders_for_user(&mut state.snapshot, state.api_id, state.user_id)
            })
        })?;
        Ok(folders)
    })
}

pub fn get_folder_dialogs(handle: u64, ids: &[i64]) -> Result<Vec<ChatDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                dialogs::get_folder_dialogs(
                    &mut state.snapshot,
                    state.api_id,
                    state.user_id,
                    &mut state.peers,
                    &mut state.media,
                    &mut state.channel_pts,
                    ids,
                )
            })
        })
    })
}

pub fn get_exact_dialog(handle: u64, id: i64) -> Result<Vec<ChatDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, id, |state| {
                    dialogs::get_exact_dialog(
                        &mut state.snapshot,
                        state.api_id,
                        state.user_id,
                        &mut state.peers,
                        &mut state.media,
                        &mut state.channel_pts,
                        id,
                    )
                })
            })
        })
    })
}

pub fn get_group_admin_tags(handle: u64, chat_id: i64) -> Result<String, MtprotoError> {
    with_client_mut(handle, |state| {
        let tags = mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    mono_proto_messages::profile::get_group_admin_tags(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        chat_id,
                    )
                })
            })
        })?;
        Ok(tags)
    })
}

pub fn get_profile(handle: u64, peer_id: i64) -> Result<ProfileDto, MtprotoError> {
    with_read_lane(handle, |state| {
        // Extra read lane so full-user does not sit behind history on main.
        let profile = mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, peer_id, |state| {
                    mono_proto_messages::profile::get_profile(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        &mut state.media,
                        state.user_id,
                        peer_id,
                    )
                })
            })
        })?;
        Ok(profile)
    })
}

/// Update only the signed-in user's bio. An empty value clears it.
pub fn update_self_bio(
    handle: u64,
    about: &str,
    current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    use mono_proto::latest::api::AccountUpdateProfileRequest;
    update_self_profile(
        handle,
        AccountUpdateProfileRequest {
            flags: AccountUpdateProfileRequest::ABOUT_FLAG,
            first_name: None,
            last_name: None,
            about: Some(about.to_owned()),
        },
        current,
    )
    .map(|_| ())
}

pub fn update_self_name(
    handle: u64,
    first: &str,
    last: &str,
    current: impl Fn() -> bool,
) -> Result<(String, String), MtprotoError> {
    use mono_proto::latest::api::AccountUpdateProfileRequest;
    let first = first.trim();
    let last = last.trim();
    if first.is_empty() {
        return Err(MtprotoError::Message("Enter a first name".into()));
    }
    update_self_profile(
        handle,
        AccountUpdateProfileRequest {
            flags: AccountUpdateProfileRequest::FIRST_NAME_FLAG
                | AccountUpdateProfileRequest::LAST_NAME_FLAG,
            first_name: Some(first.to_owned()),
            last_name: Some(last.to_owned()),
            about: None,
        },
        current,
    )
}

fn update_self_profile(
    handle: u64,
    request: mono_proto::latest::api::AccountUpdateProfileRequest,
    current: impl Fn() -> bool,
) -> Result<(String, String), MtprotoError> {
    use mono_proto::latest::api::User;
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                let user_id = state.user_id.filter(|_| current()).ok_or_else(|| {
                    MtprotoError::Message("Profile edit is no longer current".into())
                })?;
                let user: User = mono_proto_runtime::api_invoke::invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    request.clone(),
                )?;
                match user {
                    User::User(user) if user.id == user_id => Ok((
                        user.first_name.unwrap_or_default(),
                        user.last_name.unwrap_or_default(),
                    )),
                    _ => Err(MtprotoError::Message("Unexpected profile response".into())),
                }
            })
        })
    })
}

/// Update the self account's editable public username. An empty value removes it.
pub fn update_self_username(
    handle: u64,
    username: &str,
    current: impl Fn() -> bool,
) -> Result<(String, String), MtprotoError> {
    use mono_proto::latest::api::{AccountUpdateUsernameRequest, User};
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                let user_id = state.user_id.filter(|_| current()).ok_or_else(|| {
                    MtprotoError::Message("Profile edit is no longer current".into())
                })?;
                let user: User = mono_proto_runtime::api_invoke::invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    AccountUpdateUsernameRequest {
                        username: username.to_owned(),
                    },
                )?;
                match &user {
                    User::User(value) if value.id == user_id => {
                        Ok(mono_proto_messages::profile::self_usernames(&user))
                    }
                    _ => Err(MtprotoError::Message("Unexpected username response".into())),
                }
            })
        })
    })
}

pub(crate) fn stage_story_item(
    handle: u64,
    item: &crate::UploadItemDto,
    mut on_progress: Option<&mut dyn FnMut(i32, i32)>,
) -> Result<mono_proto::latest::api::InputFile, MtprotoError> {
    struct CallbackProgress<'a>(&'a mut dyn FnMut(i32, i32));
    impl mono_proto_messages::upload_rpc::UploadProgress for CallbackProgress<'_> {
        fn refresh_due(&self) -> bool {
            true
        }
        fn report(
            &mut self,
            _snapshot: &mut mono_proto_session::Snapshot,
            offset: i32,
            parts_total: i32,
        ) {
            (self.0)(offset, parts_total);
        }
    }
    let client = get_client(handle)?;
    let api_id = client.data.lock().api_id;
    let items = std::slice::from_ref(item);
    let staging = if let Some(cb) = on_progress.as_mut() {
        let mut progress = CallbackProgress(*cb);
        save_items_staged(&client, items, None, None, |snapshot, staging, check| {
            mono_proto_messages::upload_rpc::save_streaming_with_progress(
                snapshot,
                api_id,
                staging,
                check,
                Some(&mut progress),
            )
        })?
    } else {
        save_items_with(&client, api_id, items, |snapshot, batch| {
            mono_proto_messages::upload_rpc::save_batch(snapshot, api_id, batch)
        })?
    };
    Ok(mono_proto_messages::upload_rpc::staged_input_file(
        item,
        &staging[0],
    ))
}

pub fn upload_self_photo(
    handle: u64,
    item: crate::UploadItemDto,
    current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    use mono_proto::latest::api::{Photo, PhotosPhoto, PhotosUploadProfilePhotoRequest};
    use mono_proto_media::media_index::{avatar_cache_key, index_avatar, media_ref_from_photo};
    let client = get_client(handle)?;
    let (owner, api_id, user_id) = {
        let data = client.data.lock();
        let user_id = data.user_id.ok_or_else(expired_session_lease)?;
        (
            UploadOwner {
                generation: data.journal.account_generation,
                session_id: data.home_session_id,
            },
            data.api_id,
            user_id,
        )
    };
    let require_current = || {
        if !current() {
            return Err(MtprotoError::Message(
                "Profile photo edit is no longer current".into(),
            ));
        }
        check_upload_owner(&client, owner)
    };
    require_current()?;
    let staging = save_items_with_owner(
        &client,
        api_id,
        std::slice::from_ref(&item),
        Some(owner),
        |snapshot, batch| {
            require_current()?;
            mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
                mono_proto_messages::upload_rpc::save_batch(snapshot, api_id, batch)
            })
        },
    )?;
    let staged = &staging[0];
    with_interactive_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(12, || {
            call_with_migrate(state, |state| {
                require_current()?;
                if state.user_id != Some(user_id) {
                    return Err(expired_session_lease());
                }
                let file = mono_proto_messages::upload_rpc::staged_input_file(&item, staged);
                let PhotosPhoto::PhotosPhoto(result) = mono_proto_runtime::api_invoke::invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    PhotosUploadProfilePhotoRequest {
                        flags: PhotosUploadProfilePhotoRequest::FILE_FLAG,
                        fallback: None,
                        bot: None,
                        file: Some(Box::new(file)),
                        video: None,
                        video_start_ts: None,
                        video_emoji_markup: None,
                    },
                )?;
                let Photo::Photo(photo) = result.photo.as_ref() else {
                    return Err(MtprotoError::Message(
                        "Unexpected profile photo response".into(),
                    ));
                };
                if let Some(avatar) = media_ref_from_photo(
                    result.photo.as_ref(),
                    avatar_cache_key(user_id, photo.id, false),
                ) {
                    index_avatar(&mut state.media, user_id, avatar);
                }
                Ok(())
            })
        })
    })
}

/// `messages.getSearchCounters` for the requested filters, as compact JSON.
pub fn get_search_counters(
    handle: u64,
    chat_id: i64,
    filters: Vec<String>,
) -> Result<String, MtprotoError> {
    with_read_lane(handle, |state| {
        let json = mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    crate::message_ops::get_search_counters(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        chat_id,
                        &filters,
                    )
                })
            })
        })?;
        Ok(json)
    })
}

/// https://core.telegram.org/method/channels.getParticipants
pub fn get_participants(
    handle: u64,
    chat_id: i64,
    filter: String,
    query: String,
    offset: i32,
    limit: i32,
) -> Result<String, MtprotoError> {
    with_read_lane(handle, |state| {
        let json = mono_proto_runtime::rpc::with_rpc_timeout_secs(10, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    mono_proto_messages::profile::get_participants(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        &mut state.media,
                        chat_id,
                        &filter,
                        &query,
                        offset,
                        limit,
                    )
                })
            })
        })?;
        Ok(json)
    })
}

/// https://core.telegram.org/method/messages.getCommonChats
pub fn get_common_chats(
    handle: u64,
    user_id: i64,
    max_id: i64,
    limit: i32,
) -> Result<String, MtprotoError> {
    with_read_lane(handle, |state| {
        let json = mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, user_id, |state| {
                    mono_proto_messages::profile::get_common_chats(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        user_id,
                        max_id,
                        limit,
                    )
                })
            })
        })?;
        Ok(json)
    })
}

pub fn load_more_chats(
    handle: u64,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: i32,
) -> Result<Vec<ChatDto>, MtprotoError> {
    more_chats_page(
        handle,
        offset_date,
        offset_id,
        offset_peer_id,
        folder_id,
        dialogs::DIALOGS_PAGE,
        PinnedDialogs::BestEffort,
    )
    .map(|page| page.chats)
}

pub fn load_more_chats_page(
    handle: u64,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: i32,
) -> Result<DialogsPageDto, MtprotoError> {
    // Pins only attach to the head page, so continuation pages never need
    // the Required pin fetch; one large page serves foreground and folder
    // discovery alike.
    let (limit, pins) = (dialogs::DIALOGS_PAGE, PinnedDialogs::BestEffort);
    more_chats_page(
        handle,
        offset_date,
        offset_id,
        offset_peer_id,
        folder_id,
        limit,
        pins,
    )
}

fn more_chats_page(
    handle: u64,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: i32,
    limit: i32,
    pins: PinnedDialogs,
) -> Result<DialogsPageDto, MtprotoError> {
    with_read_lane(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, offset_peer_id, |state| {
                dialogs::get_dialogs_page_with_pins(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    &mut state.channel_pts,
                    offset_date,
                    offset_id,
                    offset_peer_id,
                    (folder_id >= 0).then_some(folder_id),
                    limit,
                    pins,
                )
            })
        })
    })
}

pub fn get_history(
    handle: u64,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    Ok(get_history_page(handle, chat_id, limit, offset_id, offset_date, add_offset)?.messages)
}

pub use dialogs::HistoryPageDto;

pub fn get_history_page(
    handle: u64,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
) -> Result<HistoryPageDto, MtprotoError> {
    crate::updates::observe_history_dialog(handle, chat_id);
    with_read_lane(handle, |state| {
        // Match Kotlin historyTimeoutMs=20s. Busy chats still have a mid-frame
        // rpc_result after ~100KiB of msg_container (emulator last_ctor=0x73f1f8dc).
        let messages = mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                history_page_with_peer_refresh(
                    state,
                    chat_id,
                    limit,
                    offset_id,
                    offset_date,
                    add_offset,
                )
            })
        })?;
        Ok(messages)
    })
}

pub fn get_replies(
    handle: u64,
    chat_id: i64,
    msg_id: i32,
    limit: i32,
    offset_id: i32,
    add_offset: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let user_id = state.user_id;
        mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_replies(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        msg_id,
                        limit,
                        offset_id,
                        add_offset,
                        user_id,
                    )
                })
            })
        })
    })
}

pub fn get_newer_history_page(
    handle: u64,
    chat_id: i64,
    limit: i32,
    offset_id: i32,
) -> Result<HistoryPageDto, MtprotoError> {
    crate::updates::observe_history_dialog(handle, chat_id);
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_newer_history_page(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        limit,
                        offset_id,
                        state.user_id,
                    )
                })
            })
        })
    })
}

pub fn get_newer_replies_page(
    handle: u64,
    chat_id: i64,
    msg_id: i32,
    limit: i32,
    offset_id: i32,
) -> Result<HistoryPageDto, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_newer_replies_page(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        msg_id,
                        limit,
                        offset_id,
                        state.user_id,
                    )
                })
            })
        })
    })
}

pub fn get_forum_topics(
    handle: u64,
    chat_id: i64,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
) -> Result<ForumTopicsPageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_forum_topics(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        offset_date,
                        offset_id,
                        offset_topic,
                        limit,
                    )
                })
            })
        })
    })
}

pub use mono_proto_messages::dialogs::{ForumTopicFilter, ForumTopicsPageWithMetadata};

/// Fetch forum topics with server-side filters and top icon metadata.
pub fn get_forum_topics_filtered(
    handle: u64,
    chat_id: i64,
    offset_date: i32,
    offset_id: i32,
    offset_topic: i32,
    limit: i32,
    filter: ForumTopicFilter,
) -> Result<ForumTopicsPageWithMetadata, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_forum_topics_filtered(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        offset_date,
                        offset_id,
                        offset_topic,
                        limit,
                        filter.clone(),
                    )
                })
            })
        })
    })
}

/// Fetch specific forum topics and retain top icon metadata when present.
pub fn get_forum_topics_by_id_with_metadata(
    handle: u64,
    chat_id: i64,
    topic_ids: Vec<i32>,
) -> Result<ForumTopicsPageWithMetadata, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_forum_topics_by_id_with_metadata(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        &topic_ids,
                    )
                })
            })
        })
    })
}

pub fn get_forum_topics_by_id(
    handle: u64,
    chat_id: i64,
    topic_ids: Vec<i32>,
) -> Result<ForumTopicsPageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::get_forum_topics_by_id(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        &topic_ids,
                    )
                })
            })
        })
    })
}

/// Saved Messages sublists (`messages.getSavedDialogs`). First page
/// `SAVED_DIALOGS_FIRST_PAGE`, later pages `SAVED_DIALOGS_PAGE`, cursor
/// from the previous page's `next_cursor`. `parent_peer_id` is the
/// monoforum parent, `None` for the account's own Saved Messages.
#[allow(clippy::too_many_arguments)]
pub fn get_saved_dialogs(
    handle: u64,
    parent_peer_id: Option<i64>,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    limit: i32,
) -> Result<SavedDialogsPageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, offset_peer_id, |state| {
                    dialogs::get_saved_dialogs(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        parent_peer_id,
                        offset_date,
                        offset_id,
                        offset_peer_id,
                        limit,
                    )
                })
            })
        })
    })
}

/// History of one Saved Messages sublist (`messages.getSavedHistory`).
/// `peer_id` comes from `get_saved_dialogs`; paging matches getHistory.
#[allow(clippy::too_many_arguments)]
pub fn get_saved_history(
    handle: u64,
    parent_peer_id: Option<i64>,
    peer_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
) -> Result<HistoryPageDto, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, peer_id, |state| {
                    dialogs::get_saved_history(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        parent_peer_id,
                        peer_id,
                        limit,
                        offset_id,
                        offset_date,
                        add_offset,
                        state.user_id,
                    )
                })
            })
        })
    })
}

pub fn get_pinned_saved_dialogs(handle: u64) -> Result<SavedDialogsPageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                dialogs::get_pinned_saved_dialogs(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                )
            })
        })
    })
}

pub fn get_saved_dialogs_by_id(
    handle: u64,
    peer_ids: &[i64],
) -> Result<SavedDialogsPageDto, MtprotoError> {
    let peer_ids = peer_ids.to_vec();
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                dialogs::get_saved_dialogs_by_id(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    None,
                    &peer_ids,
                )
            })
        })
    })
}

pub fn toggle_saved_dialog_pin(
    handle: u64,
    peer_id: i64,
    pinned: bool,
) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, peer_id, |state| {
                    dialogs::toggle_saved_dialog_pin(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        peer_id,
                        pinned,
                    )
                })
            })
        })
    })
}

pub fn reorder_pinned_saved_dialogs(
    handle: u64,
    peer_ids: &[i64],
    force: bool,
) -> Result<bool, MtprotoError> {
    let peer_ids = peer_ids.to_vec();
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                dialogs::reorder_pinned_saved_dialogs(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &peer_ids,
                    force,
                )
            })
        })
    })
}

/// Deletes a Saved sublist; repeats while the server reports more history.
pub fn delete_saved_history(handle: u64, peer_id: i64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(30, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, peer_id, |state| {
                    loop {
                        let offset = dialogs::delete_saved_history(
                            &mut state.snapshot,
                            state.api_id,
                            &state.peers,
                            None,
                            peer_id,
                            0,
                        )?;
                        if offset <= 0 {
                            return Ok(());
                        }
                    }
                })
            })
        })
    })
}

pub fn edit_forum_topic_hidden(
    handle: u64,
    chat_id: i64,
    topic_id: i32,
    hidden: bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    dialogs::edit_forum_topic_hidden(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        chat_id,
                        topic_id,
                        hidden,
                    )
                })
            })
        })
    })
}

pub fn search_messages(
    handle: u64,
    chat_id: i64,
    query: String,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let messages = call_with_migrate(state, |state| {
            crate::message_ops::search_messages(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                chat_id,
                &query,
                limit,
            )
        })?;
        Ok(messages)
    })
}

pub fn search_messages_filtered(
    handle: u64,
    chat_id: i64,
    query: String,
    filter: String,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let messages = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::search_messages_filtered(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    chat_id,
                    &query,
                    &filter,
                    offset_id,
                    add_offset,
                    limit,
                )
            })
        })?;
        Ok(messages)
    })
}

pub fn search_messages_page(
    handle: u64,
    chat_id: i64,
    query: String,
    filter: String,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<mono_proto_types::dto::MessagesPageDto, MtprotoError> {
    search_messages_page_in_topic(
        handle, chat_id, 0, query, filter, offset_id, add_offset, limit,
    )
}

pub fn search_messages_page_in_topic(
    handle: u64,
    chat_id: i64,
    topic_id: i32,
    query: String,
    filter: String,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
) -> Result<mono_proto_types::dto::MessagesPageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let page = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::search_messages_page_in_topic(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    chat_id,
                    topic_id,
                    &query,
                    &filter,
                    offset_id,
                    add_offset,
                    limit,
                )
            })
        })?;
        Ok(page)
    })
}

pub fn contacts_search(
    handle: u64,
    query: String,
    limit: i32,
) -> Result<crate::ContactsSearchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            crate::message_ops::search_rpc::contacts_search(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                &query,
                limit,
            )
        })?;
        Ok(dto)
    })
}

pub fn search_global(
    handle: u64,
    query: String,
    offset_rate: i32,
    offset_peer_id: i64,
    offset_id: i32,
    limit: i32,
    folder_id: i32,
) -> Result<crate::GlobalMessageSearchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let dto = call_with_migrate(state, |state| {
            crate::message_ops::search_rpc::search_global(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                &query,
                offset_rate,
                offset_peer_id,
                offset_id,
                limit,
                folder_id,
            )
        })?;
        Ok(dto)
    })
}

/// Search globally with a media filter; restart pagination when the filter changes.
pub fn search_global_filtered(
    handle: u64,
    query: String,
    filter: String,
    offset_rate: i32,
    offset_peer_id: i64,
    offset_id: i32,
    limit: i32,
    folder_id: i32,
) -> Result<crate::GlobalMessageSearchDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            crate::message_ops::search_rpc::search_global_filtered(
                &mut state.snapshot,
                state.api_id,
                &mut state.peers,
                &mut state.media,
                &query,
                &filter,
                offset_rate,
                offset_peer_id,
                offset_id,
                limit,
                folder_id,
            )
        })
    })
}

pub fn get_pinned_messages(
    handle: u64,
    chat_id: i64,
    limit: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let messages = call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::get_pinned_messages(
                    &mut state.snapshot,
                    state.api_id,
                    &mut state.peers,
                    &mut state.media,
                    chat_id,
                    limit,
                )
            })
        })?;
        Ok(messages)
    })
}

pub fn send_text_message(
    handle: u64,
    chat_id: i64,
    text: String,
    reply_to_msg_id: i32,
    entities_json: Option<String>,
    top_msg_id: i32,
    webpage_url: Option<String>,
    client_random_id: i64,
) -> Result<MessageDto, MtprotoError> {
    with_interactive_client_mut(handle, |state| {
        let sent = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_text(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &text,
                    reply_to_msg_id,
                    entities_json.as_deref(),
                    top_msg_id,
                    webpage_url.as_deref(),
                    client_random_id,
                )
            })
        })?;
        Ok(sent)
    })
}

pub fn send_location_with_options(
    handle: u64,
    chat_id: i64,
    spec: crate::LocationSendSpec,
    reply: i32,
    top: i32,
    random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if random_id == 0 {
        return Err(MtprotoError::Message(
            "location send requires persisted identity".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_location_with_options(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &spec,
                    reply,
                    top,
                    random_id,
                    &options,
                )
            })
        })?;
        let session_id =
            crate::updates::stage_outgoing_result(&client, generation, random_id, result.clone())?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn send_contact_with_options(
    handle: u64,
    chat_id: i64,
    spec: crate::ContactSendSpec,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    client_random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if client_random_id == 0 {
        return Err(MtprotoError::Message(
            "contact send requires a persisted random id".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_contact_with_options(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &spec,
                    reply_to_msg_id,
                    top_msg_id,
                    client_random_id,
                    &options,
                )
            })
        })?;
        let session_id = crate::updates::stage_outgoing_result(
            &client,
            generation,
            client_random_id,
            result.clone(),
        )?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn send_checklist_with_options(
    handle: u64,
    chat_id: i64,
    spec: crate::ChecklistSendSpec,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    client_random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if client_random_id == 0 {
        return Err(MtprotoError::Message(
            "checklist send requires a persisted random id".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_checklist_with_options(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &spec,
                    reply_to_msg_id,
                    top_msg_id,
                    client_random_id,
                    &options,
                )
            })
        })?;
        let session_id = crate::updates::stage_outgoing_result(
            &client,
            generation,
            client_random_id,
            result.clone(),
        )?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn send_poll_with_options(
    handle: u64,
    chat_id: i64,
    spec: crate::PollSendSpec,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    client_random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if client_random_id == 0 {
        return Err(MtprotoError::Message(
            "poll send requires a persisted random id".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_poll_with_options(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &spec,
                    reply_to_msg_id,
                    top_msg_id,
                    client_random_id,
                    &options,
                )
            })
        })?;
        let session_id = crate::updates::stage_outgoing_result(
            &client,
            generation,
            client_random_id,
            result.clone(),
        )?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn send_dice_with_options(
    handle: u64,
    chat_id: i64,
    emoticon: String,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    client_random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if client_random_id == 0 {
        return Err(MtprotoError::Message(
            "dice send requires a persisted random id".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::send_dice_with_options(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    &emoticon,
                    reply_to_msg_id,
                    top_msg_id,
                    client_random_id,
                    &options,
                )
            })
        })?;
        let session_id = crate::updates::stage_outgoing_result(
            &client,
            generation,
            client_random_id,
            result.clone(),
        )?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn send_text_message_with_options(
    handle: u64,
    chat_id: i64,
    text: String,
    reply_to_msg_id: i32,
    entities_json: Option<String>,
    top_msg_id: i32,
    webpage_url: Option<String>,
    client_random_id: i64,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    send_with_persisted_receipt(handle, client_random_id, |state| {
        crate::message_ops::send_text_with_options(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            &text,
            reply_to_msg_id,
            entities_json.as_deref(),
            top_msg_id,
            webpage_url.as_deref(),
            client_random_id,
            &options,
        )
    })
}

pub(crate) fn send_with_persisted_receipt(
    handle: u64,
    client_random_id: i64,
    mut send: impl FnMut(&mut ClientState) -> Result<crate::OutgoingMessageResult, MtprotoError>,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    let client = get_client(handle)?;
    if client_random_id == 0 {
        return Err(MtprotoError::Message(
            "send options require a persisted random id".into(),
        ));
    }
    let (result, session_id) = with_interactive_client_mut(handle, |state| {
        let generation = state.journal.account_generation;
        if !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| send(state))
        })?;
        let session_id = crate::updates::stage_outgoing_result(
            &client,
            generation,
            client_random_id,
            result.clone(),
        )?;
        Ok((result, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(result)
}

pub fn upload_batches(
    staging: &mut UploadStaging,
    width: usize,
    mut accept: impl FnMut(&mono_proto_messages::upload_rpc::UploadBatch) -> Result<(), MtprotoError>,
) -> Result<(), MtprotoError> {
    while let Some(batch) = staging.next_batch(width) {
        accept(&batch?)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct UploadOwner {
    generation: i64,
    session_id: i64,
}

fn check_upload_owner(client: &Client, owner: UploadOwner) -> Result<(), MtprotoError> {
    let data = client.data.lock();
    if data.journal.account_generation != owner.generation
        || !session_lease_valid(&data, owner.session_id)
    {
        return Err(expired_session_lease());
    }
    Ok(())
}

pub fn save_items(
    client: &Arc<Client>,
    api_id: i32,
    items: &[crate::UploadItemDto],
) -> Result<Vec<UploadStaging>, MtprotoError> {
    save_items_staged(client, items, None, None, |snapshot, staging, check| {
        mono_proto_messages::upload_rpc::save_streaming(snapshot, api_id, staging, check)
    })
}

pub fn save_items_with(
    client: &Arc<Client>,
    api_id: i32,
    items: &[crate::UploadItemDto],
    accept: impl FnMut(
        &mut mono_proto_session::Snapshot,
        &mono_proto_messages::upload_rpc::UploadBatch,
    ) -> Result<(), MtprotoError>,
) -> Result<Vec<UploadStaging>, MtprotoError> {
    save_items_with_owner(client, api_id, items, None, accept)
}

fn save_items_with_owner(
    client: &Arc<Client>,
    _api_id: i32,
    items: &[crate::UploadItemDto],
    expected_owner: Option<UploadOwner>,
    mut accept: impl FnMut(
        &mut mono_proto_session::Snapshot,
        &mono_proto_messages::upload_rpc::UploadBatch,
    ) -> Result<(), MtprotoError>,
) -> Result<Vec<UploadStaging>, MtprotoError> {
    save_items_staged(
        client,
        items,
        expected_owner,
        None,
        |snapshot, staging, check| {
            let width = staging.in_flight();
            upload_batches(staging, width, |batch| {
                check()?;
                accept(snapshot, batch)
            })
        },
    )
}

fn save_items_staged(
    client: &Arc<Client>,
    items: &[crate::UploadItemDto],
    expected_owner: Option<UploadOwner>,
    parallel_api_id: Option<i32>,
    accept: impl FnMut(
        &mut mono_proto_session::Snapshot,
        &mut UploadStaging,
        &mut dyn FnMut() -> Result<(), MtprotoError>,
    ) -> Result<(), MtprotoError>,
) -> Result<Vec<UploadStaging>, MtprotoError> {
    let _policy = mono_proto_runtime::transfer_policy::bind(Arc::clone(&client.policy));
    let (home, pfs, upload_owner) = {
        let _gate = client.main_gate.acquire(scheduler::current_class())?;
        let mut main = lock_request_lane(&client.main, "lane_wait.upload_home")?;
        if let Some(owner) = expected_owner {
            check_upload_owner(client, owner)?;
        }
        crate::bind_temp::ensure_main_temp(client, &mut main, false)?;
        if let Some(owner) = expected_owner {
            check_upload_owner(client, owner)?;
        }
        let data = client.data.lock();
        let upload_owner = UploadOwner {
            generation: data.journal.account_generation,
            session_id: data.home_session_id,
        };
        if !session_lease_valid(&data, upload_owner.session_id) {
            return Err(expired_session_lease());
        }
        (
            main.snapshot.clone(),
            main.temp_expires_at != 0 || main.perm_key.is_some(),
            upload_owner,
        )
    };
    crate::media_support::check_transfer_flood(
        home.dc_id,
        crate::media_support::TransferClass::Upload,
    )?;
    if let Some(api_id) = parallel_api_id.filter(|_| pfs && items.len() > 1) {
        use mono_proto_runtime::{request_control, rpc};

        let request = request_control::current_id();
        let timeout = rpc::rpc_timeout_secs();
        let class = scheduler::current_class();
        let run = |items: &[crate::UploadItemDto], stopped: &dyn Fn() -> bool| {
            let _policy = mono_proto_runtime::transfer_policy::bind(Arc::clone(&client.policy));
            request_control::with_shared_binding(request, || {
                rpc::with_rpc_timeout_secs(timeout, || {
                    scheduler::with_class(class, || {
                        save_items_on_lane(
                            client,
                            items,
                            &home,
                            true,
                            upload_owner,
                            stopped,
                            |snapshot, staging, check| {
                                staging.limit_in_flight(
                                    mono_proto_messages::upload_rpc::MAX_PARTS_IN_FLIGHT / 2,
                                );
                                mono_proto_messages::upload_rpc::save_streaming(
                                    snapshot, api_id, staging, check,
                                )
                            },
                        )
                    })
                })
            })
        };
        return stage_album_pair(items, run);
    }
    save_items_on_lane(client, items, &home, pfs, upload_owner, &|| false, accept)
}

fn stage_album_pair<T: Sync, U: Send>(
    items: &[T],
    stage: impl Fn(&[T], &dyn Fn() -> bool) -> Result<Vec<U>, MtprotoError> + Sync,
) -> Result<Vec<U>, MtprotoError> {
    use std::sync::atomic::{AtomicU8, Ordering};

    let failure = AtomicU8::new(0);
    let (first, second) = items.split_at(items.len().div_ceil(2));
    let run = |items: &[T], lane| {
        let result = stage(items, &|| failure.load(Ordering::Acquire) != 0);
        if result.is_err() {
            let _ = failure.compare_exchange(0, lane, Ordering::AcqRel, Ordering::Acquire);
        }
        result
    };
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .spawn_scoped(scope, || run(second, 2))
            .map_err(|error| MtprotoError::Message(format!("album staging worker: {error}")))?;
        let first = run(first, 1);
        let second = worker
            .join()
            .map_err(|_| MtprotoError::Message("album staging worker panicked".into()))?;
        if failure.load(Ordering::Acquire) == 2 {
            return second;
        }
        let mut staged = first?;
        staged.extend(second?);
        Ok(staged)
    })
}

fn save_items_on_lane(
    client: &Arc<Client>,
    items: &[crate::UploadItemDto],
    home: &mono_proto_session::Snapshot,
    pfs: bool,
    upload_owner: UploadOwner,
    stopped: &dyn Fn() -> bool,
    mut accept: impl FnMut(
        &mut mono_proto_session::Snapshot,
        &mut UploadStaging,
        &mut dyn FnMut() -> Result<(), MtprotoError>,
    ) -> Result<(), MtprotoError>,
) -> Result<Vec<UploadStaging>, MtprotoError> {
    let owner = upload_owner.session_id;
    let check = || {
        if stopped() {
            return Err(MtprotoError::Message("album staging stopped".into()));
        }
        check_upload_owner(client, upload_owner)
    };
    let mut io = crate::lanes::lock_upload_lane_checked(client, pfs, check)?;
    check()?;
    crate::bind_temp::ensure_main_temp(client, &mut io, pfs)?;
    check()?;
    if pfs && (io.temp_expires_at == 0 || io.perm_key.is_none()) {
        return Err(expired_session_lease());
    }
    if io.temp_expires_at == 0
        && io.perm_key.is_none()
        && sync_upload_snapshot(&mut io.snapshot, home)
    {
        io.transport = None;
    }
    let mut transport = io.transport.take();
    let saved = scheduler::with_class(scheduler::RequestClass::InteractiveMedia, || {
        with_client_transport(client, &mut transport, || {
            let mut out = Vec::with_capacity(items.len());
            let mut measured = client
                .policy
                .upload_rtt
                .lock()
                .is_some_and(|(dc, at, _)| dc == home.dc_id && at.elapsed().as_secs() < 60);
            for item in items {
                check()?;
                let rtt = client
                    .policy
                    .upload_rtt
                    .lock()
                    .filter(|(dc, at, _)| *dc == home.dc_id && at.elapsed().as_secs() < 60)
                    .map(|(_, _, rtt)| rtt);
                let mut staging =
                    mono_proto_messages::upload_rpc::open_staging_with_rtt(item, rtt)?;
                let dc_id = io.snapshot.dc_id;
                let measure = !measured && staging.has_large_part();
                let result = accept(&mut io.snapshot, &mut staging, &mut || {
                    check()?;
                    crate::media_support::check_transfer_flood(
                        dc_id,
                        crate::media_support::TransferClass::Upload,
                    )
                });
                if result.is_ok() && measure {
                    measured = true;
                    if let Ok(Some(rtt)) =
                        mono_proto_runtime::rpc::ping_existing_rtt(&mut io.snapshot)
                    {
                        *client.policy.upload_rtt.lock() =
                            Some((dc_id, std::time::Instant::now(), rtt));
                    }
                }
                if let Err(error) = &result {
                    crate::media_support::note_transfer_flood(
                        dc_id,
                        crate::media_support::TransferClass::Upload,
                        error,
                    );
                }
                result?;
                out.push(staging);
            }
            Ok(out)
        })
    });
    let temporary = saved
        .as_ref()
        .err()
        .is_some_and(|error| expire_temporary_lane(client, &mut io, error));
    io.transport = if saved.is_ok() { transport } else { None };
    drop(io);
    if !temporary
        && saved
            .as_ref()
            .err()
            .is_some_and(|error| mark_lane_session_dead(client, owner, error))
    {
        let _ = persist_updates_data(client, owner);
    }
    schedule_file_cleanup(client);
    if temporary {
        Err(temporary_key_retry_error())
    } else {
        saved
    }
}

pub fn send_uploaded_metadata<T>(
    handle: u64,
    chat_id: i64,
    staging: &[UploadStaging],
    send: impl Fn(&mut ClientState, &[UploadStaging]) -> Result<T, MtprotoError>,
) -> Result<T, MtprotoError> {
    with_interactive_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(300, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    scheduler::with_class(scheduler::RequestClass::InteractiveRead, || {
                        send(state, staging)
                    })
                })
            })
        })
    })
}

fn replacement_source(
    state: &mut ClientState,
    chat_id: i64,
    message_id: i32,
    expected_key: Option<&str>,
    item: &crate::UploadItemDto,
) -> Result<
    (
        crate::MessageDto,
        crate::media_support::MediaIndex,
        bool,
        Option<i32>,
        bool,
    ),
    MtprotoError,
> {
    use mono_proto::latest::api::{Message, MessageMedia};
    let rows = mono_proto_messages::dialogs::fetch_message(
        &mut state.snapshot,
        state.api_id,
        &state.peers,
        chat_id,
        message_id,
    )?;
    let mut rows = mono_proto_types::peers::vector_boxed_items(&rows);
    let Some(current @ Message::Message(message)) = rows.next() else {
        return Err(MtprotoError::Message(
            "replacement message unavailable".into(),
        ));
    };
    if rows.next().is_some()
        || message.id != message_id
        || message.out.is_none()
        || mono_proto_types::peers::peer_chat_id(&message.peer_id) != chat_id
    {
        return Err(MtprotoError::Message(
            "owned replacement message required".into(),
        ));
    }
    let mut index = state.media.clone();
    let dto = mono_proto_messages::dialogs::message_to_dto(current, &mut index)
        .ok_or_else(|| MtprotoError::Message("replacement message unavailable".into()))?;
    if dto.media_kind.as_deref() != Some(item.kind.as_str())
        || dto.media_cache_key.is_none()
        || expected_key.is_some_and(|key| dto.media_cache_key.as_deref() != Some(key))
    {
        return Err(MtprotoError::Message("replacement media changed".into()));
    }
    let (spoiler, ttl) = match message.media.as_deref() {
        Some(MessageMedia::MessageMediaPhoto(media)) => {
            (media.spoiler.is_some(), media.ttl_seconds)
        }
        Some(MessageMedia::MessageMediaDocument(media)) => {
            (media.spoiler.is_some(), media.ttl_seconds)
        }
        _ => {
            return Err(MtprotoError::Message(
                "unsupported replacement media".into(),
            ));
        }
    };
    Ok((
        dto,
        index.into_owned(),
        spoiler,
        ttl,
        message.invert_media.is_some(),
    ))
}

pub fn replace_uploaded_media(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    expected_key: String,
    item: crate::UploadItemDto,
) -> Result<crate::MessageDto, MtprotoError> {
    if message_id <= 0
        || expected_key.is_empty()
        || !matches!(item.kind.as_str(), "photo" | "video" | "document")
        || !item.caption.is_empty()
        || item.entities_json.is_some()
    {
        return Err(MtprotoError::Message("invalid media replacement".into()));
    }
    let client = get_client(handle)?;
    let (owner, api_id) = {
        let data = client.data.lock();
        if !session_lease_valid(&data, data.home_session_id) || !data.journal.admission_open() {
            return Err(expired_session_lease());
        }
        (
            UploadOwner {
                generation: data.journal.account_generation,
                session_id: data.home_session_id,
            },
            data.api_id,
        )
    };
    with_interactive_client_mut(handle, |state| {
        check_upload_owner(&client, owner)?;
        mono_proto_runtime::rpc::with_rpc_timeout_secs(30, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    check_upload_owner(&client, owner)?;
                    replacement_source(state, chat_id, message_id, Some(&expected_key), &item)
                        .map(|_| ())
                })
            })
        })
    })?;
    let staging = save_items_with_owner(
        &client,
        api_id,
        std::slice::from_ref(&item),
        Some(owner),
        |snapshot, batch| mono_proto_messages::upload_rpc::save_batch(snapshot, api_id, batch),
    )?;
    with_interactive_client_mut(handle, |state| {
        check_upload_owner(&client, owner)?;
        mono_proto_runtime::rpc::with_rpc_timeout_secs(30, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    check_upload_owner(&client, owner)?;
                    let (original, _, spoiler, ttl, invert_media) =
                        replacement_source(state, chat_id, message_id, Some(&expected_key), &item)?;
                    if !state.journal.admission_open() {
                        return Err(MtprotoError::Message(
                            "replacement journal requires acknowledgment".into(),
                        ));
                    }
                    let request = mono_proto_messages::upload_rpc::replacement_media_request(
                        &state.peers,
                        chat_id,
                        message_id,
                        &item.kind,
                        &item,
                        mono_proto_messages::upload_rpc::staged_input_file(&item, &staging[0]),
                        spoiler,
                        ttl,
                        invert_media,
                    )?;
                    let response: mono_proto::latest::api::Updates =
                        mono_proto_runtime::api_invoke::invoke_api(
                            &mut state.snapshot,
                            state.api_id,
                            request,
                        )?;
                    check_upload_owner(&client, owner)?;
                    super::management::cache_response_peers(state, &response);
                    super::management::enqueue_response(state.snapshot.dc_id, &response)?;
                    let (edited, index, _, _, _) =
                        replacement_source(state, chat_id, message_id, None, &item)?;
                    check_upload_owner(&client, owner)?;
                    if edited.grouped_id != original.grouped_id {
                        return Err(MtprotoError::Message(
                            "replacement album identity changed".into(),
                        ));
                    }
                    state.media = index.into();
                    Ok(edited)
                })
            })
        })
    })
}

pub fn send_photo_message(
    handle: u64,
    chat_id: i64,
    path: String,
    caption: String,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<String>,
) -> Result<MessageDto, MtprotoError> {
    let filename = std::path::Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("photo.jpg")
        .to_string();
    let item = crate::UploadItemDto {
        path,
        kind: "photo".into(),
        mime_type: String::new(),
        file_name: filename,
        caption,
        entities_json: entities_json.clone(),
        duration: 0,
        width: 0,
        height: 0,
        random_id: 0,
        spoiler: false,
        ttl_seconds: None,
    };
    let client = get_client(handle)?;
    let api_id = client.data.lock().api_id;
    let staging = save_items(&client, api_id, std::slice::from_ref(&item))?;
    send_uploaded_metadata(handle, chat_id, &staging, |state, staging| {
        mono_proto_messages::upload_rpc::send_uploaded(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            &item,
            mono_proto_messages::upload_rpc::staged_input_file(&item, &staging[0]),
            reply_to_msg_id,
            top_msg_id,
            entities_json.as_deref(),
        )
    })
}

pub fn send_uploaded_media(
    handle: u64,
    chat_id: i64,
    item: crate::UploadItemDto,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<String>,
) -> Result<MessageDto, MtprotoError> {
    let client = get_client(handle)?;
    let api_id = client.data.lock().api_id;
    let staging = save_items(&client, api_id, std::slice::from_ref(&item))?;
    send_uploaded_metadata(handle, chat_id, &staging, |state, staging| {
        mono_proto_messages::upload_rpc::send_uploaded(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            &item,
            mono_proto_messages::upload_rpc::staged_input_file(&item, &staging[0]),
            reply_to_msg_id,
            top_msg_id,
            entities_json.as_deref(),
        )
    })
}

pub fn send_recorded_voice(
    handle: u64,
    chat_id: i64,
    item: crate::UploadItemDto,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    waveform: &[u8],
) -> Result<MessageDto, MtprotoError> {
    send_recorded_voice_with_activity(
        handle,
        chat_id,
        item,
        reply_to_msg_id,
        top_msg_id,
        waveform,
        false,
    )
}

pub fn send_recorded_voice_with_activity(
    handle: u64,
    chat_id: i64,
    item: crate::UploadItemDto,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    waveform: &[u8],
    announce: bool,
) -> Result<MessageDto, MtprotoError> {
    let client = get_client(handle)?;
    let api_id = client.data.lock().api_id;
    let mut activity =
        UploadActivity::new(&client, api_id, chat_id, top_msg_id, &item.kind, announce);
    let items = std::slice::from_ref(&item);
    let staging = if activity.action.is_some() {
        save_items_staged(&client, items, None, None, |snapshot, staging, check| {
            mono_proto_messages::upload_rpc::save_streaming_with_progress(
                snapshot,
                api_id,
                staging,
                check,
                Some(&mut activity),
            )
        })?
    } else {
        save_items_with(&client, api_id, items, |snapshot, batch| {
            mono_proto_messages::upload_rpc::save_batch(snapshot, api_id, batch)
        })?
    };
    send_uploaded_metadata(handle, chat_id, &staging, |state, staging| {
        match mono_proto_messages::upload_rpc::send_uploaded_with_waveform(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            &item,
            mono_proto_messages::upload_rpc::staged_input_file(&item, &staging[0]),
            reply_to_msg_id,
            top_msg_id,
            None,
            &crate::SendOptions::default(),
            Some(waveform),
        )? {
            crate::OutgoingMessageResult::Sent { message } => Ok(message),
            _ => Err(MtprotoError::Message(
                "unexpected scheduled voice message".into(),
            )),
        }
    })
}

pub fn send_uploaded_album(
    handle: u64,
    chat_id: i64,
    items: Vec<crate::UploadItemDto>,
    reply_to_msg_id: i32,
    top_msg_id: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    let client = get_client(handle)?;
    let api_id = client.data.lock().api_id;
    let staging = save_items(&client, api_id, &items)?;
    send_uploaded_metadata(handle, chat_id, &staging, |state, staging| {
        let inputs: Vec<_> = items
            .iter()
            .zip(staging)
            .map(|(item, staged)| mono_proto_messages::upload_rpc::staged_input_file(item, staged))
            .collect();
        mono_proto_messages::upload_rpc::send_album(
            &mut state.snapshot,
            state.api_id,
            &state.peers,
            &mut state.media,
            chat_id,
            &items,
            &inputs,
            reply_to_msg_id,
            top_msg_id,
        )
    })
}

pub fn send_uploaded_media_with_options(
    handle: u64,
    chat_id: i64,
    item: crate::UploadItemDto,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<String>,
    options: crate::SendOptions,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    send_uploaded_media_with_activity(
        handle,
        chat_id,
        item,
        reply_to_msg_id,
        top_msg_id,
        entities_json,
        options,
        false,
    )
}

pub fn send_uploaded_media_with_activity(
    handle: u64,
    chat_id: i64,
    mut item: crate::UploadItemDto,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    entities_json: Option<String>,
    options: crate::SendOptions,
    announce: bool,
) -> Result<crate::OutgoingMessageResult, MtprotoError> {
    if entities_json.is_some() {
        item.entities_json = entities_json;
    }
    send_uploads_with_options(
        handle,
        chat_id,
        vec![item],
        reply_to_msg_id,
        top_msg_id,
        options,
        false,
        announce,
    )?
    .pop()
    .ok_or_else(|| MtprotoError::Message("upload result missing".into()))
}

pub fn send_uploaded_album_with_options(
    handle: u64,
    chat_id: i64,
    items: Vec<crate::UploadItemDto>,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    options: crate::SendOptions,
) -> Result<Vec<crate::OutgoingMessageResult>, MtprotoError> {
    send_uploads_with_options(
        handle,
        chat_id,
        items,
        reply_to_msg_id,
        top_msg_id,
        options,
        true,
        false,
    )
}

fn send_uploads_with_options(
    handle: u64,
    chat_id: i64,
    items: Vec<crate::UploadItemDto>,
    reply_to_msg_id: i32,
    top_msg_id: i32,
    options: crate::SendOptions,
    album: bool,
    announce: bool,
) -> Result<Vec<crate::OutgoingMessageResult>, MtprotoError> {
    let ids = items
        .iter()
        .map(|item| item.random_id)
        .collect::<std::collections::HashSet<_>>();
    if items.is_empty()
        || items.len() > 10
        || ids.len() != items.len()
        || ids.contains(&0)
        || (!album && items.len() != 1)
    {
        return Err(MtprotoError::Message(
            "upload options require distinct persisted random ids".into(),
        ));
    }
    for item in &items {
        options.validate(item.random_id)?;
        if !matches!(item.kind.as_str(), "photo" | "video" | "document") {
            return Err(MtprotoError::Message("unsupported upload kind".into()));
        }
    }
    if album {
        mono_proto_messages::upload_rpc::validate_album(
            &items
                .iter()
                .map(|item| item.kind.as_str())
                .collect::<Vec<_>>(),
        )?;
    }
    let client = get_client(handle)?;
    let (owner, api_id) = {
        let data = client.data.lock();
        if !session_lease_valid(&data, data.home_session_id) {
            return Err(expired_session_lease());
        }
        if !data.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing receipt journal requires acknowledgment".into(),
            ));
        }
        for item in &items {
            crate::message_ops::input_entities_from_json(
                item.entities_json.as_deref(),
                &data.peers,
            )?;
        }
        (
            UploadOwner {
                generation: data.journal.account_generation,
                session_id: data.home_session_id,
            },
            data.api_id,
        )
    };
    let mut activity = UploadActivity::new(
        &client,
        api_id,
        chat_id,
        top_msg_id,
        &items[0].kind,
        announce,
    );
    let staging = if !album && activity.action.is_some() {
        save_items_staged(
            &client,
            &items,
            Some(owner),
            None,
            |snapshot, staging, check| {
                mono_proto_messages::upload_rpc::save_streaming_with_progress(
                    snapshot,
                    api_id,
                    staging,
                    check,
                    Some(&mut activity),
                )
            },
        )?
    } else {
        save_items_staged(
            &client,
            &items,
            Some(owner),
            album.then_some(api_id),
            |snapshot, staging, check| {
                mono_proto_messages::upload_rpc::save_streaming(snapshot, api_id, staging, check)
            },
        )?
    };
    let (results, session_id) = with_interactive_client_mut(handle, |state| {
        check_upload_owner(&client, owner)?;
        if state.journal.account_generation != owner.generation || !state.journal.admission_open() {
            return Err(MtprotoError::Message(
                "outgoing upload ownership changed".into(),
            ));
        }
        let results = mono_proto_runtime::rpc::with_rpc_timeout_secs(300, || {
            call_with_migrate(state, |state| {
                check_upload_owner(&client, owner)?;
                with_peer_refresh(state, chat_id, |state| {
                    check_upload_owner(&client, owner)?;
                    scheduler::with_class(scheduler::RequestClass::InteractiveRead, || {
                        let inputs = items
                            .iter()
                            .zip(&staging)
                            .map(|(item, staged)| {
                                mono_proto_messages::upload_rpc::staged_input_file(item, staged)
                            })
                            .collect::<Vec<_>>();
                        if album {
                            mono_proto_messages::upload_rpc::send_album_with_options(
                                &mut state.snapshot,
                                state.api_id,
                                &state.peers,
                                &mut state.media,
                                chat_id,
                                &items,
                                &inputs,
                                reply_to_msg_id,
                                top_msg_id,
                                &options,
                            )
                        } else {
                            mono_proto_messages::upload_rpc::send_uploaded_with_options(
                                &mut state.snapshot,
                                state.api_id,
                                &state.peers,
                                &mut state.media,
                                chat_id,
                                &items[0],
                                inputs[0].clone(),
                                reply_to_msg_id,
                                top_msg_id,
                                items[0].entities_json.as_deref(),
                                &options,
                            )
                            .map(|result| vec![result])
                        }
                    })
                })
            })
        })?;
        if results.len() != items.len() {
            return Err(MtprotoError::Message(
                "upload receipt count mismatch".into(),
            ));
        }
        check_upload_owner(&client, owner)?;
        let receipts = items
            .iter()
            .zip(&results)
            .map(|(item, result)| (item.random_id, result.clone()))
            .collect();
        let session_id =
            crate::updates::stage_outgoing_results(&client, owner.generation, receipts)?;
        Ok((results, session_id))
    })?;
    super::persist::persist_journal_sync(&client, session_id)?;
    Ok(results)
}

pub fn forward_messages(
    handle: u64,
    from_chat_id: i64,
    message_ids: Vec<i32>,
    to_chat_id: i64,
    drop_author: bool,
    drop_media_captions: bool,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        let sent = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::forward_messages(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    from_chat_id,
                    message_ids.clone(),
                    to_chat_id,
                    drop_author,
                    drop_media_captions,
                )
            })
        })?;
        Ok(sent)
    })
}

pub fn edit_text_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    text: String,
    entities_json: Option<String>,
) -> Result<MessageDto, MtprotoError> {
    with_client_mut(handle, |state| {
        let sent = mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::edit_text(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    &mut state.media,
                    chat_id,
                    message_id,
                    &text,
                    entities_json.as_deref(),
                )
            })
        })?;
        Ok(sent)
    })
}

pub fn delete_message(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    revoke: bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::delete_message(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    revoke,
                )
            })
        })?;
        Ok(())
    })
}

pub fn delete_messages(
    handle: u64,
    chat_id: i64,
    message_ids: Vec<i32>,
    revoke: bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(15, || {
            call_with_migrate(state, |state| {
                crate::message_ops::delete_messages(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_ids.clone(),
                    revoke,
                )
            })
        })
    })
}

pub fn read_history(handle: u64, chat_id: i64, max_id: i32) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::read_history(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    max_id,
                )
            })
        })?;
        Ok(())
    })
}

pub fn read_message_contents(
    handle: u64,
    chat_id: i64,
    message_ids: Vec<i32>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::read_message_contents(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_ids.clone(),
                )
            })
        })?;
        Ok(())
    })
}

pub fn mark_dialog_unread(handle: u64, chat_id: i64, unread: bool) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::mark_dialog_unread(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    unread,
                )
            })
        })?;
        Ok(())
    })
}

pub fn get_unread_mentions(
    handle: u64,
    chat_id: i64,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    top_msg_id: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        let user_id = state.user_id;
        let messages = mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    crate::message_ops::get_unread_mentions(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        offset_id,
                        add_offset,
                        limit,
                        top_msg_id,
                        user_id,
                    )
                })
            })
        })?;
        Ok(messages)
    })
}

pub fn read_mentions(handle: u64, chat_id: i64, top_msg_id: i32) -> Result<(), MtprotoError> {
    read_mentions_page(handle, chat_id, top_msg_id).map(|_| ())
}

pub fn read_mentions_page(
    handle: u64,
    chat_id: i64,
    top_msg_id: i32,
) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::read_mentions_page(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    top_msg_id,
                )
            })
        })
    })
}

pub fn get_unread_reactions(
    handle: u64,
    chat_id: i64,
    offset_id: i32,
    add_offset: i32,
    limit: i32,
    top_msg_id: i32,
) -> Result<Vec<MessageDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        let user_id = state.user_id;
        let messages = mono_proto_runtime::rpc::with_rpc_timeout_secs(20, || {
            call_with_migrate(state, |state| {
                with_peer_refresh(state, chat_id, |state| {
                    crate::message_ops::get_unread_reactions(
                        &mut state.snapshot,
                        state.api_id,
                        &mut state.peers,
                        &mut state.media,
                        chat_id,
                        offset_id,
                        add_offset,
                        limit,
                        top_msg_id,
                        user_id,
                    )
                })
            })
        })?;
        Ok(messages)
    })
}

pub fn read_reactions(handle: u64, chat_id: i64, top_msg_id: i32) -> Result<(), MtprotoError> {
    read_reactions_page(handle, chat_id, top_msg_id).map(|_| ())
}

pub fn read_reactions_page(
    handle: u64,
    chat_id: i64,
    top_msg_id: i32,
) -> Result<bool, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::read_reactions_page(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    top_msg_id,
                )
            })
        })
    })
}

pub fn read_discussion(
    handle: u64,
    chat_id: i64,
    msg_id: i32,
    read_max_id: i32,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            with_peer_refresh(state, chat_id, |state| {
                crate::message_ops::read_discussion(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    msg_id,
                    read_max_id,
                )
            })
        })?;
        Ok(())
    })
}

pub fn update_status(handle: u64, offline: bool) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::profile::update_status(&mut state.snapshot, state.api_id, offline)
        })
    })
}

pub fn register_device(
    handle: u64,
    token_type: i32,
    token: String,
    secret: Vec<u8>,
    no_muted: bool,
    app_sandbox: bool,
    other_uids: Vec<i64>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::register_device(
                &mut state.snapshot,
                state.api_id,
                token_type,
                token.clone(),
                secret.clone(),
                no_muted,
                app_sandbox,
                other_uids.clone(),
            )
        })
    })
}

pub fn unregister_device(
    handle: u64,
    token_type: i32,
    token: String,
    other_uids: Vec<i64>,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::unregister_device(
                &mut state.snapshot,
                state.api_id,
                token_type,
                token.clone(),
                other_uids.clone(),
            )
        })
    })
}

/// Fetch body-free notification metadata for one exact peer. `None` is not
/// eligibility evidence; an inherited mute still requires a fresh class default.
pub fn get_notification_dialog(
    handle: u64,
    chat_id: i64,
) -> Result<Option<crate::NotificationDialog>, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                mono_proto_messages::notifications::get_notification_dialog(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                )
            })
        })
    })
}

pub fn get_notify_settings(
    handle: u64,
    peer_kind: String,
    chat_id: i64,
) -> Result<NotifySettingsDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::get_notify_settings(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                peer_kind.clone(),
                chat_id,
            )
        })
    })
}

/// Fetch a class default for the catalog on a bounded read lane.
pub fn get_dialog_mute_default(handle: u64, peer_kind: &str) -> Result<i32, MtprotoError> {
    get_notification_class_settings(handle, peer_kind).map(|settings| settings.mute_until)
}

pub fn get_notification_class_settings(
    handle: u64,
    peer_kind: &str,
) -> Result<NotifySettingsDto, MtprotoError> {
    if !matches!(peer_kind, "users" | "chats" | "broadcasts") {
        return Err(MtprotoError::Message("Invalid notification class".into()));
    }
    get_notification_settings_on_read_lane(handle, peer_kind, 0)
}

pub fn get_dialog_notification_previews(
    handle: u64,
    chat_id: i64,
) -> Result<Option<bool>, MtprotoError> {
    get_notification_settings_on_read_lane(handle, "peer", chat_id)
        .map(|settings| settings.show_previews)
}

fn get_notification_settings_on_read_lane(
    handle: u64,
    peer_kind: &str,
    chat_id: i64,
) -> Result<NotifySettingsDto, MtprotoError> {
    with_read_lane(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(4, || {
            call_with_migrate(state, |state| {
                mono_proto_messages::notifications::get_notify_settings(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    peer_kind.to_owned(),
                    chat_id,
                )
            })
        })
    })
}

pub fn set_dialog_notification_previews(
    handle: u64,
    chat_id: i64,
    show_previews: Option<bool>,
    is_current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    mono_proto_runtime::rpc::with_rpc_timeout_secs(4, || {
        with_client_mut(handle, |state| {
            call_with_migrate(state, |state| {
                mono_proto_messages::notifications::set_dialog_notification_previews(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    show_previews,
                    &is_current,
                )
            })
        })
    })
}

pub fn update_notify_settings(
    handle: u64,
    peer_kind: String,
    chat_id: i64,
    show_previews: Option<bool>,
    silent: bool,
    mute_until: i32,
    stories_muted: bool,
    sound: String,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::update_notify_settings(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                peer_kind.clone(),
                chat_id,
                show_previews,
                silent,
                mute_until,
                stories_muted,
                sound.clone(),
            )
        })
    })
}

pub fn set_dialog_mute(
    handle: u64,
    chat_id: i64,
    mute_until: impl Into<Option<i32>>,
    is_current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    set_notify_mute(handle, "peer", chat_id, mute_until.into(), is_current)
}

pub fn set_dialog_mute_default(
    handle: u64,
    peer_kind: &str,
    mute_until: i32,
    is_current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    if !matches!(peer_kind, "users" | "chats" | "broadcasts") {
        return Err(MtprotoError::Message("Invalid notification class".into()));
    }
    mono_proto_runtime::rpc::with_rpc_timeout_secs(4, || {
        set_notify_mute(handle, peer_kind, 0, Some(mute_until), is_current)
    })
}

fn set_notify_mute(
    handle: u64,
    peer_kind: &str,
    chat_id: i64,
    mute_until: Option<i32>,
    is_current: impl Fn() -> bool,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::set_notify_mute(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                peer_kind,
                chat_id,
                mute_until,
                &is_current,
            )
        })
    })
}

pub fn join_chat(handle: u64, chat_id: i64) -> Result<JoinChatDto, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| super::membership::join_chat(state, chat_id))
    })
}

pub fn block_user(handle: u64, chat_id: i64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| super::membership::block_user(state, chat_id))
    })
}

pub fn unblock_user(handle: u64, chat_id: i64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            super::membership::unblock_user(state, chat_id)
        })
    })
}

pub fn reset_notify_settings(handle: u64) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::reset_notify_settings(
                &mut state.snapshot,
                state.api_id,
            )
        })
    })
}

pub fn set_contact_joined_silent(handle: u64, silent: bool) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::set_contact_joined_silent(
                &mut state.snapshot,
                state.api_id,
                silent,
            )
        })
    })
}

pub fn get_notify_exceptions(
    handle: u64,
    compare_sound: bool,
) -> Result<Vec<NotifyExceptionDto>, MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            mono_proto_messages::notifications::get_notify_exceptions(
                &mut state.snapshot,
                state.api_id,
                compare_sound,
            )
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/upload_options_tests.rs"]
mod upload_options_tests;

pub fn set_typing(handle: u64, chat_id: i64, typing: bool) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            crate::message_ops::set_typing(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                chat_id,
                typing,
            )
        })
    })
}

pub use mono_proto_messages::messages::read::ChatActivity;

struct UploadActivity {
    api_id: i32,
    peer: i64,
    topic: i32,
    peers: mono_proto_types::collections::HashMap<i64, mono_proto_types::peers::CachedPeer>,
    action: Option<fn(i32) -> ChatActivity>,
    last_sent: Option<std::time::Instant>,
}

impl UploadActivity {
    fn new(
        client: &Client,
        api_id: i32,
        peer: i64,
        topic: i32,
        kind: &str,
        announce: bool,
    ) -> Self {
        let action: Option<fn(i32) -> ChatActivity> = if announce {
            match kind {
                "photo" => Some(ChatActivity::UploadPhoto),
                "video" => Some(ChatActivity::UploadVideo),
                "voice" => Some(ChatActivity::UploadVoice),
                "document" => Some(ChatActivity::UploadFile),
                _ => None,
            }
        } else {
            None
        };
        let mut peers = mono_proto_types::collections::HashMap::default();
        if action.is_some()
            && let Some(cached) = client.data.lock().peers.get(&peer)
        {
            peers.insert(peer, cached.clone());
        }
        Self {
            api_id,
            peer,
            topic,
            peers,
            action,
            last_sent: None,
        }
    }
}

impl mono_proto_messages::upload_rpc::UploadProgress for UploadActivity {
    fn refresh_due(&self) -> bool {
        self.action.is_some()
            && self
                .last_sent
                .is_none_or(|sent| sent.elapsed().as_secs() >= 4)
    }

    fn report(
        &mut self,
        snapshot: &mut mono_proto_session::Snapshot,
        offset: i32,
        parts_total: i32,
    ) {
        if !self.refresh_due() {
            return;
        }
        let Some(action) = self.action else {
            return;
        };
        self.last_sent = Some(std::time::Instant::now());
        let progress = (i64::from(offset) * 100 / i64::from(parts_total.max(1))) as i32;
        let result = mono_proto_runtime::rpc::with_rpc_timeout_secs(1, || {
            mono_proto_runtime::api_invoke::with_invoke_without_updates(|| {
                crate::message_ops::set_chat_activity(
                    snapshot,
                    self.api_id,
                    &self.peers,
                    self.peer,
                    self.topic,
                    action(progress),
                )
            })
        });
        if result.is_err() {
            self.action = None;
        }
    }
}

pub fn set_chat_activity(
    handle: u64,
    peer: i64,
    topic: i32,
    action: ChatActivity,
) -> Result<(), MtprotoError> {
    with_client_mut(handle, |state| {
        mono_proto_runtime::rpc::with_rpc_timeout_secs(1, || {
            crate::message_ops::set_chat_activity(
                &mut state.snapshot,
                state.api_id,
                &state.peers,
                peer,
                topic,
                action,
            )
        })
    })
}
