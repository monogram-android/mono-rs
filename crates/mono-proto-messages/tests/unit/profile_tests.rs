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
