use super::*;
use mono_proto::codec::{
    Boxed, BoxedDecode, Decoder, Encoder, Limits, TlEncode, VECTOR_CONSTRUCTOR,
};
use mono_proto::latest::api::{DocumentConstructor, DocumentEmptyConstructor, VectorConstructor};
use mono_proto_media::location::MediaLocation;

fn document(size: i64) -> Document {
    Document::Document(DocumentConstructor {
        flags: 0,
        id: 42,
        access_hash: 7,
        file_reference: vec![1, 2, 3],
        date: 1_700_000_000,
        mime_type: "application/octet-stream".into(),
        size,
        thumbs: None,
        video_thumbs: None,
        dc_id: 2,
        attributes: Box::new(Vector::Vector(VectorConstructor {
            field_0: 0,
            field_1: vec![],
        })),
    })
}

fn models_response(models: &[(Document, i32)]) -> Vec<u8> {
    let mut encoder = Encoder::new();
    encoder.write_u32(VECTOR_CONSTRUCTOR);
    encoder.write_u32(models.len() as u32);
    for (document, version) in models {
        encoder.write_u32(0x1736_aece); // voipModel
        document.encode(&mut encoder).unwrap();
        version.encode(&mut encoder).unwrap();
    }
    encoder.into_bytes()
}

#[test]
fn get_voip_models_request_encodes_constructor_and_library_version() {
    let mut encoder = Encoder::new();
    MessagesGetVoipModelsRequest {
        version: 0x0102_0304,
    }
    .encode_boxed(&mut encoder)
    .unwrap();
    assert_eq!(
        encoder.into_bytes(),
        [0x0b, 0xe4, 0x8d, 0x20, 0x04, 0x03, 0x02, 0x01]
    );
}

#[test]
fn voip_models_response_maps_document_and_version_and_skips_unusable_documents() {
    let bytes = models_response(&[
        (document(98_765), 5),
        (
            Document::DocumentEmpty(DocumentEmptyConstructor { id: 9 }),
            6,
        ),
        (document(0), 7),
        (document(-1), 8),
    ]);
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    let response = Vector::<Box<VoipModel>>::decode_boxed(&mut decoder).unwrap();
    decoder.finish().unwrap();

    let models: Vec<_> = vector_boxed_items(&response)
        .filter_map(|VoipModel::VoipModel(model)| model_dto(model, 3))
        .collect();
    assert_eq!(models.len(), 1);
    let model = &models[0];
    assert_eq!(model.version, 5);
    assert_eq!(model.library_version, 3);
    assert_eq!(model.document_id, 42);
    assert_eq!(model.size, 98_765);
    assert_eq!(model.mime_type, "application/octet-stream");
    assert_eq!(model.media.cache_key, "voip:5:42");
    assert_eq!(model.media.file_size, Some(98_765));
    assert_eq!(
        model.media.location,
        MediaLocation::Document {
            id: 42,
            access_hash: 7,
            file_reference: vec![1, 2, 3],
            thumb_size: String::new(),
            dc_id: 2,
            mime_type: "application/octet-stream".into(),
        }
    );
}

#[test]
fn voip_models_response_rejects_unknown_model_constructor() {
    let mut bytes = models_response(&[(document(98_765), 5)]);
    bytes[8] ^= 0xff; // first model constructor, after the vector header
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert!(Vector::<Box<VoipModel>>::decode_boxed(&mut decoder).is_err());
}
