use super::*;
use mono_proto::codec::{Decoder, Encoder, Limits, TlDecode, TlEncode};
use mono_proto::latest::api::*;

fn rows(messages: Vec<Message>) -> Vector<Box<Message>> {
    Vector::Vector(VectorConstructor {
        field_0: messages.len() as u32,
        field_1: messages.into_iter().map(Box::new).collect(),
    })
}

fn service(id: i32) -> Message {
    Message::MessageService(MessageServiceConstructor {
        flags: 0,
        out: None,
        mentioned: None,
        media_unread: None,
        reactions_are_possible: None,
        silent: None,
        post: None,
        legacy: None,
        id,
        from_id: Some(Box::new(Peer::PeerUser(PeerUserConstructor { user_id: 8 }))),
        peer_id: Box::new(Peer::PeerChat(PeerChatConstructor { chat_id: 3 })),
        saved_peer_id: None,
        reply_to: None,
        date: 1,
        action: Box::new(MessageAction::MessageActionChatEditTitle(
            MessageActionChatEditTitleConstructor {
                title: "fixture".into(),
            },
        )),
        reactions: None,
        ttl_period: None,
    })
}

#[test]
fn exact_lookup_accepts_only_one_matching_message() {
    let mut index = MediaIndex::default();
    let result = select_message(&rows(vec![service(37)]), &mut index, -3, 37)
        .unwrap()
        .unwrap();
    assert_eq!((result.chat_id, result.id), (-3, 37));
    assert!(select_message(&rows(vec![service(37)]), &mut index, -4, 37).is_err());
    assert!(select_message(&rows(vec![service(38)]), &mut index, -3, 37).is_err());
    assert!(select_message(&rows(vec![service(37), service(37)]), &mut index, -3, 37).is_err());
}

#[test]
fn deleted_lookup_requires_matching_empty_identity() {
    let mut index = MediaIndex::default();
    assert!(
        select_message(&rows(vec![]), &mut index, -3, 37)
            .unwrap()
            .is_none()
    );
    for (id, peer, valid) in [(37, 3, true), (38, 3, false), (37, 4, false)] {
        let empty = Message::MessageEmpty(MessageEmptyConstructor {
            flags: 1,
            id,
            peer_id: Some(Box::new(Peer::PeerChat(PeerChatConstructor {
                chat_id: peer,
            }))),
        });
        assert_eq!(
            select_message(&rows(vec![empty]), &mut index, -3, 37).is_ok(),
            valid
        );
    }
}

#[test]
fn lookup_rejects_local_ids_before_resolving_peers_or_connecting() {
    let mut snapshot =
        mono_proto_session::Snapshot::new(2, &mut mono_proto_session::OsRandom).unwrap();
    for id in [0, -1] {
        assert!(
            matches!(get_message(&mut snapshot, 1, &HashMap::default(), &mut MediaIndex::default(), -3, id),
            Err(MtprotoError::Message(ref value)) if value == "message id required")
        );
    }
}

#[test]
fn exact_note_receipts_require_unread_incoming_playable_media() {
    fn vector<T>(items: Vec<T>) -> Box<Vector<T>> {
        Box::new(Vector::Vector(VectorConstructor {
            field_0: items.len() as u32,
            field_1: items,
        }))
    }

    fn note(unread: bool, outgoing: bool, voice: bool, spoiler: bool) -> Message {
        let mut encoder = Encoder::new();
        for value in [0u32, 0, 37] {
            value.encode(&mut encoder).unwrap();
        }
        Peer::PeerUser(PeerUserConstructor { user_id: 7 })
            .encode(&mut encoder)
            .unwrap();
        100i32.encode(&mut encoder).unwrap();
        String::new().encode(&mut encoder).unwrap();
        let bytes = encoder.into_bytes();
        let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
        let mut message = MessageConstructor::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        let present = || Box::new(True::True(TrueConstructor {}));
        message.media_unread = unread.then(present);
        message.out = outgoing.then(present);
        message.media = Some(Box::new(MessageMedia::MessageMediaDocument(
            MessageMediaDocumentConstructor {
                flags: 0,
                nopremium: None,
                spoiler: spoiler.then(present),
                video: None,
                round: None,
                voice: voice.then(present),
                document: Some(Box::new(Document::Document(DocumentConstructor {
                    flags: 0,
                    id: 777,
                    access_hash: 888,
                    file_reference: vec![9],
                    date: 100,
                    mime_type: "audio/ogg".into(),
                    size: 1024,
                    thumbs: None,
                    video_thumbs: None,
                    dc_id: 2,
                    attributes: vector(vec![Box::new(DocumentAttribute::DocumentAttributeAudio(
                        DocumentAttributeAudioConstructor {
                            flags: 0,
                            voice: voice.then(present),
                            duration: 1,
                            title: None,
                            performer: None,
                            waveform: None,
                        },
                    ))]),
                }))),
                alt_documents: None,
                video_cover: None,
                video_timestamp: None,
                ttl_seconds: None,
            },
        )));
        Message::Message(message)
    }

    fn page(messages: Vec<Message>) -> MessagesMessages {
        let mut encoder = Encoder::new();
        UserConstructor::ACCESS_HASH_FLAG
            .encode(&mut encoder)
            .unwrap();
        0u32.encode(&mut encoder).unwrap();
        7i64.encode(&mut encoder).unwrap();
        8i64.encode(&mut encoder).unwrap();
        let bytes = encoder.into_bytes();
        let mut decoder = Decoder::new(&bytes, Limits::default()).unwrap();
        let user = UserConstructor::decode(&mut decoder).unwrap();
        decoder.finish().unwrap();
        MessagesMessages::MessagesMessages(MessagesMessagesConstructor {
            messages: Box::new(rows(messages)),
            topics: vector(Vec::new()),
            chats: vector(Vec::new()),
            users: vector(vec![Box::new(User::User(user))]),
        })
    }

    let voice = note(true, false, true, false);
    let eligible = unread_note_from_response(page(vec![voice.clone()]), 7, 37)
        .unwrap()
        .unwrap();
    assert_eq!(eligible.media_kind.as_deref(), Some("voice"));
    for rejected in [
        unread_note_from_response(page(vec![voice.clone()]), 8, 37),
        unread_note_from_response(page(vec![voice.clone()]), 7, 38),
        unread_note_from_response(page(vec![voice.clone(), voice]), 7, 37),
        unread_note_from_response(page(vec![note(false, false, true, false)]), 7, 37),
        unread_note_from_response(page(vec![note(true, true, true, false)]), 7, 37),
        unread_note_from_response(page(vec![note(true, false, false, false)]), 7, 37),
        unread_note_from_response(page(vec![note(true, false, true, true)]), 7, 37),
    ] {
        assert!(rejected.unwrap().is_none());
    }

    let mut video = note(false, false, false, false);
    let Message::Message(message) = &mut video else { unreachable!() };
    let Some(MessageMedia::MessageMediaDocument(media)) = message.media.as_deref_mut() else {
        unreachable!()
    };
    let Some(Document::Document(document)) = media.document.as_deref_mut() else { unreachable!() };
    document.mime_type = "video/mp4".into();
    document.attributes = vector(vec![]);
    document.thumbs = Some(vector(vec![Box::new(PhotoSize::PhotoSize(PhotoSizeConstructor {
        type_: "m".into(),
        w: 320,
        h: 180,
        size: 8192,
    }))]));
    let expected = DocumentPosterRevision { document_id: 777, message_revision: 100 };
    let lookup = |message, expected| document_poster_from_response(page(vec![message]), 7, 37, expected).unwrap();
    assert!(matches!(
        lookup(video.clone(), expected),
        Some(crate::media_location::MediaLocation::Document { id: 777, thumb_size, .. })
            if thumb_size == "m"
    ));
    assert!(lookup(video.clone(), DocumentPosterRevision { message_revision: 99, ..expected }).is_none());
    let Message::Message(message) = &mut video else { unreachable!() };
    message.noforwards = Some(Box::new(True::True(TrueConstructor {})));
    assert!(lookup(video, expected).is_none());
}
