use super::UpdateEventDto;

#[test]
fn outgoing_message_id_serializes_in_legacy_journal_shape() {
    let event = UpdateEventDto::OutgoingMessageId {
        random_id: 99,
        message_id: 44,
    };
    // Exact shape an older binary wrote and can still decode on downgrade.
    assert_eq!(
        serde_json::to_string(&event).unwrap(),
        r#"{"Ignored":{"kind":"UpdateMessageId:99:44"}}"#
    );
}

#[test]
fn legacy_journal_event_replays_as_typed_outgoing_message_id() {
    let event: UpdateEventDto =
        serde_json::from_str(r#"{"Ignored":{"kind":"UpdateMessageId:-99:44"}}"#).unwrap();
    assert!(matches!(
        event,
        UpdateEventDto::OutgoingMessageId {
            random_id: -99,
            message_id: 44
        }
    ));
    let typed: UpdateEventDto =
        serde_json::from_str(r#"{"OutgoingMessageId":{"random_id":99,"message_id":44}}"#).unwrap();
    assert!(matches!(
        typed,
        UpdateEventDto::OutgoingMessageId {
            random_id: 99,
            message_id: 44
        }
    ));
}

#[test]
fn malformed_legacy_message_id_stays_ignored() {
    for kind in [
        "UpdateMessageId:",
        "UpdateMessageId:99",
        "UpdateMessageId:99:44:1",
        "UpdateMessageId:x:44",
        "UpdateMessageId:99:9999999999",
    ] {
        let json = format!(r#"{{"Ignored":{{"kind":"{kind}"}}}}"#);
        let event: UpdateEventDto = serde_json::from_str(&json).unwrap();
        assert!(
            matches!(&event, UpdateEventDto::Ignored { kind: got } if got == kind),
            "{kind}"
        );
    }
}

#[test]
fn protocol_metadata_replays_without_breaking_legacy_journal_readers() {
    use super::{ProtocolMetadataDto, journal_api::UpdateChannelTooLongConstructor};

    #[derive(serde::Deserialize)]
    enum LegacyEvent {
        Ignored { kind: String },
    }

    let event = UpdateEventDto::ProtocolMetadata {
        update: Box::new(ProtocolMetadataDto::ChannelTooLong {
            chat_id: -1_000_000_000_042,
            hint: Box::new(UpdateChannelTooLongConstructor {
                flags: UpdateChannelTooLongConstructor::LAST_MSG_ID_FLAG,
                channel_id: 42,
                pts: None,
                last_msg_id: Some(31),
                last_msg_date: Some(101),
                last_message: None,
            }),
        }),
    };
    let json = serde_json::to_string(&event).unwrap();
    let LegacyEvent::Ignored { kind } = serde_json::from_str(&json).unwrap();
    assert_eq!(kind, "protocol_metadata");
    let UpdateEventDto::ProtocolMetadata { update } = serde_json::from_str(&json).unwrap() else {
        panic!("expected a typed event after journal replay");
    };
    assert!(
        matches!(update.as_ref(), ProtocolMetadataDto::ChannelTooLong { chat_id, hint }
        if *chat_id == -1_000_000_000_042 && hint.last_msg_id == Some(31) && hint.last_msg_date == Some(101))
    );
}

#[test]
fn rich_draft_from_previous_layer_decodes_when_encoding_is_unchanged() {
    use mono_proto::codec::{Encoder, TlEncode};
    use mono_proto::latest::api::{RichMessage, RichMessageConstructor, Vector, VectorConstructor};

    let document = RichMessage::RichMessage(RichMessageConstructor {
        flags: 0,
        rtl: None,
        part: None,
        blocks: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        photos: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
        documents: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: Vec::new(),
        })),
    });
    let mut encoder = Encoder::new();
    document.encode(&mut encoder).unwrap();
    let draft = super::CloudRichDraft {
        layer: 233,
        tl: encoder.into_bytes(),
    };
    assert_eq!(draft.decode().unwrap(), document);
    assert!(
        super::CloudRichDraft {
            layer: mono_proto::LATEST_API_LAYER + 1,
            tl: draft.tl,
        }
        .decode()
        .is_err()
    );
}
