use super::{api, feed};
use mono_proto::codec::{Boxed, BoxedDecode, Decoder, Encoder, Limits};

#[test]
fn feed_settings_request_uses_the_expected_constructor() {
    let mut encoder = Encoder::new();
    api::FeedGetSettingsRequest {}
        .encode_boxed(&mut encoder)
        .unwrap();
    assert_eq!(
        encoder.into_bytes().as_slice(),
        api::FeedGetSettingsRequest::ID.to_le_bytes()
    );
}

#[test]
fn feed_settings_does_not_try_an_rpc_without_a_client() {
    assert!(feed::get_settings(u64::MAX, api::FeedGetSettingsRequest {}).is_err());
}

#[test]
fn feed_not_modified_retains_settings() {
    let result = api::FeedFeedMessagesNotModifiedConstructor {
        settings: Box::new(api::FeedSettings::FeedSettings(
            api::FeedSettingsConstructor {
                flags: 0,
                exclude_archive: None,
                open_added: None,
                expanded_view: None,
                filter_ids: Box::new(api::Vector::Vector(api::VectorConstructor {
                    field_0: 2,
                    field_1: vec![19, 7],
                })),
                for_you_translate_to_lang: None,
                for_you_do_not_translate_langs: None,
            },
        )),
    };
    let mut encoder = Encoder::new();
    result.encode_boxed(&mut encoder).unwrap();
    let bytes = encoder.into_bytes();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    let decoded = api::FeedFeedMessages::decode_boxed(&mut decoder).unwrap();
    let api::FeedFeedMessages::FeedFeedMessagesNotModified(result) = decoded else {
        panic!("expected not-modified feed");
    };
    let api::FeedSettings::FeedSettings(settings) = result.settings.as_ref();
    let api::Vector::Vector(ids) = settings.filter_ids.as_ref();
    assert_eq!(ids.field_1, [19, 7]);
}
