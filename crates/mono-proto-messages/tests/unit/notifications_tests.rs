use super::*;

#[test]
fn token_types_match_telegram_push_docs() {
    assert_eq!(TOKEN_TYPE_FCM, 2);
    assert_eq!(TOKEN_TYPE_SIMPLE, 4);
    assert_eq!(TOKEN_TYPE_WEB_PUSH, 10);
}

#[test]
fn empty_token_is_rejected_without_network() {
    let err = register_device(
        &mut Snapshot::new(2, &mut mono_proto_session::OsRandom).expect("snap"),
        1,
        TOKEN_TYPE_FCM,
        "  ".into(),
        vec![0; 256],
        true,
        false,
        Vec::new(),
    )
    .unwrap_err();
    assert!(format!("{err}").contains("TOKEN_EMPTY"));
}

#[test]
fn fcm_secret_must_be_256_bytes() {
    let err = register_device(
        &mut Snapshot::new(2, &mut mono_proto_session::OsRandom).expect("snap"),
        1,
        TOKEN_TYPE_FCM,
        "token".into(),
        vec![0; 16],
        true,
        false,
        vec![1],
    )
    .unwrap_err();
    assert!(format!("{err}").contains("256"));
}

#[test]
fn invalid_token_type_is_rejected_without_network() {
    let err = register_device(
        &mut Snapshot::new(2, &mut mono_proto_session::OsRandom).expect("snap"),
        1,
        99,
        "token".into(),
        Vec::new(),
        true,
        false,
        Vec::new(),
    )
    .unwrap_err();
    assert!(format!("{err}").contains("TOKEN_TYPE_INVALID"));
}

#[test]
fn decrypt_round_trip_encrypted_fcm_p() {
    let secret = vec![0x42_u8; 256];
    let json = r#"{"loc_key":"MESSAGE_TEXT","loc_args":["Ada","hi"],"user_id":"22","custom":{"from_id":7,"msg_id":9}}"#;
    let payload = encrypt_push_payload_for_test(&secret, json).expect("encrypt");
    let out = decrypt_push_payload(secret, payload).expect("decrypt");
    assert_eq!(out, json);
}

#[test]
fn decrypt_accepts_plain_json_and_simple_push() {
    let json = r#"{"loc_key":"MESSAGE_MUTED"}"#;
    assert_eq!(decrypt_push_payload(Vec::new(), json.into()).unwrap(), json);
    assert_eq!(
        decrypt_push_payload(Vec::new(), "version=12".into()).unwrap(),
        r#"{"loc_key":"WAKE"}"#
    );
}

#[test]
fn decrypt_rejects_wrong_secret() {
    let secret = vec![0x11_u8; 256];
    let json = r#"{"loc_key":"MESSAGE_TEXT"}"#;
    let payload = encrypt_push_payload_for_test(&secret, json).expect("encrypt");
    let err = decrypt_push_payload(vec![0x22; 256], payload).unwrap_err();
    assert!(format!("{err}").contains("auth_key_id") || format!("{err}").contains("msg_key"));
}

#[test]
fn dialog_notification_changes_preserve_explicit_settings_and_inheritance() {
    use mono_proto::latest::api::PeerNotifySettingsConstructor;

    let current = PeerNotifySettings::PeerNotifySettings(PeerNotifySettingsConstructor {
        flags: 0,
        show_previews: Some(tl_bool(false)),
        silent: Some(tl_bool(true)),
        mute_until: None,
        ios_sound: None,
        android_sound: None,
        other_sound: sound_from_name("none"),
        stories_muted: Some(tl_bool(true)),
        stories_hide_sender: None,
        stories_ios_sound: None,
        stories_android_sound: Some(Box::new(NotificationSound::NotificationSoundDefault(
            NotificationSoundDefaultConstructor {},
        ))),
        stories_other_sound: None,
    });
    let InputPeerNotifySettings::InputPeerNotifySettings(output) =
        *input_notify_settings(current.clone(), NotifySettingsChange::Mute(Some(0)));
    type Input = InputPeerNotifySettingsConstructor;
    assert_eq!(
        output.flags,
        Input::SHOW_PREVIEWS_FLAG
            | Input::SILENT_FLAG
            | Input::MUTE_UNTIL_FLAG
            | Input::SOUND_FLAG
            | Input::STORIES_MUTED_FLAG
    );
    assert_eq!(output.mute_until, Some(0));
    assert!(matches!(
        output.show_previews.as_deref(),
        Some(Bool::BoolFalse(_))
    ));
    assert!(as_bool(&output.silent));
    assert!(as_bool(&output.stories_muted));
    assert_eq!(sound_name(output.sound.as_deref()), "none");
    assert!(output.stories_hide_sender.is_none());
    assert!(output.stories_sound.is_none());
    let InputPeerNotifySettings::InputPeerNotifySettings(inherited) =
        *input_notify_settings(current.clone(), NotifySettingsChange::Mute(None));
    assert_eq!(inherited.flags, output.flags & !Input::MUTE_UNTIL_FLAG);
    assert_eq!(inherited.mute_until, None);
    assert!(matches!(
        inherited.show_previews.as_deref(),
        Some(Bool::BoolFalse(_))
    ));
    assert!(as_bool(&inherited.silent));
    assert!(as_bool(&inherited.stories_muted));
    assert_eq!(sound_name(inherited.sound.as_deref()), "none");

    let PeerNotifySettings::PeerNotifySettings(mut muted) = current;
    muted.mute_until = Some(123);
    for previews in [None, Some(true), Some(false)] {
        let InputPeerNotifySettings::InputPeerNotifySettings(updated) = *input_notify_settings(
            PeerNotifySettings::PeerNotifySettings(muted.clone()),
            NotifySettingsChange::Previews(previews),
        );
        assert_eq!(
            updated.flags & Input::SHOW_PREVIEWS_FLAG != 0,
            previews.is_some()
        );
        assert_eq!(
            updated
                .show_previews
                .as_deref()
                .map(|flag| matches!(flag, Bool::BoolTrue(_))),
            previews
        );
        assert_eq!(updated.mute_until, Some(123));
        assert!(as_bool(&updated.silent));
        assert!(as_bool(&updated.stories_muted));
        assert_eq!(sound_name(updated.sound.as_deref()), "none");
    }
}

#[test]
fn dialog_notification_change_requires_server_confirmation() {
    assert!(confirm_notify_change(*tl_bool(true)).is_ok());
    assert!(confirm_notify_change(*tl_bool(false)).is_err());
}
