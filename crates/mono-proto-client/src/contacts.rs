use crate::{
    access::{with_client_mut, with_read_lane},
    session::call_with_migrate,
};
use mono_proto::latest::api::{
    Contact, ContactsAddContactRequest, ContactsBlocked, ContactsContacts,
    ContactsGetBlockedRequest, ContactsGetContactsRequest, ContactsImportedContacts, InputUser,
    InputUserConstructor, PeerBlocked, Updates, User,
};
use mono_proto_messages::contacts::{
    ContactImportResult, ContactImportSpec, import_request, import_result,
};
use mono_proto_messages::dialogs;
use mono_proto_runtime::{api_invoke::invoke_api, rpc::with_rpc_timeout_secs};
use mono_proto_types::peers::{PeerKind, peer_chat_id, require_usable_peer, vector_boxed_items};
use mono_proto_types::{MtprotoError, dto_types::SearchPeerDto};
use mono_proto_types::collections::{HashMap, HashMapExt, HashSet, HashSetExt};

/// Fetches the signed-in account's saved Telegram contacts and caches their peer credentials.
pub fn get_contacts(handle: u64) -> Result<Vec<SearchPeerDto>, MtprotoError> {
    with_read_lane(handle, |state| {
        with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                let response: ContactsContacts = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    ContactsGetContactsRequest { hash: 0 },
                )?;
                let ContactsContacts::ContactsContacts(body) = response else {
                    return Err(MtprotoError::Message("Missing full contacts list".into()));
                };
                dialogs::cache_from_users_chats(
                    &mut state.peers,
                    &mut state.media,
                    vector_boxed_items(&body.users).cloned(),
                    std::iter::empty(),
                );
                let mut ids: HashSet<_> = vector_boxed_items(&body.contacts)
                    .map(|Contact::Contact(contact)| contact.user_id)
                    .collect();
                let mut contacts = Vec::with_capacity(ids.len());
                for user in vector_boxed_items(&body.users) {
                    if let User::User(contact) = user
                        && contact.self_.is_none()
                        && contact.deleted.is_none()
                        && contact.min.is_none()
                        && ids.remove(&contact.id)
                        && require_usable_peer(&state.peers, contact.id).is_ok()
                    {
                        contacts.push(SearchPeerDto {
                            peer_id: contact.id,
                            title: dialogs::display_name(user).to_string(),
                            username: contact.username.clone(),
                            kind: "user".into(),
                            is_bot: contact.bot.is_some(),
                            is_group: false,
                            is_channel: false,
                        });
                    }
                }
                contacts
                    .sort_by_cached_key(|contact| (contact.title.to_lowercase(), contact.peer_id));
                Ok(contacts)
            })
        })
    })
}

/// An entry in the account's main blocklist.
pub struct BlockedPeer {
    pub id: i64,
    pub title: String,
    pub username: Option<String>,
    pub can_unblock: bool,
}

pub struct BlockedPeersPage {
    pub peers: Vec<BlockedPeer>,
    pub next_offset: Option<i32>,
}

pub fn get_blocked_peers(handle: u64, offset: i32) -> Result<BlockedPeersPage, MtprotoError> {
    with_read_lane(handle, |state| {
        with_rpc_timeout_secs(8, || {
            call_with_migrate(state, |state| {
                let response: ContactsBlocked = invoke_api(
                    &mut state.snapshot,
                    state.api_id,
                    ContactsGetBlockedRequest {
                        flags: 0,
                        my_stories_from: None,
                        offset,
                        limit: 40,
                    },
                )?;
                let (blocked, chats, users, total) = match response {
                    ContactsBlocked::ContactsBlocked(body) => {
                        (body.blocked, body.chats, body.users, None)
                    }
                    ContactsBlocked::ContactsBlockedSlice(body) => {
                        (body.blocked, body.chats, body.users, Some(body.count))
                    }
                };
                dialogs::cache_from_users_chats(
                    &mut state.peers,
                    &mut state.media,
                    vector_boxed_items(&users).cloned(),
                    vector_boxed_items(&chats).cloned(),
                );
                let mut labels = HashMap::new();
                for user in vector_boxed_items(&users) {
                    match user {
                        User::User(body) => {
                            labels.insert(
                                body.id,
                                (
                                    dialogs::display_name(user).to_string(),
                                    body.username.clone(),
                                ),
                            );
                        }
                        User::UserEmpty(body) => {
                            labels.insert(body.id, (String::new(), None));
                        }
                    }
                }
                for chat in vector_boxed_items(&chats) {
                    if let Some((id, meta)) = dialogs::chat_meta_from_tl(chat) {
                        labels.insert(id, (meta.title.to_string(), None));
                    }
                }
                let raw_len = vector_boxed_items(&blocked).count() as i32;
                let next = offset.saturating_add(raw_len);
                let peers = vector_boxed_items(&blocked)
                    .map(|PeerBlocked::PeerBlocked(peer)| peer_chat_id(&peer.peer_id))
                    .filter(|&id| id != 0)
                    .map(|id| {
                        let (title, username) = labels.get(&id).cloned().unwrap_or_default();
                        BlockedPeer {
                            id,
                            title,
                            username,
                            can_unblock: require_usable_peer(&state.peers, id).is_ok(),
                        }
                    })
                    .collect();
                Ok(BlockedPeersPage {
                    peers,
                    next_offset: total
                        .filter(|&count| raw_len > 0 && next < count)
                        .map(|_| next),
                })
            })
        })
    })
}

/// Adds an existing Telegram peer with no phone privacy exception.
pub fn add_contact(
    handle: u64,
    peer_id: i64,
    first_name: &str,
    last_name: &str,
) -> Result<(), MtprotoError> {
    let first_name = first_name.trim();
    let last_name = last_name.trim();
    if first_name.is_empty() || first_name.chars().count() > 64 || last_name.chars().count() > 64 {
        return Err(MtprotoError::Message("Invalid contact name".into()));
    }
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let peer = require_usable_peer(&state.peers, peer_id)?;
            if peer.kind != PeerKind::User || Some(peer.id) == state.user_id {
                return Err(MtprotoError::Message("Select another Telegram user".into()));
            }
            let response: Updates = mono_proto_runtime::api_invoke::invoke_api(
                &mut state.snapshot,
                state.api_id,
                ContactsAddContactRequest {
                    flags: 0,
                    add_phone_privacy_exception: None,
                    id: Box::new(InputUser::InputUser(InputUserConstructor {
                        user_id: peer.id,
                        access_hash: peer.access_hash,
                    })),
                    first_name: first_name.into(),
                    last_name: last_name.into(),
                    phone: String::new(),
                    note: None,
                },
            )?;
            crate::management::cache_response_peers(state, &response);
            crate::management::enqueue_response(state.snapshot.dc_id, &response)
        })
    })
}

pub fn import_contacts(
    handle: u64,
    contacts: Vec<ContactImportSpec>,
) -> Result<ContactImportResult, MtprotoError> {
    let request = import_request(&contacts)?;
    with_client_mut(handle, |state| {
        call_with_migrate(state, |state| {
            let response: ContactsImportedContacts = mono_proto_runtime::api_invoke::invoke_api(
                &mut state.snapshot,
                state.api_id,
                request.clone(),
            )?;
            let ContactsImportedContacts::ContactsImportedContacts(body) = response;
            let result = import_result(&contacts, &body)?;
            mono_proto_messages::dialogs::cache_from_users_chats(
                &mut state.peers,
                &mut state.media,
                mono_proto_types::peers::vector_boxed_items(&body.users).cloned(),
                std::iter::empty(),
            );
            Ok(result)
        })
    })
}
