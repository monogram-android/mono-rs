use super::*;
use mono_proto::latest::api::{
    BoolTrueConstructor, ChannelAdminLogEventActionChangeTitleConstructor,
    ChannelAdminLogEventActionParticipantJoinConstructor,
    ChannelAdminLogEventActionToggleSlowModeConstructor, ChannelAdminLogEventConstructor,
    ChannelsAdminLogResultsConstructor, UserConstructor, Vector, VectorConstructor,
};

fn vector<T>(items: Vec<T>) -> Box<Vector<T>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items,
    }))
}

#[test]
fn request_clamps_limit_and_max_id() {
    let req = build_get_admin_log_request(7, 8, "q", -5, 500);
    assert_eq!(req.flags, 0);
    assert_eq!(req.q, "q");
    assert_eq!(req.max_id, 0);
    assert_eq!(req.min_id, 0);
    assert_eq!(req.limit, 100);
    assert!(req.events_filter.is_none());
    assert!(req.admins.is_none());
}

#[test]
fn maps_events_with_actor_and_detail() {
    let user = User::User(UserConstructor {
        flags: 0,
        self_: None,
        contact: None,
        mutual_contact: None,
        deleted: None,
        bot: None,
        bot_chat_history: None,
        bot_nochats: None,
        verified: None,
        restricted: None,
        min: None,
        bot_inline_geo: None,
        support: None,
        scam: None,
        apply_min_photo: None,
        fake: None,
        bot_attach_menu: None,
        premium: None,
        attach_menu_enabled: None,
        flags2: 0,
        bot_can_edit: None,
        close_friend: None,
        stories_hidden: None,
        stories_unavailable: None,
        contact_require_premium: None,
        bot_business: None,
        bot_has_main_app: None,
        bot_forum_view: None,
        bot_forum_can_manage_topics: None,
        bot_can_manage_bots: None,
        bot_guestchat: None,
        bot_guard: None,
        bot_forum_sidebar: None,
        id: 42,
        access_hash: Some(1),
        first_name: Some("Ada".into()),
        last_name: Some("Lovelace".into()),
        username: None,
        phone: None,
        photo: None,
        status: None,
        bot_info_version: None,
        restriction_reason: None,
        bot_inline_placeholder: None,
        lang_code: None,
        emoji_status: None,
        usernames: None,
        stories_max_id: None,
        color: None,
        profile_color: None,
        bot_active_users: None,
        bot_verification_icon: None,
        send_paid_messages_stars: None,
        linked_community_id: None,
    });
    let event = |id: i64, action: ChannelAdminLogEventAction| {
        Box::new(ChannelAdminLogEvent::ChannelAdminLogEvent(
            ChannelAdminLogEventConstructor {
                id,
                date: 1_700_000_000,
                user_id: 42,
                action: Box::new(action),
            },
        ))
    };
    let response =
        ChannelsAdminLogResults::ChannelsAdminLogResults(ChannelsAdminLogResultsConstructor {
            events: vector(vec![
                event(
                    9,
                    ChannelAdminLogEventAction::ChannelAdminLogEventActionChangeTitle(
                        ChannelAdminLogEventActionChangeTitleConstructor {
                            prev_value: "Old".into(),
                            new_value: "New".into(),
                        },
                    ),
                ),
                event(
                    8,
                    ChannelAdminLogEventAction::ChannelAdminLogEventActionToggleSlowMode(
                        ChannelAdminLogEventActionToggleSlowModeConstructor {
                            prev_value: 0,
                            new_value: 30,
                        },
                    ),
                ),
                event(
                    7,
                    ChannelAdminLogEventAction::ChannelAdminLogEventActionParticipantJoin(
                        ChannelAdminLogEventActionParticipantJoinConstructor {},
                    ),
                ),
            ]),
            chats: vector(vec![]),
            users: vector(vec![Box::new(user)]),
        });
    let events = map_admin_log_response(&response);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].kind, "change_title");
    assert_eq!(events[0].detail, "Old → New");
    assert_eq!(events[0].actor.as_deref(), Some("Ada Lovelace"));
    assert_eq!(events[1].kind, "toggle_slow_mode");
    assert_eq!(events[1].detail, "0 → 30");
    assert_eq!(events[2].kind, "participant_join");
    assert!(events[2].detail.is_empty());
    // Bool import is exercised through on_off in toggle mapping.
    assert_eq!(on_off(&Bool::BoolTrue(BoolTrueConstructor {})), "on");
}
