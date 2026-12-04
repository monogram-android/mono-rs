use super::*;
use mono_proto::latest::api::{UploadFile, UploadGetFileRequest};
use mono_proto_media::{exact_transfer::transfer_exact_with_validator, location};
use mono_proto_runtime::request_control;
use std::io;

/// A caller-owned cancellation handle for one exact-photo download.
/// Share it with the download worker using `Arc` to cancel from another thread.
pub struct ExactPhotoCancellation(u64);

impl Default for ExactPhotoCancellation {
    fn default() -> Self {
        Self(request_control::create())
    }
}

impl ExactPhotoCancellation {
    pub fn cancel(&self) {
        request_control::cancel(self.0);
    }

    pub fn is_cancelled(&self) -> bool {
        request_control::with_shared_binding(self.0, || request_control::check().is_err())
    }

    /// Commit a short local operation only while this request is active.
    pub fn while_active<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        self.run(|| request_control::while_active(work).map_err(|_| io::ErrorKind::Interrupted)?)
    }

    /// Bind cancellation for a transfer without holding the local commit lock.
    pub fn run<T>(&self, work: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        request_control::with_shared_binding(self.0, || {
            let result = work();
            if result.is_err() && request_control::check().is_err() {
                Err(io::ErrorKind::Interrupted.into())
            } else {
                result
            }
        })
    }
}

impl Drop for ExactPhotoCancellation {
    fn drop(&mut self) {
        request_control::release(self.0);
    }
}

const WIRE: usize = 64 * 1024;
pub const EXACT_PHOTO_VIEWER_CAP: u64 = 8 * 1024 * 1024;

pub(super) type ViewerHome = (i64, Snapshot);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PhotoTransfer {
    Bound,
    Viewer,
    Inline,
}

#[cfg(test)]
mod tests;

/// Download only through an already authorized, bound media lane for the selected DC.
pub fn download_exact_photo(
    handle: u64,
    session_id: i64,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    rendition: &str,
    destination: &Path,
    cap: u64,
    cancellation: &ExactPhotoCancellation,
) -> io::Result<()> {
    cancellation.run(|| {
        download_bound(
            handle,
            session_id,
            chat_id,
            message_id,
            photo_id,
            rendition,
            destination,
            cap,
            PhotoTransfer::Bound,
        )
    })
}

/// Explicit full-viewer transfer; may prepare one lane for the eligible origin.
pub fn download_exact_photo_for_viewer(
    handle: u64,
    session_id: i64,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    rendition: &str,
    destination: &Path,
    cancellation: &ExactPhotoCancellation,
) -> io::Result<()> {
    cancellation.run(|| {
        download_bound(
            handle,
            session_id,
            chat_id,
            message_id,
            photo_id,
            rendition,
            destination,
            EXACT_PHOTO_VIEWER_CAP,
            PhotoTransfer::Viewer,
        )
    })
}

/// Download a bounded chat rendition of a photo authorized by a fresh message read.
pub fn download_inline_photo(
    handle: u64,
    session_id: i64,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    rendition: &str,
    destination: &Path,
    cap: u64,
    cancellation: &ExactPhotoCancellation,
) -> io::Result<()> {
    cancellation.run(|| {
        download_bound(
            handle,
            session_id,
            chat_id,
            message_id,
            photo_id,
            rendition,
            destination,
            cap,
            PhotoTransfer::Inline,
        )
    })
}

fn download_bound(
    handle: u64,
    session_id: i64,
    chat_id: i64,
    message_id: i32,
    photo_id: i64,
    rendition: &str,
    destination: &Path,
    cap: u64,
    transfer: PhotoTransfer,
) -> io::Result<()> {
    request_control::check().map_err(io::Error::other)?;
    let client = get_client(handle).map_err(io::Error::other)?;
    let _policy = mono_proto_runtime::transfer_policy::bind(std::sync::Arc::clone(&client.policy));
    let viewer_home = if transfer != PhotoTransfer::Bound {
        let data = client.data.lock();
        Some(
            data.user_id
                .zip(home_fork_source(&data).filter(|home| home.session_id == session_id))
                .ok_or_else(|| io::Error::other(expired_session_lease()))?,
        )
    } else {
        None
    };
    let current = || photo_home_current(&client.data.lock(), session_id, viewer_home.as_ref());
    let stopped = || request_control::check().is_err() || !current();
    let lookup = || {
        scheduler::with_class(scheduler::RequestClass::InteractiveRead, || {
            with_client_mut(handle, |state| {
                if !home_lease_ok(state, session_id) || !current() {
                    return Err(expired_session_lease());
                }
                if transfer == PhotoTransfer::Inline {
                    return dialogs::fetch_inline_photo_eligibility(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        chat_id,
                        message_id,
                        photo_id,
                        rendition,
                        cap,
                    );
                }
                dialogs::fetch_exact_photo_eligibility(
                    &mut state.snapshot,
                    state.api_id,
                    &state.peers,
                    chat_id,
                    message_id,
                    photo_id,
                    rendition,
                )
            })
            .map_err(io::Error::other)
        })
    };
    stage(destination, cap, lookup, stopped, |photo, offset, limit| {
        read_exact_media_chunk(
            handle,
            &client,
            session_id,
            viewer_home.as_ref(),
            &photo.location,
            photo.file_size >= 20_000_000,
            offset,
            limit,
        )
    })
}

pub(super) fn read_exact_media_chunk(
    handle: u64,
    client: &Client,
    session_id: i64,
    viewer_home: Option<&ViewerHome>,
    location: &location::MediaLocation,
    large: bool,
    offset: u64,
    limit: usize,
) -> io::Result<Vec<u8>> {
    let dc = location::media_dc(location)
        .filter(|dc| *dc > 0)
        .ok_or_else(|| io::Error::other("missing media DC"))?;
    read_media_on_exact_lane(
        handle,
        client,
        session_id,
        viewer_home,
        dc,
        large,
        offset,
        |snapshot, api_id| {
            exact_photo_rpc(dc, location, offset, limit, |request| {
                api_invoke::invoke_api_without_updates(snapshot, api_id, request)
            })
        },
    )
}

pub(super) fn read_media_on_exact_lane(
    handle: u64,
    client: &Client,
    session_id: i64,
    viewer_home: Option<&ViewerHome>,
    dc: i32,
    large: bool,
    offset: u64,
    invoke: impl FnOnce(&mut Snapshot, i32) -> Result<Vec<u8>, MtprotoError>,
) -> io::Result<Vec<u8>> {
    scheduler::with_class(scheduler::RequestClass::InteractiveMedia, || {
        media::check_transfer_flood(dc, media::TransferClass::Download)
            .map_err(io::Error::other)?;
        request_control::check().map_err(io::Error::other)?;
        if !photo_home_current(&client.data.lock(), session_id, viewer_home) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let _permit = client
            .policy
            .admit_download(dc, large)
            .map_err(io::Error::other)?;
        let (mut lane, api_id) =
            acquire_photo_lane(client, session_id, dc, offset, viewer_home, |lane, home| {
                prepare_download_lane(handle, client, lane, home, dc)
            })
            .map_err(io::Error::other)?;
        let mut transport = lane.transport.take();
        let result = with_client_transport(client, &mut transport, || {
            invoke(&mut lane.snapshot, api_id)
        });
        if let Err(error) = &result {
            let temporary = expire_temporary_lane(client, &mut lane, error);
            drop(lane);
            if !temporary && mark_lane_session_dead(client, session_id, error) {
                let _ = persist_updates_data(client, session_id);
            }
        } else {
            lane.transport = transport;
        }
        result.map_err(io::Error::other)
    })
}

pub(super) fn photo_home_current(
    data: &ClientData,
    session: i64,
    viewer: Option<&ViewerHome>,
) -> bool {
    session_lease_valid(data, session)
        && viewer.is_none_or(|(owner, home)| {
            data.user_id == Some(*owner)
                && data.home_dc == home.dc_id
                && data.home_auth_key == home.auth_key
        })
}

fn acquire_photo_lane<'a>(
    client: &'a Client,
    session: i64,
    dc: i32,
    offset: u64,
    viewer: Option<&ViewerHome>,
    prepare: impl FnOnce(&mut LaneLease<'_>, &Snapshot) -> Result<(), MtprotoError>,
) -> Result<(LaneLease<'a>, i32), MtprotoError> {
    let check = || {
        request_control::check().map_err(|e| MtprotoError::Message(e.to_string()))?;
        if !photo_home_current(&client.data.lock(), session, viewer) {
            return Err(expired_session_lease());
        }
        media::check_transfer_flood(dc, media::TransferClass::Download)
    };
    check()?;
    let (api_id, key) = {
        let data = client.data.lock();
        (data.api_id, data.home_auth_key.clone())
    };
    let lane = if let Some((_, home)) = viewer {
        // Only the first chunk may prepare; every later chunk is ready-only.
        let (mut lane, needs_preparation) =
            ready_lane::lock_exact_photo_lane(client, dc, key.as_deref(), offset == 0, check)?;
        if needs_preparation {
            check()?;
            prepare(&mut lane, home).inspect_err(|err| {
                media::note_transfer_flood(dc, media::TransferClass::Download, err);
            })?;
        }
        lane
    } else {
        lock_ready_download_lane(client, dc, key.as_deref())?
    };
    if viewer.is_some() && !download_temp_ready(&lane, client, dc, key.as_deref()) {
        // A successful preparation alone does not authorize a byte RPC.
        return Err(MtprotoError::Message("no authorized photo lane".into()));
    }
    check()?;
    Ok((lane, api_id))
}

pub(super) fn exact_photo_rpc(
    dc: i32,
    photo: &location::MediaLocation,
    offset: u64,
    limit: usize,
    invoke: impl FnOnce(UploadGetFileRequest) -> Result<UploadFile, MtprotoError>,
) -> Result<Vec<u8>, MtprotoError> {
    let request = UploadGetFileRequest {
        flags: 0,
        precise: None,
        cdn_supported: None,
        location: Box::new(location::input_location(photo)?),
        offset: offset as i64,
        limit: limit as i32,
    };
    match invoke(request).inspect_err(|err| {
        media::note_transfer_flood(dc, media::TransferClass::Download, err);
    })? {
        UploadFile::UploadFile(file) => Ok(file.bytes),
        UploadFile::UploadFileCdnRedirect(_) => {
            Err(MtprotoError::Message("exact photo redirected".into()))
        }
    }
}

#[cfg(test)]
mod rpc_tests {
    use super::*;
    use mono_proto::latest::api::*;

    fn photo() -> location::MediaLocation {
        location::MediaLocation::Photo {
            id: 17,
            access_hash: 23,
            dc_id: 2,
            file_reference: vec![31],
            thumb_size: "y".into(),
        }
    }

    #[test]
    fn direct_request_and_file_response() {
        let bytes = exact_photo_rpc(2, &photo(), WIRE as u64, WIRE, |req| {
            assert_eq!(
                (req.flags, req.offset, req.limit),
                (0, WIRE as i64, WIRE as i32)
            );
            assert!(req.precise.is_none() && req.cdn_supported.is_none());
            let InputFileLocation::InputPhotoFileLocation(loc) = *req.location else {
                panic!("not a photo")
            };
            assert_eq!((loc.id, loc.access_hash), (17, 23));
            assert_eq!(loc.file_reference, [31]);
            assert_eq!(loc.thumb_size, "y");
            Ok(UploadFile::UploadFile(UploadFileConstructor {
                type_: Box::new(StorageFileType::StorageFileUnknown(
                    StorageFileUnknownConstructor {},
                )),
                mtime: 0,
                bytes: vec![41],
            }))
        })
        .unwrap();
        assert_eq!(bytes, [41]);
    }

    #[test]
    fn rejects_redirect_without_followup() {
        let err = exact_photo_rpc(2, &photo(), 0, WIRE, |_| {
            Ok(UploadFile::UploadFileCdnRedirect(
                UploadFileCdnRedirectConstructor {
                    dc_id: 4,
                    file_token: vec![],
                    encryption_key: vec![],
                    encryption_iv: vec![],
                    file_hashes: Box::new(Vector::Vector(VectorConstructor {
                        field_0: 0,
                        field_1: vec![],
                    })),
                },
            ))
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "exact photo redirected");
    }

    #[test]
    fn preserves_error_and_parks_only_download_dc() {
        use mono_proto_runtime::transfer_policy::{TransferPolicy, bind};
        let _policy = bind(std::sync::Arc::new(TransferPolicy::stock()));
        let err = exact_photo_rpc(2, &photo(), 0, WIRE, |_| {
            Err(MtprotoError::Message("FLOOD_PREMIUM_WAIT_60".into()))
        })
        .unwrap_err();
        assert!(matches!(err, MtprotoError::Message(s) if s == "FLOOD_PREMIUM_WAIT_60"));
        assert!(media::check_transfer_flood(2, media::TransferClass::Download).is_err());
        assert!(media::check_transfer_flood(3, media::TransferClass::Download).is_ok());
        assert!(media::check_transfer_flood(2, media::TransferClass::Upload).is_ok());
    }
}

fn stage(
    destination: &Path,
    cap: u64,
    mut lookup: impl FnMut() -> io::Result<Option<dialogs::EligiblePhoto>>,
    cancelled: impl Fn() -> bool,
    mut read: impl FnMut(&dialogs::EligiblePhoto, u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let photo = lookup()?.ok_or_else(|| io::Error::other("photo not eligible"))?;
    let total = u64::try_from(photo.file_size)
        .ok()
        .filter(|n| *n > 0 && *n <= cap)
        .ok_or_else(|| io::Error::other("invalid photo length"))?;
    transfer_exact_with_validator(
        destination,
        total,
        cap,
        WIRE,
        |off, _| read(&photo, off, WIRE),
        cancelled,
        || {
            if lookup()?.as_ref() != Some(&photo) {
                return Err(io::Error::other("photo eligibility changed"));
            }
            Ok(())
        },
    )
}
