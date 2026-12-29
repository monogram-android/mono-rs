use super::*;

use crate::{HashMap, HashMapExt};

use mono_proto::codec::{Encoder, TlEncode};
use mono_proto::latest::api::{
    MessageReactions, MessageReactionsConstructor, Peer, PeerUserConstructor, Update,
    UpdateBotStoppedConstructor, UpdateChannelReadMessagesContentsConstructor,
    UpdateChannelTooLongConstructor, UpdateDeleteChannelMessagesConstructor,
    UpdateDeleteMessagesConstructor, UpdateMessageReactionsConstructor,
    UpdatePtsChangedConstructor, UpdateReadChannelDiscussionInboxConstructor,
    UpdateReadMessagesContentsConstructor, UpdateShortConstructor, Updates, UpdatesConstructor,
    Vector, VectorConstructor,
};

#[test]
fn poll_results_become_durable_invalidation_without_advancing_pts() {
    use mono_proto::latest::api::{
        PollResults, PollResultsConstructor, UpdateMessagePollConstructor,
    };
    let update = Update::UpdateMessagePoll(UpdateMessagePollConstructor {
        flags: 0,
        peer: None,
        msg_id: None,
        top_msg_id: None,
        poll_id: i64::MAX,
        poll: None,
        results: Box::new(PollResults::PollResults(PollResultsConstructor {
            flags: 4,
            min: None,
            has_unread_votes: None,
            can_view_stats: None,
            results: None,
            total_voters: Some(12),
            recent_voters: None,
            solution: None,
            solution_entities: None,
            solution_media: None,
        })),
    });
    let mut state = cursor();
    let before = (state.pts, state.qts, state.seq);
    let bytes = encode(Updates::UpdateShort(UpdateShortConstructor {
        update: Box::new(update),
        date: 101,
    }));
    let events = apply(&bytes, &mut state).unwrap();
    assert_eq!((state.pts, state.qts, state.seq), before);
    assert!(
        matches!(events.as_slice(),[UpdateEventDto::PollChanged {poll_id}] if *poll_id==i64::MAX)
    );
    let restored: Vec<UpdateEventDto> =
        serde_json::from_slice(&serde_json::to_vec(&events).unwrap()).unwrap();
    assert!(
        matches!(restored.as_slice(),[UpdateEventDto::PollChanged {poll_id}] if *poll_id==i64::MAX)
    );
}

#[test]
fn cloud_draft_changes_are_typed_serializable_events_instead_of_ignored_updates() {
    use mono_proto::latest::api::{
        DraftMessage, DraftMessageEmptyConstructor, UpdateDraftMessageConstructor,
    };
    let update = Update::UpdateDraftMessage(UpdateDraftMessageConstructor {
        flags: 1,
        peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
        top_msg_id: Some(99),
        saved_peer_id: None,
        draft: Box::new(DraftMessage::DraftMessageEmpty(
            DraftMessageEmptyConstructor {
                flags: 1,
                date: Some(123),
                ai_style: None,
            },
        )),
    });
    let mut events = Vec::new();
    collect_other_updates(
        std::iter::once(&update),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert_eq!(events.len(), 1);
    let encoded = serde_json::to_vec(&events).unwrap();
    let restored: Vec<UpdateEventDto> = serde_json::from_slice(&encoded).unwrap();
    let UpdateEventDto::DraftChanged { draft } = &restored[0] else {
        panic!("draft event required")
    };
    assert_eq!((draft.chat_id, draft.thread_id, draft.date), (7, 99, 123));
    assert!(draft.text.is_empty());
}

#[test]
fn typing_keeps_channel_and_bot_forum_thread_ids() {
    use mono_proto::latest::api::{
        SendMessageAction, SendMessageTypingActionConstructor, UpdateChannelUserTypingConstructor,
        UpdateUserTypingConstructor,
    };
    let action = Box::new(SendMessageAction::SendMessageTypingAction(
        SendMessageTypingActionConstructor {},
    ));
    let channel = Update::UpdateChannelUserTyping(UpdateChannelUserTypingConstructor {
        flags: 1,
        channel_id: 123,
        top_msg_id: Some(99),
        from_id: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
        action: action.clone(),
    });
    let user = Update::UpdateUserTyping(UpdateUserTypingConstructor {
        flags: 1,
        user_id: 8,
        top_msg_id: Some(101),
        action,
    });
    let mut events = Vec::new();
    collect_other_updates(
        [&channel, &user].into_iter(),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(matches!(
        events.as_slice(),
        [
            UpdateEventDto::PeerTyping {
                chat_id,
                user_id: 7,
                thread_id: Some(99),
                typing: true,
                action,
            },
            UpdateEventDto::PeerTyping { chat_id: 8, thread_id: Some(101), .. },
        ] if *chat_id == chat_id_for_channel(123) && action == "typing"
    ));
    let old_event = r#"{"PeerTyping":{"chat_id":7,"user_id":7,"typing":true,"action":"typing"}}"#;
    assert!(matches!(
        serde_json::from_str(old_event),
        Ok(UpdateEventDto::PeerTyping {
            thread_id: None,
            ..
        })
    ));
}

#[test]
fn only_explicit_cancel_clears_chat_activity() {
    use mono_proto::latest::api::{
        SendMessageAction, SendMessageCancelActionConstructor,
        SendMessageHistoryImportActionConstructor, SendMessageUploadPhotoActionConstructor,
        UpdateUserTypingConstructor,
    };
    let from = |action| {
        Update::UpdateUserTyping(UpdateUserTypingConstructor {
            flags: 0,
            user_id: 8,
            top_msg_id: None,
            action: Box::new(action),
        })
    };
    let upload = from(SendMessageAction::SendMessageUploadPhotoAction(
        SendMessageUploadPhotoActionConstructor { progress: 30 },
    ));
    let unsupported = from(SendMessageAction::SendMessageHistoryImportAction(
        SendMessageHistoryImportActionConstructor { progress: 80 },
    ));
    let cancel = from(SendMessageAction::SendMessageCancelAction(
        SendMessageCancelActionConstructor {},
    ));
    let mut events = Vec::new();
    collect_other_updates(
        [&upload, &unsupported, &cancel].into_iter(),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(matches!(events.as_slice(), [
        UpdateEventDto::PeerTyping { typing: true, action, .. },
        UpdateEventDto::PeerTyping { typing: false, .. },
    ] if action == "upload_photo"));
}

#[test]
fn difference_too_long_advances_authoritative_pts_and_emits_cache_invalidation() {
    let mut state = cursor();
    state.pts = 10;
    state.qts = 7;
    state.date = 100;
    state.seq = 3;

    let mut events = Vec::new();
    apply_difference_too_long(&mut state, 42, &mut events);

    assert_eq!(
        (state.pts, state.qts, state.date, state.seq),
        (42, 7, 100, 3)
    );
    assert!(matches!(
        events.as_slice(),
        [
            UpdateEventDto::Ignored { kind },
            UpdateEventDto::ChatsChanged,
        ] if kind == "difference_too_long"
    ));
}

fn vector<T>(items: Vec<T>) -> Box<Vector<T>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items,
    }))
}

fn difference_topics() -> Box<Vector<Box<ForumTopic>>> {
    use mono_proto::latest::api::{
        ForumTopicConstructor, ForumTopicDeletedConstructor, PeerChannelConstructor,
        PeerNotifySettings, PeerNotifySettingsConstructor,
    };

    vector(vec![
        Box::new(ForumTopic::ForumTopic(ForumTopicConstructor {
            flags: ForumTopicConstructor::ICON_EMOJI_ID_FLAG,
            my: None,
            closed: None,
            pinned: None,
            short: None,
            hidden: None,
            title_missing: None,
            id: 41,
            date: 100,
            peer: Box::new(Peer::PeerChannel(PeerChannelConstructor { channel_id: 7 })),
            title: "release".into(),
            icon_color: 1,
            icon_emoji_id: Some(42),
            top_message: 43,
            read_inbox_max_id: 40,
            read_outbox_max_id: 39,
            unread_count: 1,
            unread_mentions_count: 0,
            unread_reactions_count: 0,
            unread_poll_votes_count: 2,
            from_id: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 3 })),
            notify_settings: Box::new(PeerNotifySettings::PeerNotifySettings(
                PeerNotifySettingsConstructor {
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
                },
            )),
            draft: None,
        })),
        Box::new(ForumTopic::ForumTopicDeleted(
            ForumTopicDeletedConstructor { id: 5 },
        )),
    ])
}

fn assert_difference_topics(
    event: &UpdateEventDto,
    channel: Option<i64>,
    expected: &Vector<Box<ForumTopic>>,
) {
    let UpdateEventDto::ProtocolMetadata { update } = event else {
        panic!("expected protocol metadata");
    };
    let ProtocolMetadataDto::ForumTopics {
        channel_chat_id,
        topics,
    } = update.as_ref()
    else {
        panic!("expected difference topics");
    };
    assert_eq!(*channel_chat_id, channel);
    assert_eq!(topics.as_ref(), expected);
}

#[test]
fn global_full_and_sliced_differences_deliver_topics_without_changing_pagination() {
    use mono_proto::latest::api::{
        UpdatesDifferenceConstructor, UpdatesDifferenceSliceConstructor, UpdatesStateConstructor,
    };

    for sliced in [false, true] {
        let topics = difference_topics();
        let state = Box::new(UpdatesState::UpdatesState(UpdatesStateConstructor {
            pts: 42,
            qts: 8,
            date: 111,
            seq: 9,
            unread_count: 2,
        }));
        let response = if sliced {
            UpdatesDifference::UpdatesDifferenceSlice(UpdatesDifferenceSliceConstructor {
                flags: UpdatesDifferenceSliceConstructor::TOPICS_FLAG,
                topics: Some(topics.clone()),
                new_messages: vector(vec![]),
                new_encrypted_messages: vector(vec![]),
                other_updates: vector(vec![]),
                chats: vector(vec![]),
                users: vector(vec![]),
                intermediate_state: state,
            })
        } else {
            UpdatesDifference::UpdatesDifference(UpdatesDifferenceConstructor {
                flags: UpdatesDifferenceConstructor::TOPICS_FLAG,
                topics: Some(topics.clone()),
                new_messages: vector(vec![]),
                new_encrypted_messages: vector(vec![]),
                other_updates: vector(vec![]),
                chats: vector(vec![]),
                users: vector(vec![]),
                state,
            })
        };
        let mut cursor = cursor();
        let mut pending = Vec::new();
        let (events, has_more) = apply_difference_response(
            &mut HashMap::new(),
            &mut MediaIndex::default(),
            &mut cursor,
            &mut pending,
            response,
        );
        assert_eq!(has_more, sliced);
        assert!(pending.is_empty());
        assert_eq!(
            (cursor.pts, cursor.qts, cursor.date, cursor.seq),
            (42, 8, 111, 9)
        );
        let [event] = events.as_slice() else {
            panic!("expected only topics");
        };
        assert_difference_topics(event, None, &topics);
        let replay = serde_json::from_slice(&serde_json::to_vec(event).unwrap()).unwrap();
        assert_difference_topics(&replay, None, &topics);
    }
}

#[test]
fn normal_channel_difference_schedules_nested_gap_and_delivers_topics() {
    use mono_proto::latest::api::UpdatesChannelDifferenceConstructor;

    let topics = difference_topics();
    let pending = Update::UpdateChannelTooLong(UpdateChannelTooLongConstructor {
        flags: 0,
        channel_id: 8,
        pts: None,
        last_msg_id: None,
        last_msg_date: None,
        last_message: None,
    });
    let response =
        UpdatesChannelDifference::UpdatesChannelDifference(UpdatesChannelDifferenceConstructor {
            flags: UpdatesChannelDifferenceConstructor::TOPICS_FLAG,
            final_: None,
            pts: 40,
            timeout: None,
            topics: Some(topics.clone()),
            new_messages: vector(Vec::new()),
            other_updates: vector(vec![Box::new(pending)]),
            chats: vector(Vec::new()),
            users: vector(Vec::new()),
        });
    let page = apply_channel_difference_response(
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        chat_id_for_channel(7),
        10,
        response,
    );
    assert_eq!(page.pts, 40);
    assert_eq!(page.pending_channels, vec![chat_id_for_channel(8)]);
    let [event] = page.events.as_slice() else {
        panic!("expected only topics");
    };
    assert_difference_topics(event, Some(chat_id_for_channel(7)), &topics);
}

#[test]
fn channel_too_long_response_invalidates_before_recovered_messages() {
    use mono_proto::codec::{Decoder, Limits, TlDecode};
    use mono_proto::latest::api::{
        DialogConstructor, ForumTopicDeletedConstructor, MessageActionHistoryClearConstructor,
        MessageServiceConstructor, PeerChannelConstructor, PeerNotifySettingsConstructor,
        UpdatesChannelDifferenceTooLongConstructor,
    };
    let words: Vec<u32> = vec![
        UpdatesChannelDifferenceTooLongConstructor::ID,
        UpdatesChannelDifferenceTooLongConstructor::TOPICS_FLAG | 3,
        30,
        VectorConstructor::<Box<ForumTopic>>::ID,
        1,
        ForumTopicDeletedConstructor::ID,
        5,
        DialogConstructor::ID,
        1,
        PeerChannelConstructor::ID,
        7,
        0,
        41,
        0,
        0,
        1,
        0,
        0,
        0,
        PeerNotifySettingsConstructor::ID,
        0,
        40,
        VectorConstructor::<Box<Message>>::ID,
        1,
        MessageServiceConstructor::ID,
        0,
        41,
        PeerChannelConstructor::ID,
        7,
        0,
        100,
        MessageActionHistoryClearConstructor::ID,
        VectorConstructor::<Box<mono_proto::latest::api::Chat>>::ID,
        0,
        VectorConstructor::<Box<mono_proto::latest::api::User>>::ID,
        0,
    ];
    let bytes: Vec<u8> = words.into_iter().flat_map(u32::to_le_bytes).collect();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    let response = UpdatesChannelDifference::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    let chat_id = chat_id_for_channel(7);
    let page = apply_channel_difference_response(
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        chat_id,
        10,
        response,
    );
    assert_eq!(page.pts, 40);
    assert!(page.final_page);
    assert_eq!(page.timeout, Some(30));
    assert!(page.pending_channels.is_empty());
    let [
        UpdateEventDto::ChannelHistoryLost { chat_id: lost },
        UpdateEventDto::NewMessage { message },
        topics,
    ] = page.events.as_slice()
    else {
        panic!("expected invalidation before recovered messages and topics");
    };
    assert_eq!((*lost, message.chat_id, message.id), (chat_id, chat_id, 41));
    let expected = vector(vec![Box::new(ForumTopic::ForumTopicDeleted(
        ForumTopicDeletedConstructor { id: 5 },
    ))]);
    assert_difference_topics(topics, Some(chat_id), &expected);
}

#[test]
fn too_long_uses_higher_dialog_pts() {
    assert_eq!(next_channel_pts_after_too_long(10, 40, 3), 40);
}

#[test]
fn too_long_never_invents_pts_from_message_count() {
    assert_eq!(next_channel_pts_after_too_long(10, 10, 0), 10);
    assert_eq!(next_channel_pts_after_too_long(10, 8, 5), 10);
}

#[test]
fn discussion_receipt_preserves_thread_and_read_boundary() {
    let update =
        Update::UpdateReadChannelDiscussionInbox(UpdateReadChannelDiscussionInboxConstructor {
            flags: 0,
            channel_id: 42,
            top_msg_id: 100,
            read_max_id: 120,
            broadcast_id: None,
            broadcast_post: None,
        });
    let mut events = Vec::new();
    collect_other_updates(
        std::iter::once(&update),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(matches!(
        events.first(),
        Some(UpdateEventDto::DiscussionInbox {
            channel_id, top_message_id: 100, read_max_id: 120,
        }) if *channel_id == chat_id_for_channel(42)
    ));
    assert_eq!(events.len(), 1);
}

#[test]
fn reaction_snapshot_keeps_the_peer_scope_even_when_empty() {
    let reactions = MessageReactions::MessageReactions(MessageReactionsConstructor {
        flags: 0,
        min: None,
        can_see_list: None,
        reactions_as_tags: None,
        results: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        recent_reactions: None,
        top_reactors: None,
    });
    let update = Update::UpdateMessageReactions(UpdateMessageReactionsConstructor {
        flags: 0,
        peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 42 })),
        msg_id: 9,
        top_msg_id: None,
        saved_peer_id: None,
        reactions: Box::new(reactions),
    });
    let mut events = Vec::new();
    collect_other_updates(
        std::iter::repeat(&update).take(2),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|event| matches!(
        event,
        UpdateEventDto::MessageReactions {
            chat_id: 42,
            message_id: 9,
            ..
        }
    )));
}

#[test]
fn remote_message_contents_reads_request_authoritative_dialog_refresh() {
    let regular = Update::UpdateReadMessagesContents(UpdateReadMessagesContentsConstructor {
        flags: 0,
        messages: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![9],
        })),
        pts: 11,
        pts_count: 1,
        date: None,
    });
    let channel =
        Update::UpdateChannelReadMessagesContents(UpdateChannelReadMessagesContentsConstructor {
            flags: 0,
            channel_id: 42,
            top_msg_id: None,
            saved_peer_id: None,
            messages: Box::new(Vector::Vector(VectorConstructor {
                field_0: 1,
                field_1: vec![9],
            })),
        });
    assert!(
        advance_push_update(
            &channel,
            &mut cursor(),
            &mut HashMap::new(),
            true,
            &mut Vec::new(),
        )
        .unwrap()
    );
    let mut events = Vec::new();
    collect_other_updates(
        [&regular, &channel].into_iter(),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(matches!(
        events.as_slice(),
        [UpdateEventDto::Ignored { kind: common }, UpdateEventDto::Ignored { kind: scoped }]
            if common == "dialog_counters_refresh"
                && *scoped == format!("dialog_refresh:{}", chat_id_for_channel(42))
    ));
}

#[test]
fn update_message_id_emits_random_mapping() {
    let update = Update::UpdateMessageId(mono_proto::latest::api::UpdateMessageIdConstructor {
        id: 44,
        random_id: 99,
    });
    let mut events = Vec::new();
    collect_other_updates(
        std::iter::once(&update),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(matches!(
        events.as_slice(),
        [UpdateEventDto::OutgoingMessageId {
            random_id: 99,
            message_id: 44
        }]
    ));
}

fn cursor() -> UpdatesStateDto {
    UpdatesStateDto {
        pts: 10,
        qts: 2,
        seq: 3,
        date: 100,
    }
}

fn delete(pts: i32) -> Update {
    Update::UpdateDeleteMessages(UpdateDeleteMessagesConstructor {
        messages: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![7],
        })),
        pts,
        pts_count: 1,
    })
}

fn packet(seq: i32, updates: Vec<Update>) -> Vec<u8> {
    let value = Updates::Updates(UpdatesConstructor {
        updates: Box::new(Vector::Vector(VectorConstructor {
            field_0: updates.len() as u32,
            field_1: updates.into_iter().map(Box::new).collect(),
        })),
        users: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        chats: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        date: 101,
        seq,
    });
    encode(value)
}

fn encode(value: Updates) -> Vec<u8> {
    let mut encoder = Encoder::new();
    value.encode(&mut encoder).unwrap();
    encoder.into_bytes()
}

fn apply(bytes: &[u8], cursor: &mut UpdatesStateDto) -> Result<Vec<UpdateEventDto>, MtprotoError> {
    apply_push(
        bytes,
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        cursor,
        &mut HashMap::new(),
        &mut Vec::new(),
    )
}

#[test]
fn observed_gap_requires_a_numeric_global_discontinuity() {
    use mono_proto::latest::api::{
        Bool, BoolFalseConstructor, UpdatePtsChangedConstructor, UpdatesTooLongConstructor,
    };

    let bot_stopped = Update::UpdateBotStopped(UpdateBotStoppedConstructor {
        user_id: 42,
        date: 101,
        stopped: Box::new(Bool::BoolFalse(BoolFalseConstructor {})),
        qts: 4,
    });
    for (bytes, expected) in [
        (packet(4, vec![delete(13)]), Some(GlobalCursorGap::Pts(12))),
        (packet(4, vec![bot_stopped]), Some(GlobalCursorGap::Qts(3))),
        (packet(6, vec![]), Some(GlobalCursorGap::Seq(5))),
        (packet(4, vec![delete(-1)]), None),
        (
            packet(
                4,
                vec![Update::UpdatePtsChanged(UpdatePtsChangedConstructor {})],
            ),
            None,
        ),
        (
            encode(Updates::UpdatesTooLong(UpdatesTooLongConstructor {})),
            None,
        ),
        (vec![0; 4], None),
    ] {
        let mut observed = None;
        let result = apply_push_observing_gap(
            &bytes,
            &mut HashMap::new(),
            &mut MediaIndex::default(),
            &mut cursor(),
            &mut HashMap::new(),
            &mut Vec::new(),
            |gap| observed = Some(gap),
        );
        assert!(result.is_err());
        assert!(observed == expected);
    }
}

#[test]
fn push_continuity_and_duplicate_suppression() {
    let mut state = cursor();
    let receipt = encode(Updates::UpdateShort(UpdateShortConstructor {
        update: Box::new(delete(11)),
        date: 0,
    }));
    let events = apply(&receipt, &mut state).unwrap();
    assert!(matches!(
        events.as_slice(),
        [UpdateEventDto::MessagesDeleted {
            chat_id: None,
            message_ids,
        }] if message_ids == &[7]
    ));
    assert_eq!((state.pts, state.seq, state.date), (11, 3, 100));
    let bytes = packet(4, vec![delete(11)]);
    assert!(apply(&bytes, &mut state).unwrap().is_empty());
    assert_eq!((state.pts, state.seq, state.date), (11, 4, 101));
    assert!(apply(&bytes, &mut state).unwrap().is_empty());
    // Pts belongs to a separate sequence even if outer seq was seen.
    assert_eq!(
        apply(&packet(4, vec![delete(12)]), &mut state)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(state.pts, 12);
}

#[test]
fn push_gap_and_unsupported_update_roll_back_entire_packet() {
    for bytes in [
        packet(5, vec![delete(11)]),
        packet(4, vec![delete(11), delete(13)]),
        packet(
            4,
            vec![
                delete(11),
                Update::UpdatePtsChanged(UpdatePtsChangedConstructor {}),
            ],
        ),
    ] {
        let mut state = cursor();
        assert!(apply(&bytes, &mut state).is_err());
        assert_eq!(
            (state.pts, state.qts, state.seq, state.date),
            (10, 2, 3, 100)
        );
    }
}

#[test]
fn push_counter_checks_zero_count_overflow_and_qts() {
    let mut local = 10;
    assert!(advance_push_counter(&mut local, 10, 0).unwrap());
    assert!(!advance_push_counter(&mut local, 9, 0).unwrap());
    assert!(advance_push_counter(&mut local, 11, 0).is_err());
    assert!(advance_push_counter(&mut i32::MAX, i32::MAX, 1).is_err());
    assert!(advance_push_counter(&mut local, 10, -1).is_err());
    let mut state = cursor();
    let update = Update::UpdateBotStopped(UpdateBotStoppedConstructor {
        user_id: 42,
        date: 101,
        stopped: Box::new(mono_proto::latest::api::Bool::BoolFalse(
            mono_proto::latest::api::BoolFalseConstructor {},
        )),
        qts: 3,
    });
    assert!(
        advance_push_update(
            &update,
            &mut state,
            &mut HashMap::new(),
            true,
            &mut Vec::new()
        )
        .unwrap()
    );
    assert_eq!(state.qts, 3);
    assert!(
        !advance_push_update(
            &update,
            &mut state,
            &mut HashMap::new(),
            true,
            &mut Vec::new()
        )
        .unwrap()
    );
}

#[test]
fn push_channel_gaps_defer_channel_but_apply_common_updates() {
    let id = chat_id_for_channel(42);
    let update = Update::UpdateDeleteChannelMessages(UpdateDeleteChannelMessagesConstructor {
        channel_id: 42,
        messages: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![7],
        })),
        pts: 15,
        pts_count: 1,
    });
    let mut state = cursor();
    let mut channels = HashMap::from_iter([(id, 10)]);
    let mut pending = Vec::new();
    let events = apply_push(
        &packet(4, vec![delete(11), update]),
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        &mut state,
        &mut channels,
        &mut pending,
    )
    .unwrap();
    assert_eq!(state.pts, 11);
    assert_eq!(state.seq, 4);
    assert_eq!(events.len(), 1);
    assert_eq!(channels[&id], 10);
    assert_eq!(pending, vec![id]);
}

#[test]
fn push_channel_too_long_and_malformed_payload() {
    use mono_proto::latest::api::MessageEmptyConstructor;

    let mut state = cursor();
    let chat_id = chat_id_for_channel(42);
    let before = (state.pts, state.qts, state.seq);
    let mut channels = HashMap::from_iter([(chat_id, 10)]);
    let mut pending = Vec::new();
    let hint = UpdateChannelTooLongConstructor {
        flags: UpdateChannelTooLongConstructor::PTS_FLAG
            | UpdateChannelTooLongConstructor::LAST_MSG_ID_FLAG
            | UpdateChannelTooLongConstructor::LAST_MESSAGE_FLAG,
        channel_id: 42,
        pts: Some(50),
        last_msg_id: Some(29),
        last_msg_date: Some(100),
        last_message: Some(Box::new(Message::MessageEmpty(MessageEmptyConstructor {
            flags: 0,
            id: 29,
            peer_id: None,
        }))),
    };
    let bytes = encode(Updates::UpdateShort(UpdateShortConstructor {
        update: Box::new(Update::UpdateChannelTooLong(hint.clone())),
        date: 101,
    }));
    let events = apply_push(
        &bytes,
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        &mut state,
        &mut channels,
        &mut pending,
    )
    .unwrap();
    assert_eq!(pending, vec![chat_id]);
    assert_eq!(channels[&chat_id], 10);
    assert_eq!((state.pts, state.qts, state.seq), before);
    let replay: Vec<UpdateEventDto> =
        serde_json::from_slice(&serde_json::to_vec(&events).unwrap()).unwrap();
    let [UpdateEventDto::ProtocolMetadata { update }] = replay.as_slice() else {
        panic!("expected recovery metadata, not a NewMessage event");
    };
    assert!(
        matches!(update.as_ref(), ProtocolMetadataDto::ChannelTooLong { chat_id: id, hint: value }
        if *id == chat_id && value.as_ref() == &hint)
    );
    let mut malformed = packet(4, vec![delete(11)]);
    malformed.push(0);
    assert!(apply(&malformed, &mut state).is_err());
    assert!(apply(&[0; 8], &mut state).is_err());
}

#[test]
fn dialog_unread_mark_ignores_saved_subdialogs_and_invalid_peers() {
    use mono_proto::latest::api::{
        DialogPeer, DialogPeerConstructor, DialogPeerFolderConstructor, PeerChannelConstructor,
        True, TrueConstructor, UpdateDialogUnreadMarkConstructor,
    };
    let unread = |peer: Box<DialogPeer>, saved_peer_id: Option<Box<Peer>>, mark: bool| {
        let mut flags = 0;
        if mark {
            flags |= UpdateDialogUnreadMarkConstructor::UNREAD_FLAG;
        }
        if saved_peer_id.is_some() {
            flags |= UpdateDialogUnreadMarkConstructor::SAVED_PEER_ID_FLAG;
        }
        Update::UpdateDialogUnreadMark(UpdateDialogUnreadMarkConstructor {
            flags,
            unread: mark.then(|| Box::new(True::True(TrueConstructor {}))),
            peer,
            saved_peer_id,
        })
    };
    let channel_peer = Box::new(DialogPeer::DialogPeer(DialogPeerConstructor {
        peer: Box::new(Peer::PeerChannel(PeerChannelConstructor { channel_id: 42 })),
    }));
    let zero_peer = Box::new(DialogPeer::DialogPeer(DialogPeerConstructor {
        peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 0 })),
    }));
    let folder_peer = Box::new(DialogPeer::DialogPeerFolder(DialogPeerFolderConstructor {
        folder_id: 1,
    }));
    let saved_subpeer = Some(Box::new(Peer::PeerUser(PeerUserConstructor {
        user_id: 99,
    })));

    let mut state = cursor();
    let events = apply_push(
        &packet(
            4,
            vec![
                unread(channel_peer.clone(), saved_subpeer, true),
                unread(zero_peer, None, true),
                unread(folder_peer, None, true),
                unread(channel_peer.clone(), None, true),
                unread(channel_peer, None, false),
            ],
        ),
        &mut HashMap::new(),
        &mut MediaIndex::default(),
        &mut state,
        &mut HashMap::new(),
        &mut Vec::new(),
    )
    .unwrap();
    assert_eq!(state.seq, 4);
    let expected = chat_id_for_channel(42);
    assert!(matches!(
        events.as_slice(),
        [
            UpdateEventDto::Ignored { kind: first },
            UpdateEventDto::Ignored { kind: second },
        ] if first == &format!("dialog_unread_mark:{expected}:1")
            && second == &format!("dialog_unread_mark:{expected}:0")
    ));
}

#[test]
fn folder_payloads_preserve_delta_order_and_unknown_invalidation() {
    use mono_proto::latest::api::{
        DialogFilter, DialogFilterChatlistConstructor, TextWithEntities,
        TextWithEntitiesConstructor, UpdateDialogFilterConstructor,
        UpdateDialogFilterOrderConstructor, UpdateDialogFiltersConstructor,
    };
    let vector = |items| {
        Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: items,
        }))
    };
    let filter = DialogFilter::DialogFilterChatlist(DialogFilterChatlistConstructor {
        flags: 0,
        has_my_invites: None,
        title_noanimate: None,
        id: 7,
        title: Box::new(TextWithEntities::TextWithEntities(
            TextWithEntitiesConstructor {
                text: "Updated".into(),
                entities: vector(Vec::new()),
            },
        )),
        emoticon: Some("folder".into()),
        color: None,
        pinned_peers: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        include_peers: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
    });
    let updates = vec![
        Update::UpdateDialogFilter(UpdateDialogFilterConstructor {
            flags: 1,
            id: 7,
            filter: Some(Box::new(filter.clone())),
        }),
        Update::UpdateDialogFilterOrder(UpdateDialogFilterOrderConstructor {
            order: Box::new(Vector::Vector(VectorConstructor {
                field_0: 2,
                field_1: vec![0, 7],
            })),
        }),
        Update::UpdateDialogFilter(UpdateDialogFilterConstructor {
            flags: 0,
            id: 7,
            filter: None,
        }),
        Update::UpdateDialogFilters(UpdateDialogFiltersConstructor {}),
        Update::UpdateDialogFilter(UpdateDialogFilterConstructor {
            flags: 1,
            id: 8,
            filter: Some(Box::new(filter)),
        }),
    ];
    let mut events = Vec::new();
    collect_other_updates(
        updates.iter(),
        &mut MediaIndex::default(),
        &mut Vec::new(),
        &mut events,
    );
    assert!(
        matches!(&events[0], UpdateEventDto::FolderChanged { id: 7, folder: Some(folder) }
        if folder.title == "Updated" && folder.shared)
    );
    assert!(matches!(&events[1], UpdateEventDto::FolderOrderChanged { order } if order == &[0, 7]));
    assert!(matches!(
        &events[2],
        UpdateEventDto::FolderChanged {
            id: 7,
            folder: None
        }
    ));
    assert!(matches!(
        &events[3..],
        [
            UpdateEventDto::FoldersChanged,
            UpdateEventDto::FoldersChanged
        ]
    ));
    let json = serde_json::to_vec(&events).unwrap();
    let restored: Vec<UpdateEventDto> = serde_json::from_slice(&json).unwrap();
    assert_eq!(serde_json::to_vec(&restored).unwrap(), json);
}

#[test]
fn phone_and_secret_updates_are_unsequenced_and_payload_free() {
    use mono_proto::latest::api::{
        EncryptedChat, EncryptedChatEmptyConstructor, PhoneCall, PhoneCallEmptyConstructor,
        UpdateEncryptedChatTypingConstructor, UpdateEncryptedMessagesReadConstructor,
        UpdateEncryptionConstructor, UpdatePhoneCallConstructor,
        UpdatePhoneCallSignalingDataConstructor,
    };
    let updates = vec![
        Update::UpdatePhoneCall(UpdatePhoneCallConstructor {
            phone_call: Box::new(PhoneCall::PhoneCallEmpty(PhoneCallEmptyConstructor {
                id: 1,
            })),
        }),
        Update::UpdatePhoneCallSignalingData(UpdatePhoneCallSignalingDataConstructor {
            phone_call_id: 1,
            data: vec![9, 9, 9],
        }),
        Update::UpdateEncryption(UpdateEncryptionConstructor {
            chat: Box::new(EncryptedChat::EncryptedChatEmpty(
                EncryptedChatEmptyConstructor { id: 2 },
            )),
            date: 101,
        }),
        Update::UpdateEncryptedChatTyping(UpdateEncryptedChatTypingConstructor { chat_id: 2 }),
        Update::UpdateEncryptedMessagesRead(UpdateEncryptedMessagesReadConstructor {
            chat_id: 2,
            max_date: 100,
            date: 101,
        }),
    ];
    let mut state = cursor();
    let before = (state.pts, state.qts);
    let events = apply(&packet(4, updates), &mut state).unwrap();
    assert_eq!((state.pts, state.qts), before);
    let kinds: Vec<&str> = events
        .iter()
        .map(|event| match event {
            UpdateEventDto::Ignored { kind } => kind.as_str(),
            _ => "other",
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "phone_call",
            "phone_call_signaling",
            "secret_chat",
            "secret_chat_typing",
            "secret_messages_read"
        ]
    );
}

#[test]
fn feed_widget_and_sim_updates_are_unsequenced() {
    use mono_proto::latest::api::{
        AccountSimBindState, AccountSimBindStateConstructor, FeedPosition, FeedPositionConstructor,
        FeedSettings, FeedSettingsConstructor, UpdateBotProfileWidgetConstructor,
        UpdateBotProfileWidgetDataConstructor, UpdateBotProfileWidgetQueryConstructor,
        UpdateForYouSettingsConstructor, UpdateReadFeedConstructor, UpdateSimBindStateConstructor,
        WidgetQueryType, WidgetQueryTypeDataConstructor,
    };
    let updates = vec![
        Update::UpdateBotProfileWidgetQuery(UpdateBotProfileWidgetQueryConstructor {
            flags: 0,
            query_id: 1,
            query_type: Box::new(WidgetQueryType::WidgetQueryTypeData(
                WidgetQueryTypeDataConstructor {
                    flags: 0,
                    with_wallet: None,
                },
            )),
            user_id: 2,
            data: vec![1],
            wallet_card: None,
        }),
        Update::UpdateBotProfileWidgetData(UpdateBotProfileWidgetDataConstructor {
            bot_id: 3,
            chat_data: String::new(),
        }),
        Update::UpdateBotProfileWidget(UpdateBotProfileWidgetConstructor {
            flags: 0,
            bot_id: 3,
            widget: None,
        }),
        Update::UpdateReadFeed(UpdateReadFeedConstructor {
            flags: 0,
            filter_id: 0,
            max_position: Box::new(FeedPosition::FeedPosition(FeedPositionConstructor {
                date: 101,
                peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 2 })),
                id: 4,
            })),
            unread_count: None,
            unread_muted_count: None,
        }),
        Update::UpdateSimBindState(UpdateSimBindStateConstructor {
            state: Box::new(AccountSimBindState::AccountSimBindState(
                AccountSimBindStateConstructor {
                    flags: 0,
                    bound: None,
                    primary: None,
                    weak: None,
                    required: None,
                    restricted: None,
                    until_date: None,
                },
            )),
        }),
        Update::UpdateForYouSettings(UpdateForYouSettingsConstructor {
            settings: Box::new(FeedSettings::FeedSettings(FeedSettingsConstructor {
                flags: 0,
                exclude_archive: None,
                open_added: None,
                expanded_view: None,
                filter_ids: Box::new(Vector::Vector(VectorConstructor {
                    field_0: 0,
                    field_1: Vec::new(),
                })),
                for_you_translate_to_lang: None,
                for_you_do_not_translate_langs: None,
            })),
        }),
    ];
    let mut state = cursor();
    let before = (state.pts, state.qts);
    let events = apply(&packet(4, updates.clone()), &mut state).unwrap();
    assert_eq!((state.pts, state.qts), before);
    let replay: Vec<UpdateEventDto> =
        serde_json::from_slice(&serde_json::to_vec(&events).unwrap()).unwrap();
    assert_eq!(replay.len(), updates.len());
    for (event, expected) in replay.iter().zip(updates.iter()) {
        let UpdateEventDto::ProtocolMetadata { update } = event else {
            panic!("expected protocol metadata");
        };
        assert!(
            matches!(update.as_ref(), ProtocolMetadataDto::Unsequenced { update }
            if update.as_ref() == expected)
        );
    }
}
