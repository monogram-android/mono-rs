use super::*;
use exact_photo::{photo_home_current, read_exact_media_chunk};
use mono_proto_media::location::MediaLocation;
use mono_proto_runtime::request_control;
use std::io;

/// Download one response-authorized TGS document directly into memory.
pub fn download_exact_tgs(
    handle: u64,
    chat_id: i64,
    message_id: i32,
    expected: TgsRevision,
    cancellation: &ExactTgsCancellation,
) -> io::Result<Vec<u8>> {
    if chat_id == 0
        || message_id <= 0
        || expected.document_id == 0
        || !(1..=MAX_TGS_BYTES).contains(&expected.byte_size)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    cancellation.run(|| {
        request_control::check().map_err(io::Error::other)?;
        let client = get_client(handle).map_err(io::Error::other)?;
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        let home = {
            let data = client.data.lock();
            data.user_id
                .zip(home_fork_source(&data))
                .ok_or_else(|| io::Error::other(expired_session_lease()))?
        };
        let session = home.1.session_id;
        let current = || photo_home_current(&client.data.lock(), session, Some(&home));
        let stopped = || request_control::check().is_err() || !current();
        let lookup = || {
            scheduler::with_class(scheduler::RequestClass::InteractiveRead, || {
                with_client_mut(handle, |state| {
                    if !home_lease_ok(state, session) || !current() {
                        return Err(expired_session_lease());
                    }
                    dialogs::fetch_exact_tgs_location(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        chat_id,
                        message_id,
                        expected,
                    )
                })
            })
            .map_err(io::Error::other)
        };
        receive(expected.byte_size, lookup, stopped, |location| {
            read_exact_media_chunk(
                handle,
                &client,
                session,
                Some(&home),
                location,
                false,
                0,
                MAX_TGS_BYTES,
            )
        })
    })
}

fn receive(
    size: usize,
    mut lookup: impl FnMut() -> io::Result<Option<MediaLocation>>,
    stopped: impl Fn() -> bool,
    read: impl FnOnce(&MediaLocation) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    let check = || {
        if stopped() {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        } else {
            Ok(())
        }
    };
    check()?;
    let location = lookup()?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "sticker unavailable before transfer",
        )
    })?;
    check()?;
    let bytes = read(&location)?;
    check()?;
    if bytes.len() != size || !bytes.starts_with(&[0x1f, 0x8b, 8]) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if !lookup()?
        .as_ref()
        .is_some_and(|fresh| same_document(fresh, &location))
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "sticker unavailable or changed after transfer",
        ));
    }
    check()?;
    Ok(bytes)
}

fn same_document(fresh: &MediaLocation, original: &MediaLocation) -> bool {
    match (fresh, original) {
        (
            MediaLocation::Document {
                id,
                access_hash,
                dc_id,
                mime_type,
                thumb_size,
                ..
            },
            MediaLocation::Document {
                id: original_id,
                access_hash: original_access_hash,
                dc_id: original_dc_id,
                mime_type: original_mime_type,
                thumb_size: original_thumb_size,
                ..
            },
        ) => {
            // A fresh message lookup can renew the file reference for the
            // same immutable document. Each lookup checks policy and revision.
            id == original_id
                && access_hash == original_access_hash
                && dc_id == original_dc_id
                && mime_type == original_mime_type
                && thumb_size == original_thumb_size
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_download::exact_photo::exact_photo_rpc;
    use mono_proto::latest::api::*;
    use std::cell::Cell;

    fn document() -> MediaLocation {
        MediaLocation::Document {
            id: 17,
            access_hash: 23,
            file_reference: vec![31],
            dc_id: 2,
            mime_type: "application/x-tgsticker".into(),
            thumb_size: String::new(),
        }
    }

    #[test]
    fn exact_tgs_uses_one_bounded_full_document_request() {
        let bytes = exact_photo_rpc(2, &document(), 0, MAX_TGS_BYTES, |request| {
            assert_eq!((request.offset, request.limit), (0, 65_536));
            assert!(request.cdn_supported.is_none());
            let InputFileLocation::InputDocumentFileLocation(origin) = *request.location else {
                panic!("expected a full document location");
            };
            assert_eq!(
                (origin.id, origin.access_hash, origin.file_reference),
                (17, 23, vec![31])
            );
            assert!(origin.thumb_size.is_empty());
            Ok(UploadFile::UploadFile(UploadFileConstructor {
                type_: Box::new(StorageFileType::StorageFileUnknown(
                    StorageFileUnknownConstructor {},
                )),
                mtime: 0,
                bytes: vec![0x1f, 0x8b, 8],
            }))
        })
        .unwrap();
        assert_eq!(bytes, [0x1f, 0x8b, 8]);
    }

    #[test]
    fn exact_tgs_bytes_require_unchanged_authorization_and_length() {
        let location = document();
        let valid = [0x1f, 0x8b, 8, 0];
        for (data, revoked, cancel, error) in [
            (valid.as_slice(), false, false, None),
            (
                valid.as_slice(),
                true,
                false,
                Some(io::ErrorKind::PermissionDenied),
            ),
            (
                valid.as_slice(),
                false,
                true,
                Some(io::ErrorKind::Interrupted),
            ),
            (&valid[..3], false, false, Some(io::ErrorKind::InvalidData)),
            (
                &[0x1f, 0x8b, 8, 0, 0],
                false,
                false,
                Some(io::ErrorKind::InvalidData),
            ),
            (
                &[0, 0, 0, 0],
                false,
                false,
                Some(io::ErrorKind::InvalidData),
            ),
        ] {
            let looked_up = Cell::new(false);
            let stopped = Cell::new(false);
            let result = receive(
                valid.len(),
                || Ok((!looked_up.replace(true) || !revoked).then(|| location.clone())),
                || stopped.get(),
                |actual| {
                    assert!(actual == &location);
                    stopped.set(cancel);
                    Ok(data.to_vec())
                },
            );
            match error {
                Some(kind) => assert_eq!(result.unwrap_err().kind(), kind),
                None => assert_eq!(result.unwrap(), valid),
            }
        }
    }

    #[test]
    fn exact_tgs_accepts_renewed_reference_for_same_authorized_document() {
        let original = document();
        let mut renewed = original.clone();
        let MediaLocation::Document { file_reference, .. } = &mut renewed else {
            unreachable!();
        };
        *file_reference = vec![77];
        let looked_up = Cell::new(false);
        let bytes = vec![0x1f, 0x8b, 8, 0];
        assert_eq!(
            receive(
                bytes.len(),
                || Ok(Some(if looked_up.replace(true) {
                    renewed.clone()
                } else {
                    original.clone()
                })),
                || false,
                |location| {
                    assert_eq!(location, &original);
                    Ok(bytes.clone())
                },
            )
            .unwrap(),
            bytes,
        );
    }
}
