use super::{fill_missing_reply_quotes, fwd_from_label, message_to_dto, reply_meta, via_bot_label};
use crate::MessageDto;
use crate::{HashMap, HashMapExt};
use mono_proto::latest::api::{
    MessageFwdHeader, MessageFwdHeaderConstructor, MessageReplyHeader,
    MessageReplyHeaderConstructor, RichText, TextBoldConstructor, TextPlainConstructor, True,
    TrueConstructor, Vector, VectorConstructor,
};

#[test]
fn hidden_edit_keeps_the_server_revision_out_of_the_visible_date() {
    use mono_proto::latest::api::Message;
    let mut message = text_message(57, 18);
    let Message::Message(body) = &mut message else {
        unreachable!()
    };
    body.edit_hide = Some(Box::new(True::True(TrueConstructor {})));
    body.edit_date = Some(10);
    let dto = message_to_dto(&message, &mut crate::media::MediaIndex::default()).unwrap();
    assert_eq!(dto.edit_date, None);
    assert_eq!(dto.edit_revision(), Some(10));
    let encoded = serde_json::to_string(&dto).unwrap();
    let restored: MessageDto = serde_json::from_str(&encoded).unwrap();
    assert_eq!(restored.edit_revision(), Some(10));
}

fn reply_header(id: Option<i32>) -> MessageReplyHeaderConstructor {
    MessageReplyHeaderConstructor {
        flags: if id.is_some() {
            MessageReplyHeaderConstructor::REPLY_TO_MSG_ID_FLAG
        } else {
            0
        },
        reply_to_scheduled: None,
        forum_topic: None,
        quote: None,
        reply_to_msg_id: id,
        reply_to_peer_id: None,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        quote_rich: None,
        todo_item_id: None,
        poll_option: None,
        reply_to_ephemeral: None,
    }
}

#[test]
fn reply_meta_reads_id_and_quote() {
    let header = MessageReplyHeader::MessageReplyHeader(MessageReplyHeaderConstructor {
        flags: 0,
        reply_to_scheduled: None,
        forum_topic: None,
        quote: None,
        reply_to_msg_id: Some(9),
        reply_to_peer_id: None,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: Some(42),
        quote_text: Some("quoted".into()),
        quote_entities: None,
        quote_offset: None,
        quote_rich: None,
        todo_item_id: None,
        poll_option: None,
        reply_to_ephemeral: None,
    });
    assert_eq!(
        reply_meta(Some(&header)),
        (Some(9), Some(42), Some("quoted".into()), None, false),
    );
}

#[test]
fn reply_meta_reads_rich_quote() {
    let rich = Vector::Vector(VectorConstructor {
        field_0: 1,
        field_1: vec![Box::new(RichText::TextBold(TextBoldConstructor {
            text: Box::new(RichText::TextPlain(TextPlainConstructor {
                text: "quoted".into(),
            })),
        }))],
    });
    let header = MessageReplyHeader::MessageReplyHeader(MessageReplyHeaderConstructor {
        flags: MessageReplyHeaderConstructor::QUOTE_RICH_FLAG,
        reply_to_scheduled: None,
        forum_topic: None,
        quote: None,
        reply_to_msg_id: Some(9),
        reply_to_peer_id: None,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: None,
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        quote_rich: Some(Box::new(rich)),
        todo_item_id: None,
        poll_option: None,
        reply_to_ephemeral: None,
    });
    let (id, top, quote, entities, forum) = reply_meta(Some(&header));
    assert_eq!(
        (id, top, quote, forum),
        (Some(9), None, Some("quoted".into()), false)
    );
    assert!(
        entities
            .as_deref()
            .unwrap_or_default()
            .contains(r#""kind":"bold""#),
        "expected bold entity, got {entities:?}",
    );
}

#[test]
fn reply_meta_reads_forum_topic_flag() {
    let header = MessageReplyHeader::MessageReplyHeader(MessageReplyHeaderConstructor {
        flags: 0,
        reply_to_scheduled: None,
        forum_topic: Some(Box::new(True::True(TrueConstructor {}))),
        quote: None,
        reply_to_msg_id: Some(9),
        reply_to_peer_id: None,
        reply_from: None,
        reply_media: None,
        reply_to_top_id: Some(42),
        quote_text: None,
        quote_entities: None,
        quote_offset: None,
        quote_rich: None,
        todo_item_id: None,
        poll_option: None,
        reply_to_ephemeral: None,
    });
    assert_eq!(reply_meta(Some(&header)).4, true);
}

#[test]
fn fwd_prefers_from_name() {
    let header = MessageFwdHeader::MessageFwdHeader(MessageFwdHeaderConstructor {
        flags: 0,
        imported: None,
        saved_out: None,
        from_id: None,
        from_name: Some("Alice".into()),
        date: 1,
        channel_post: None,
        post_author: Some("Bob".into()),
        saved_from_peer: None,
        saved_from_msg_id: None,
        saved_from_id: None,
        saved_from_name: None,
        saved_date: None,
        psa_type: None,
    });
    assert_eq!(
        fwd_from_label(Some(&header), &HashMap::new()).as_deref(),
        Some("Alice")
    );
    assert_eq!(super::fwd_origin(Some(&header)), (None, Some(1)));
    let MessageFwdHeader::MessageFwdHeader(mut visible) = header else {
        panic!("expected forward header");
    };
    visible.from_id = Some(Box::new(mono_proto::latest::api::Peer::PeerUser(
        mono_proto::latest::api::PeerUserConstructor { user_id: 7 },
    )));
    assert_eq!(
        super::fwd_origin(Some(&MessageFwdHeader::MessageFwdHeader(visible))),
        (Some(7), Some(1))
    );
}

#[test]
fn via_bot_uses_username() {
    let mut names = HashMap::new();
    names.insert(7_i64, "Helper Bot".into());
    let mut users = HashMap::new();
    users.insert(7_i64, "helperbot".into());
    assert_eq!(
        via_bot_label(Some(7), &users, &names).as_deref(),
        Some("helperbot")
    );
}

fn tl_vector<T>(items: Vec<T>) -> Box<Vector<Box<T>>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items.into_iter().map(Box::new).collect(),
    }))
}

fn wire_page(messages: Vec<mono_proto::latest::api::Message>) -> Vec<MessageDto> {
    use mono_proto::codec::{Limits, from_bytes, to_bytes};
    use mono_proto::latest::api::{MessagesMessages, MessagesMessagesConstructor};
    let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
        messages: tl_vector(messages),
        topics: tl_vector(vec![]),
        chats: tl_vector(vec![]),
        users: tl_vector(vec![]),
    });
    let bytes = to_bytes(&response).unwrap();
    let decoded = from_bytes(&bytes, Limits::default()).unwrap();
    super::dtos_from_messages(decoded, &mut Default::default(), &mut Default::default()).unwrap()
}

fn channel(id: i64) -> mono_proto::latest::api::Peer {
    use mono_proto::latest::api::{Peer, PeerChannelConstructor};
    Peer::PeerChannel(PeerChannelConstructor { channel_id: id })
}

fn wire_message(
    channel_id: i64,
    id: i32,
    text: &str,
    reply: Option<MessageReplyHeaderConstructor>,
    entities: Vec<mono_proto::latest::api::MessageEntity>,
) -> mono_proto::latest::api::Message {
    use mono_proto::latest::api::{Message, MessageConstructor};
    let mut message = text_message(1, id);
    let Message::Message(body) = &mut message else {
        unreachable!()
    };
    body.flags = MessageConstructor::FROM_ID_FLAG;
    body.message = text.into();
    body.peer_id = Box::new(channel(channel_id));
    if let Some(reply) = reply {
        body.flags |= MessageConstructor::REPLY_TO_FLAG;
        body.reply_to = Some(Box::new(MessageReplyHeader::MessageReplyHeader(reply)));
    }
    if !entities.is_empty() {
        body.flags |= MessageConstructor::ENTITIES_FLAG;
        body.entities = Some(tl_vector(entities));
    }
    message
}

fn spoiler() -> mono_proto::latest::api::MessageEntity {
    use mono_proto::latest::api::{MessageEntity, MessageEntitySpoilerConstructor};
    MessageEntity::MessageEntitySpoiler(MessageEntitySpoilerConstructor {
        offset: 2,
        length: 6,
    })
}

fn assert_spoiler(dto: &MessageDto) {
    let entities: serde_json::Value =
        serde_json::from_str(dto.reply_quote_entities_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        entities,
        serde_json::json!([{"kind": "spoiler", "offset": 2, "length": 6}])
    );
}

#[test]
fn reply_quote_lookup_uses_layer_peer_and_message_identity() {
    use crate::{ReplyQuoteSource, ReplyTargetDto};
    use mono_proto::latest::api::{MessageMedia, MessageMediaEmptyConstructor};
    let external = |peer| MessageReplyHeaderConstructor {
        flags: MessageReplyHeaderConstructor::REPLY_TO_MSG_ID_FLAG
            | MessageReplyHeaderConstructor::REPLY_TO_PEER_ID_FLAG,
        reply_to_peer_id: Some(Box::new(channel(peer))),
        ..reply_header(Some(9))
    };
    let ambiguous = MessageReplyHeaderConstructor {
        flags: MessageReplyHeaderConstructor::REPLY_TO_MSG_ID_FLAG
            | MessageReplyHeaderConstructor::REPLY_MEDIA_FLAG,
        reply_media: Some(Box::new(MessageMedia::MessageMediaEmpty(
            MessageMediaEmptyConstructor {},
        ))),
        ..reply_header(Some(9))
    };
    let dtos = wire_page(vec![
        wire_message(1, 9, "😀secret", None, vec![spoiler()]),
        wire_message(2, 9, "other peer", None, vec![]),
        wire_message(1, 10, "local", Some(reply_header(Some(9))), vec![]),
        wire_message(1, 11, "external", Some(external(2)), vec![]),
        wire_message(1, 12, "missing", Some(external(3)), vec![]),
        wire_message(1, 13, "ambiguous", Some(ambiguous), vec![]),
        wire_message(
            4,
            14,
            "no local parent",
            Some(reply_header(Some(9))),
            vec![],
        ),
    ]);
    assert_eq!(dtos[2].reply_to_msg_id, Some(9));
    assert_eq!(dtos[2].reply_quote.as_deref(), Some("😀secret"));
    assert_eq!(dtos[2].reply_quote_source, Some(ReplyQuoteSource::Derived));
    assert_spoiler(&dtos[2]);
    assert_eq!(dtos[3].reply_to_msg_id, None);
    assert_eq!(
        dtos[3].reply_target,
        Some(ReplyTargetDto {
            peer_id: dtos[1].chat_id,
            message_id: Some(9),
        })
    );
    assert_eq!(dtos[3].reply_quote.as_deref(), Some("other peer"));
    assert_eq!(dtos[3].reply_quote_source, Some(ReplyQuoteSource::Derived));
    assert_eq!(dtos[4].reply_to_msg_id, None);
    assert_eq!(dtos[4].reply_target.unwrap().message_id, Some(9));
    assert!(dtos[4..].iter().all(|dto| dto.reply_quote.is_none()));
    assert!(dtos[5].reply_target.is_none());
    assert!(dtos[5].reply_to_msg_id.is_none());
}

#[test]
fn wire_explicit_quote_without_parent_retains_spoiler_and_provenance() {
    use crate::ReplyQuoteSource;
    let header = MessageReplyHeaderConstructor {
        flags: MessageReplyHeaderConstructor::QUOTE_FLAG
            | MessageReplyHeaderConstructor::QUOTE_TEXT_FLAG
            | MessageReplyHeaderConstructor::QUOTE_ENTITIES_FLAG
            | MessageReplyHeaderConstructor::QUOTE_OFFSET_FLAG,
        quote: Some(Box::new(True::True(TrueConstructor {}))),
        quote_text: Some("😀secret".into()),
        quote_entities: Some(tl_vector(vec![spoiler()])),
        quote_offset: Some(12),
        ..reply_header(None)
    };
    let dtos = wire_page(vec![wire_message(1, 10, "reply", Some(header), vec![])]);
    assert_eq!(dtos[0].reply_quote.as_deref(), Some("😀secret"));
    assert_eq!(dtos[0].reply_quote_source, Some(ReplyQuoteSource::Explicit));
    assert_eq!(dtos[0].reply_quote_offset, Some(12));
    assert!(dtos[0].reply_to_msg_id.is_none());
    assert!(dtos[0].reply_target.unwrap().message_id.is_none());
    assert_spoiler(&dtos[0]);
}

#[test]
fn wire_topic_root_is_not_a_direct_parent() {
    let forum_header = |id, top_id: Option<i32>| MessageReplyHeaderConstructor {
        flags: reply_header(id).flags
            | MessageReplyHeaderConstructor::FORUM_TOPIC_FLAG
            | if top_id.is_some() {
                MessageReplyHeaderConstructor::REPLY_TO_TOP_ID_FLAG
            } else {
                0
            },
        forum_topic: Some(Box::new(True::True(TrueConstructor {}))),
        reply_to_top_id: top_id,
        ..reply_header(id)
    };
    let mut external_marker = forum_header(Some(9), None);
    external_marker.flags |= MessageReplyHeaderConstructor::REPLY_TO_PEER_ID_FLAG;
    external_marker.reply_to_peer_id = Some(Box::new(channel(2)));
    let dtos = wire_page(vec![
        wire_message(1, 9, "root", None, vec![]),
        wire_message(
            1,
            10,
            "top field",
            Some(forum_header(None, Some(9))),
            vec![],
        ),
        wire_message(
            1,
            11,
            "topic marker",
            Some(forum_header(Some(9), None)),
            vec![],
        ),
        wire_message(
            1,
            12,
            "root in both fields",
            Some(forum_header(Some(9), Some(9))),
            vec![],
        ),
        wire_message(
            1,
            13,
            "direct in topic",
            Some(forum_header(Some(12), Some(9))),
            vec![],
        ),
        wire_message(2, 9, "external root", None, vec![]),
        wire_message(
            1,
            14,
            "external topic marker",
            Some(external_marker),
            vec![],
        ),
    ]);
    for dto in &dtos[1..4] {
        assert!(dto.forum_topic);
        assert_eq!(dto.reply_to_top_id, Some(9));
        assert!(dto.reply_to_msg_id.is_none());
        assert!(dto.reply_target.unwrap().message_id.is_none());
        assert!(dto.reply_quote.is_none());
    }
    assert_eq!(dtos[4].reply_to_msg_id, Some(12));
    assert_eq!(dtos[4].reply_quote.as_deref(), Some("root in both fields"));
    assert_eq!(dtos[6].reply_target.unwrap().peer_id, dtos[5].chat_id);
    assert!(dtos[6].reply_target.unwrap().message_id.is_none());
    assert!(dtos[6].reply_to_top_id.is_none());
    assert!(dtos[6].reply_quote.is_none());
}

#[test]
fn legacy_dto_deserializes_without_claiming_reply_identity_or_quote_provenance() {
    let mut dtos = wire_page(vec![wire_message(1, 9, "parent", None, vec![])]);
    let mut legacy = serde_json::to_value(&dtos[0]).unwrap();
    assert!(legacy.get("reply_target").is_none());
    assert!(legacy.get("reply_quote_source").is_none());
    legacy["id"] = 10.into();
    legacy["reply_to_msg_id"] = 9.into();
    let mut quoted = legacy.clone();
    quoted["id"] = 11.into();
    quoted["reply_quote"] = "legacy quote".into();
    dtos.push(serde_json::from_value(legacy).unwrap());
    dtos.push(serde_json::from_value(quoted).unwrap());
    fill_missing_reply_quotes(&mut dtos);
    assert_eq!(dtos[1].reply_to_msg_id, Some(9));
    assert!(dtos[1].reply_quote.is_none());
    assert_eq!(dtos[2].reply_quote.as_deref(), Some("legacy quote"));
    assert!(
        dtos[1..]
            .iter()
            .all(|dto| dto.reply_target.is_none() && dto.reply_quote_source.is_none())
    );
}

use super::entity_json;

#[test]
fn entity_json_roundtrip_shape() {
    let payload = serde_json::to_string(&vec![entity_json("bold", 0, 4, None)]).expect("json");
    assert!(payload.contains("\"kind\":\"bold\""));
    assert!(payload.contains("\"offset\":0"));
    assert!(payload.contains("\"length\":4"));
}

fn photo_slot(cache_key: &str) -> crate::media::MediaRef {
    crate::media::MediaRef {
        file_size: None,
        kind: "photo".into(),
        cache_key: cache_key.into(),
        location: crate::media::MediaLocation::Inline {
            bytes: Vec::new(),
            extension: "jpg".into(),
        },
        thumb_cache_key: None,
        thumb_location: None,
        display_cache_key: None,
        display_location: None,
        sticker_set_id: None,
        sticker_set_access_hash: None,
        source_url: None,
        refresh_source: None,
        webpage_id: None,
        video_start_ms: None,
        avatar_video_preview: None,
    }
}

pub(super) fn text_message(sender_id: i64, id: i32) -> mono_proto::latest::api::Message {
    use mono_proto::latest::api::{
        Message, MessageConstructor, Peer, PeerChatConstructor, PeerUserConstructor,
    };
    Message::Message(MessageConstructor {
        flags: 0,
        out: None,
        mentioned: None,
        media_unread: None,
        silent: None,
        post: None,
        from_scheduled: None,
        legacy: None,
        edit_hide: None,
        pinned: None,
        noforwards: None,
        invert_media: None,
        flags2: 0,
        offline: None,
        video_processing_pending: None,
        paid_suggested_post_stars: None,
        paid_suggested_post_ton: None,
        id,
        from_id: Some(Box::new(Peer::PeerUser(PeerUserConstructor {
            user_id: sender_id,
        }))),
        from_boosts_applied: None,
        from_rank: None,
        peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 })),
        saved_peer_id: None,
        fwd_from: None,
        via_bot_id: None,
        via_business_bot_id: None,
        guestchat_via_from: None,
        reply_to: None,
        date: 1,
        message: "hi".into(),
        media: None,
        reply_markup: None,
        entities: None,
        views: None,
        forwards: None,
        replies: None,
        edit_date: None,
        post_author: None,
        grouped_id: None,
        reactions: None,
        restriction_reason: None,
        ttl_period: None,
        quick_reply_shortcut_id: None,
        effect: None,
        factcheck: None,
        report_delivery_until_date: None,
        paid_message_stars: None,
        suggested_post: None,
        schedule_repeat_period: None,
        summary_from_language: None,
        rich_message: None,
    })
}

fn mixed_representation_message() -> mono_proto::latest::api::Message {
    use mono_proto::latest::api::{
        Message, PageBlock, PageBlockParagraphConstructor, RichMessage, RichMessageConstructor,
    };
    let mut message = text_message(1, 1);
    let Message::Message(ref mut body) = message else {
        unreachable!()
    };
    body.rich_message = Some(Box::new(RichMessage::RichMessage(RichMessageConstructor {
        flags: 0,
        rtl: None,
        part: None,
        blocks: Box::new(Vector::Vector(VectorConstructor {
            field_0: 1,
            field_1: vec![Box::new(PageBlock::PageBlockParagraph(
                PageBlockParagraphConstructor {
                    text: Box::new(RichText::TextBold(TextBoldConstructor {
                        text: Box::new(RichText::TextPlain(TextPlainConstructor {
                            text: "long emoji \u{1f600}".into(),
                        })),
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
    })));
    message
}

#[test]
fn message_entities_follow_the_selected_text_representation() {
    use mono_proto::latest::api::Message;
    let mut message = mixed_representation_message();
    let mixed = message_to_dto(&message, &mut Default::default()).unwrap();
    assert_eq!(mixed.text.as_deref(), Some("long emoji \u{1f600}"));
    assert!(mixed.entities_json.unwrap().contains("\"length\":13"));
    let Message::Message(ref mut body) = message else {
        unreachable!()
    };
    body.message.clear();
    let rich = message_to_dto(&message, &mut Default::default()).unwrap();
    assert_eq!(rich.text.as_deref(), Some("long emoji \u{1f600}"));
    assert!(rich.entities_json.unwrap().contains("\"length\":13"));
}

#[test]
fn optional_rich_top_up_measures_one_unavailable_candidate_without_losing_preview() {
    use mono_proto_runtime::perf;
    use mono_proto_session::{OsRandom, Snapshot};
    use mono_proto_types::collections::{HashSet, HashSetExt};

    // Other tests in this binary can share the native recorder.
    const ISOLATED: &str = "MONO_RICH_TOP_UP_TEST_ISOLATED";
    if std::env::var_os(ISOLATED).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "dialogs::header_tests::optional_rich_top_up_measures_one_unavailable_candidate_without_losing_preview",
            ])
            .env(ISOLATED, "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("running 1 test"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let dto = message_to_dto(&mixed_representation_message(), &mut Default::default()).unwrap();
    let original_text = dto.text.clone();
    let keys: HashSet<(i64, i32)> = [(dto.chat_id, dto.id)].into_iter().collect();
    let mut rows = [dto.clone(), dto];
    let mut snapshot = Snapshot::new(1, &mut OsRandom).unwrap();
    let peers = HashMap::new();
    perf::set_enabled(true);
    super::rich_rpc::fill_rich_text(&mut snapshot, 1, &peers, None, &HashSet::new(), &mut rows);
    let before: serde_json::Value = serde_json::from_str(&perf::snapshot_json(true)).unwrap();
    assert!(before["ops"].as_array().unwrap().is_empty());
    super::rich_rpc::fill_rich_text(&mut snapshot, 1, &peers, None, &keys, &mut rows);
    let after: serde_json::Value = serde_json::from_str(&perf::snapshot_json(true)).unwrap();
    let ops = after["ops"].as_array().unwrap();
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0]["op"], "history.rich_top_up.unavailable");
    assert_eq!(ops[0]["count"], 1);
    assert!(rows.iter().all(|row| row.text == original_text));
}

#[test]
fn rich_message_completion_checks_identity_and_preserves_math_entities() {
    use mono_proto::codec::{Limits, from_bytes, to_bytes};
    use mono_proto::latest::api::{
        Message, MessageConstructor, MessagesMessages, MessagesMessagesConstructor, PageBlock,
        PageBlockMathConstructor, PageBlockParagraphConstructor, RichMessage, RichMessageConstructor,
        TextMathConstructor,
    };
    use super::rich_rpc::{complete_rich_text, editable_rich_document, partial_messages};

    let mut preview = mixed_representation_message();
    let Message::Message(body) = &mut preview else {
        unreachable!()
    };
    body.flags = MessageConstructor::FROM_ID_FLAG | MessageConstructor::OUT_FLAG;
    body.out = Some(Box::new(True::True(TrueConstructor {})));
    body.flags2 = MessageConstructor::RICH_MESSAGE_FLAG;
    let RichMessage::RichMessage(rich) = body.rich_message.as_deref_mut().unwrap();
    rich.flags = RichMessageConstructor::PART_FLAG;
    rich.part = Some(Box::new(True::True(TrueConstructor {})));

    let response = |rows| {
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: tl_vector(rows),
            topics: tl_vector(vec![]),
            chats: tl_vector(vec![]),
            users: tl_vector(vec![]),
        });
        from_bytes(&to_bytes(&response).unwrap(), Limits::default()).unwrap()
    };
    let dto = message_to_dto(&preview, &mut Default::default()).unwrap();
    let revision = dto.edit_revision().unwrap_or(dto.date);
    let partial = response(vec![preview.clone()]);
    assert!(partial_messages(&partial).contains(&(dto.chat_id, dto.id)));
    assert!(complete_rich_text(&partial, &dto).is_none());
    assert!(editable_rich_document(&partial, dto.chat_id, dto.id, revision).is_none());

    let mut full = preview;
    let Message::Message(body) = &mut full else {
        unreachable!()
    };
    let RichMessage::RichMessage(rich) = body.rich_message.as_deref_mut().unwrap();
    rich.flags = 0;
    rich.part = None;
    let inline = r"$\sqrt{x}$";
    let display = r"\frac{1}{2}";
    rich.blocks = tl_vector(vec![
        PageBlock::PageBlockParagraph(PageBlockParagraphConstructor {
            text: Box::new(RichText::TextMath(TextMathConstructor {
                source: inline.into(),
            })),
        }),
        PageBlock::PageBlockMath(PageBlockMathConstructor {
            source: display.into(),
        }),
    ]);

    let mut other_peer = full.clone();
    let Message::Message(body) = &mut other_peer else {
        unreachable!()
    };
    body.peer_id = Box::new(channel(99));
    assert!(complete_rich_text(&response(vec![other_peer.clone()]), &dto).is_none());
    let expected = match &full {
        Message::Message(message) => message.rich_message.as_deref().unwrap().clone(),
        _ => unreachable!(),
    };
    let mut incoming = full.clone();
    if let Message::Message(message) = &mut incoming {
        message.flags &= !MessageConstructor::OUT_FLAG;
        message.out = None;
    }
    let rejected = response(vec![other_peer.clone(), incoming]);
    assert!(editable_rich_document(&rejected, dto.chat_id, dto.id, revision).is_none());
    let completed = response(vec![other_peer, full]);
    assert!(editable_rich_document(&completed, dto.chat_id, dto.id + 1, revision).is_none());
    assert!(editable_rich_document(&completed, dto.chat_id, dto.id, revision + 1).is_none());
    assert_eq!(editable_rich_document(&completed, dto.chat_id, dto.id, revision), Some(&expected));
    let formatted = complete_rich_text(&completed, &dto).unwrap();
    assert_eq!(
        formatted.text.lines().filter(|line| !line.is_empty()).collect::<Vec<_>>(),
        [inline, display],
    );
    assert_eq!(formatted.entities.len(), 2);
    assert_eq!(formatted.entities[0].url.as_deref(), Some("inline"));
    assert_eq!(formatted.entities[1].url.as_deref(), Some("block"));
}

#[test]
fn dialog_preview_conceals_rich_spoilers_even_with_legacy_text() {
    use mono_proto::latest::api::{Message, PageBlock, RichMessage, TextSpoilerConstructor};
    let Message::Message(mut message) = mixed_representation_message() else {
        unreachable!()
    };
    message.message = "secret".into();
    let RichMessage::RichMessage(rich) = message.rich_message.as_deref_mut().unwrap();
    let Vector::Vector(blocks) = rich.blocks.as_mut();
    let PageBlock::PageBlockParagraph(block) = blocks.field_1[0].as_mut() else {
        unreachable!()
    };
    block.text = Box::new(RichText::TextSpoiler(TextSpoilerConstructor {
        text: Box::new(RichText::TextPlain(TextPlainConstructor { text: "secret".into() })),
    }));
    let caption = super::preview::dialog_list_caption(&message, &Default::default());
    assert_eq!(caption, "[Spoiler]");
}

#[test]
#[ignore = "manual mapping microbenchmark"]
fn benchmark_plain_message_with_rich_content() {
    use std::{hint::black_box, time::Instant};
    let message = mixed_representation_message();
    let mut media = Default::default();
    let iterations = 100_000;
    let started = Instant::now();
    for _ in 0..iterations {
        black_box(message_to_dto(black_box(&message), &mut media));
    }
    eprintln!("{iterations} mappings: {:?}", started.elapsed());
}

fn service_message(sender_id: i64, id: i32) -> mono_proto::latest::api::Message {
    use mono_proto::latest::api::{
        Message, MessageAction, MessageActionHistoryClearConstructor, MessageServiceConstructor,
        Peer, PeerChatConstructor, PeerUserConstructor,
    };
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
        from_id: Some(Box::new(Peer::PeerUser(PeerUserConstructor {
            user_id: sender_id,
        }))),
        peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 })),
        saved_peer_id: None,
        reply_to: None,
        date: 1,
        action: Box::new(MessageAction::MessageActionHistoryClear(
            MessageActionHistoryClearConstructor {},
        )),
        reactions: None,
        ttl_period: None,
    })
}

#[test]
fn private_media_kinds_come_from_constructors() {
    use mono_proto::latest::api::*;
    let point = || Box::new(GeoPoint::GeoPointEmpty(GeoPointEmptyConstructor {}));
    for (kind, media) in [
        (
            "contact",
            MessageMedia::MessageMediaContact(MessageMediaContactConstructor {
                phone_number: "private".into(),
                first_name: "Alice".into(),
                last_name: String::new(),
                vcard: String::new(),
                user_id: 42,
            }),
        ),
        (
            "dice",
            MessageMedia::MessageMediaDice(MessageMediaDiceConstructor {
                flags: 0,
                value: 4,
                emoticon: "🎲".into(),
                game_outcome: None,
            }),
        ),
        (
            "geo",
            MessageMedia::MessageMediaGeo(MessageMediaGeoConstructor { geo: point() }),
        ),
        (
            "geo_live",
            MessageMedia::MessageMediaGeoLive(MessageMediaGeoLiveConstructor {
                flags: 0,
                geo: point(),
                heading: None,
                period: 60,
                proximity_notification_radius: None,
            }),
        ),
        (
            "venue",
            MessageMedia::MessageMediaVenue(MessageMediaVenueConstructor {
                geo: point(),
                title: "Cafe".into(),
                address: String::new(),
                provider: String::new(),
                venue_id: String::new(),
                venue_type: String::new(),
            }),
        ),
    ] {
        let mut message = text_message(7, 3);
        let Message::Message(inner) = &mut message else {
            unreachable!()
        };
        inner.media = Some(Box::new(media));
        inner.message = "caption".into();
        let dto = message_to_dto(&message, &mut crate::media::MediaIndex::default()).unwrap();
        assert_eq!(dto.media_kind.as_deref(), Some(kind));
        assert_eq!(dto.text.as_deref(), Some("caption"));
        if kind == "dice" {
            let payload: serde_json::Value =
                serde_json::from_str(dto.file_name.as_deref().unwrap()).unwrap();
            assert_eq!(payload, serde_json::json!({"e":"🎲","v":4}));
        }
    }
}

#[test]
fn notification_media_privacy_keeps_unknown_distinct_from_spoilers_and_expiry() {
    use mono_proto::latest::api::{
        Message, MessageMedia, MessageMediaDocumentConstructor, MessageMediaPhotoConstructor,
    };
    let mapped = message_to_dto(&text_message(1, 1), &mut Default::default()).unwrap();
    let mut old = serde_json::to_value(mapped).unwrap();
    old.as_object_mut()
        .unwrap()
        .remove("media_preview_restricted");
    old.as_object_mut().unwrap().remove("media_spoiler");
    old.as_object_mut().unwrap().remove("media_ttl_seconds");
    assert!(
        serde_json::from_value::<MessageDto>(old)
            .unwrap()
            .media_preview_restricted
            .is_none()
    );
    for document in [false, true] {
        for (spoiler, ttl) in [
            (false, None),
            (true, None),
            (false, Some(10)),
            (true, Some(0)),
        ] {
            let mut message = text_message(7, 3);
            let media = if document {
                MessageMedia::MessageMediaDocument(MessageMediaDocumentConstructor {
                    flags: 0,
                    nopremium: None,
                    spoiler: spoiler.then(|| Box::new(True::True(TrueConstructor {}))),
                    video: None,
                    round: None,
                    voice: None,
                    document: None,
                    alt_documents: None,
                    video_cover: None,
                    video_timestamp: None,
                    ttl_seconds: ttl,
                })
            } else {
                MessageMedia::MessageMediaPhoto(MessageMediaPhotoConstructor {
                    flags: 0,
                    spoiler: spoiler.then(|| Box::new(True::True(TrueConstructor {}))),
                    live_photo: None,
                    photo: None,
                    ttl_seconds: ttl,
                    video: None,
                })
            };
            if let Message::Message(ref mut inner) = message {
                inner.media = Some(Box::new(media));
            }
            let mapped =
                message_to_dto(&message, &mut crate::media::MediaIndex::default()).unwrap();
            assert_eq!(
                mapped.media_preview_restricted,
                Some(spoiler || ttl.is_some())
            );
            assert_eq!(mapped.media_spoiler, Some(spoiler));
            assert_eq!(mapped.media_ttl_seconds, ttl);
            if let Message::Message(ref mut inner) = message {
                inner.ttl_period = Some(60);
            }
            assert_eq!(
                message_to_dto(&message, &mut crate::media::MediaIndex::default())
                    .unwrap()
                    .media_preview_restricted,
                Some(true)
            );
        }
    }
    assert!(
        message_to_dto(
            &text_message(7, 3),
            &mut crate::media::MediaIndex::default()
        )
        .unwrap()
        .media_preview_restricted
        .is_none()
    );
}

#[test]
fn sender_photo_cache_key_defaults_and_copies_avatar_slots_only() {
    let mapped = message_to_dto(&text_message(1, 1), &mut Default::default()).unwrap();
    let mut value = serde_json::to_value(mapped).expect("json");
    value
        .as_object_mut()
        .expect("object")
        .remove("sender_photo_cache_key");
    let parsed: MessageDto = serde_json::from_value(value).expect("old json");
    assert!(parsed.sender_photo_cache_key.is_none());

    let mut media = crate::media::MediaIndex::default();
    media.insert((7, 0), photo_slot("avatar:7"));
    let mapped = message_to_dto(&text_message(7, 3), &mut media).expect("text");
    assert_eq!(mapped.sender_photo_cache_key.as_deref(), Some("avatar:7"));

    media.insert((8, 0), photo_slot("avatar:8:video"));
    let video = message_to_dto(&text_message(8, 4), &mut media).expect("video");
    assert_eq!(
        video.sender_photo_cache_key.as_deref(),
        Some("avatar:8:video")
    );

    media.insert((9, 0), photo_slot("doc:9"));
    let document = message_to_dto(&text_message(9, 5), &mut media).expect("doc");
    assert!(document.sender_photo_cache_key.is_none());

    let service = message_to_dto(&service_message(7, 6), &mut media).expect("service");
    assert_eq!(service.sender_photo_cache_key.as_deref(), Some("avatar:7"));
}

#[test]
fn fill_rich_text_caps_at_three_candidates_and_stops_on_budget_error() {
    use mono_proto_types::collections::{HashSet, HashSetExt};
    let mut dtos = (1..=5)
        .map(|id| {
            let mut dto = message_to_dto(&text_message(7, id), &mut Default::default()).unwrap();
            if id == 2 {
                dto.media_kind = Some("unsupported".into());
                dto.text = None;
            }
            dto
        })
        .collect::<Vec<_>>();
    let chat_id = dtos[0].chat_id;
    let partial: HashSet<(i64, i32)> = [(chat_id, 1), (chat_id, 3), (chat_id, 4), (chat_id, 5)]
        .into_iter()
        .collect();
    let mut attempted = Vec::new();
    super::rich_rpc::fill_rich_text_with(&partial, &mut dtos, |dto| {
        attempted.push(dto.id);
        Ok(Some(crate::media::FormattedText {
            text: format!("rich-{}", dto.id),
            entities: Default::default(),
        }))
    });
    assert_eq!(attempted, vec![1, 2, 3]);
    assert_eq!(dtos[0].is_rich, Some(true));
    assert_eq!(dtos[0].text.as_deref(), Some("rich-1"));
    assert_eq!(dtos[1].media_kind, None);
    assert_eq!(dtos[1].text.as_deref(), Some("rich-2"));
    assert_eq!(dtos[2].text.as_deref(), Some("rich-3"));
    assert_eq!(dtos[3].is_rich, Some(false));

    // Budget/transport error aborts remaining candidates immediately.
    let mut attempted_after_err = Vec::new();
    super::rich_rpc::fill_rich_text_with(&partial, &mut dtos, |dto| {
        attempted_after_err.push(dto.id);
        if dto.id == 1 {
            Err(crate::MtprotoError::Message(
                "RPC timeout: optional read budget".into(),
            ))
        } else {
            Ok(None)
        }
    });
    assert_eq!(attempted_after_err, vec![1]);
}
