use super::forum::forum_topics_request;
use super::{
    ForumTopicFilter, map_forum_topic, page_from_forum_topics, page_from_forum_topics_with_metadata,
};
use crate::{HashMap, media::MediaIndex};
use mono_proto::codec::{Decoder, Limits, TlDecode, from_bytes, to_bytes};
use mono_proto::latest::api::{
    Bool, ForumTopic, ForumTopicConstructor, ForumTopicDeletedConstructor, InputPeer,
    InputPeerSelfConstructor, MessagesForumTopics, MessagesForumTopicsConstructor,
    MessagesGetForumTopicsRequest, Peer, PeerChannelConstructor, PeerNotifySettings,
    PeerNotifySettingsConstructor, PeerUserConstructor, True, TrueConstructor, Vector,
    VectorConstructor,
};

fn flag(on: bool) -> Option<Box<True>> {
    on.then(|| Box::new(True::True(TrueConstructor {})))
}

fn topic(id: i32, title: &str, short: bool, unread: i32) -> ForumTopic {
    ForumTopic::ForumTopic(ForumTopicConstructor {
        flags: 0,
        my: None,
        closed: None,
        pinned: flag(id == 1),
        short: flag(short),
        hidden: None,
        title_missing: None,
        id,
        date: 10,
        peer: Box::new(Peer::PeerChannel(PeerChannelConstructor { channel_id: 5 })),
        title: title.into(),
        icon_color: 0x6FB9F0,
        icon_emoji_id: None,
        top_message: 99,
        read_inbox_max_id: 80,
        read_outbox_max_id: 90,
        unread_count: unread,
        unread_mentions_count: 1,
        unread_reactions_count: 3,
        unread_poll_votes_count: 0,
        from_id: Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 7 })),
        notify_settings: Box::new(PeerNotifySettings::PeerNotifySettings(
            PeerNotifySettingsConstructor {
                flags: 0,
                show_previews: None,
                silent: None,
                mute_until: None,
                ios_sound: None,
                android_sound: None,
                other_sound: None,
                stories_muted: None,
                stories_hide_sender: None,
                stories_ios_sound: None,
                stories_android_sound: None,
                stories_other_sound: None,
            },
        )),
        draft: None,
    })
}

#[test]
fn maps_general_topic() {
    let mapped = map_forum_topic(&topic(1, "General", false, 2), Some("hi".into()));
    assert_eq!(mapped.id, 1);
    assert_eq!(mapped.title, "General");
    assert!(mapped.pinned);
    assert!(!mapped.deleted);
    assert_eq!(mapped.unread_count, 2);
    assert_eq!(mapped.unread_reactions_count, 3);
    assert_eq!(mapped.last_message_preview.as_deref(), Some("hi"));
    assert_eq!(mapped.icon_color, 0x6FB9F0);
}

#[test]
fn maps_short_topic_unread() {
    let mapped = map_forum_topic(&topic(8, "Bugs", true, 4), None);
    assert!(mapped.short);
    assert_eq!(mapped.unread_count, 4);
    assert_eq!(mapped.unread_mentions_count, 1);
}

#[test]
fn maps_deleted_topic() {
    let mapped = map_forum_topic(
        &ForumTopic::ForumTopicDeleted(ForumTopicDeletedConstructor { id: 9 }),
        Some("gone".into()),
    );
    assert_eq!(mapped.id, 9);
    assert!(mapped.deleted);
    assert!(mapped.title.is_empty());
    assert!(mapped.last_message_preview.is_none());
}

#[test]
fn forum_filters_encode_independent_flags_and_preserve_false() {
    let peer = InputPeer::InputPeerSelf(InputPeerSelfConstructor {});
    for flags in 0..8 {
        for closed in [false, true] {
            let request = forum_topics_request(
                peer.clone(),
                12,
                34,
                56,
                if flags == 0 { 0 } else { 501 },
                ForumTopicFilter {
                    query: (flags & 1 != 0).then(|| "Bugs".into()),
                    icon_emoji_id: (flags & 2 != 0).then_some(9_000_000_000),
                    closed: (flags & 4 != 0).then_some(closed),
                },
            );
            let bytes = crate::rpc::encode_boxed_bytes(&request).unwrap();
            let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
            assert_eq!(
                decoder.read_u32().unwrap(),
                MessagesGetForumTopicsRequest::ID
            );
            let decoded = MessagesGetForumTopicsRequest::decode(&mut decoder).unwrap();
            decoder.finish().unwrap();
            assert_eq!(decoded.flags, flags);
            assert_eq!(decoded.peer.as_ref(), &peer);
            assert_eq!(decoded.q.as_deref(), (flags & 1 != 0).then_some("Bugs"));
            assert_eq!(
                decoded.icon_emoji_id,
                (flags & 2 != 0).then_some(9_000_000_000)
            );
            assert_eq!(
                decoded
                    .closed
                    .as_deref()
                    .map(|value| matches!(value, Bool::BoolTrue(_))),
                (flags & 4 != 0).then_some(closed),
            );
            assert_eq!(
                (decoded.offset_date, decoded.offset_id, decoded.offset_topic),
                (12, 34, 56)
            );
            assert_eq!(decoded.limit, if flags == 0 { 1 } else { 500 });
        }
    }
}

#[test]
fn forum_page_preserves_top_icon_order_and_presence() {
    fn vector<T>(items: Vec<T>) -> Box<Vector<T>> {
        Box::new(Vector::Vector(VectorConstructor {
            field_0: items.len() as u32,
            field_1: items,
        }))
    }

    let mut peers = HashMap::default();
    let mut media = MediaIndex::default();
    for top_icons in [None, Some(vec![]), Some(vec![9_000_000_000, 23, 42])] {
        let response = MessagesForumTopics::MessagesForumTopics(MessagesForumTopicsConstructor {
            flags: if top_icons.is_some() {
                MessagesForumTopicsConstructor::TOP_ICONS_FLAG
            } else {
                0
            },
            order_by_create_date: None,
            top_icons: top_icons.clone().map(vector),
            count: 123,
            topics: vector(vec![Box::new(ForumTopic::ForumTopicDeleted(
                ForumTopicDeletedConstructor { id: 9 },
            ))]),
            messages: vector(vec![]),
            chats: vector(vec![]),
            users: vector(vec![]),
            pts: 0,
        });
        let bytes = to_bytes(&response).unwrap();
        let decoded: MessagesForumTopics = from_bytes(&bytes, Limits::default()).unwrap();
        let legacy = page_from_forum_topics(decoded.clone(), &mut peers, &mut media).unwrap();
        let page = page_from_forum_topics_with_metadata(decoded, &mut peers, &mut media).unwrap();
        assert_eq!(page.top_icons, top_icons);
        for mapped in [legacy, page.page] {
            assert_eq!(mapped.count, 123);
            assert_eq!(mapped.topics.len(), 1);
            assert_eq!(mapped.topics[0].id, 9);
            assert!(mapped.topics[0].deleted);
        }
    }
}
