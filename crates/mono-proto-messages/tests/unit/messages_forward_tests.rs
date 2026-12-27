use super::*;

fn peer(id: i64) -> CachedPeer {
    CachedPeer {
        kind: PeerKind::User,
        id,
        access_hash: 99,
        min_hash: false,
    }
}

#[test]
fn forward_request_sets_drop_author_and_drop_media_captions_independently() {
    use mono_proto::codec::TlEncode;

    assert_eq!(
        MessagesForwardMessagesRequest::DROP_MEDIA_CAPTIONS_FLAG,
        1 << 12
    );
    for (drop_author, drop_media_captions) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let request = forward_messages_request(
            &peer(7),
            &peer(8),
            vec![10, 11],
            drop_author,
            drop_media_captions,
        );
        let mut expected = 0;
        if drop_author {
            expected |= MessagesForwardMessagesRequest::DROP_AUTHOR_FLAG;
        }
        if drop_media_captions {
            expected |= MessagesForwardMessagesRequest::DROP_MEDIA_CAPTIONS_FLAG;
        }
        assert_eq!(request.flags, expected);
        assert_eq!(request.drop_author.is_some(), drop_author);
        assert_eq!(request.drop_media_captions.is_some(), drop_media_captions);
        let Vector::Vector(ref ids) = *request.id;
        assert_eq!(ids.field_1, vec![10, 11]);
        request
            .encode(&mut mono_proto::codec::Encoder::new())
            .expect("TL encode forward request");
    }
}
