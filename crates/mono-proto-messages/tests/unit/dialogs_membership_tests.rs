use super::*;
use crate::{HashMap, HashMapExt};
use mono_proto::latest::api::{
    ChannelForbiddenConstructor, ChatConstructor, ChatForbiddenConstructor, ChatPhoto,
    ChatPhotoEmptyConstructor, Dialog, DialogConstructor, DialogFolderConstructor, Folder,
    FolderConstructor, Message, MessageAction, MessageActionEmptyConstructor,
    MessageServiceConstructor, MessagesDialogs, MessagesDialogsConstructor,
    MessagesDialogsSliceConstructor, Peer, PeerChatConstructor, PeerNotifySettings,
    PeerNotifySettingsConstructor, True, TrueConstructor, User, Vector, VectorConstructor,
};

fn flag(on: bool) -> Option<Box<True>> {
    on.then(|| Box::new(True::True(TrueConstructor {})))
}

fn basic_group(left: bool, deactivated: bool) -> TlChat {
    group(11, left, deactivated)
}

fn group(id: i64, left: bool, deactivated: bool) -> TlChat {
    TlChat::Chat(ChatConstructor {
        flags: 0,
        creator: None,
        left: flag(left),
        deactivated: flag(deactivated),
        call_active: None,
        call_not_empty: None,
        noforwards: None,
        id,
        title: "Comment group".into(),
        photo: Box::new(ChatPhoto::ChatPhotoEmpty(ChatPhotoEmptyConstructor {})),
        participants_count: 3,
        date: 20,
        version: 1,
        migrated_to: None,
        admin_rights: None,
        default_banned_rights: None,
    })
}

#[test]
fn history_retention_requires_matching_policy_and_plain_text() {
    use mono_proto::latest::api::{MessagesMessages, MessagesMessagesConstructor};
    for (peer, protected, ttl, expected) in [
        (3, false, None, Some(true)),
        (3, true, None, Some(false)),
        (4, false, None, None),
        (4, false, Some(0), Some(false)),
    ] {
        let mut chat = group(peer, false, false);
        let TlChat::Chat(c) = &mut chat else {
            unreachable!()
        };
        c.noforwards = flag(protected);
        let mut message = super::header_tests::text_message(5, 1);
        let Message::Message(m) = &mut message else {
            unreachable!()
        };
        m.ttl_period = ttl;
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: boxed_vec(vec![message]),
            chats: boxed_vec(vec![chat]),
            users: boxed_vec(vec![]),
            topics: boxed_vec(vec![]),
        });
        let page = super::history::history_page_from_response(
            response,
            &mut HashMap::new(),
            &mut Default::default(),
        )
        .unwrap();
        let dto = &page.messages[0];
        assert_eq!(dto.safe_to_retain, expected);
        let mut legacy = serde_json::to_value(dto).unwrap();
        legacy.as_object_mut().unwrap().remove("safe_to_retain");
        assert_eq!(
            serde_json::from_value::<crate::MessageDto>(legacy)
                .unwrap()
                .safe_to_retain,
            None
        );
    }
    // Private dialogs (chat_id > 0) and messages with entities/replies/media are also retainable
    // unless marked noforwards, ttl, or restricted.
    {
        let mut message = super::header_tests::text_message(6, 1);
        let Message::Message(m) = &mut message else {
            unreachable!()
        };
        m.peer_id = Box::new(Peer::PeerUser(
            mono_proto::latest::api::PeerUserConstructor { user_id: 99 },
        ));
        let user = User::User(mono_proto::latest::api::UserConstructor {
            flags: 0,
            flags2: 0,
            self_: None,
            contact: None,
            mutual_contact: None,
            deleted: None,
            bot: None,
            bot_chat_history: None,
            bot_nochats: None,
            verified: None,
            restricted: None,
            min: None,
            bot_inline_geo: None,
            support: None,
            scam: None,
            apply_min_photo: None,
            fake: None,
            bot_attach_menu: None,
            premium: None,
            attach_menu_enabled: None,
            bot_can_edit: None,
            close_friend: None,
            stories_hidden: None,
            stories_unavailable: None,
            contact_require_premium: None,
            bot_business: None,
            bot_has_main_app: None,
            bot_forum_view: None,
            bot_forum_can_manage_topics: None,
            bot_can_manage_bots: None,
            bot_guestchat: None,
            bot_guard: None,
            bot_forum_sidebar: None,
            id: 99,
            access_hash: Some(42),
            first_name: Some("Alice".into()),
            last_name: None,
            username: None,
            phone: None,
            photo: None,
            status: None,
            bot_info_version: None,
            restriction_reason: None,
            bot_inline_placeholder: None,
            lang_code: None,
            emoji_status: None,
            usernames: None,
            stories_max_id: None,
            color: None,
            profile_color: None,
            bot_active_users: None,
            bot_verification_icon: None,
            send_paid_messages_stars: None,
            linked_community_id: None,
        });
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: boxed_vec(vec![message]),
            chats: boxed_vec(vec![]),
            users: boxed_vec(vec![user]),
            topics: boxed_vec(vec![]),
        });
        let page = super::history::history_page_from_response(
            response,
            &mut HashMap::new(),
            &mut Default::default(),
        )
        .unwrap();
        assert_eq!(page.messages[0].safe_to_retain, Some(true));
    }
}

#[test]
fn exact_tgs_requires_fresh_peer_policy_and_document_identity() {
    use mono_proto::latest::api::*;
    let revision = TgsRevision {
        document_id: 7,
        message_revision: 20,
        byte_size: 128,
    };
    for case in [
        "eligible",
        "protected",
        "missing peer",
        "wrong peer",
        "left",
        "spoiler",
        "ttl",
        "edited",
        "wrong document",
        "wrong size",
        "webm",
        "duplicate",
    ] {
        let mut message = super::header_tests::text_message(5, 1);
        let Message::Message(m) = &mut message else {
            unreachable!()
        };
        m.date = 20;
        m.edit_date = (case == "edited").then_some(30);
        m.media = Some(Box::new(MessageMedia::MessageMediaDocument(
            MessageMediaDocumentConstructor {
                flags: 0,
                nopremium: None,
                spoiler: flag(case == "spoiler"),
                video: None,
                round: None,
                voice: None,
                document: Some(Box::new(Document::Document(DocumentConstructor {
                    flags: 0,
                    id: if case == "wrong document" { 8 } else { 7 },
                    access_hash: 11,
                    file_reference: vec![13],
                    date: 20,
                    mime_type: if case == "webm" {
                        "video/webm"
                    } else {
                        "application/x-tgsticker"
                    }
                    .into(),
                    size: if case == "wrong size" { 129 } else { 128 },
                    thumbs: None,
                    video_thumbs: None,
                    dc_id: 2,
                    attributes: boxed_vec(vec![
                        DocumentAttribute::DocumentAttributeSticker(
                            DocumentAttributeStickerConstructor {
                                flags: 0,
                                mask: None,
                                alt: String::new(),
                                stickerset: Box::new(InputStickerSet::InputStickerSetEmpty(
                                    InputStickerSetEmptyConstructor {},
                                )),
                                mask_coords: None,
                            },
                        ),
                        DocumentAttribute::DocumentAttributeAnimated(
                            DocumentAttributeAnimatedConstructor {},
                        ),
                    ]),
                }))),
                alt_documents: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: (case == "ttl").then_some(10),
            },
        )));
        let mut chat = group(
            if case == "wrong peer" { 4 } else { 3 },
            case == "left",
            false,
        );
        let TlChat::Chat(c) = &mut chat else {
            unreachable!()
        };
        c.noforwards = flag(case == "protected");
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: boxed_vec(if case == "duplicate" {
                vec![message.clone(), message]
            } else {
                vec![message]
            }),
            chats: boxed_vec(if case == "missing peer" {
                vec![]
            } else {
                vec![chat]
            }),
            users: boxed_vec(vec![]),
            topics: boxed_vec(vec![]),
        });
        let actual = super::history::exact_tgs_from_response(response, -3, 1, revision).unwrap();
        assert_eq!(actual.is_some(), case == "eligible", "{case}");
        if let Some(crate::media_location::MediaLocation::Document {
            id,
            dc_id,
            file_reference,
            thumb_size,
            ..
        }) = actual
        {
            assert_eq!((id, dc_id, file_reference), (7, 2, vec![13]));
            assert!(thumb_size.is_empty());
        }
    }
}

#[test]
fn joined_group_is_not_left() {
    let (id, meta) = chat_meta_from_tl(&basic_group(false, false)).expect("meta");
    assert_eq!(id, 11);
    assert!(meta.is_group);
    assert!(!meta.left);
}

#[test]
fn left_group_reports_membership_loss() {
    let (_, meta) = chat_meta_from_tl(&basic_group(true, false)).expect("meta");
    assert!(meta.left);
}

#[test]
fn migrated_group_reports_membership_loss() {
    let (_, meta) = chat_meta_from_tl(&basic_group(false, true)).expect("meta");
    assert!(meta.left);
}

#[test]
fn forbidden_peers_are_left() {
    let chat = TlChat::ChatForbidden(ChatForbiddenConstructor {
        id: 12,
        title: "Gone".into(),
    });
    let (_, meta) = chat_meta_from_tl(&chat).expect("meta");
    assert!(meta.left, "a forbidden group cannot be a membership");

    let channel = TlChat::ChannelForbidden(ChannelForbiddenConstructor {
        flags: 0,
        broadcast: None,
        megagroup: flag(true),
        monoforum: None,
        id: 13,
        access_hash: 99,
        title: "Gone too".into(),
        until_date: None,
    });
    let (_, meta) = chat_meta_from_tl(&channel).expect("meta");
    assert!(meta.left, "a forbidden channel cannot be a membership");
}

fn boxed_vec<T>(items: Vec<T>) -> Box<Vector<Box<T>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items.into_iter().map(Box::new).collect(),
    }))
}

fn notify() -> PeerNotifySettings {
    PeerNotifySettings::PeerNotifySettings(PeerNotifySettingsConstructor {
        flags: 0,
        show_previews: None,
        silent: None,
        mute_until: None,
        ios_sound: None,
        android_sound: None,
        other_sound: None,
        stories_muted: None,
        stories_hide_sender: None,
        stories_ios_sound: None,
        stories_android_sound: None,
        stories_other_sound: None,
    })
}

fn chat_dialog(chat_id: i64) -> Dialog {
    Dialog::Dialog(DialogConstructor {
        flags: 0,
        pinned: None,
        unread_mark: None,
        view_forum_as_messages: None,
        spam: None,
        peer: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id })),
        top_message: 1,
        read_inbox_max_id: 1,
        read_outbox_max_id: 0,
        unread_count: 6,
        unread_mentions_count: 0,
        unread_reactions_count: 0,
        unread_poll_votes_count: 0,
        notify_settings: Box::new(notify()),
        pts: None,
        draft: None,
        folder_id: None,
        ttl_period: None,
    })
}

fn service_message(chat_id: i64, id: i32, date: i32) -> Message {
    Message::MessageService(MessageServiceConstructor {
        flags: 0,
        out: None,
        mentioned: None,
        media_unread: None,
        reactions_are_possible: None,
        silent: None,
        post: None,
        legacy: None,
        id,
        from_id: None,
        peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id })),
        saved_peer_id: None,
        reply_to: None,
        date,
        action: Box::new(MessageAction::MessageActionEmpty(
            MessageActionEmptyConstructor {},
        )),
        reactions: None,
        ttl_period: None,
    })
}

#[test]
fn dialogs_page_continues_from_raw_slice_but_not_full_response() {
    let mut dialogs = (1..=39).map(chat_dialog).collect::<Vec<_>>();
    dialogs.push(Dialog::DialogFolder(DialogFolderConstructor {
        flags: 0,
        pinned: None,
        folder: Box::new(Folder::Folder(FolderConstructor {
            flags: 0,
            autofill_new_broadcasts: None,
            autofill_public_groups: None,
            autofill_new_correspondents: None,
            id: 1,
            title: "Archive".into(),
            photo: None,
        })),
        peer: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 90 })),
        top_message: 1,
        unread_muted_peers_count: 11,
        unread_unmuted_peers_count: 3,
        unread_muted_messages_count: 194,
        unread_unmuted_messages_count: 0,
    }));
    let mut peers = HashMap::new();
    let mut media = crate::media::MediaIndex::default();
    let mut channel_pts = HashMap::new();
    let first = get_dialogs::map_dialogs_page(
        MessagesDialogs::MessagesDialogsSlice(MessagesDialogsSliceConstructor {
            flags: 0,
            topics: None,
            count: 80,
            dialogs: boxed_vec(dialogs),
            messages: boxed_vec(vec![
                service_message(39, 1, 100),
                service_message(39, 2, 300),
                service_message(90, 1, 400),
            ]),
            chats: boxed_vec((1..=39).map(|id| group(id, false, false)).collect()),
            users: boxed_vec(vec![]),
        }),
        &mut peers,
        &mut media,
        &mut channel_pts,
    )
    .expect("slice");
    assert!(first.is_slice);
    assert_eq!(first.archive_unread_chats, Some(14));
    assert_eq!(first.raw_count, 40);
    assert_eq!(first.chats.len(), 39);
    assert_eq!(
        first.next_cursor,
        Some(crate::DialogsCursorDto {
            offset_date: 100,
            offset_id: 1,
            offset_peer_id: -39,
        }),
    );

    let last = get_dialogs::map_dialogs_page(
        MessagesDialogs::MessagesDialogs(MessagesDialogsConstructor {
            flags: 0,
            topics: None,
            dialogs: boxed_vec((40..80).map(chat_dialog).collect()),
            messages: boxed_vec(vec![service_message(79, 1, 50)]),
            chats: boxed_vec((40..80).map(|id| group(id, false, false)).collect()),
            users: boxed_vec(vec![]),
        }),
        &mut peers,
        &mut media,
        &mut channel_pts,
    )
    .expect("full response");
    assert!(!last.is_slice);
    assert_eq!(last.raw_count, 40);
    assert_eq!(last.chats.len(), 40);
    assert_eq!(last.next_cursor, None);
}

#[test]
fn short_raw_dialog_slice_is_terminal_even_without_a_cursor() {
    let mut page = crate::DialogsPageDto {
        chats: vec![],
        raw_count: 0,
        next_cursor: None,
        is_slice: true,
        archive_unread_chats: None,
    };
    get_dialogs::finish_short_dialogs_slice(&mut page, 40);
    assert!(!page.is_slice);
    assert_eq!(page.next_cursor, None);

    page.is_slice = true;
    page.raw_count = 40;
    get_dialogs::finish_short_dialogs_slice(&mut page, 40);
    assert!(page.is_slice);
    assert_eq!(page.next_cursor, None);

    page.is_slice = true;
    page.raw_count = 39;
    page.next_cursor = Some(crate::DialogsCursorDto {
        offset_date: 100,
        offset_id: 20,
        offset_peer_id: 30,
    });
    get_dialogs::finish_short_dialogs_slice(&mut page, 40);
    assert!(!page.is_slice);
    assert_eq!(page.next_cursor, None);
}

#[test]
fn first_dialogs_page_requires_pinned_dialogs_after_get_dialogs_succeeds() {
    let mut peers = HashMap::new();
    let mut media = crate::media::MediaIndex::default();
    let mut channel_pts = HashMap::new();
    let page = get_dialogs::map_dialogs_page(
        MessagesDialogs::MessagesDialogs(MessagesDialogsConstructor {
            flags: 0,
            topics: None,
            dialogs: boxed_vec(vec![chat_dialog(11)]),
            messages: boxed_vec(vec![]),
            chats: boxed_vec(vec![basic_group(false, false)]),
            users: boxed_vec(vec![]),
        }),
        &mut peers,
        &mut media,
        &mut channel_pts,
    )
    .expect("getDialogs success");
    let first = crate::DialogsCursorDto {
        offset_date: 0,
        offset_id: 0,
        offset_peer_id: 0,
    };
    use get_dialogs::PinnedDialogs;
    let fallback =
        get_dialogs::finish_dialogs_page(page.clone(), first, PinnedDialogs::BestEffort, || {
            Err(crate::MtprotoError::Message("pins unavailable".into()))
        })
        .expect("legacy list keeps regular dialogs");
    assert_eq!(fallback.chats.len(), 1);
    assert_eq!(fallback.chats[0].id, -11);
    let deferred =
        get_dialogs::finish_dialogs_page(page.clone(), first, PinnedDialogs::Deferred, || {
            panic!("ordinary startup head must not request pins")
        })
        .expect("startup list publishes ordinary dialogs");
    assert_eq!(deferred.chats[0].id, -11);
    let error =
        get_dialogs::finish_dialogs_page(page.clone(), first, PinnedDialogs::Required, || {
            Err(crate::MtprotoError::Message(
                "RPC 420: FLOOD_WAIT_17".into(),
            ))
        })
        .expect_err("required pinned dialogs failed");
    assert_eq!(error.to_string(), "RPC 420: FLOOD_WAIT_17");

    let pinned = map_peer_dialogs(
        &mut peers,
        &mut media,
        &mut channel_pts,
        boxed_vec(vec![chat_dialog(12)]),
        boxed_vec(vec![]),
        boxed_vec(vec![group(12, false, false)]),
        boxed_vec(vec![]),
    );
    let complete = get_dialogs::finish_dialogs_page(page, first, PinnedDialogs::Required, || {
        Ok(crate::PinnedDialogsDto {
            chats: pinned,
            archive_unread_chats: Some(7),
        })
    })
    .expect("both RPCs succeeded");
    assert_eq!(complete.archive_unread_chats, Some(7));
    assert_eq!(complete.raw_count, 1);
    assert_eq!(complete.next_cursor, None);
    let rows: Vec<_> = complete
        .chats
        .iter()
        .map(|chat| (chat.id, chat.pinned))
        .collect();
    assert_eq!(rows, [(-12, true), (-11, false)]);
}

#[test]
fn dialog_keeps_the_server_draft_text_peer_and_revision() {
    use mono_proto::latest::api::{DraftMessage, DraftMessageConstructor};

    let mut dialog = chat_dialog(11);
    let Dialog::Dialog(fields) = &mut dialog else {
        unreachable!()
    };
    fields.draft = Some(Box::new(DraftMessage::DraftMessage(
        DraftMessageConstructor {
            flags: 0,
            no_webpage: None,
            invert_media: None,
            reply_to: None,
            message: "first line\n  second line".into(),
            entities: None,
            media: None,
            date: 90,
            effect: None,
            suggested_post: None,
            rich_message: None,
            ai_style: None,
        },
    )));
    let out = map_peer_dialogs(
        &mut HashMap::new(),
        &mut crate::media::MediaIndex::default(),
        &mut HashMap::new(),
        boxed_vec(vec![dialog]),
        boxed_vec(vec![]),
        boxed_vec(vec![group(11, false, false)]),
        boxed_vec(vec![]),
    );
    let draft = out[0].cloud_draft.as_ref().expect("server draft on dialog");
    assert_eq!((draft.chat_id, draft.thread_id, draft.date), (-11, 0, 90));
    assert_eq!(draft.text, "first line\n  second line");
    assert!(!draft.has_unsupported_content);
}

#[test]
fn left_dialogs_are_kept_so_room_can_hide_them() {
    let mut peers = HashMap::new();
    let mut media = crate::media::MediaIndex::default();
    let mut channel_pts = HashMap::new();
    let out = map_peer_dialogs(
        &mut peers,
        &mut media,
        &mut channel_pts,
        boxed_vec(vec![chat_dialog(11), chat_dialog(12)]),
        boxed_vec(Vec::<Message>::new()),
        boxed_vec(vec![group(11, true, false), group(12, false, false)]),
        boxed_vec(Vec::<User>::new()),
    );
    let left = out
        .iter()
        .find(|c| c.id == crate::peers::chat_id_for_chat(11));
    let joined = out
        .iter()
        .find(|c| c.id == crate::peers::chat_id_for_chat(12));
    assert!(left.expect("left dialog").left);
    assert!(!joined.expect("joined dialog").left);
}

#[test]
fn unknown_peer_dialogs_are_dropped() {
    let mut peers = HashMap::new();
    let mut media = crate::media::MediaIndex::default();
    let mut channel_pts = HashMap::new();
    let out = map_peer_dialogs(
        &mut peers,
        &mut media,
        &mut channel_pts,
        boxed_vec(vec![chat_dialog(99)]),
        boxed_vec(Vec::<Message>::new()),
        boxed_vec(Vec::<TlChat>::new()),
        boxed_vec(Vec::<User>::new()),
    );
    assert!(out.is_empty());
}

fn photo_policy_channel(protected: bool) -> TlChat {
    use mono_proto::latest::api::ChannelConstructor;
    TlChat::Channel(ChannelConstructor {
        flags: 0,
        creator: None,
        left: None,
        broadcast: None,
        verified: None,
        megagroup: None,
        restricted: None,
        signatures: None,
        min: None,
        scam: None,
        has_link: None,
        has_geo: None,
        slowmode_enabled: None,
        call_active: None,
        call_not_empty: None,
        fake: None,
        gigagroup: None,
        noforwards: flag(protected),
        join_to_send: None,
        join_request: None,
        forum: None,
        flags2: 0,
        stories_hidden: None,
        stories_hidden_min: None,
        stories_unavailable: None,
        signature_profiles: None,
        autotranslation: None,
        broadcast_messages_allowed: None,
        monoforum: None,
        forum_tabs: None,
        in_news: None,
        forum_sidebar: None,
        id: 3,
        access_hash: None,
        title: String::new(),
        username: None,
        photo: Box::new(ChatPhoto::ChatPhotoEmpty(ChatPhotoEmptyConstructor {})),
        date: 0,
        restriction_reason: None,
        admin_rights: None,
        banned_rights: None,
        default_banned_rights: None,
        participants_count: None,
        usernames: None,
        stories_max_id: None,
        color: None,
        profile_color: None,
        emoji_status: None,
        level: None,
        subscription_until_date: None,
        bot_verification_icon: None,
        send_paid_messages_stars: None,
        linked_monoforum_id: None,
        linked_community_id: None,
        pinned_msg_id: None,
    })
}

#[test]
fn history_photo_save_requires_ordinary_photo_and_known_unrestricted_channel() {
    use mono_proto::latest::api::*;
    for case in [
        "ordinary",
        "unknown",
        "protected",
        "noforwards",
        "ttl_period",
        "ttl_seconds",
        "spoiler",
        "missing_photo",
        "minimal",
        "forbidden",
        "text",
    ] {
        let mut message = super::header_tests::text_message(5, 1);
        let Message::Message(m) = &mut message else {
            unreachable!()
        };
        m.peer_id = Box::new(Peer::PeerChannel(PeerChannelConstructor { channel_id: 3 }));
        m.noforwards = flag(case == "noforwards");
        m.ttl_period = (case == "ttl_period").then_some(10);
        if case != "text" {
            m.media = Some(Box::new(MessageMedia::MessageMediaPhoto(
                MessageMediaPhotoConstructor {
                    flags: 0,
                    spoiler: flag(case == "spoiler"),
                    ttl_seconds: (case == "ttl_seconds").then_some(10),
                    live_photo: None,
                    video: None,
                    photo: (case != "missing_photo").then(|| {
                        Box::new(Photo::Photo(PhotoConstructor {
                            flags: 0,
                            has_stickers: None,
                            id: 12,
                            access_hash: 34,
                            file_reference: vec![1],
                            date: 1,
                            sizes: boxed_vec(vec![
                                PhotoSize::PhotoSize(PhotoSizeConstructor {
                                    type_: "m".into(),
                                    w: 16,
                                    h: 16,
                                    size: 80,
                                }),
                                PhotoSize::PhotoSize(PhotoSizeConstructor {
                                    type_: "x".into(),
                                    w: 32,
                                    h: 32,
                                    size: 123,
                                }),
                            ]),
                            video_sizes: None,
                            dc_id: 2,
                        }))
                    }),
                },
            )));
        }
        let chats = (case != "unknown")
            .then(|| {
                let mut chat = photo_policy_channel(case == "protected");
                if let TlChat::Channel(c) = &mut chat {
                    c.min = flag(case == "minimal");
                    if case == "forbidden" {
                        return TlChat::ChannelForbidden(ChannelForbiddenConstructor {
                            flags: 0,
                            broadcast: None,
                            megagroup: None,
                            monoforum: None,
                            id: c.id,
                            access_hash: 99,
                            title: String::new(),
                            until_date: None,
                        });
                    }
                }
                chat
            })
            .into_iter()
            .collect();
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: boxed_vec(vec![message]),
            chats: boxed_vec(chats),
            users: boxed_vec(vec![]),
            topics: boxed_vec(vec![]),
        });
        let chat_id = crate::peers::chat_id_for_channel(3);
        let lookup = |peer, ty| {
            super::history::exact_photo_from_response(response.clone(), peer, 1, 12, ty).unwrap()
        };
        assert_eq!(
            lookup(chat_id, "x").map(|p| p.file_size),
            (case == "ordinary").then_some(123),
            "{case}"
        );
        assert!(lookup(crate::peers::chat_id_for_channel(4), "x").is_none());
        assert!(lookup(chat_id, "m").is_none());
        let inline = super::history::inline_photo_from_response(
            response.clone(), chat_id, 1, 12, "x", 100,
        )
        .unwrap();
        assert_eq!(
            inline.as_ref().map(|photo| (photo.thumb_size.as_str(), photo.file_size)),
            (case == "ordinary").then_some(("m", 80)),
            "{case}"
        );
        let page = super::history::history_page_from_response(
            response,
            &mut HashMap::new(),
            &mut Default::default(),
        )
        .unwrap();
        assert_eq!(
            page.messages[0].photo_candidate.as_ref().map(|p| (
                p.photo_id,
                p.thumb_size.as_str(),
                p.file_size
            )),
            (case == "ordinary").then_some((12, "x", 123)),
            "{case}"
        );
        assert_eq!(
            page.messages[0].photo_save_eligible,
            (case == "ordinary").then_some(true),
            "{case}"
        );
    }
}
