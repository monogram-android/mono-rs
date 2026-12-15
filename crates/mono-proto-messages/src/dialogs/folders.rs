//! https://core.telegram.org/api/folders
//! https://core.telegram.org/method/messages.getDialogFilters
//! https://core.telegram.org/method/messages.updateDialogFilter

use crate::HashMap;

use mono_proto::latest::api::{
    Bool, DialogFilter, DialogFilterChatlistConstructor, DialogFilterConstructor, InputDialogPeer,
    InputDialogPeerConstructor, InputPeer, InputPeerSelfConstructor, MessagesDialogFilters,
    MessagesGetDialogFiltersRequest, MessagesGetPeerDialogsRequest, MessagesPeerDialogs,
    MessagesUpdateDialogFilterRequest, MessagesUpdateDialogFiltersOrderRequest, TextWithEntities,
    TextWithEntitiesConstructor, True, TrueConstructor, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::api_invoke;
use crate::peers::{
    self, CachedPeer, input_peer_from_cached, require_usable_peer, vector_boxed_items,
};
use crate::{ChatDto, FolderDto, MtprotoError, media::MediaIndex};

pub fn folder_title(title: &TextWithEntities) -> String {
    match title {
        TextWithEntities::TextWithEntities(t) => t.text.clone(),
        _ => "Folder".into(),
    }
}

pub fn collect_input_peer_ids(peers: impl Iterator<Item = InputPeer>) -> Vec<i64> {
    peers
        .filter_map(|peer| peers::chat_id_from_input_peer(&peer))
        .collect()
}

pub fn flag(value: &Option<Box<True>>) -> bool {
    value.is_some()
}

fn load_filters(
    snapshot: &mut Snapshot,
    api_id: i32,
) -> Result<Box<Vector<Box<DialogFilter>>>, MtprotoError> {
    let MessagesDialogFilters::MessagesDialogFilters(filters) =
        api_invoke::invoke_api(snapshot, api_id, MessagesGetDialogFiltersRequest {})?
    else {
        return Err(MtprotoError::Message(
            "unexpected messages.dialogFilters".into(),
        ));
    };
    Ok(filters.filters)
}

fn filter_peer_id(peer: &InputPeer, self_id: Option<i64>) -> Option<i64> {
    match peers::chat_id_from_input_peer(peer) {
        Some(0) => self_id.filter(|id| *id > 0),
        value => value,
    }
}

fn filter_inputs(
    filters: &Vector<Box<DialogFilter>>,
    self_id: Option<i64>,
) -> HashMap<i64, InputPeer> {
    let mut out = HashMap::default();
    for filter in vector_boxed_items(filters) {
        let (pins, includes, excludes) = match filter {
            DialogFilter::DialogFilter(f) => {
                (&*f.pinned_peers, &*f.include_peers, Some(&*f.exclude_peers))
            }
            DialogFilter::DialogFilterChatlist(f) => (&*f.pinned_peers, &*f.include_peers, None),
            _ => continue,
        };
        for peer in vector_boxed_items(pins)
            .chain(vector_boxed_items(includes))
            .chain(excludes.into_iter().flat_map(vector_boxed_items))
        {
            if let Some(id) = filter_peer_id(peer, self_id) {
                out.insert(id, peer.clone());
            }
        }
    }
    out
}

pub fn get_folders(
    snapshot: &mut Snapshot,
    api_id: i32,
    _peers: &HashMap<i64, CachedPeer>,
) -> Result<Vec<FolderDto>, MtprotoError> {
    get_folders_for_user(snapshot, api_id, None)
}

pub fn get_folders_for_user(
    snapshot: &mut Snapshot,
    api_id: i32,
    self_id: Option<i64>,
) -> Result<Vec<FolderDto>, MtprotoError> {
    let filters = load_filters(snapshot, api_id)?;
    Ok(vector_boxed_items(&filters)
        .filter_map(|filter| folder_from_filter(filter, self_id))
        .collect())
}

pub fn folder_from_filter(filter: &DialogFilter, self_id: Option<i64>) -> Option<FolderDto> {
    // A live update has no self-user context; do not silently drop InputPeerSelf.
    let inputs = match filter {
        DialogFilter::DialogFilter(f) => vec![&f.pinned_peers, &f.include_peers, &f.exclude_peers],
        DialogFilter::DialogFilterChatlist(f) => vec![&f.pinned_peers, &f.include_peers],
        _ => Vec::new(),
    };
    if self_id.is_none()
        && inputs.iter().any(|items| {
            vector_boxed_items(items).any(|peer| matches!(peer, InputPeer::InputPeerSelf(_)))
        })
    {
        return None;
    }
    let ids = |items| {
        vector_boxed_items(items)
            .filter_map(|peer| filter_peer_id(peer, self_id))
            .collect::<Vec<_>>()
    };
    match filter {
        DialogFilter::DialogFilter(f) => {
            let pinned_chat_ids = ids(&f.pinned_peers);
            let include = ids(&f.include_peers);
            let exclude_chat_ids = ids(&f.exclude_peers);
            Some(FolderDto {
                id: f.id,
                shared: false,
                title: folder_title(&f.title),
                chat_ids: merge_folder_chat_ids(&pinned_chat_ids, &include),
                exclude_chat_ids,
                include_contacts: flag(&f.contacts),
                include_non_contacts: flag(&f.non_contacts),
                include_groups: flag(&f.groups),
                include_channels: flag(&f.broadcasts),
                include_bots: flag(&f.bots),
                exclude_muted: flag(&f.exclude_muted),
                exclude_read: flag(&f.exclude_read),
                exclude_archived: flag(&f.exclude_archived),
                emoticon: f.emoticon.clone().unwrap_or_default(),
                pinned_chat_ids,
            })
        }
        DialogFilter::DialogFilterDefault(_) => Some(FolderDto {
            id: 0,
            shared: false,
            title: "All chats".into(),
            chat_ids: Vec::new(),
            exclude_chat_ids: Vec::new(),
            include_contacts: true,
            include_non_contacts: true,
            include_groups: true,
            include_channels: true,
            include_bots: true,
            exclude_muted: false,
            exclude_read: false,
            exclude_archived: true,
            emoticon: String::new(),
            pinned_chat_ids: Vec::new(),
        }),
        DialogFilter::DialogFilterChatlist(f) => {
            let pinned_chat_ids = ids(&f.pinned_peers);
            let include = ids(&f.include_peers);
            Some(FolderDto {
                id: f.id,
                shared: true,
                title: folder_title(&f.title),
                chat_ids: merge_folder_chat_ids(&pinned_chat_ids, &include),
                exclude_chat_ids: Vec::new(),
                include_contacts: false,
                include_non_contacts: false,
                include_groups: false,
                include_channels: false,
                include_bots: false,
                exclude_muted: false,
                exclude_read: false,
                exclude_archived: false,
                emoticon: f.emoticon.clone().unwrap_or_default(),
                pinned_chat_ids,
            })
        }
        _ => None,
    }
}

pub fn merge_folder_chat_ids(pinned: &[i64], include: &[i64]) -> Vec<i64> {
    let mut chat_ids = pinned.to_vec();
    for id in include {
        if !chat_ids.contains(id) {
            chat_ids.push(*id);
        }
    }
    chat_ids
}

pub fn folder_flag(on: bool) -> Option<Box<True>> {
    on.then(|| Box::new(True::True(TrueConstructor {})))
}

fn folder_input_peers(
    peers: &HashMap<i64, CachedPeer>,
    inputs: &HashMap<i64, InputPeer>,
    self_id: Option<i64>,
    ids: &[i64],
) -> Result<Vector<Box<InputPeer>>, MtprotoError> {
    let items = ids
        .iter()
        .map(|id| {
            let input = if *id > 0 && self_id == Some(*id) {
                InputPeer::InputPeerSelf(InputPeerSelfConstructor {})
            } else if let Some(input) = inputs.get(id) {
                input.clone()
            } else {
                input_peer_from_cached(peers::require_usable_peer(peers, *id)?)
            };
            Ok(Box::new(input))
        })
        .collect::<Result<Vec<_>, MtprotoError>>()?;
    Ok(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items,
    }))
}

pub fn get_folder_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    self_id: Option<i64>,
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    ids: &[i64],
) -> Result<Vec<ChatDto>, MtprotoError> {
    let filters = load_filters(snapshot, api_id)?;
    let inputs = filter_inputs(&filters, self_id);
    let mut out = Vec::new();
    for chunk in ids.chunks(100) {
        let inputs = chunk.iter().filter_map(|id| inputs.get(id).cloned());
        out.extend(fetch_peer_dialogs(
            snapshot,
            api_id,
            peers,
            media,
            channel_pts,
            inputs,
        )?);
    }
    out.retain(|chat| ids.contains(&chat.id));
    Ok(out)
}

pub fn get_exact_dialog(
    snapshot: &mut Snapshot,
    api_id: i32,
    self_id: Option<i64>,
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    id: i64,
) -> Result<Vec<ChatDto>, MtprotoError> {
    let input = if self_id == Some(id) {
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {})
    } else {
        input_peer_from_cached(require_usable_peer(peers, id)?)
    };
    let mut rows = fetch_peer_dialogs(snapshot, api_id, peers, media, channel_pts, [input])?;
    rows.retain(|chat| chat.id == id);
    Ok(rows)
}

fn fetch_peer_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    inputs: impl IntoIterator<Item = InputPeer>,
) -> Result<Vec<ChatDto>, MtprotoError> {
    let items = inputs
        .into_iter()
        .map(|peer| {
            Box::new(InputDialogPeer::InputDialogPeer(
                InputDialogPeerConstructor {
                    peer: Box::new(peer),
                },
            ))
        })
        .collect::<Vec<_>>();
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let MessagesPeerDialogs::MessagesPeerDialogs(rows) = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetPeerDialogsRequest {
            peers: Box::new(Vector::Vector(VectorConstructor {
                field_0: items.len() as u32,
                field_1: items,
            })),
        },
    )?;
    Ok(super::map_peer_dialogs(
        peers,
        media,
        channel_pts,
        rows.dialogs,
        rows.messages,
        rows.chats,
        rows.users,
    ))
}

pub fn require_folder_confirmation(result: Bool) -> Result<(), MtprotoError> {
    if matches!(result, Bool::BoolTrue(_)) {
        Ok(())
    } else {
        Err(MtprotoError::Message("Folder change rejected".into()))
    }
}

pub fn update_folder(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    self_id: Option<i64>,
    folder: &FolderDto,
) -> Result<(), MtprotoError> {
    if folder.id <= 1 {
        return Err(MtprotoError::Message("folder id required".into()));
    }
    let title = folder.title.trim();
    if title.is_empty() {
        return Err(MtprotoError::Message("folder title required".into()));
    }
    let mut flags = 0u32;
    if folder.include_contacts {
        flags |= DialogFilterConstructor::CONTACTS_FLAG;
    }
    if folder.include_non_contacts {
        flags |= DialogFilterConstructor::NON_CONTACTS_FLAG;
    }
    if folder.include_groups {
        flags |= DialogFilterConstructor::GROUPS_FLAG;
    }
    if folder.include_channels {
        flags |= DialogFilterConstructor::BROADCASTS_FLAG;
    }
    if folder.include_bots {
        flags |= DialogFilterConstructor::BOTS_FLAG;
    }
    if folder.exclude_muted {
        flags |= DialogFilterConstructor::EXCLUDE_MUTED_FLAG;
    }
    if folder.exclude_read {
        flags |= DialogFilterConstructor::EXCLUDE_READ_FLAG;
    }
    if folder.exclude_archived {
        flags |= DialogFilterConstructor::EXCLUDE_ARCHIVED_FLAG;
    }
    let emoticon = folder.emoticon.trim();
    if !emoticon.is_empty() {
        flags |= DialogFilterConstructor::EMOTICON_FLAG;
    }
    let include_ids: Vec<i64> = folder
        .chat_ids
        .iter()
        .copied()
        .filter(|id| !folder.pinned_chat_ids.contains(id))
        .collect();
    let filters = load_filters(snapshot, api_id)?;
    let inputs = filter_inputs(&filters, self_id);
    let title = || {
        Box::new(TextWithEntities::TextWithEntities(
            TextWithEntitiesConstructor {
                text: title.to_string(),
                entities: Box::new(Vector::Vector(VectorConstructor {
                    field_0: 0,
                    field_1: Vec::new(),
                })),
            },
        ))
    };
    let existing = vector_boxed_items(&filters).find_map(|filter| match filter {
        DialogFilter::DialogFilterChatlist(shared) if shared.id == folder.id => Some(shared),
        _ => None,
    });
    let pinned = Box::new(folder_input_peers(
        peers,
        &inputs,
        self_id,
        &folder.pinned_chat_ids,
    )?);
    let included = Box::new(folder_input_peers(peers, &inputs, self_id, &include_ids)?);
    let emoticon = (!emoticon.is_empty()).then(|| emoticon.to_owned());
    let filter = if let Some(existing) = existing {
        if flags & !DialogFilterConstructor::EMOTICON_FLAG != 0
            || !folder.exclude_chat_ids.is_empty()
        {
            return Err(MtprotoError::Message(
                "shared folders only support specific chats".into(),
            ));
        }
        if folder.chat_ids.is_empty() && folder.pinned_chat_ids.is_empty() {
            return Err(MtprotoError::Message(
                "shared folder needs at least one chat".into(),
            ));
        }
        let replacement_title = (folder_title(&existing.title) != folder.title.trim()).then(title);
        DialogFilter::DialogFilterChatlist(edit_shared_filter(
            existing.clone(),
            replacement_title,
            emoticon,
            pinned,
            included,
        ))
    } else if folder.shared {
        return Err(MtprotoError::Message(
            "shared folder is no longer available".into(),
        ));
    } else {
        DialogFilter::DialogFilter(DialogFilterConstructor {
            flags,
            contacts: folder_flag(folder.include_contacts),
            non_contacts: folder_flag(folder.include_non_contacts),
            groups: folder_flag(folder.include_groups),
            broadcasts: folder_flag(folder.include_channels),
            bots: folder_flag(folder.include_bots),
            exclude_muted: folder_flag(folder.exclude_muted),
            exclude_read: folder_flag(folder.exclude_read),
            exclude_archived: folder_flag(folder.exclude_archived),
            title_noanimate: None,
            id: folder.id,
            title: title(),
            emoticon,
            color: None,
            pinned_peers: pinned,
            include_peers: included,
            exclude_peers: Box::new(folder_input_peers(
                peers,
                &inputs,
                self_id,
                &folder.exclude_chat_ids,
            )?),
        })
    };
    let result: Bool = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesUpdateDialogFilterRequest {
            flags: MessagesUpdateDialogFilterRequest::FILTER_FLAG,
            id: folder.id,
            filter: Some(Box::new(filter)),
        },
    )?;
    require_folder_confirmation(result)
}

fn edit_shared_filter(
    mut filter: DialogFilterChatlistConstructor,
    title: Option<Box<TextWithEntities>>,
    emoticon: Option<String>,
    pinned: Box<Vector<Box<InputPeer>>>,
    included: Box<Vector<Box<InputPeer>>>,
) -> DialogFilterChatlistConstructor {
    // The invite flag describes server state. Telegram Desktop omits it on updates.
    filter.flags &= !(DialogFilterChatlistConstructor::HAS_MY_INVITES_FLAG
        | DialogFilterChatlistConstructor::EMOTICON_FLAG);
    filter.has_my_invites = None;
    if emoticon.is_some() {
        filter.flags |= DialogFilterChatlistConstructor::EMOTICON_FLAG;
    }
    if let Some(title) = title {
        filter.title = title;
    }
    filter.emoticon = emoticon;
    filter.pinned_peers = pinned;
    filter.include_peers = included;
    filter
}

#[cfg(test)]
#[path = "../../tests/unit/dialogs_folders_tests.rs"]
mod tests;

pub fn delete_folder(snapshot: &mut Snapshot, api_id: i32, id: i32) -> Result<(), MtprotoError> {
    if id <= 1 {
        return Err(MtprotoError::Message("folder id required".into()));
    }
    let result: Bool = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesUpdateDialogFilterRequest {
            flags: 0,
            id,
            filter: None,
        },
    )?;
    require_folder_confirmation(result)
}

pub fn update_folder_order(
    snapshot: &mut Snapshot,
    api_id: i32,
    order: &[i32],
) -> Result<(), MtprotoError> {
    let items = order.to_vec();
    let result: Bool = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesUpdateDialogFiltersOrderRequest {
            order: Box::new(Vector::Vector(VectorConstructor {
                field_0: items.len() as u32,
                field_1: items,
            })),
        },
    )?;
    require_folder_confirmation(result)
}
