use crate::{HashMap, HashMapExt};

use mono_proto::latest::api::{
    InputPeer, InputPeerEmptyConstructor, Message, MessagesGetSavedDialogsRequest,
    MessagesGetSavedHistoryRequest, MessagesMessages, MessagesSavedDialogs, SavedDialog,
};
use mono_proto_session::Snapshot;

use super::history::{HistoryPageDto, history_page_from_response};
use super::peers::{cache_from_users_chats, index_users_chats, title_for_peer};
use crate::api_invoke;
use crate::media::MediaIndex;
use crate::peers::{self, CachedPeer, input_peer_from_cached, peer_chat_id, vector_boxed_items};
use crate::{DialogsCursorDto, MtprotoError, SavedDialogDto, SavedDialogsPageDto};

/// tdesktop Saved Messages sublist paging: first page 20, later pages 100.
pub const SAVED_DIALOGS_FIRST_PAGE: i32 = 20;
pub const SAVED_DIALOGS_PAGE: i32 = 100;

/// https://core.telegram.org/method/messages.getSavedDialogs
///
/// Pinned sublists are included (no `exclude_pinned`): unlike the main
/// dialog list there is no separate pinned request for saved dialogs, so
/// excluding them would hide them entirely. `parent_peer_id` is the
/// monoforum parent peer, `None` for the account's own Saved Messages.
#[allow(clippy::too_many_arguments)]
pub fn get_saved_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    parent_peer_id: Option<i64>,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    limit: i32,
) -> Result<SavedDialogsPageDto, MtprotoError> {
    let parent_peer = optional_input_peer(peers, parent_peer_id)?;
    let offset_peer = if offset_peer_id == 0 {
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {})
    } else {
        input_peer_from_cached(peers::require_usable_peer(peers, offset_peer_id)?)
    };
    let limit = limit.clamp(1, SAVED_DIALOGS_PAGE);
    let request = saved_dialogs_request(parent_peer, offset_date, offset_id, offset_peer, limit);
    let response: MessagesSavedDialogs = api_invoke::invoke_api(snapshot, api_id, request)?;
    page_from_saved_dialogs(response, peers, media_index, limit)
}

fn optional_input_peer(
    peers: &HashMap<i64, CachedPeer>,
    peer_id: Option<i64>,
) -> Result<Option<InputPeer>, MtprotoError> {
    peer_id
        .map(|id| peers::require_usable_peer(peers, id).map(input_peer_from_cached))
        .transpose()
}

pub fn saved_dialogs_request(
    parent_peer: Option<InputPeer>,
    offset_date: i32,
    offset_id: i32,
    offset_peer: InputPeer,
    limit: i32,
) -> MessagesGetSavedDialogsRequest {
    MessagesGetSavedDialogsRequest {
        flags: if parent_peer.is_some() {
            MessagesGetSavedDialogsRequest::PARENT_PEER_FLAG
        } else {
            0
        },
        exclude_pinned: None,
        parent_peer: parent_peer.map(Box::new),
        offset_date,
        offset_id,
        offset_peer: Box::new(offset_peer),
        limit: limit.clamp(1, SAVED_DIALOGS_PAGE),
        hash: 0,
    }
}

pub fn page_from_saved_dialogs(
    response: MessagesSavedDialogs,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    limit: i32,
) -> Result<SavedDialogsPageDto, MtprotoError> {
    let (count, dialogs, messages, chats, users, is_slice) = match response {
        MessagesSavedDialogs::MessagesSavedDialogs(page) => {
            let count = vector_boxed_items(&page.dialogs).count() as i32;
            (
                count,
                page.dialogs,
                page.messages,
                page.chats,
                page.users,
                false,
            )
        }
        MessagesSavedDialogs::MessagesSavedDialogsSlice(page) => (
            page.count,
            page.dialogs,
            page.messages,
            page.chats,
            page.users,
            true,
        ),
        MessagesSavedDialogs::MessagesSavedDialogsNotModified(page) => {
            return Ok(SavedDialogsPageDto {
                count: page.count,
                dialogs: Vec::new(),
                next_cursor: None,
                not_modified: true,
            });
        }
    };
    // Cache sublist peers so getSavedHistory can address them afterwards.
    cache_from_users_chats(
        peers,
        media_index,
        vector_boxed_items(&users).cloned(),
        vector_boxed_items(&chats).cloned(),
    );
    let (user_names, chat_meta) = index_users_chats(
        vector_boxed_items(&users).cloned(),
        vector_boxed_items(&chats).cloned(),
    );
    let mut previews = HashMap::new();
    let mut top_dates = HashMap::new();
    for msg in vector_boxed_items(&messages) {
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
    let dialogs: Vec<SavedDialogDto> = vector_boxed_items(&dialogs)
        .map(|dialog| {
            // Saved sublists and monoforum dialogs share the peer/top shape.
            let (peer, pinned, top_message, unread_count) = match dialog {
                SavedDialog::SavedDialog(dialog) => {
                    (&dialog.peer, dialog.pinned.is_some(), dialog.top_message, 0)
                }
                SavedDialog::MonoForumDialog(dialog) => {
                    (&dialog.peer, false, dialog.top_message, dialog.unread_count)
                }
            };
            let peer_id = peer_chat_id(peer);
            SavedDialogDto {
                peer_id,
                title: title_for_peer(peer, &user_names, &chat_meta)
                    .title
                    .to_string(),
                pinned,
                top_message,
                top_message_date: top_dates.get(&top_message).copied().unwrap_or(0),
                unread_count,
                last_message_preview: previews.get(&top_message).cloned(),
                avatar_cache_key: media_index
                    .get(&(peer_id, 0))
                    .map(|m| m.cache_key.clone()),
            }
        })
        .collect();
    // A short slice is the last page; a full one continues from its last
    // raw dialog, mirroring getDialogs cursor paging.
    let next_cursor = if is_slice && dialogs.len() as i32 >= limit.clamp(1, SAVED_DIALOGS_PAGE) {
        dialogs.last().map(|last| DialogsCursorDto {
            offset_date: last.top_message_date,
            offset_id: last.top_message,
            offset_peer_id: last.peer_id,
        })
    } else {
        None
    };
    Ok(SavedDialogsPageDto {
        count,
        dialogs,
        next_cursor,
        not_modified: false,
    })
}

/// https://core.telegram.org/method/messages.getSavedHistory
///
/// History of one Saved Messages sublist (`peer_id` from
/// [`get_saved_dialogs`]). Paging matches `messages.getHistory`:
/// `offset_id` + `add_offset`, limit clamped to 100.
#[allow(clippy::too_many_arguments)]
pub fn get_saved_history(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    parent_peer_id: Option<i64>,
    peer_id: i64,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
    user_id: Option<i64>,
) -> Result<HistoryPageDto, MtprotoError> {
    let parent_peer = optional_input_peer(peers, parent_peer_id)?;
    let peer = input_peer_from_cached(peers::require_usable_peer(peers, peer_id)?);
    let request =
        saved_history_request(parent_peer, peer, limit, offset_id, offset_date, add_offset);
    let response: MessagesMessages = api_invoke::invoke_api(snapshot, api_id, request)?;
    let partial = super::rich_rpc::partial_messages(&response);
    let mut page = history_page_from_response(response, peers, media_index)?;
    super::rich_rpc::fill_rich_text(
        snapshot,
        api_id,
        peers,
        user_id,
        &partial,
        &mut page.messages,
    );
    Ok(page)
}

pub fn saved_history_request(
    parent_peer: Option<InputPeer>,
    peer: InputPeer,
    limit: i32,
    offset_id: i32,
    offset_date: i32,
    add_offset: i32,
) -> MessagesGetSavedHistoryRequest {
    MessagesGetSavedHistoryRequest {
        flags: if parent_peer.is_some() {
            MessagesGetSavedHistoryRequest::PARENT_PEER_FLAG
        } else {
            0
        },
        parent_peer: parent_peer.map(Box::new),
        peer: Box::new(peer),
        offset_id,
        offset_date,
        add_offset,
        limit: limit.clamp(1, 100),
        max_id: 0,
        min_id: 0,
        hash: 0,
    }
}

use mono_proto::latest::api::{
    Bool, InputDialogPeer, InputDialogPeerConstructor, MessagesAffectedHistory,
    MessagesDeleteSavedHistoryRequest, MessagesGetPinnedSavedDialogsRequest,
    MessagesGetSavedDialogsByIdRequest, MessagesReorderPinnedSavedDialogsRequest,
    MessagesToggleSavedDialogPinRequest, True, TrueConstructor, Vector, VectorConstructor,
};

fn dialog_peer(peer: InputPeer) -> Box<InputDialogPeer> {
    Box::new(InputDialogPeer::InputDialogPeer(
        InputDialogPeerConstructor {
            peer: Box::new(peer),
        },
    ))
}

fn input_peer(peers: &HashMap<i64, CachedPeer>, peer_id: i64) -> Result<InputPeer, MtprotoError> {
    Ok(input_peer_from_cached(peers::require_usable_peer(
        peers, peer_id,
    )?))
}

/// `messages.getPinnedSavedDialogs`: pinned sublists in saved order.
pub fn get_pinned_saved_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
) -> Result<SavedDialogsPageDto, MtprotoError> {
    let response: MessagesSavedDialogs =
        api_invoke::invoke_api(snapshot, api_id, MessagesGetPinnedSavedDialogsRequest {})?;
    page_from_saved_dialogs(response, peers, media_index, SAVED_DIALOGS_PAGE)
}

/// `messages.getSavedDialogsByID`: refresh specific sublists (stale check
/// after deletions). At most 100 ids, as in tdesktop.
pub fn get_saved_dialogs_by_id(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    parent_peer_id: Option<i64>,
    peer_ids: &[i64],
) -> Result<SavedDialogsPageDto, MtprotoError> {
    if peer_ids.is_empty() || peer_ids.len() > 100 {
        return Err(MtprotoError::Message(
            "1..=100 saved dialog ids are required".into(),
        ));
    }
    let parent_peer = optional_input_peer(peers, parent_peer_id)?;
    let ids = peer_ids
        .iter()
        .map(|id| input_peer(peers, *id).map(Box::new))
        .collect::<Result<Vec<_>, _>>()?;
    let request = MessagesGetSavedDialogsByIdRequest {
        flags: if parent_peer.is_some() {
            MessagesGetSavedDialogsByIdRequest::PARENT_PEER_FLAG
        } else {
            0
        },
        parent_peer: parent_peer.map(Box::new),
        ids: Box::new(Vector::Vector(VectorConstructor {
            field_0: ids.len() as u32,
            field_1: ids,
        })),
    };
    let response: MessagesSavedDialogs = api_invoke::invoke_api(snapshot, api_id, request)?;
    page_from_saved_dialogs(response, peers, media_index, SAVED_DIALOGS_PAGE)
}

/// `messages.toggleSavedDialogPin`.
pub fn toggle_saved_dialog_pin(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    peer_id: i64,
    pinned: bool,
) -> Result<bool, MtprotoError> {
    let response: Bool = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesToggleSavedDialogPinRequest {
            flags: u32::from(pinned) * MessagesToggleSavedDialogPinRequest::PINNED_FLAG,
            pinned: pinned.then(|| Box::new(True::True(TrueConstructor {}))),
            peer: dialog_peer(input_peer(peers, peer_id)?),
        },
    )?;
    Ok(matches!(response, Bool::BoolTrue(_)))
}

/// `messages.reorderPinnedSavedDialogs` (drag-and-drop order).
pub fn reorder_pinned_saved_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    peer_ids: &[i64],
    force: bool,
) -> Result<bool, MtprotoError> {
    let order = peer_ids
        .iter()
        .map(|id| input_peer(peers, *id).map(dialog_peer))
        .collect::<Result<Vec<_>, _>>()?;
    let response: Bool = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesReorderPinnedSavedDialogsRequest {
            flags: u32::from(force) * MessagesReorderPinnedSavedDialogsRequest::FORCE_FLAG,
            force: force.then(|| Box::new(True::True(TrueConstructor {}))),
            order: Box::new(Vector::Vector(VectorConstructor {
                field_0: order.len() as u32,
                field_1: order,
            })),
        },
    )?;
    Ok(matches!(response, Bool::BoolTrue(_)))
}

/// `messages.deleteSavedHistory`: delete a sublist's saved messages up to
/// `max_id` (0 = all). Returns the affected-history offset; callers repeat
/// while it is positive, as with deleteHistory.
pub fn delete_saved_history(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    parent_peer_id: Option<i64>,
    peer_id: i64,
    max_id: i32,
) -> Result<i32, MtprotoError> {
    let parent_peer = optional_input_peer(peers, parent_peer_id)?;
    let response: MessagesAffectedHistory = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesDeleteSavedHistoryRequest {
            flags: if parent_peer.is_some() {
                MessagesDeleteSavedHistoryRequest::PARENT_PEER_FLAG
            } else {
                0
            },
            parent_peer: parent_peer.map(Box::new),
            peer: Box::new(input_peer(peers, peer_id)?),
            max_id,
            min_date: None,
            max_date: None,
        },
    )?;
    let MessagesAffectedHistory::MessagesAffectedHistory(body) = response;
    Ok(body.offset)
}
