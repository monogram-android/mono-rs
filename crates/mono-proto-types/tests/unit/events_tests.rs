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
fn rich_draft_from_previous_layer_decodes_when_encoding_is_unchanged() {
    use mono_proto::codec::{Encoder, TlEncode};
    use mono_proto::latest::api::{
        RichMessage, RichMessageConstructor, Vector, VectorConstructor,
    };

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
