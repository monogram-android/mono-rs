use super::*;
use mono_proto::latest::api::{Bool, BoolTrueConstructor, HelpGetConfigRequest};

#[test]
fn media_rpc_response_counters_are_limited_to_part_methods_and_server_errors() {
    use mono_proto::latest::api::*;

    for id in [
        UploadGetFileRequest::ID,
        UploadGetCdnFileRequest::ID,
        UploadReuploadCdnFileRequest::ID,
        UploadSaveFilePartRequest::ID,
        UploadSaveBigFilePartRequest::ID,
    ] {
        assert_eq!(
            media_rpc_response_counter(id, None),
            Some("media.rpc.other_response")
        );
        for reason in ["FLOOD_WAIT_17", "FLOOD_PREMIUM_WAIT_60"] {
            let error = MtprotoError::Message(format!("RPC 420: {reason}"));
            assert_eq!(
                media_rpc_response_counter(id, Some(&error)),
                Some("media.rpc.flood_wait")
            );
        }
    }

    let flood = MtprotoError::Message("RPC 420: FLOOD_WAIT_17".into());
    for id in [
        UploadGetFileHashesRequest::ID,
        UploadGetCdnFileHashesRequest::ID,
        UploadGetWebFileRequest::ID,
        HelpGetConfigRequest::ID,
        0,
    ] {
        assert_eq!(media_rpc_response_counter(id, Some(&flood)), None);
        assert_eq!(media_rpc_response_counter(id, None), None);
    }

    let id = UploadGetFileRequest::ID;
    for message in [
        "RPC 303: FILE_MIGRATE_2",
        "RPC 400: FLOOD_WAIT_17",
        "RPC 420: SLOWMODE_WAIT_17",
        "RPC 420: OTHER_FLOOD_WAIT_17",
        "RPC 420: FLOOD_WAIT_",
        "RPC 420: FLOOD_WAIT_17 trailing",
        "RPC 420: FLOOD_PREMIUM_WAIT_+17",
        "RPC 420: FLOOD_WAIT_4294967296",
    ] {
        let error = MtprotoError::Message(message.into());
        assert_eq!(
            media_rpc_response_counter(id, Some(&error)),
            Some("media.rpc.other_response")
        );
    }
    for message in ["FLOOD_WAIT_17", "RPC timeout", "RPC x: FLOOD_WAIT_17"] {
        let error = MtprotoError::Message(message.into());
        assert_eq!(media_rpc_response_counter(id, Some(&error)), None);
    }
}

#[test]
fn streaming_media_rpc_counts_each_raw_completion_once() {
    use mono_proto::latest::api::UploadSaveFilePartRequest;

    // The recorder is process-wide and other runtime tests reset its snapshots.
    const ISOLATED: &str = "MONO_MEDIA_RPC_COUNTER_TEST_ISOLATED";
    if std::env::var_os(ISOLATED).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "api_invoke::tests::streaming_media_rpc_counts_each_raw_completion_once",
                "--nocapture",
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

    let part = |index| UploadSaveFilePartRequest {
        file_id: 42,
        file_part: index,
        bytes: vec![0; 4],
    };
    let flood = MtprotoError::Message("RPC 420: FLOOD_PREMIUM_WAIT_60".into());
    let accepted = rpc::encode_boxed_bytes(&BoolTrueConstructor {}).unwrap();
    let mut callback_indices = Vec::new();
    crate::perf::set_enabled(true);
    let results = run_streaming_batch::<_, Bool>(
        1,
        vec![part(0), part(1)],
        &mut |index, response| {
            callback_indices.push(index);
            if index == 0 {
                assert!(matches!(response, Err(MtprotoError::Message(message)) if message == flood.to_string()));
            } else {
                assert!(matches!(response, Ok(Bool::BoolTrue(_))));
            }
            None
        },
        |make_bodies, complete| {
            assert_eq!(make_bodies(true)?.len(), 2);
            assert_eq!(complete(0, Err(&flood)), None);
            assert_eq!(complete(1, Ok(&accepted)), None);
            Ok(())
        },
    )
    .unwrap();

    let snapshot: serde_json::Value =
        serde_json::from_str(&crate::perf::snapshot_json(true)).unwrap();
    assert_eq!(
        snapshot["counters"],
        serde_json::json!([["media.rpc.flood_wait", 1], ["media.rpc.other_response", 1]])
    );
    assert_eq!(callback_indices, [0, 1]);
    assert!(
        matches!(&results[0], Err(MtprotoError::Message(message)) if *message == flood.to_string())
    );
    assert!(matches!(results[1], Ok(Bool::BoolTrue(_))));
}

#[test]
fn streaming_retry_preserves_refilled_parts_and_logical_indices() {
    use mono_proto::latest::api::{BoolTrueConstructor, UploadSaveFilePartRequest};

    let part = |index| UploadSaveFilePartRequest {
        file_id: 42,
        file_part: index,
        bytes: vec![index as u8; 4],
    };
    let encoded = |index| rpc::encode_boxed_bytes(&wrap_without_updates(part(index))).unwrap();
    let initialized = |index| {
        rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(1, part(index))).unwrap()
    };
    let accepted = rpc::encode_boxed_bytes(&BoolTrueConstructor {}).unwrap();
    let mut completed = Vec::new();
    let result = run_streaming_batch::<_, Bool>(
        1,
        vec![part(0), part(1)],
        &mut |index, response| {
            assert!(matches!(response, Ok(Bool::BoolTrue(_))));
            completed.push(index);
            (index == 0).then(|| part(2))
        },
        |make_bodies, complete| {
            assert_eq!(make_bodies(true)?, vec![initialized(0), encoded(1)]);
            assert_eq!(complete(0, Ok(&accepted)), Some(encoded(2)));
            assert_eq!(make_bodies(true)?, vec![initialized(1), encoded(2)]);
            assert_eq!(complete(1, Ok(&accepted)), None);
            assert_eq!(complete(0, Ok(&accepted)), None);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(completed, vec![0, 2, 1]);
    assert_eq!(result.len(), 3);
    assert!(result.iter().all(|item| matches!(item, Ok(Bool::BoolTrue(_)))));
}

#[test]
fn reconnect_replays_reads_but_not_mutations_or_unknown_methods() {
    use mono_proto::latest::api::*;
    assert!(replay_safe_method(MessagesGetHistoryRequest::ID));
    assert!(replay_safe_method(UploadGetFileRequest::ID));
    assert!(replay_safe_method(UploadSaveFilePartRequest::ID));
    assert!(replay_safe_method(UploadSaveBigFilePartRequest::ID));
    assert!(!replay_safe_method(AuthSendCodeRequest::ID));
    assert!(!replay_safe_method(MessagesSendMessageRequest::ID));
    assert!(!replay_safe_method(MessagesSendMediaRequest::ID));
    assert!(!replay_safe_method(MessagesForwardMessagesRequest::ID));
    assert!(!replay_safe_method(0));
}

#[test]
fn management_mutations_are_not_replayed_after_an_unknown_network_outcome() {
    use mono_proto::latest::api::*;
    for id in [
        MessagesUpdatePinnedMessageRequest::ID,
        MessagesToggleDialogPinRequest::ID,
        FoldersEditPeerFoldersRequest::ID,
        ChannelsLeaveChannelRequest::ID,
        MessagesDeleteChatUserRequest::ID,
        MessagesDeleteHistoryRequest::ID,
        ChannelsDeleteHistoryRequest::ID,
        MessagesCreateChatRequest::ID,
        ChannelsCreateChannelRequest::ID,
        ChannelsInviteToChannelRequest::ID,
        MessagesAddChatUserRequest::ID,
        ChannelsEditAdminRequest::ID,
        MessagesEditChatAdminRequest::ID,
        ChannelsEditBannedRequest::ID,
        MessagesEditChatTitleRequest::ID,
        ChannelsEditTitleRequest::ID,
        MessagesEditChatPhotoRequest::ID,
        ChannelsEditPhotoRequest::ID,
        MessagesEditChatAboutRequest::ID,
        ChannelsUpdateUsernameRequest::ID,
        MessagesEditChatDefaultBannedRightsRequest::ID,
        MessagesEditChatCreatorRequest::ID,
        MessagesCreateForumTopicRequest::ID,
        MessagesEditForumTopicRequest::ID,
        MessagesDeleteTopicHistoryRequest::ID,
        MessagesUpdatePinnedForumTopicRequest::ID,
        MessagesReorderPinnedForumTopicsRequest::ID,
        ChatlistsExportChatlistInviteRequest::ID,
        ChatlistsEditExportedInviteRequest::ID,
        ChatlistsDeleteExportedInviteRequest::ID,
        ChatlistsJoinChatlistInviteRequest::ID,
        ChatlistsJoinChatlistUpdatesRequest::ID,
        ChatlistsHideChatlistUpdatesRequest::ID,
        ChatlistsLeaveChatlistRequest::ID,
        MessagesUpdateDialogFilterRequest::ID,
        MessagesUpdateDialogFiltersOrderRequest::ID,
        ChannelsToggleForumRequest::ID,
        MessagesExportChatInviteRequest::ID,
        MessagesEditExportedChatInviteRequest::ID,
        MessagesDeleteExportedChatInviteRequest::ID,
        MessagesImportChatInviteRequest::ID,
        MessagesHideChatJoinRequestRequest::ID,
        MessagesHideAllChatJoinRequestsRequest::ID,
        AccountUpdateNotifySettingsRequest::ID,
        MessagesSaveDraftRequest::ID,
    ] {
        assert!(
            !replay_safe_method(id),
            "management method {id:#x} must not replay"
        );
    }
}

#[test]
fn scheduled_queue_reads_replay_but_mutations_do_not() {
    use mono_proto::latest::api::*;
    assert!(replay_safe_method(MessagesGetScheduledHistoryRequest::ID));
    assert!(replay_safe_method(MessagesGetScheduledMessagesRequest::ID));
    for id in [
        MessagesSendScheduledMessagesRequest::ID,
        MessagesDeleteScheduledMessagesRequest::ID,
        MessagesEditMessageRequest::ID,
    ] {
        assert!(!replay_safe_method(id));
    }
}

fn contains_ctor(bytes: &[u8], ctor: u32) -> bool {
    let marker = ctor.to_le_bytes();
    bytes.windows(4).any(|w| w == marker)
}

#[test]
fn updates_lane_gzip_packs_a_large_query() {
    let plain = vec![b'q'; 20_000];
    let encoded = super::encode_updates_lane_body(&plain);
    assert_eq!(
        u32::from_le_bytes(encoded[0..4].try_into().unwrap()),
        0x3072_cfa1
    );
    assert!(encoded.len() < plain.len());
    assert_eq!(rpc::ungzip_if_needed(&encoded).expect("ungzip"), plain);
}

#[test]
fn file_wrap_includes_invoke_without_updates() {
    let query = rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(
        1,
        HelpGetConfigRequest {},
    ))
    .expect("query wrap");
    let updates = rpc::encode_boxed_bytes(&wrap_init_connection(1, HelpGetConfigRequest {}))
        .expect("updates wrap");
    let file = rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(
        1,
        HelpGetConfigRequest {},
    ))
    .expect("file wrap");
    assert!(
        contains_ctor(&query, InvokeWithoutUpdatesRequest::<()>::ID),
        "query RPCs must wrap invokeWithoutUpdates so updates do not starve rpc_result",
    );
    assert!(
        !contains_ctor(&updates, InvokeWithoutUpdatesRequest::<()>::ID),
        "getDifference/getState must subscribe the updates lane",
    );
    assert!(
        contains_ctor(&file, InvokeWithoutUpdatesRequest::<()>::ID),
        "file RPCs must wrap invokeWithoutUpdates (0xbf9459b7)",
    );
    assert!(contains_ctor(&file, InitConnectionRequest::<()>::ID));
    assert!(contains_ctor(&file, InvokeWithLayerRequest::<()>::ID));
    assert_ne!(query, updates);
}

#[test]
fn established_query_uses_only_invoke_without_updates() {
    let first = rpc::encode_boxed_bytes(&wrap_init_connection_without_updates(
        1,
        HelpGetConfigRequest {},
    ))
    .expect("first query wrap");
    let established = rpc::encode_boxed_bytes(&wrap_without_updates(HelpGetConfigRequest {}))
        .expect("established query wrap");
    assert!(contains_ctor(&first, InitConnectionRequest::<()>::ID));
    assert!(contains_ctor(&first, InvokeWithLayerRequest::<()>::ID));
    assert!(contains_ctor(
        &established,
        InvokeWithoutUpdatesRequest::<()>::ID
    ));
    assert!(!contains_ctor(
        &established,
        InitConnectionRequest::<()>::ID
    ));
    assert!(!contains_ctor(
        &established,
        InvokeWithLayerRequest::<()>::ID
    ));
}

#[test]
fn established_updates_lane_uses_the_method_without_wrappers() {
    let first = rpc::encode_boxed_bytes(&wrap_init_connection(1, HelpGetConfigRequest {}))
        .expect("first update-lane wrap");
    let established =
        rpc::encode_boxed_bytes(&HelpGetConfigRequest {}).expect("established update-lane request");
    assert!(contains_ctor(&first, InitConnectionRequest::<()>::ID));
    assert!(contains_ctor(&first, InvokeWithLayerRequest::<()>::ID));
    assert!(!contains_ctor(
        &established,
        InitConnectionRequest::<()>::ID
    ));
    assert!(!contains_ctor(
        &established,
        InvokeWithLayerRequest::<()>::ID
    ));
    assert!(!contains_ctor(
        &established,
        InvokeWithoutUpdatesRequest::<()>::ID
    ));
}

#[test]
fn file_migrate_still_media_dc_only() {
    assert_eq!(
        migrate_dc(&MtprotoError::Message("FILE_MIGRATE_4".into())),
        Some(4)
    );
    assert_eq!(
        migrate_dc(&MtprotoError::Message("RPC 303: FILE_MIGRATE_2".into())),
        Some(2)
    );
    assert_eq!(
        migrate_dc(&MtprotoError::Message("USER_MIGRATE_5".into())),
        Some(5)
    );
    assert_eq!(
        migrate_dc(&MtprotoError::Message("RPC timeout recv=0".into())),
        None
    );
}

#[test]
fn extra_read_flag_selects_without_updates_wrap() {
    assert!(!invoking_without_updates());
    with_invoke_without_updates(|| {
        assert!(invoking_without_updates());
        let established = rpc::encode_boxed_bytes(&wrap_without_updates(HelpGetConfigRequest {}))
            .expect("extra-lane wrap");
        assert!(contains_ctor(
            &established,
            InvokeWithoutUpdatesRequest::<()>::ID,
        ));
        assert!(!contains_ctor(
            &established,
            InitConnectionRequest::<()>::ID
        ));
    });
    assert!(!invoking_without_updates());
}

#[test]
fn response_decode_rejects_trailing_tl_bytes() {
    let mut encoded = rpc::encode_boxed_bytes(&BoolTrueConstructor {}).expect("encode bool");
    encoded.extend_from_slice(&0_u32.to_le_bytes());

    assert!(decode_response::<Bool>(&encoded).is_err());
}
