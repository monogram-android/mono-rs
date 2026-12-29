use super::*;
use mono_proto::codec::{Decoder, Limits, TlDecode};
use mono_proto::latest::api::*;

fn vector<T>(items: Vec<T>) -> Box<Vector<Box<T>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items.into_iter().map(Box::new).collect(),
    }))
}

fn cached(kind: PeerKind) -> CachedPeer {
    CachedPeer {
        kind,
        id: 42,
        access_hash: 123,
        min_hash: false,
    }
}

fn dialog(peer: Peer, mute_until: Option<i32>) -> Dialog {
    Dialog::Dialog(DialogConstructor {
        flags: 0,
        pinned: None,
        unread_mark: None,
        view_forum_as_messages: None,
        spam: None,
        peer: Box::new(peer),
        top_message: 10,
        read_inbox_max_id: 7,
        read_outbox_max_id: 9,
        unread_count: 3,
        unread_mentions_count: 1,
        unread_reactions_count: 1,
        unread_poll_votes_count: 0,
        notify_settings: Box::new(PeerNotifySettings::PeerNotifySettings(
            PeerNotifySettingsConstructor {
                flags: 0,
                show_previews: None,
                silent: None,
                mute_until,
                ios_sound: None,
                android_sound: None,
                other_sound: None,
                stories_muted: None,
                stories_hide_sender: None,
                stories_ios_sound: None,
                stories_android_sound: None,
                stories_other_sound: None,
            },
        )),
        pts: None,
        draft: None,
        folder_id: None,
        ttl_period: None,
    })
}

fn group(id: i64, left: bool) -> Chat {
    Chat::Chat(ChatConstructor {
        flags: 0,
        creator: None,
        left: left.then(|| Box::new(True::True(TrueConstructor {}))),
        deactivated: None,
        call_active: None,
        call_not_empty: None,
        noforwards: None,
        id,
        title: "private fixture title".into(),
        photo: Box::new(ChatPhoto::ChatPhotoEmpty(ChatPhotoEmptyConstructor {})),
        participants_count: 2,
        date: 0,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    })
}

fn reply(
    dialogs: Vec<Dialog>,
    chats: Vec<Chat>,
    users: Vec<User>,
) -> MessagesPeerDialogsConstructor {
    MessagesPeerDialogsConstructor {
        flags: 0,
        topics: None,
        dialogs: vector(dialogs),
        // An unrelated preview must not affect exact dialog metadata.
        messages: vector(vec![Message::MessageEmpty(MessageEmptyConstructor {
            flags: 0,
            id: 999,
            peer_id: None,
        })]),
        chats: vector(chats),
        users: vector(users),
        state: Box::new(UpdatesState::UpdatesState(UpdatesStateConstructor {
            pts: 90,
            qts: 0,
            date: 5,
            seq: 1,
            unread_count: 123,
        })),
    }
}

fn chat_dialog(id: i64, mute: Option<i32>) -> Dialog {
    dialog(Peer::PeerChat(PeerChatConstructor { chat_id: id }), mute)
}

#[test]
fn notification_dialog_adapter_requests_one_exact_peer_and_preserves_settings_presence() {
    let peers = [(-42, cached(PeerKind::Chat))].into_iter().collect();
    for (mute, previews) in [
        (None, None),
        (Some(0), Some(false)),
        (Some(123), Some(true)),
        (Some(i32::MAX), None),
    ] {
        let value = lookup(&peers, -42, |request| {
            let [input] = crate::peers::vector_items(&request.peers) else {
                panic!("expected exactly one input dialog peer");
            };
            assert_eq!(
                input.as_ref(),
                &InputDialogPeer::InputDialogPeer(InputDialogPeerConstructor {
                    peer: Box::new(InputPeer::InputPeerChat(InputPeerChatConstructor {
                        chat_id: 42
                    })),
                })
            );
            let mut exact = chat_dialog(42, mute);
            let Dialog::Dialog(dialog) = &mut exact else {
                unreachable!();
            };
            let PeerNotifySettings::PeerNotifySettings(settings) = dialog.notify_settings.as_mut();
            settings.show_previews = previews.map(|enabled| {
                Box::new(if enabled {
                    Bool::BoolTrue(BoolTrueConstructor {})
                } else {
                    Bool::BoolFalse(BoolFalseConstructor {})
                })
            });
            Ok(MessagesPeerDialogs::MessagesPeerDialogs(reply(
                vec![chat_dialog(12, Some(55)), exact],
                vec![group(12, false), group(42, false)],
                vec![],
            )))
        })
        .unwrap();
        assert_eq!(
            value,
            Some(NotificationDialog {
                chat_id: -42,
                read_inbox_max_id: 7,
                unread_count: 3,
                class: NotificationPeerClass::Chats,
                is_forum: false,
                mute_until: mute,
                show_previews: previews,
            })
        );
    }
}

#[test]
fn notification_dialog_adapter_skips_unknown_and_incompatible_cache_entries() {
    let mut peers = HashMap::default();
    let invoke = |_| panic!("must not invoke without an exact usable cached peer");
    assert_eq!(lookup(&peers, -42, invoke).unwrap(), None);
    peers.insert(-42, cached(PeerKind::User));
    assert_eq!(lookup(&peers, -42, invoke).unwrap(), None);
    for entry in [
        CachedPeer {
            min_hash: true,
            ..cached(PeerKind::User)
        },
        CachedPeer {
            access_hash: 0,
            ..cached(PeerKind::User)
        },
    ] {
        peers.insert(42, entry);
        assert_eq!(lookup(&peers, 42, invoke).unwrap(), None);
    }
    peers.insert(i64::MIN, cached(PeerKind::Channel));
    assert_eq!(lookup(&peers, i64::MIN, invoke).unwrap(), None);
}

#[test]
fn notification_dialog_adapter_propagates_rpc_failure() {
    let peers = [(-42, cached(PeerKind::Chat))].into_iter().collect();
    assert!(
        matches!(lookup(&peers, -42, |_| Err(MtprotoError::Message("fixture failure".into()))),
        Err(MtprotoError::Message(message)) if message == "fixture failure")
    );
}

#[test]
fn notification_dialog_rejects_missing_ambiguous_or_inaccessible_evidence() {
    let forbidden = Chat::ChatForbidden(ChatForbiddenConstructor {
        id: 42,
        title: String::new(),
    });
    let cases = [
        (vec![], vec![group(42, false)]),
        (vec![chat_dialog(12, None)], vec![group(42, false)]),
        (
            vec![dialog(
                Peer::PeerUser(PeerUserConstructor { user_id: 42 }),
                None,
            )],
            vec![group(42, false)],
        ),
        (
            vec![chat_dialog(42, None), chat_dialog(42, None)],
            vec![group(42, false)],
        ),
        (vec![chat_dialog(42, None)], vec![group(12, false)]),
        (vec![chat_dialog(42, None)], vec![group(42, true)]),
        (vec![chat_dialog(42, None)], vec![forbidden.clone()]),
        (
            vec![chat_dialog(42, None)],
            vec![group(42, false), forbidden],
        ),
    ];
    for (dialogs, chats) in cases {
        assert_eq!(
            reduce(-42, &cached(PeerKind::Chat), &reply(dialogs, chats, vec![])),
            None
        );
    }
}

#[test]
fn notification_dialog_requires_full_active_user() {
    for (flags, flags2, expected) in [
        (0, 0, Some(NotificationPeerClass::Users)),
        (UserConstructor::MIN_FLAG, 0, None),
        (UserConstructor::DELETED_FLAG, 0, None),
        (0, UserConstructor::BOT_FORUM_VIEW_FLAG, None),
    ] {
        // user constructor, flags, flags2, id; no optional payloads.
        let mut bytes = UserConstructor::ID.to_le_bytes().to_vec();
        bytes.extend(flags.to_le_bytes());
        bytes.extend(flags2.to_le_bytes());
        bytes.extend(42_i64.to_le_bytes());
        let user = User::decode(&mut Decoder::new(&bytes, Limits::default()).unwrap()).unwrap();
        let d = dialog(Peer::PeerUser(PeerUserConstructor { user_id: 42 }), None);
        assert_eq!(
            reduce(
                42,
                &cached(PeerKind::User),
                &reply(vec![d], vec![], vec![user])
            )
            .map(|d| d.class),
            expected
        );
    }
}

#[test]
fn notification_dialog_classifies_channels_and_excludes_partial_or_left() {
    use ChannelConstructor as C;
    for (flags, flags2, expected) in [
        (
            C::BROADCAST_FLAG,
            0,
            Some((NotificationPeerClass::Broadcasts, false)),
        ),
        (
            C::MEGAGROUP_FLAG,
            0,
            Some((NotificationPeerClass::Chats, false)),
        ),
        (C::MEGAGROUP_FLAG | C::MIN_FLAG, 0, None),
        (C::MEGAGROUP_FLAG | C::LEFT_FLAG, 0, None),
        (C::MEGAGROUP_FLAG | C::BANNED_RIGHTS_FLAG, 0, None),
        (
            C::MEGAGROUP_FLAG | C::FORUM_FLAG,
            0,
            Some((NotificationPeerClass::Chats, true)),
        ),
        (C::MEGAGROUP_FLAG, C::FORUM_TABS_FLAG, None),
        (C::MEGAGROUP_FLAG, C::FORUM_SIDEBAR_FLAG, None),
        (C::BROADCAST_FLAG, C::MONOFORUM_FLAG, None),
        (0, 0, None),
    ] {
        let mut bytes = C::ID.to_le_bytes().to_vec();
        bytes.extend(flags.to_le_bytes());
        bytes.extend(flags2.to_le_bytes());
        bytes.extend(42_i64.to_le_bytes());
        bytes.extend([0; 4]); // empty title
        bytes.extend(ChatPhotoEmptyConstructor::ID.to_le_bytes());
        bytes.extend(0_i32.to_le_bytes()); // date
        if flags & C::BANNED_RIGHTS_FLAG != 0 {
            bytes.extend(ChatBannedRightsConstructor::ID.to_le_bytes());
            bytes.extend(ChatBannedRightsConstructor::VIEW_MESSAGES_FLAG.to_le_bytes());
            bytes.extend(i32::MAX.to_le_bytes()); // until_date
        }
        let channel = Chat::decode(&mut Decoder::new(&bytes, Limits::default()).unwrap()).unwrap();
        let d = dialog(
            Peer::PeerChannel(PeerChannelConstructor { channel_id: 42 }),
            None,
        );
        let chat_id = crate::peers::chat_id_for_channel(42);
        assert_eq!(
            reduce(
                chat_id,
                &cached(PeerKind::Channel),
                &reply(vec![d], vec![channel], vec![])
            )
            .map(|d| (d.class, d.is_forum)),
            expected
        );
    }
}
