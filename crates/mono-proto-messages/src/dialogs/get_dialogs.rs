//! https://core.telegram.org/method/messages.getDialogs
//! https://core.telegram.org/api/folders

use crate::{HashMap, HashMapExt, HashSet, HashSetExt};

use mono_proto::latest::api::{
    Chat as TlChat, ChatPhoto, Dialog, DraftMessage, Folder, InputDialogPeer,
    InputDialogPeerFolderConstructor, InputPeer, InputPeerEmptyConstructor,
    Message, MessageEntity, MessageMedia, MessagesDialogs, MessagesGetDialogsRequest,
    MessagesGetPeerDialogsRequest, MessagesGetPinnedDialogsRequest, MessagesPeerDialogs, Peer,
    PeerNotifySettings, True, TrueConstructor, User, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use super::peers::{cache_from_users_chats, index_users_chats, title_for_peer};
use super::preview::{chat_list_media_word, message_preview};
use crate::api_invoke;
use crate::emoji_status::emoji_status_parts;
use crate::media::{self, MediaIndex};
use crate::peers::{
    self, CachedPeer, chat_id_for_channel, chat_id_for_chat, chat_id_for_user,
    input_peer_from_cached, peer_chat_id, vector_boxed_items, vector_items,
};
use crate::presence::user_status_parts;
use crate::{
    ChatDto, DialogPreviewCache, DialogsCursorDto, DialogsPageDto, MtprotoError, PinnedDialogsDto,
};

fn mute_deadline(settings: &PeerNotifySettings) -> Option<i32> {
    let PeerNotifySettings::PeerNotifySettings(s) = settings else {
        return None;
    };
    s.mute_until
}

fn preview_cache(
    m: &mono_proto::latest::api::MessageConstructor,
    media_kind: Option<&str>,
) -> Option<DialogPreviewCache> {
    if m.noforwards.is_some()
        || m.ttl_period.is_some()
        || m.restriction_reason.is_some()
        || m.legacy.is_some()
        || m.rich_message.is_some()
        || m.entities.as_deref().is_some_and(|entities| {
            vector_boxed_items(entities)
                .any(|e| matches!(e, MessageEntity::MessageEntitySpoiler(_)))
        })
        || matches!(m.media.as_deref(), Some(MessageMedia::MessageMediaPhoto(p)) if p.ttl_seconds.is_some() || p.spoiler.is_some())
        || matches!(m.media.as_deref(), Some(MessageMedia::MessageMediaDocument(d)) if d.ttl_seconds.is_some() || d.spoiler.is_some())
    {
        return Some(DialogPreviewCache::Omit);
    }
    let edit_date = m.edit_date.map(i64::from);
    if matches!(
        m.media.as_deref(),
        None | Some(MessageMedia::MessageMediaEmpty(_))
    ) && !m.message.trim().is_empty()
    {
        Some(DialogPreviewCache::Text { edit_date })
    } else {
        media_kind
            .and_then(chat_list_media_word)
            .map(|label| DialogPreviewCache::Media {
                label: label.into(),
                edit_date,
            })
    }
}

pub fn is_muted(settings: &PeerNotifySettings) -> bool {
    let until = mute_deadline(settings).unwrap_or(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    i64::from(until) > now
}

/// True when the dialog carries its own mute setting instead of inheriting the peer type default
/// (`account.getNotifySettings` for users/chats/broadcasts). Telegram clients treat a missing
/// `mute_until` flag as "inherited", and an explicitly past `mute_until` as "not muted".
pub fn is_mute_override(settings: &PeerNotifySettings) -> bool {
    mute_deadline(settings).is_some()
}

pub fn get_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: Option<i32>,
) -> Result<Vec<ChatDto>, MtprotoError> {
    get_dialogs_page_with_pins(
        snapshot,
        api_id,
        peers,
        media_index,
        channel_pts,
        offset_date,
        offset_id,
        offset_peer_id,
        folder_id,
        40,
        PinnedDialogs::BestEffort,
    )
    .map(|page| page.chats)
}

pub fn get_dialogs_page(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: Option<i32>,
) -> Result<DialogsPageDto, MtprotoError> {
    get_dialogs_page_with_pins(
        snapshot,
        api_id,
        peers,
        media_index,
        channel_pts,
        offset_date,
        offset_id,
        offset_peer_id,
        folder_id,
        40,
        PinnedDialogs::Required,
    )
}

#[derive(Clone, Copy)]
pub enum PinnedDialogs {
    BestEffort,
    Required,
    Deferred,
}

pub fn get_dialogs_page_with_pins(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    offset_date: i32,
    offset_id: i32,
    offset_peer_id: i64,
    folder_id: Option<i32>,
    limit: i32,
    pins: PinnedDialogs,
) -> Result<DialogsPageDto, MtprotoError> {
    let offset_peer = if offset_peer_id == 0 {
        InputPeer::InputPeerEmpty(InputPeerEmptyConstructor {})
    } else {
        let cached = peers::require_usable_peer(peers, offset_peer_id)?;
        input_peer_from_cached(cached)
    };
    let folder_present = folder_id.is_some();
    let request = MessagesGetDialogsRequest {
        // Pins have their own request and must not consume ordinary page slots.
        flags: if folder_present { 3 } else { 1 },
        exclude_pinned: Some(Box::new(True::True(TrueConstructor {}))),
        folder_id,
        offset_date,
        offset_id,
        offset_peer: Box::new(offset_peer),
        limit: limit.clamp(1, 100),
        hash: 0,
    };
    let head = offset_date == 0 && offset_id == 0 && offset_peer_id == 0;
    let response: MessagesDialogs = if head {
        trace_dialog_head_rpc("ordinary", folder_id, || {
            api_invoke::invoke_api(snapshot, api_id, request)
        })?
    } else {
        api_invoke::invoke_api(snapshot, api_id, request)?
    };
    if matches!(response, MessagesDialogs::MessagesDialogsNotModified(_)) {
        return Err(MtprotoError::Message("Unexpected unchanged dialog page".into()));
    }
    let mut page = map_dialogs_page(response, peers, media_index, channel_pts)?;
    finish_short_dialogs_slice(&mut page, limit.clamp(1, 100));
    finish_dialogs_page(
        page,
        DialogsCursorDto {
            offset_date,
            offset_id,
            offset_peer_id,
        },
        pins,
        || {
            trace_dialog_head_rpc("pinned", folder_id, || {
                fetch_pinned_dialogs_with_summary(
                    snapshot,
                    api_id,
                    peers,
                    media_index,
                    channel_pts,
                    folder_id.unwrap_or(0),
                )
            })
        },
    )
}

pub(super) fn finish_short_dialogs_slice(page: &mut DialogsPageDto, limit: i32) {
    if page.is_slice && page.raw_count < limit {
        page.is_slice = false;
        page.next_cursor = None;
    }
}

fn trace_dialog_head_rpc<T>(
    stage: &str,
    folder_id: Option<i32>,
    run: impl FnOnce() -> Result<T, MtprotoError>,
) -> Result<T, MtprotoError> {
    if std::env::var_os("MONOGRAM_STARTUP_TRACE").as_deref() != Some("1".as_ref()) {
        return run();
    }
    let started = std::time::Instant::now();
    let result = run();
    eprintln!(
        "monogram.dialogs head={stage} folder={} ok={} elapsed_ms={}",
        folder_id.unwrap_or(0),
        result.is_ok(),
        started.elapsed().as_millis(),
    );
    result
}

pub(super) fn finish_dialogs_page(
    mut page: DialogsPageDto,
    offset: DialogsCursorDto,
    pins: PinnedDialogs,
    fetch_pinned: impl FnOnce() -> Result<PinnedDialogsDto, MtprotoError>,
) -> Result<DialogsPageDto, MtprotoError> {
    if page.next_cursor == Some(offset) {
        page.next_cursor = None;
    }
    if !matches!(pins, PinnedDialogs::Deferred)
        && offset.offset_date == 0
        && offset.offset_id == 0
        && offset.offset_peer_id == 0
    {
        match fetch_pinned() {
            Ok(pinned) => {
                page.archive_unread_chats = pinned.archive_unread_chats.or(page.archive_unread_chats);
                page.chats = merge_pinned_prefix(pinned.chats, page.chats);
            }
            Err(error) if matches!(pins, PinnedDialogs::Required) => return Err(error),
            Err(_) => {}
        }
    }
    Ok(page)
}

pub(super) fn map_dialogs_page(
    response: MessagesDialogs,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
) -> Result<DialogsPageDto, MtprotoError> {
    let (dialogs, messages, chats, users, is_slice) = match response {
        MessagesDialogs::MessagesDialogs(d) => (d.dialogs, d.messages, d.chats, d.users, false),
        MessagesDialogs::MessagesDialogsSlice(d) => (d.dialogs, d.messages, d.chats, d.users, true),
        MessagesDialogs::MessagesDialogsNotModified(_) => return Ok(DialogsPageDto::default()),
        _ => return Err(MtprotoError::Message("unexpected messages.dialogs".into())),
    };
    let raw_count = vector_items(&dialogs).len() as i32;
    let archive_unread_chats = archive_unread_chats(&dialogs);
    let next_cursor = if is_slice {
        raw_dialogs_cursor(&dialogs, &messages)
    } else {
        None
    };
    let chats = map_peer_dialogs(
        peers,
        media_index,
        channel_pts,
        dialogs,
        messages,
        chats,
        users,
    );
    Ok(DialogsPageDto {
        chats,
        raw_count,
        next_cursor,
        is_slice,
        archive_unread_chats,
    })
}

fn raw_dialogs_cursor(
    dialogs: &Vector<Box<Dialog>>,
    messages: &Vector<Box<Message>>,
) -> Option<DialogsCursorDto> {
    let mut dates = HashMap::new();
    for message in vector_boxed_items(messages) {
        let (peer, id, date) = match message {
            Message::Message(m) => (&m.peer_id, m.id, m.date),
            Message::MessageService(m) => (&m.peer_id, m.id, m.date),
            _ => continue,
        };
        if id > 0 && date > 0 {
            dates.insert((peer_chat_id(peer), id), date);
        }
    }
    // A folder entry is not a dialog position in this list. Use the last raw peer dialog
    // with a dated top message, even if mapping omits that dialog or picks another preview.
    vector_items(dialogs).iter().rev().find_map(|dialog| {
        let Dialog::Dialog(dialog) = dialog.as_ref() else {
            return None;
        };
        let offset_peer_id = peer_chat_id(&dialog.peer);
        if offset_peer_id == 0 {
            return None;
        }
        let offset_id = dialog.top_message;
        let offset_date = *dates.get(&(offset_peer_id, offset_id))?;
        Some(DialogsCursorDto {
            offset_date,
            offset_id,
            offset_peer_id,
        })
    })
}

fn archive_unread_chats(dialogs: &Vector<Box<Dialog>>) -> Option<i32> {
    vector_boxed_items(dialogs).find_map(|dialog| {
        let Dialog::DialogFolder(dialog) = dialog else {
            return None;
        };
        let Folder::Folder(folder) = dialog.folder.as_ref();
        (folder.id == 1).then(|| {
            dialog
                .unread_muted_peers_count
                .max(0)
                .saturating_add(dialog.unread_unmuted_peers_count.max(0))
        })
    })
}

pub fn fetch_archive_unread_chats(
    snapshot: &mut Snapshot,
    api_id: i32,
) -> Result<Option<i32>, MtprotoError> {
    let request = MessagesGetPeerDialogsRequest {
        peers: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![Box::new(InputDialogPeer::InputDialogPeerFolder(
                InputDialogPeerFolderConstructor { folder_id: 1 },
            ))],
        })),
    };
    let MessagesPeerDialogs::MessagesPeerDialogs(response) =
        api_invoke::invoke_api(snapshot, api_id, request)?;
    Ok(archive_unread_chats(&response.dialogs))
}

pub fn fetch_pinned_dialogs(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    folder_id: i32,
) -> Result<Vec<ChatDto>, MtprotoError> {
    fetch_pinned_dialogs_with_summary(snapshot, api_id, peers, media_index, channel_pts, folder_id)
        .map(|pinned| pinned.chats)
}

pub fn fetch_pinned_dialogs_with_summary(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    folder_id: i32,
) -> Result<PinnedDialogsDto, MtprotoError> {
    let response: MessagesPeerDialogs = api_invoke::invoke_api(
        snapshot,
        api_id,
        MessagesGetPinnedDialogsRequest { folder_id },
    )?;
    let MessagesPeerDialogs::MessagesPeerDialogs(d) = response;
    let archive_unread_chats = archive_unread_chats(&d.dialogs);
    let chats = map_peer_dialogs(
        peers,
        media_index,
        channel_pts,
        d.dialogs,
        d.messages,
        d.chats,
        d.users,
    );
    Ok(PinnedDialogsDto {
        chats,
        archive_unread_chats,
    })
}

pub fn map_peer_dialogs(
    peers: &mut HashMap<i64, CachedPeer>,
    media_index: &mut MediaIndex,
    channel_pts: &mut HashMap<i64, i32>,
    dialogs: Box<Vector<Box<Dialog>>>,
    messages: Box<Vector<Box<Message>>>,
    chats: Box<Vector<Box<TlChat>>>,
    users: Box<Vector<Box<User>>>,
) -> Vec<ChatDto> {
    let user_list: Vec<User> = vector_boxed_items(&users).cloned().collect();
    let chat_list: Vec<TlChat> = vector_boxed_items(&chats).cloned().collect();
    cache_from_users_chats(
        peers,
        media_index,
        user_list.iter().cloned(),
        chat_list.iter().cloned(),
    );
    let mut extras: HashMap<
        i64,
        (
            bool,
            bool,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<(i64, Option<i64>)>,
        ),
    > = HashMap::new();
    let mut poll_peers: HashSet<i64> = HashSet::new();
    let mut verified_ids: HashSet<i64> = HashSet::new();
    let mut peer_warnings: HashMap<i64, (bool, bool)> = HashMap::new();
    let mut known_photos: HashSet<i64> = HashSet::new();
    let mut retainable_peers: HashSet<i64> = HashSet::new();
    for user in &user_list {
        if let User::User(u) = user {
            let chat_id = chat_id_for_user(u.id);
            if u.bot.is_some() || u.self_.is_some() {
                poll_peers.insert(chat_id);
            }
            if u.verified.is_some() {
                verified_ids.insert(chat_id);
            }
            if u.scam.is_some() || u.fake.is_some() {
                peer_warnings.insert(chat_id, (u.scam.is_some(), u.fake.is_some()));
            }
            if u.min.is_none() {
                known_photos.insert(chat_id);
                if u.deleted.is_none()
                    && u.restriction_reason.is_none()
                    && peers::require_usable_peer(peers, chat_id).is_ok()
                {
                    retainable_peers.insert(chat_id);
                }
            }
            let photo_key = media_index
                .get(&(chat_id, 0))
                .map(|media| media.cache_key.clone());
            let (peer_status, peer_status_at) =
                user_status_parts(u.status.as_ref().map(|s| s.as_ref()));
            extras.insert(
                chat_id,
                (
                    u.contact.is_some(),
                    u.bot.is_some(),
                    photo_key,
                    peer_status,
                    peer_status_at,
                    emoji_status_parts(u.emoji_status.as_deref()),
                ),
            );
        }
    }
    for chat in &chat_list {
        if super::peers::chat_poll_permission(chat)
            && let Some((id, meta)) = super::peers::chat_meta_from_tl(chat)
        {
            poll_peers.insert(if meta.is_channel || matches!(chat, TlChat::Channel(_)) {
                chat_id_for_channel(id)
            } else {
                chat_id_for_chat(id)
            });
        }
        match chat {
            TlChat::Chat(c) => {
                let chat_id = chat_id_for_chat(c.id);
                known_photos.insert(chat_id);
                let photo_key = media_index
                    .get(&(chat_id, 0))
                    .map(|media| media.cache_key.clone());
                extras.insert(chat_id, (false, false, photo_key, None, None, None));
            }
            TlChat::Channel(c) => {
                let chat_id = chat_id_for_channel(c.id);
                if c.verified.is_some() {
                    verified_ids.insert(chat_id);
                }
                if c.scam.is_some() || c.fake.is_some() {
                    peer_warnings.insert(chat_id, (c.scam.is_some(), c.fake.is_some()));
                }
                if c.min.is_none() && matches!(c.photo.as_ref(), ChatPhoto::ChatPhotoEmpty(_)) {
                    known_photos.insert(chat_id);
                }
                let photo_key = media_index
                    .get(&(chat_id, 0))
                    .map(|media| media.cache_key.clone());
                extras.insert(
                    chat_id,
                    (
                        false,
                        false,
                        photo_key,
                        None,
                        None,
                        emoji_status_parts(c.emoji_status.as_deref()),
                    ),
                );
            }
            _ => {}
        }
    }
    for chat in &chat_list {
        match chat {
            TlChat::Chat(c)
                if c.noforwards.is_none() && c.left.is_none() && c.deactivated.is_none() =>
            {
                retainable_peers.insert(chat_id_for_chat(c.id));
            }
            TlChat::Channel(c)
                if c.min.is_none()
                    && c.noforwards.is_none()
                    && c.left.is_none()
                    && c.restriction_reason.is_none() =>
            {
                retainable_peers.insert(chat_id_for_channel(c.id));
            }
            _ => {}
        }
    }
    let (user_names, chat_meta) = index_users_chats(user_list.into_iter(), chat_list.into_iter());

    let mut last_by_peer: crate::IndexMap<
        i64,
        (
            Option<String>,
            Option<i64>,
            Option<String>,
            i32,
            bool,
            Option<String>,
            Option<DialogPreviewCache>,
        ),
    > = crate::IndexMap::default();
    for msg in vector_boxed_items(&messages) {
        let indexed = media::index_message_media(msg, media_index);
        if let Some((id, date, text, outgoing)) =
            message_preview(msg, &user_names, &chat_meta, &indexed)
        {
            let (chat_id, sender_name, cache) = match msg {
                Message::Message(m) => {
                    let chat_id = peer_chat_id(&m.peer_id);
                    let sender_name = if outgoing {
                        None
                    } else {
                        m.from_id.as_ref().and_then(|p| {
                            let sid = peer_chat_id(p);
                            user_names
                                .get(&sid)
                                .or_else(|| match p.as_ref() {
                                    Peer::PeerUser(u) => user_names.get(&u.user_id),
                                    _ => None,
                                })
                                .map(|s| s.to_string())
                        })
                    };
                    (
                        chat_id,
                        sender_name,
                        preview_cache(m, indexed.kind.as_deref()),
                    )
                }
                Message::MessageService(m) => (peer_chat_id(&m.peer_id), None, None),
                _ => continue,
            };
            let thumb = indexed.thumb_cache_key;
            last_by_peer
                .entry(chat_id)
                .and_modify(|e| {
                    if e.1.map(|d| date >= d).unwrap_or(true) {
                        *e = (
                            text.clone(),
                            Some(date),
                            thumb.clone(),
                            id,
                            outgoing,
                            sender_name.clone(),
                            cache.clone(),
                        );
                    }
                })
                .or_insert((text, Some(date), thumb, id, outgoing, sender_name, cache));
        }
    }

    let mut out = Vec::new();
    for dialog in vector_boxed_items(&dialogs) {
        let Dialog::Dialog(d) = dialog else {
            continue;
        };
        let chat_id = peer_chat_id(&d.peer);
        let meta = title_for_peer(&d.peer, &user_names, &chat_meta);
        let known_peer = match d.peer.as_ref() {
            Peer::PeerChat(c) => chat_meta.contains_key(&c.chat_id),
            Peer::PeerChannel(c) => chat_meta.contains_key(&c.channel_id),
            _ => true,
        };
        // Chats Telegram omitted from the payload stay out. Left/kicked dialogs
        // are returned with `left = true` so Room can hide them.
        if !known_peer {
            continue;
        }
        let title = meta.title.clone();
        let is_channel = meta.is_channel;
        let is_group = meta.is_group;
        if is_channel {
            merge_channel_pts(channel_pts, chat_id, d.pts);
        }
        let (preview, date, last_thumb, last_id, last_outgoing, last_sender_name, cache) =
            last_by_peer.shift_remove(&chat_id).unwrap_or_default();
        let last_message_cache = if last_id <= 0
            || last_id != d.top_message
            || !meta.can_view
            || meta.left
            || !meta.write_access_known
            || !meta.can_forward
            || !retainable_peers.contains(&chat_id)
        {
            Some(DialogPreviewCache::Omit)
        } else {
            cache
        };
        let draft_text = d.draft.as_deref().and_then(|draft| match draft {
            DraftMessage::DraftMessage(m) if !m.message.trim().is_empty() => {
                Some(m.message.clone())
            }
            _ => None,
        });
        let cloud_draft = d
            .draft
            .as_deref()
            .map(|draft| crate::drafts::draft_from_wire(chat_id, None, false, draft, 0));
        let (is_contact, is_bot, photo_cache_key, peer_status, peer_status_at, emoji_status) =
            extras
                .get(&chat_id)
                .cloned()
                .unwrap_or((false, false, None, None, None, None));
        let (is_scam, is_fake) = peer_warnings.get(&chat_id).copied().unwrap_or_default();
        out.push(ChatDto {
            id: chat_id,
            title: title.into(),
            is_channel,
            is_group,
            is_forum: meta.is_forum,
            left: meta.left,
            unread_count: d.unread_count,
            last_message_preview: preview,
            last_message_cache,
            last_message_date: date,
            archived: d.folder_id == Some(1),
            muted: is_muted(&d.notify_settings),
            mute_override: is_mute_override(&d.notify_settings),
            mute_until: mute_deadline(&d.notify_settings),
            unread_mark: d.unread_mark.is_some(),
            unread_mentions_count: d.unread_mentions_count,
            unread_reactions_count: d.unread_reactions_count,
            is_contact,
            is_bot,
            is_verified: verified_ids.contains(&chat_id),
            is_scam,
            is_fake,
            photo_known: photo_cache_key.is_some() || known_photos.contains(&chat_id),
            photo_cache_key,
            pinned: d.pinned.is_some(),
            read_inbox_max_id: d.read_inbox_max_id,
            read_outbox_max_id: d.read_outbox_max_id,
            peer_status,
            peer_status_at,
            last_media_thumb_cache_key: last_thumb,
            last_message_id: last_id,
            can_view: meta.can_view,
            write_access_known: meta.write_access_known,
            can_send_plain: meta.can_send_plain,
            can_send_photos: meta.can_send_photos,
            can_send_polls: poll_peers.contains(&chat_id),
            can_forward: meta.can_forward,
            can_delete_others: meta.can_delete_others,
            can_manage_topics: meta.can_manage_topics,
            emoji_status_document_id: emoji_status.map(|(id, _)| id),
            emoji_status_until: emoji_status.and_then(|(_, until)| until),
            last_message_outgoing: last_outgoing,
            // Dialogs carry the channel flag only; `translations_disabled`
            // needs full peer info and is filled on demand.
            translations_disabled: false,
            autotranslation: meta.autotranslation,
            draft_text,
            cloud_draft,
            last_message_sender_name: last_sender_name.filter(|_| is_group && !is_channel),
        });
    }
    out
}

pub fn merge_pinned_prefix(pinned: Vec<ChatDto>, rest: Vec<ChatDto>) -> Vec<ChatDto> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(pinned.len() + rest.len());
    for mut chat in pinned {
        if seen.insert(chat.id) {
            chat.pinned = true;
            out.push(chat);
        }
    }
    for chat in rest {
        if seen.insert(chat.id) {
            out.push(chat);
        }
    }
    out
}

/// Dialog and pin snapshots can seed unknown channels, but do not apply the
/// updates needed to advance a known cursor.
pub fn merge_channel_pts(
    channel_pts: &mut HashMap<i64, i32>,
    chat_id: i64,
    dialog_pts: Option<i32>,
) {
    let Some(dialog_pts) = dialog_pts.filter(|pts| *pts > 0) else {
        return;
    };
    channel_pts.entry(chat_id).or_insert(dialog_pts);
}
