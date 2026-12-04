use super::*;
use mono_proto::latest::api::*;

fn reply(bytes: Vec<u8>) -> UploadFile {
    UploadFile::UploadFile(UploadFileConstructor {
        type_: Box::new(StorageFileType::StorageFileJpeg(
            StorageFileJpegConstructor {},
        )),
        mtime: 0,
        bytes,
    })
}

#[test]
fn fixture_display_origin_and_bounded_writes() {
    let path = std::env::temp_dir().join(format!("mono-poster-fixture-{}", std::process::id()));
    let handle = crate::construct::create_client(1, "test".into(), path.to_string_lossy().into());
    let client = get_client(handle).unwrap();
    let mut data = client.data.lock();
    data.user_id = Some(1);
    let lease = data.home_session_id;
    peers::upsert_cached_peer(&mut data.peers, 7, peers::PeerKind::User, 7, 19, false);
    fixture_avatar(&mut data, 23, true);
    let origin = current_origin(&data, lease, 7, 23).unwrap();
    assert!(current_origin(&data, lease, 7, 24).is_none());
    assert!(current_origin(&data, lease ^ 1, 7, 23).is_none());
    for (length, writes, ok) in [
        (37, 37, true),
        (CAP, CAP, true),
        (CAP + 1, CAP, false),
        (PART + 1, PART + 1, true),
    ] {
        let mut output = Vec::new();
        let mut calls = 0;
        let result = transfer(&mut output, |offset, limit| {
            let bytes = exact_photo_rpc(4, &origin, offset, limit, |request| {
                assert_eq!(request.offset, (calls * PART) as i64);
                assert_eq!(request.limit, PART as i32);
                assert!(request.cdn_supported.is_none());
                let InputFileLocation::InputPeerPhotoFileLocation(loc) = *request.location else {
                    panic!("not peer-photo origin")
                };
                assert_eq!(loc.photo_id, 23);
                assert!(loc.big.is_none());
                let InputPeer::InputPeerUser(user) = *loc.peer else {
                    panic!("not user origin")
                };
                assert_eq!((user.user_id, user.access_hash), (7, 19));
                calls += 1;
                Ok(reply(vec![42; (length - offset as usize).min(limit)]))
            });
            bytes.map_err(io::Error::other)
        });
        assert_eq!(calls, length / PART + 1);
        assert_eq!(output, vec![42; writes]);
        assert_eq!(result.is_ok(), ok);
    }
    drop(data);
    let is_current =
        |data: &ClientData| current_origin(data, lease, 7, 23).as_ref() == Some(&origin);
    let bytes = receive(|offset, limit| {
        exact_photo_rpc(4, &origin, offset, limit, |_| Ok(reply(vec![42; 37])))
            .map_err(io::Error::other)
    })
    .unwrap();
    assert_eq!(
        publish_current(&client, is_current, &bytes, |out| Ok(out.len())).unwrap(),
        37
    );
    let cancel = ExactPhotoCancellation::default();
    cancel.cancel();
    let err = cancel
        .run(|| {
            publish_current::<()>(&client, is_current, &bytes, |_| {
                panic!("cancelled poster published")
            })
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    fixture_avatar(&mut client.data.lock(), 24, false);
    let err = publish_current::<()>(&client, is_current, &bytes, |_| {
        panic!("stale poster published")
    })
    .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
    let mut data = client.data.lock();
    data.peers.remove(&7);
    assert!(current_origin(&data, lease, 7, 24).is_none());
    drop(data);
    crate::registry::destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

fn fixture_avatar(data: &mut ClientData, photo: i64, video: bool) {
    use mono_proto_media::index::{avatar_cache_key, index_avatar, media_ref_peer_photo};
    let media = media_ref_peer_photo(
        peers::PeerKind::User,
        7,
        11,
        photo,
        4,
        avatar_cache_key(7, photo, video),
        video,
        None,
    );
    index_avatar(&mut data.media, 7, media);
}

#[test]
fn self_full_photo_poster_does_not_require_a_dialog_peer() {
    let handle = crate::construct::create_client(1, "test".into(), String::new());
    let client = get_client(handle).unwrap();
    let mut data = client.data.lock();
    data.user_id = Some(7);
    let lease = data.home_session_id;
    fixture_avatar(&mut data, 23, true);
    let mut media = data.media.get(&(7, 0)).unwrap().clone();
    let still = MediaLocation::Photo {
        id: 23,
        access_hash: 11,
        file_reference: vec![1],
        thumb_size: "m".into(),
        dc_id: 4,
    };
    media.display_location = Some(still.clone());
    data.media.insert((7, 0), media);
    assert_eq!(current_origin(&data, lease, 7, 23), Some(still));
    assert!(current_origin(&data, lease, 7, 24).is_none());
    data.user_id = Some(8);
    assert!(current_origin(&data, lease, 7, 23).is_none());
    drop(data);
    crate::registry::destroy_client(handle);
}

#[test]
fn oversize_reply_and_cancel_after_fetch_never_write() {
    let mut output = Vec::new();
    assert!(transfer(&mut output, |_, _| Ok(vec![0; PART + 1])).is_err());
    assert!(output.is_empty());
    assert!(receive(|_, _| Ok(Vec::new())).is_err());
    let cancel = ExactPhotoCancellation::default();
    let err = cancel
        .run(|| {
            transfer(&mut output, |_, _| {
                cancel.cancel();
                Ok(vec![1; PART])
            })
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    assert!(output.is_empty());
}
