use mono_proto::latest::api::{
    Bool, ChannelConstructor, Chat, Dialog, InputDialogPeer, InputDialogPeerConstructor,
    MessagesGetPeerDialogsRequest, MessagesPeerDialogs, MessagesPeerDialogsConstructor, Peer,
    PeerNotifySettings, User, Vector, VectorConstructor,
};
use mono_proto_session::Snapshot;

use crate::peers::{
    CachedPeer, PeerKind, channel_id_from_chat_id, input_peer_from_cached, is_channel_chat_id,
    usable_cached_peer, vector_boxed_items,
};
use crate::{HashMap, MtprotoError, api_invoke};

/// The server default to consult when a dialog inherits its mute setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotificationPeerClass {
    Users,
    Chats,
    Broadcasts,
}

/// Body-free metadata for a positively identified, accessible peer. Group and
/// broadcast results require current membership. Forum results still require a topic lookup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NotificationDialog {
    pub chat_id: i64,
    pub read_inbox_max_id: i32,
    pub unread_count: i32,
    pub class: NotificationPeerClass,
    pub is_forum: bool,
    /// `None` inherits the class default; `Some(0)` is an explicit override.
    pub mute_until: Option<i32>,
    pub show_previews: Option<bool>,
}

/// Fetch a single dialog. `Ok(None)` means there is no positive eligibility
/// evidence. This neither resolves class defaults nor identifies an unread message.
pub fn get_notification_dialog(
    snapshot: &mut Snapshot,
    api_id: i32,
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
) -> Result<Option<NotificationDialog>, MtprotoError> {
    lookup(peers, chat_id, |request| {
        api_invoke::invoke_api(snapshot, api_id, request)
    })
}

fn lookup(
    peers: &HashMap<i64, CachedPeer>,
    chat_id: i64,
    invoke: impl FnOnce(MessagesGetPeerDialogsRequest) -> Result<MessagesPeerDialogs, MtprotoError>,
) -> Result<Option<NotificationDialog>, MtprotoError> {
    let Some(cached) = usable_cached_peer(peers, chat_id).filter(|peer| {
        peer.id > 0
            && match peer.kind {
                PeerKind::User => chat_id == peer.id,
                PeerKind::Chat => chat_id == -peer.id && !is_channel_chat_id(chat_id),
                PeerKind::Channel => {
                    chat_id != i64::MIN && channel_id_from_chat_id(chat_id) == Some(peer.id)
                }
            }
    }) else {
        return Ok(None);
    };
    let request = MessagesGetPeerDialogsRequest {
        peers: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![Box::new(InputDialogPeer::InputDialogPeer(
                InputDialogPeerConstructor {
                    peer: Box::new(input_peer_from_cached(cached)),
                },
            ))],
        })),
    };
    let MessagesPeerDialogs::MessagesPeerDialogs(reply) = invoke(request)?;
    Ok(reduce(chat_id, cached, &reply))
}

fn reduce(
    chat_id: i64,
    peer: &CachedPeer,
    reply: &MessagesPeerDialogsConstructor,
) -> Option<NotificationDialog> {
    // Compare raw peer kind and ID, not just an encoded integer. Ignore the
    // response's messages vector entirely (no preview mapping or indexing).
    let mut dialogs = vector_boxed_items(&reply.dialogs).filter_map(|item| match item {
        Dialog::Dialog(d) if matches_peer(peer, &d.peer) => Some(d),
        _ => None,
    });
    let dialog = dialogs.next()?;
    if dialogs.next().is_some() || dialog.read_inbox_max_id < 0 || dialog.unread_count < 0 {
        return None;
    }
    let (class, is_forum) = accessible_class(peer, reply)?;
    if dialog.view_forum_as_messages.is_some() && !is_forum {
        return None;
    }
    let PeerNotifySettings::PeerNotifySettings(settings) = dialog.notify_settings.as_ref();
    Some(NotificationDialog {
        chat_id,
        read_inbox_max_id: dialog.read_inbox_max_id,
        unread_count: dialog.unread_count,
        class,
        is_forum,
        mute_until: settings.mute_until,
        show_previews: settings
            .show_previews
            .as_deref()
            .map(|flag| matches!(flag, Bool::BoolTrue(_))),
    })
}

fn matches_peer(peer: &CachedPeer, tl: &Peer) -> bool {
    match (peer.kind, tl) {
        (PeerKind::User, Peer::PeerUser(u)) => peer.id == u.user_id,
        (PeerKind::Chat, Peer::PeerChat(c)) => peer.id == c.chat_id,
        (PeerKind::Channel, Peer::PeerChannel(c)) => peer.id == c.channel_id,
        _ => false,
    }
}

fn accessible_class(
    peer: &CachedPeer,
    reply: &MessagesPeerDialogsConstructor,
) -> Option<(NotificationPeerClass, bool)> {
    use NotificationPeerClass::{Chats, Users};
    if peer.kind == PeerKind::User {
        let mut users = vector_boxed_items(&reply.users).filter(|u| match u {
            User::User(u) => u.id == peer.id,
            User::UserEmpty(u) => u.id == peer.id,
        });
        return match (users.next()?, users.next()) {
            (User::User(u), None)
                if u.min.is_none() && u.deleted.is_none() && u.bot_forum_view.is_none() =>
            {
                Some((Users, false))
            }
            _ => None,
        };
    }

    let mut chats = vector_boxed_items(&reply.chats).filter(|c| match (peer.kind, c) {
        (PeerKind::Chat, Chat::Chat(c)) => c.id == peer.id,
        (PeerKind::Chat, Chat::ChatEmpty(c)) => c.id == peer.id,
        (PeerKind::Chat, Chat::ChatForbidden(c)) => c.id == peer.id,
        (PeerKind::Channel, Chat::Channel(c)) => c.id == peer.id,
        (PeerKind::Channel, Chat::ChannelForbidden(c)) => c.id == peer.id,
        _ => false,
    });
    match (chats.next()?, chats.next()) {
        (Chat::Chat(c), None)
            if c.left.is_none() && c.deactivated.is_none() && c.migrated_to.is_none() =>
        {
            Some((Chats, false))
        }
        (Chat::Channel(c), None) => accessible_channel_class(c),
        _ => None,
    }
}

fn accessible_channel_class(channel: &ChannelConstructor) -> Option<(NotificationPeerClass, bool)> {
    let forum = channel.forum.is_some();
    if channel.min.is_some()
        || channel.left.is_some()
        || (!forum && (channel.forum_tabs.is_some() || channel.forum_sidebar.is_some()))
        || channel.monoforum.is_some()
        || crate::dialogs::banned_view(channel.banned_rights.as_deref())
    {
        return None;
    }
    match (channel.broadcast.is_some(), channel.megagroup.is_some()) {
        (true, false) if !forum => Some((NotificationPeerClass::Broadcasts, false)),
        (false, true) => Some((NotificationPeerClass::Chats, forum)),
        _ => None,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/notification_dialog_tests.rs"]
mod tests;
