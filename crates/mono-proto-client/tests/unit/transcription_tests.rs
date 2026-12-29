use super::*;
use mono_proto::codec::{
    Boxed, BoxedDecode, Decoder, Encoder, Limits, TlEncode, VECTOR_CONSTRUCTOR,
};
use mono_proto::latest::api::{
    DocumentConstructor, DocumentEmptyConstructor, HelpAppConfigConstructor,
    HelpAppConfigNotModifiedConstructor, JsonNumberConstructor, JsonObjectConstructor,
    JsonObjectValueConstructor, JsonStringConstructor, VectorConstructor,
};

fn document() -> Document {
    Document::Document(DocumentConstructor {
        flags: 0,
        id: 42,
        access_hash: 7,
        file_reference: vec![1, 2, 3],
        date: 1_700_000_000,
        mime_type: "application/gzip".into(),
        size: 98_765,
        thumbs: None,
        video_thumbs: None,
        dc_id: 2,
        attributes: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: vec![],
        })),
    })
}

fn languages(values: &[&str]) -> Vector<String> {
    Vector::Vector(VectorConstructor {
        field_0: values.len() as u32,
        field_1: values.iter().map(|value| (*value).to_string()).collect(),
    })
}

/// `Vector<TranscriptionModel>` wire bytes: boxed vector header, then each
/// model as constructor id + document + languages + version.
fn models_response(models: &[(Document, &[&str], i32)]) -> Vec<u8> {
    let mut encoder = Encoder::new();
    encoder.write_u32(VECTOR_CONSTRUCTOR);
    encoder.write_u32(models.len() as u32);
    for (document, langs, version) in models {
        encoder.write_u32(TranscriptionModelConstructor::ID);
        document.encode(&mut encoder).unwrap();
        languages(langs).encode(&mut encoder).unwrap();
        version.encode(&mut encoder).unwrap();
    }
    encoder.into_bytes()
}

#[test]
fn get_transcription_models_request_encodes_constructor_and_version() {
    let request = MessagesGetTranscriptionModelsRequest {
        version: 0x0102_0304,
    };
    let mut encoder = Encoder::new();
    request.encode_boxed(&mut encoder).unwrap();
    assert_eq!(
        encoder.into_bytes(),
        vec![0x21, 0x63, 0x1f, 0x08, 0x04, 0x03, 0x02, 0x01]
    );
}

#[test]
fn transcription_models_response_decodes_document_languages_and_version() {
    let bytes = models_response(&[
        (document(), &["en", "ru"], 5),
        (
            Document::DocumentEmpty(DocumentEmptyConstructor { id: 9 }),
            &["de"],
            5,
        ),
    ]);
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    let response = Vector::<TranscriptionModel>::decode_boxed(&mut decoder).unwrap();
    decoder.finish().unwrap();

    let models = vector_items(&response)
        .iter()
        .map(|model| match model {
            TranscriptionModel::TranscriptionModel(model) => model,
        })
        .collect::<Vec<_>>();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].version, 5);
    assert_eq!(vector_items(&models[0].languages), ["en", "ru"]);
    let Document::Document(decoded) = models[0].document.as_ref() else {
        panic!("expected a full document");
    };
    assert_eq!(decoded.id, 42);
    assert_eq!(decoded.access_hash, 7);
    assert_eq!(decoded.file_reference, [1, 2, 3]);
    assert_eq!(decoded.mime_type, "application/gzip");
    assert_eq!(decoded.size, 98_765);
    assert_eq!(decoded.dc_id, 2);

    let dto = model_dto(&models[0], 3).unwrap();
    assert_eq!(dto.languages, ["en", "ru"]);
    assert_eq!(dto.version, 5);
    assert_eq!(dto.document_id, 42);
    assert_eq!(dto.size, 98_765);
    assert_eq!(dto.mime_type, "application/gzip");
    assert_eq!(dto.library_version, 3);
    assert_eq!(dto.media.cache_key, "transcription:5:42");
    assert_eq!(dto.media.file_size, Some(98_765));

    // A model whose document is unavailable is skipped, not fatal.
    assert!(model_dto(&models[1], 3).is_none());
}

#[test]
fn transcription_models_response_rejects_unknown_model_constructor() {
    let mut bytes = models_response(&[(document(), &["en"], 5)]);
    // Corrupt the model constructor id right after the vector header.
    bytes[8] ^= 0xff;
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert!(Vector::<TranscriptionModel>::decode_boxed(&mut decoder).is_err());
}

#[test]
fn speech_to_text_gate_parses_known_values_and_fails_closed() {
    assert_eq!(SpeechToTextGate::parse(None), SpeechToTextGate::Enabled);
    assert_eq!(
        SpeechToTextGate::parse(Some("enabled")),
        SpeechToTextGate::Enabled
    );
    assert_eq!(
        SpeechToTextGate::parse(Some(" premium ")),
        SpeechToTextGate::Premium
    );
    assert_eq!(
        SpeechToTextGate::parse(Some("disabled")),
        SpeechToTextGate::Disabled
    );
    assert_eq!(
        SpeechToTextGate::parse(Some("garbage")),
        SpeechToTextGate::Disabled
    );
    assert_eq!(
        SpeechToTextGate::parse(Some("")),
        SpeechToTextGate::Disabled
    );
    assert_eq!(SpeechToTextGate::Enabled.as_str(), "enabled");
    assert_eq!(SpeechToTextGate::Premium.as_str(), "premium");
    assert_eq!(SpeechToTextGate::Disabled.as_str(), "disabled");
}

fn app_config(entries: Vec<(&str, JsonValue)>) -> HelpAppConfig {
    let values = entries
        .into_iter()
        .map(|(key, value)| {
            Box::new(JsonObjectValue::JsonObjectValue(
                JsonObjectValueConstructor {
                    key: key.into(),
                    value: Box::new(value),
                },
            ))
        })
        .collect::<Vec<_>>();
    HelpAppConfig::HelpAppConfig(HelpAppConfigConstructor {
        hash: 1,
        config: Box::new(JsonValue::JsonObject(JsonObjectConstructor {
            value: Box::new(Vector::Vector(VectorConstructor {
                field_0: values.len() as u32,
                field_1: values,
            })),
        })),
    })
}

fn json_string(value: &str) -> JsonValue {
    JsonValue::JsonString(JsonStringConstructor {
        value: value.into(),
    })
}

#[test]
fn gate_from_app_config_reads_speech_to_text() {
    for (raw, expected) in [
        ("enabled", SpeechToTextGate::Enabled),
        ("premium", SpeechToTextGate::Premium),
        ("disabled", SpeechToTextGate::Disabled),
        ("garbage", SpeechToTextGate::Disabled),
    ] {
        let config = app_config(vec![
            ("unrelated", json_string("disabled")),
            ("speech_to_text", json_string(raw)),
        ]);
        assert_eq!(gate_from_app_config(&config), expected, "value {raw}");
    }
}

#[test]
fn gate_from_app_config_defaults_enabled_without_the_key() {
    let config = app_config(vec![("unrelated", json_string("disabled"))]);
    assert_eq!(gate_from_app_config(&config), SpeechToTextGate::Enabled);
    let not_modified =
        HelpAppConfig::HelpAppConfigNotModified(HelpAppConfigNotModifiedConstructor {});
    assert_eq!(
        gate_from_app_config(&not_modified),
        SpeechToTextGate::Enabled
    );
}

#[test]
fn gate_from_app_config_fails_closed_on_malformed_values() {
    let numeric = app_config(vec![(
        "speech_to_text",
        JsonValue::JsonNumber(JsonNumberConstructor { value: 1.0 }),
    )]);
    assert_eq!(gate_from_app_config(&numeric), SpeechToTextGate::Disabled);

    let not_an_object = HelpAppConfig::HelpAppConfig(HelpAppConfigConstructor {
        hash: 1,
        config: Box::new(json_string("enabled")),
    });
    assert_eq!(
        gate_from_app_config(&not_an_object),
        SpeechToTextGate::Disabled
    );
}
