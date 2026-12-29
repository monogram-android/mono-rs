use super::*;
use mono_proto::codec::{Decoder, Limits, TlDecode};

fn local(thread_id: i32) -> CloudDraft {
    CloudDraft {
        chat_id: 7,
        thread_id,
        text: "Hello".into(),
        entities_json: Some(r#"[{"kind":"bold","offset":0,"length":5}]"#.into()),
        reply_to_message_id: 42,
        date: 10,
        no_webpage: true,
        has_unsupported_content: false,
        rich_message: None,
    }
}

fn update(draft: DraftMessage) -> UpdateDraftMessageConstructor {
    UpdateDraftMessageConstructor {
        flags: 1,
        peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
        top_msg_id: Some(99),
        saved_peer_id: None,
        draft: Box::new(draft),
    }
}

#[test]
fn saved_named_mentions_use_full_input_user_references() {
    let mut draft = local(0);
    draft.entities_json =
        Some(r#"[{"kind":"mention_name","offset":0,"length":5,"url":"42"}]"#.into());
    let peers = [(
        42,
        crate::peers::CachedPeer {
            kind: crate::peers::PeerKind::User,
            id: 42,
            access_hash: 99,
            min_hash: false,
        },
    )]
    .into_iter()
    .collect();
    let request = save_request(
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        &draft,
        &peers,
    )
    .unwrap();
    assert!(matches!(
        crate::peers::vector_items(request.entities.as_ref().unwrap())[0].as_ref(),
        MessageEntity::InputMessageEntityMentionName(_)
    ));
    assert!(
        save_request(
            InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
            &draft,
            &crate::HashMap::default()
        )
        .is_err()
    );
}

#[test]
fn save_flags_preserve_text_entities_reply_and_thread_context() {
    for thread in [0, 99] {
        let request = save_request(
            InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
            &local(thread),
            &crate::HashMap::default(),
        )
        .unwrap();
        let bytes = crate::rpc::encode_boxed_bytes(&request).unwrap();
        let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
        assert_eq!(decoder.read_u32().unwrap(), MessagesSaveDraftRequest::ID);
        let result = MessagesSaveDraftRequest::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        assert!(result.no_webpage.is_some());
        assert_eq!(result.message, "Hello");
        assert_eq!(
            crate::peers::vector_items(result.entities.as_ref().unwrap()).len(),
            1
        );
        let InputReplyTo::InputReplyToMessage(reply) = *result.reply_to.unwrap() else {
            panic!("message reply required")
        };
        assert_eq!(reply.reply_to_msg_id, 42);
        assert_eq!(reply.top_msg_id, (thread != 0).then_some(thread));
        assert!(result.media.is_none());
    }
}

#[test]
fn clearing_a_thread_draft_keeps_its_thread_and_deletion_timestamp() {
    let mut draft = local(99);
    draft.text.clear();
    draft.entities_json = None;
    draft.reply_to_message_id = 0;
    draft.no_webpage = false;
    let request = save_request(
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        &draft,
        &crate::HashMap::default(),
    )
    .unwrap();
    assert!(request.message.is_empty());
    let InputReplyTo::InputReplyToMessage(reply) = *request.reply_to.unwrap() else {
        panic!("thread context required")
    };
    assert_eq!((reply.reply_to_msg_id, reply.top_msg_id), (99, Some(99)));
    for date in [None, Some(456)] {
        let result = draft_from_update(
            &update(DraftMessage::DraftMessageEmpty(
                DraftMessageEmptyConstructor {
                    flags: u32::from(date.is_some()),
                    date,
                    ai_style: None,
                },
            )),
            123,
        );
        assert_eq!(result.date, date.unwrap_or(123));
        assert_eq!((result.chat_id, result.thread_id), (7, 99));
        assert!(result.text.is_empty());
    }
}

#[test]
fn decoded_formatting_round_trips_and_lossy_entities_are_protected() {
    let request = save_request(
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        &local(99),
        &crate::HashMap::default(),
    )
    .unwrap();
    let mut remote = DraftMessageConstructor {
        flags: request.flags,
        no_webpage: request.no_webpage,
        invert_media: None,
        reply_to: request.reply_to,
        message: request.message,
        entities: request.entities,
        media: None,
        date: 123,
        effect: None,
        suggested_post: None,
        rich_message: None,
        ai_style: None,
    };
    let result = draft_from_update(&update(DraftMessage::DraftMessage(remote.clone())), 0);
    assert_eq!(result.reply_to_message_id, 42);
    assert_eq!(result.date, 123);
    assert!(!result.has_unsupported_content);
    let document = RichMessage::RichMessage(RichMessageConstructor {
        flags: 0,
        rtl: None,
        part: None,
        blocks: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![Box::new(PageBlock::PageBlockParagraph(
                PageBlockParagraphConstructor {
                    text: Box::new(RichText::TextPlain(TextPlainConstructor {
                        text: "Rich draft paragraph".into(),
                    })),
                },
            ))],
        })),
        photos: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: vec![],
        })),
        documents: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: vec![],
        })),
    });
    let mut rich = remote.clone();
    rich.flags |= DraftMessageConstructor::RICH_MESSAGE_FLAG;
    rich.rich_message = Some(Box::new(document.clone()));
    let draft = draft_from_update(&update(DraftMessage::DraftMessage(rich)), 0);
    assert!(!draft.is_text_composer_compatible());
    let payload = draft.rich_message.unwrap();
    assert_eq!(payload.layer, mono_proto::LATEST_API_LAYER);
    assert_eq!(payload.decode().unwrap(), document);
    let mut invalid = payload;
    invalid.layer -= 1;
    assert_eq!(invalid.decode().unwrap(), document);
    invalid.layer = mono_proto::LATEST_API_LAYER + 1;
    assert!(invalid.decode().is_err());
    invalid.layer = mono_proto::LATEST_API_LAYER;
    invalid.tl.push(0);
    assert!(invalid.decode().is_err());

    remote.entities = Some(Box::new(Vector::Vector(VectorConstructor {
        field_0: 1,
        field_1: vec![Box::new(MessageEntity::MessageEntityMentionName(
            MessageEntityMentionNameConstructor {
                offset: 0,
                length: 5,
                user_id: 123,
            },
        ))],
    })));
    let result = draft_from_update(&update(DraftMessage::DraftMessage(remote.clone())), 0);
    assert!(!result.has_unsupported_content);
    assert!(
        result
            .entities_json
            .as_deref()
            .unwrap()
            .contains("mention_name")
    );
    remote.entities = Some(Box::new(Vector::Vector(VectorConstructor {
        field_0: 1,
        field_1: vec![Box::new(MessageEntity::MessageEntityUnknown(
            MessageEntityUnknownConstructor {
                offset: 0,
                length: 5,
            },
        ))],
    })));
    let result = draft_from_update(&update(DraftMessage::DraftMessage(remote)), 0);
    assert!(result.has_unsupported_content);
}

#[test]
fn root_clear_and_validation_rules_hold_in_save_request() {
    let request = save_request(
        InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
        &empty_cloud_draft(7, 0),
        &crate::HashMap::default(),
    )
    .unwrap();
    assert!(request.message.is_empty());
    assert!(request.reply_to.is_none());
    assert!(request.entities.is_none());
    assert!(request.no_webpage.is_none());

    let mut unsupported = local(0);
    unsupported.has_unsupported_content = true;
    assert!(
        save_request(
            InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
            &unsupported,
            &crate::HashMap::default(),
        )
        .is_err()
    );

    for (thread_id, reply_to_message_id) in [(-1, 0), (0, -1)] {
        let mut invalid = local(thread_id);
        invalid.reply_to_message_id = reply_to_message_id;
        assert!(
            save_request(
                InputPeer::InputPeerSelf(InputPeerSelfConstructor {}),
                &invalid,
                &crate::HashMap::default(),
            )
            .is_err()
        );
    }
}

#[test]
fn drafts_from_updates_extracts_root_topic_and_short_updates() {
    let root_draft = Update::UpdateDraftMessage(UpdateDraftMessageConstructor {
        flags: 0,
        peer: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
        top_msg_id: None,
        saved_peer_id: None,
        draft: Box::new(DraftMessage::DraftMessage(DraftMessageConstructor {
            flags: 0,
            no_webpage: None,
            invert_media: None,
            reply_to: None,
            message: "root".into(),
            entities: None,
            media: None,
            date: 55,
            effect: None,
            suggested_post: None,
            rich_message: None,
            ai_style: None,
        })),
    });
    let topic_clear = Update::UpdateDraftMessage(UpdateDraftMessageConstructor {
        flags: 1,
        peer: Box::new(Peer::PeerChannel(PeerChannelConstructor { channel_id: 12 })),
        top_msg_id: Some(88),
        saved_peer_id: None,
        draft: Box::new(DraftMessage::DraftMessageEmpty(
            DraftMessageEmptyConstructor {
                flags: 0,
                date: None,
                ai_style: None,
            },
        )),
    });
    let batch = Updates::Updates(UpdatesConstructor {
        updates: Box::new(Vector::Vector(VectorConstructor {
            field_0: 2,
            field_1: vec![Box::new(root_draft.clone()), Box::new(topic_clear)],
        })),
        users: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        chats: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        date: 77,
        seq: 1,
    });
    let parsed = drafts_from_updates(&batch);
    assert_eq!(parsed.len(), 2);
    assert_eq!(
        (
            parsed[0].chat_id,
            parsed[0].thread_id,
            parsed[0].text.as_str(),
            parsed[0].date
        ),
        (7, 0, "root", 55)
    );
    assert_eq!(
        (
            parsed[1].chat_id,
            parsed[1].thread_id,
            parsed[1].text.as_str(),
            parsed[1].date
        ),
        (-(1_000_000_000_000 + 12), 88, "", 77)
    );

    let short = Updates::UpdateShort(UpdateShortConstructor {
        update: Box::new(root_draft),
        date: 99,
    });
    assert_eq!(drafts_from_updates(&short).len(), 1);
}
