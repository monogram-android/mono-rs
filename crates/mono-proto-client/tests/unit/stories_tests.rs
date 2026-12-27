use super::*;
use mono_proto::codec::{Decoder, Limits, TlDecode};
use mono_proto::latest::api::{
    InputPeerSelfConstructor, MessageMediaEmptyConstructor, PeerChannelConstructor,
    PeerStoriesConstructor, PhotoEmptyConstructor, StoriesAllStoriesConstructor,
    StoriesAllStoriesNotModifiedConstructor, StoriesPeerStoriesConstructor,
    StoriesStealthModeConstructor, StoryItemConstructor, StoryItemDeletedConstructor,
    StoryItemSkippedConstructor, VectorConstructor,
};

fn vector<T>(items: Vec<T>) -> Box<Vector<T>> {
    Box::new(Vector::Vector(VectorConstructor {
        field_0: items.len() as u32,
        field_1: items,
    }))
}

fn stealth() -> Box<StoriesStealthMode> {
    Box::new(StoriesStealthMode::StoriesStealthMode(
        StoriesStealthModeConstructor {
            flags: 0,
            active_until_date: None,
            cooldown_until_date: None,
        },
    ))
}

fn story(id: i32) -> StoryItem {
    StoryItem::StoryItem(StoryItemConstructor {
        flags: 0,
        pinned: None,
        public: None,
        close_friends: None,
        min: None,
        noforwards: None,
        edited: None,
        contacts: None,
        selected_contacts: None,
        out: None,
        id,
        date: 1_700_000_000,
        from_id: None,
        fwd_from: None,
        expire_date: 1_700_086_400,
        caption: Some("hello".into()),
        entities: None,
        media: Box::new(MessageMedia::MessageMediaEmpty(
            MessageMediaEmptyConstructor {},
        )),
        media_areas: None,
        privacy: None,
        views: None,
        sent_reaction: Some(Box::new(Reaction::ReactionEmoji(
            ReactionEmojiConstructor {
                emoticon: "🔥".into(),
            },
        ))),
        albums: None,
        music: None,
    })
}

fn peer_stories() -> PeerStories {
    PeerStories::PeerStories(PeerStoriesConstructor {
        flags: 0,
        peer: Box::new(mono_proto::latest::api::Peer::PeerChannel(
            PeerChannelConstructor { channel_id: 42 },
        )),
        max_read_id: Some(7),
        stories: vector(vec![
            Box::new(story(8)),
            Box::new(StoryItem::StoryItemSkipped(StoryItemSkippedConstructor {
                flags: 0,
                close_friends: None,
                live: None,
                id: 9,
                date: 1_700_000_100,
                expire_date: 1_700_086_500,
            })),
            Box::new(StoryItem::StoryItemDeleted(StoryItemDeletedConstructor {
                id: 10,
            })),
        ]),
    })
}

#[test]
fn parses_all_stories_feed() {
    let response = StoriesAllStories::StoriesAllStories(StoriesAllStoriesConstructor {
        flags: 1,
        has_more: Some(Box::new(True::True(TrueConstructor {}))),
        count: 3,
        state: "state-1".into(),
        peer_stories: vector(vec![Box::new(peer_stories())]),
        chats: vector(vec![]),
        users: vector(vec![]),
        stealth_mode: stealth(),
    });
    let dto = parse_all_stories(&response);
    assert!(!dto.not_modified);
    assert!(dto.has_more);
    assert_eq!(dto.count, 3);
    assert_eq!(dto.state, "state-1");
    assert_eq!(dto.peers.len(), 1);
    let peer = &dto.peers[0];
    assert_eq!(peer.chat_id, -1_000_000_000_042);
    assert_eq!(peer.max_read_id, Some(7));
    assert_eq!(peer.stories.len(), 3);
    assert_eq!(peer.stories[0].caption.as_deref(), Some("hello"));
    assert_eq!(
        peer.stories[0]
            .sent_reaction
            .as_ref()
            .map(|r| r.emoticon.as_str()),
        Some("🔥")
    );
    assert!(peer.stories[1].skipped);
    assert!(peer.stories[2].deleted);
    assert_eq!(peer.stories[2].date, None);
}

#[test]
fn parses_not_modified_and_peer_page() {
    let response =
        StoriesAllStories::StoriesAllStoriesNotModified(StoriesAllStoriesNotModifiedConstructor {
            flags: 0,
            state: "state-2".into(),
            stealth_mode: stealth(),
        });
    let dto = parse_all_stories(&response);
    assert!(dto.not_modified);
    assert_eq!(dto.state, "state-2");
    assert!(dto.peers.is_empty());

    let page = StoriesPeerStories::StoriesPeerStories(StoriesPeerStoriesConstructor {
        stories: Box::new(peer_stories()),
        chats: vector(vec![]),
        users: vector(vec![]),
    });
    let dto = parse_peer_stories_page(&page);
    assert_eq!(dto.chat_id, -1_000_000_000_042);
    assert_eq!(dto.stories.len(), 3);
}

#[test]
fn requests_encode_flags_and_reaction_kinds() {
    let request = all_stories_request(Some("state-1"), true, true).unwrap();
    assert_eq!(
        request.flags,
        StoriesGetAllStoriesRequest::STATE_FLAG
            | StoriesGetAllStoriesRequest::NEXT_FLAG
            | StoriesGetAllStoriesRequest::HIDDEN_FLAG
    );
    let bytes = mono_proto_runtime::rpc::encode_boxed_bytes(&request).unwrap();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert_eq!(decoder.read_u32().unwrap(), StoriesGetAllStoriesRequest::ID);
    let decoded = StoriesGetAllStoriesRequest::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    assert_eq!(decoded.state.as_deref(), Some("state-1"));
    assert!(decoded.next.is_some() && decoded.hidden.is_some());

    let peer = InputPeer::InputPeerSelf(InputPeerSelfConstructor {});
    for (reaction, expect_emoji) in [
        (
            ReactionChoiceDto {
                emoticon: "❤️".into(),
                document_id: 0,
            },
            true,
        ),
        (
            ReactionChoiceDto {
                emoticon: String::new(),
                document_id: 99,
            },
            false,
        ),
        (
            ReactionChoiceDto {
                emoticon: String::new(),
                document_id: 0,
            },
            false,
        ),
    ] {
        let request = send_reaction_request(peer.clone(), 5, &reaction, true);
        assert_eq!(
            request.flags,
            StoriesSendReactionRequest::ADD_TO_RECENT_FLAG
        );
        match &*request.reaction {
            Reaction::ReactionEmoji(body) => {
                assert!(expect_emoji);
                assert_eq!(body.emoticon, "❤️");
            }
            Reaction::ReactionCustomEmoji(body) => assert_eq!(body.document_id, 99),
            Reaction::ReactionEmpty(_) => assert_eq!(reaction.document_id, 0),
            Reaction::ReactionPaid(_) => panic!("paid reaction is never sent"),
        }
    }
}

#[test]
fn invalid_story_operations_fail_before_accessing_a_session() {
    assert!(all_stories_request(None, true, false).is_err());
    assert!(all_stories_request(Some(""), false, false).is_err());
    assert!(get_all_stories(0, None, true, false).is_err());
    assert!(get_peer_stories(0, 0).is_err());
    assert!(read_stories(0, 42, 0).is_err());
    assert!(
        send_story_reaction(
            0,
            42,
            0,
            &ReactionChoiceDto {
                emoticon: "🔥".into(),
                document_id: 0,
            },
            false,
        )
        .is_err()
    );
    // Photo placeholder media parses without a photo id.
    let media =
        MessageMedia::MessageMediaPhoto(mono_proto::latest::api::MessageMediaPhotoConstructor {
            flags: 0,
            spoiler: None,
            live_photo: None,
            photo: Some(Box::new(Photo::PhotoEmpty(PhotoEmptyConstructor { id: 1 }))),
            ttl_seconds: None,
            video: None,
        });
    assert_eq!(
        parse_media(&media),
        StoryMediaDto::Photo {
            photo_id: None,
            width: None,
            height: None,
            file_size: None,
        }
    );
    assert!(download_story_media(0, 42, 0, "/tmp/story", false).is_err());
    assert!(send_story_reply(0, 42, 1, "  ", 7).is_err());
}

#[test]
fn story_id_batches_are_validated_before_accessing_a_session() {
    assert!(story_ids(&[]).is_err());
    assert!(story_ids(&[0]).is_err());
    assert!(story_ids(&[1, -2]).is_err());
    assert!(story_ids(&vec![1; 201]).is_err());
    let ids = story_ids(&[3, 1]).unwrap();
    assert_eq!(vector_items(&ids), &[3, 1]);
    assert!(get_stories_by_id(0, 42, &vec![1; 101]).is_err());
    assert!(increment_story_views(0, 42, &[]).is_err());
    assert!(delete_stories(0, 42, &[0]).is_err());
    assert!(export_story_link(0, 42, 0).is_err());
    assert!(activate_stealth_mode(0, false, false).is_err());
}
