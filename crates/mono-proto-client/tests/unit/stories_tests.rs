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

fn sample_upload_item(kind: &str) -> crate::UploadItemDto {
    crate::UploadItemDto {
        path: "story.jpg".into(),
        kind: kind.into(),
        mime_type: String::new(),
        file_name: "story.jpg".into(),
        caption: String::new(),
        entities_json: None,
        duration: 0,
        width: 0,
        height: 0,
        random_id: 77,
        spoiler: false,
        ttl_seconds: None,
    }
}

#[test]
fn validates_story_period_and_parses_can_send_count() {
    for secs in [6 * 3600, 12 * 3600, 24 * 3600, 48 * 3600] {
        assert!(validate_story_period(Some(secs)).is_ok());
    }
    assert!(validate_story_period(None).is_ok());
    assert!(validate_story_period(Some(3600)).is_err());
    assert!(validate_story_period(Some(72 * 3600)).is_err());

    let count = StoriesCanSendStoryCount::StoriesCanSendStoryCount(
        mono_proto::latest::api::StoriesCanSendStoryCountConstructor { count_remains: 3 },
    );
    assert_eq!(parse_can_send_story_count(&count), 3);
    assert!(can_send_story(0, 0).is_err());
}

#[test]
fn builds_privacy_rules_for_all_modes() {
    let mut peers = mono_proto_types::collections::HashMap::default();
    peers.insert(
        42,
        CachedPeer {
            kind: PeerKind::User,
            id: 42,
            access_hash: 999,
            min_hash: false,
        },
    );
    peers.insert(
        -10,
        CachedPeer {
            kind: PeerKind::Chat,
            id: 10,
            access_hash: 0,
            min_hash: false,
        },
    );

    let all = build_privacy_rules(&StoryPrivacyDto::Everyone, &peers).unwrap();
    assert!(matches!(
        vector_boxed_items(&all).next().unwrap(),
        InputPrivacyRule::InputPrivacyValueAllowAll(_)
    ));
    let contacts = build_privacy_rules(&StoryPrivacyDto::Contacts, &peers).unwrap();
    assert!(matches!(
        vector_boxed_items(&contacts).next().unwrap(),
        InputPrivacyRule::InputPrivacyValueAllowContacts(_)
    ));
    let close = build_privacy_rules(&StoryPrivacyDto::CloseFriends, &peers).unwrap();
    assert!(matches!(
        vector_boxed_items(&close).next().unwrap(),
        InputPrivacyRule::InputPrivacyValueAllowCloseFriends(_)
    ));
    let selected = build_privacy_rules(&StoryPrivacyDto::SelectedUsers(vec![42]), &peers).unwrap();
    match vector_boxed_items(&selected).next().unwrap() {
        InputPrivacyRule::InputPrivacyValueAllowUsers(body) => {
            let user = vector_boxed_items(&body.users).next().unwrap();
            assert!(matches!(
                user,
                InputUser::InputUser(u) if u.user_id == 42 && u.access_hash == 999
            ));
        }
        other => panic!("unexpected rule: {other:?}"),
    }

    assert!(build_privacy_rules(&StoryPrivacyDto::SelectedUsers(vec![]), &peers).is_err());
    assert!(build_privacy_rules(&StoryPrivacyDto::SelectedUsers(vec![-10]), &peers).is_err());
    assert!(build_privacy_rules(&StoryPrivacyDto::SelectedUsers(vec![123]), &peers).is_err());
}

#[test]
fn send_and_edit_story_requests_round_trip_flags_and_entities() {
    let peers = mono_proto_types::collections::HashMap::default();
    let peer = InputPeer::InputPeerSelf(InputPeerSelfConstructor {});
    let media = InputMedia::InputMediaEmpty(mono_proto::latest::api::InputMediaEmptyConstructor {});
    let options = SendStoryOptionsDto {
        pinned: true,
        noforwards: true,
        period: Some(48 * 3600),
        caption: Some("hi bold".into()),
        entities_json: Some(r#"[{"kind":"bold","offset":3,"length":4}]"#.into()),
        privacy: StoryPrivacyDto::CloseFriends,
        random_id: 12345,
    };
    let req = build_send_story_request(peer.clone(), media, &options, &peers).unwrap();
    assert_eq!(
        req.flags,
        StoriesSendStoryRequest::PINNED_FLAG
            | StoriesSendStoryRequest::NOFORWARDS_FLAG
            | StoriesSendStoryRequest::CAPTION_FLAG
            | StoriesSendStoryRequest::ENTITIES_FLAG
            | StoriesSendStoryRequest::PERIOD_FLAG
    );
    let bytes = mono_proto_runtime::rpc::encode_boxed_bytes(&req).unwrap();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert_eq!(decoder.read_u32().unwrap(), StoriesSendStoryRequest::ID);
    let decoded = StoriesSendStoryRequest::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    assert_eq!(decoded.period, Some(48 * 3600));
    assert_eq!(decoded.caption.as_deref(), Some("hi bold"));
    assert_eq!(decoded.random_id, 12345);
    assert!(decoded.pinned.is_some() && decoded.noforwards.is_some());
    assert!(decoded.entities.is_some());

    // Edit request shares bit 1 between caption and entities.
    let edit_opts = EditStoryOptionsDto {
        caption: Some("updated".into()),
        entities_json: None,
        privacy: Some(StoryPrivacyDto::Contacts),
    };
    let edit_req = build_edit_story_request(peer, 9, &edit_opts, &peers).unwrap();
    assert_eq!(
        edit_req.flags,
        StoriesEditStoryRequest::CAPTION_FLAG | StoriesEditStoryRequest::PRIVACY_RULES_FLAG
    );
    let bytes = mono_proto_runtime::rpc::encode_boxed_bytes(&edit_req).unwrap();
    let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
    assert_eq!(decoder.read_u32().unwrap(), StoriesEditStoryRequest::ID);
    let decoded = StoriesEditStoryRequest::decode(&mut decoder).unwrap();
    decoder.finish().unwrap();
    assert_eq!(decoded.id, 9);
    assert_eq!(decoded.caption.as_deref(), Some("updated"));
    assert!(decoded.entities.is_some());
    assert!(decoded.privacy_rules.is_some());

    // Invalid inputs fail before accessing a session.
    assert!(send_story(0, 0, &sample_upload_item("photo"), &options).is_err());
    assert!(send_story(0, 1, &sample_upload_item("document"), &options).is_err());
    let mut zero_id = options.clone();
    zero_id.random_id = 0;
    assert!(send_story(0, 1, &sample_upload_item("photo"), &zero_id).is_err());
    assert!(edit_story(0, 1, 0, &edit_opts).is_err());
    assert!(
        edit_story(
            0,
            1,
            5,
            &EditStoryOptionsDto {
                caption: None,
                entities_json: None,
                privacy: None,
            },
        )
        .is_err()
    );
}

#[test]
fn album_stories_request_clamps_paging() {
    use mono_proto::latest::api::{InputPeerUserConstructor, MessageMediaVideoStreamConstructor};
    let req = build_get_album_stories_request(
        InputPeer::InputPeerUser(InputPeerUserConstructor {
            user_id: 5,
            access_hash: 6,
        }),
        3,
        -2,
        500,
    );
    assert_eq!(req.album_id, 3);
    assert_eq!(req.offset, 0);
    assert_eq!(req.limit, 100);

    // A live story carries a group-call video stream, not a file.
    let mut live = story(11);
    if let StoryItem::StoryItem(body) = &mut live {
        body.media = Box::new(MessageMedia::MessageMediaVideoStream(
            MessageMediaVideoStreamConstructor {
                flags: 0,
                rtmp_stream: None,
                call: Box::new(mono_proto::latest::api::InputGroupCall::InputGroupCall(
                    mono_proto::latest::api::InputGroupCallConstructor {
                        id: 9,
                        access_hash: 10,
                    },
                )),
            },
        ));
    }
    let dto = parse_story(&live);
    assert!(dto.live);
    assert!(matches!(
        dto.media,
        StoryMediaDto::LiveStream { rtmp: false }
    ));
    assert!(!parse_story(&story(12)).live);
}
