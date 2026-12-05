use super::*;
use mono_proto::latest::api::{
    MessagesMessagesConstructor, True, TrueConstructor, UserConstructor, UserProfilePhoto,
    UserProfilePhotoConstructor,
};

#[test]
fn sender_photo_revision_requires_fresh_full_user_in_history_response() {
    let build = |min: bool, photo_id: i64| {
        User::User(UserConstructor {
            flags: if min { UserConstructor::MIN_FLAG } else { 0 },
            self_: None,
            contact: None,
            mutual_contact: None,
            deleted: None,
            bot: None,
            bot_chat_history: None,
            bot_nochats: None,
            verified: None,
            restricted: None,
            min: min.then(|| Box::new(True::True(TrueConstructor {}))),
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
            contact_require_premium: None,
            bot_business: None,
            bot_has_main_app: None,
            bot_forum_view: None,
            bot_forum_can_manage_topics: None,
            bot_can_manage_bots: None,
            bot_guestchat: None,
            bot_guard: None,
            bot_forum_sidebar: None,
            id: 501,
            access_hash: Some(123),
            first_name: Some("Fixture".into()),
            last_name: None,
            username: None,
            phone: None,
            photo: Some(Box::new(UserProfilePhoto::UserProfilePhoto(
                UserProfilePhotoConstructor {
                    flags: 0,
                    has_video: None,
                    personal: None,
                    photo_id,
                    stripped_thumb: None,
                    dc_id: 2,
                },
            ))),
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
            stories_unavailable: None,
            linked_community_id: None,
        })
    };

    for (is_min, revision, expected) in [
        (false, 7, Some("avatar:501:7")),
        (false, 8, Some("avatar:501:8")),
        (true, 8, None),
    ] {
        let message = super::super::header_tests::text_message(501, 9);
        let mut peers = HashMap::new();
        let mut media = MediaIndex::default();
        cache_from_users_chats(
            &mut peers,
            &mut media,
            [build(false, 7)].into_iter(),
            [].into_iter(),
        );
        let response = MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: vector(vec![Box::new(message)]),
            topics: vector(vec![]),
            chats: vector(vec![]),
            users: vector(vec![Box::new(build(is_min, revision))]),
        });
        let (rows, _, _) = map_page(response, &mut peers, &mut media, PageEvidence::History).unwrap();
        assert_eq!(rows[0].sender_photo_cache_key.as_deref(), expected);
    }
}

fn vector<T>(items: Vec<T>) -> Box<mono_proto::latest::api::Vector<T>> {
    use mono_proto::latest::api::{Vector, VectorConstructor};
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items,
    }))
}
