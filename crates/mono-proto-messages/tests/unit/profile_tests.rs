use crate::profile::{channel_participant_rank, custom_or_role, profile_extra_json};
use mono_proto::latest::api::{
    ChannelParticipant, ChannelParticipantConstructor, ChannelParticipantSelfConstructor,
};

#[test]
fn rank_is_read_for_member_and_self_participant() {
    let member = ChannelParticipant::ChannelParticipant(ChannelParticipantConstructor {
        flags: 0,
        user_id: 1,
        date: 0,
        subscription_until_date: None,
        rank: Some("Studio".into()),
    });
    let self_member =
        ChannelParticipant::ChannelParticipantSelf(ChannelParticipantSelfConstructor {
            flags: 0,
            via_request: None,
            user_id: 2,
            inviter_id: 1,
            date: 0,
            subscription_until_date: None,
            rank: Some("Maintainer".into()),
        });
    assert_eq!(channel_participant_rank(&member).as_deref(), Some("Studio"));
    assert_eq!(
        channel_participant_rank(&self_member).as_deref(),
        Some("Maintainer")
    );
}

#[test]
fn admin_tags_default_to_role_and_preserve_custom_rank() {
    assert_eq!(custom_or_role(&None, "admin"), "role:admin");
    assert_eq!(
        custom_or_role(&Some("Helper".into()), "admin"),
        "rank:Helper"
    );
}

#[test]
fn extra_json_omits_empty_and_keeps_counts() {
    assert_eq!(
        profile_extra_json(
            None, None, None, None, false, false, None, None, false, None, false, None,
        ),
        None
    );
    let raw = profile_extra_json(
        Some(12),
        Some(3),
        Some(4),
        Some("+1"),
        true,
        true,
        Some("fake"),
        Some((9, Some(1_923_456_789))),
        true,
        Some(false),
        true,
        None,
    )
    .expect("json");
    assert!(raw.contains("\"members\":12"));
    assert!(raw.contains("\"online\":3"));
    assert!(raw.contains("\"common\":4"));
    assert!(raw.contains("\"bot\":true"));
    assert!(raw.contains("\"verified\":true"));
    assert!(raw.contains("\"scam\":true"));
    assert!(raw.contains("\"peer_warning\":\"fake\""));
    assert!(raw.contains("\"phone\":\"+1\""));
    assert!(raw.contains("\"premium\":true"));
    assert!(raw.contains("\"participants\":false"));
    assert!(raw.contains("\"blocked\":true"));
    assert!(raw.contains("\"emoji\":9"));
    assert!(raw.contains("\"emoji_until\":1923456789"));
}

#[test]
fn chat_access_reports_admin_only_for_creator_or_admin_rights() {
    use mono_proto::codec::{Decoder, Limits, TlDecode};
    use mono_proto::latest::api::{
        ChannelConstructor, Chat, ChatAdminRights, ChatAdminRightsConstructor, ChatConstructor,
        ChatPhoto, ChatPhotoEmptyConstructor, True, TrueConstructor,
    };

    let admin_rights = {
        let mut bytes = ChatAdminRightsConstructor::ID.to_le_bytes().to_vec();
        bytes.extend(ChatAdminRightsConstructor::POST_MESSAGES_FLAG.to_le_bytes());
        Box::new(
            ChatAdminRights::decode(&mut Decoder::new(&bytes, Limits::default()).unwrap()).unwrap(),
        )
    };
    let channel = |flags: u32, with_rights: bool| {
        let mut bytes = ChannelConstructor::ID.to_le_bytes().to_vec();
        bytes.extend(flags.to_le_bytes());
        bytes.extend(0_u32.to_le_bytes()); // flags2
        bytes.extend(42_i64.to_le_bytes());
        bytes.extend([0; 4]); // empty title
        bytes.extend(ChatPhotoEmptyConstructor::ID.to_le_bytes());
        bytes.extend(0_i32.to_le_bytes()); // date
        if with_rights {
            bytes.extend(ChatAdminRightsConstructor::ID.to_le_bytes());
            bytes.extend(ChatAdminRightsConstructor::POST_MESSAGES_FLAG.to_le_bytes());
        }
        Chat::decode(&mut Decoder::new(&bytes, Limits::default()).unwrap()).unwrap()
    };

    let member_channel = channel(ChannelConstructor::BROADCAST_FLAG, false);
    assert_eq!(
        crate::profile::chat_access(&member_channel).unwrap()["admin"],
        serde_json::json!(false)
    );
    let creator_channel = channel(
        ChannelConstructor::BROADCAST_FLAG | ChannelConstructor::CREATOR_FLAG,
        false,
    );
    assert_eq!(
        crate::profile::chat_access(&creator_channel).unwrap()["admin"],
        serde_json::json!(true)
    );
    let admin_channel = channel(
        ChannelConstructor::BROADCAST_FLAG | ChannelConstructor::ADMIN_RIGHTS_FLAG,
        true,
    );
    assert_eq!(
        crate::profile::chat_access(&admin_channel).unwrap()["admin"],
        serde_json::json!(true)
    );

    let basic = |creator: bool, rights: Option<Box<ChatAdminRights>>| {
        Chat::Chat(ChatConstructor {
            flags: 0,
            creator: creator.then(|| Box::new(True::True(TrueConstructor {}))),
            left: None,
            deactivated: None,
            call_active: None,
            call_not_empty: None,
            noforwards: None,
            id: 7,
            title: "Group".into(),
            photo: Box::new(ChatPhoto::ChatPhotoEmpty(ChatPhotoEmptyConstructor {})),
            participants_count: 3,
            date: 0,
            version: 1,
            migrated_to: None,
            admin_rights: rights,
            default_banned_rights: None,
        })
    };
    assert_eq!(
        crate::profile::chat_access(&basic(false, None)).unwrap()["admin"],
        serde_json::json!(false)
    );
    assert_eq!(
        crate::profile::chat_access(&basic(true, None)).unwrap()["admin"],
        serde_json::json!(true)
    );
    assert_eq!(
        crate::profile::chat_access(&basic(false, Some(admin_rights))).unwrap()["admin"],
        serde_json::json!(true)
    );
}
