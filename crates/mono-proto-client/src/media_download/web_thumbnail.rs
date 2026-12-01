use super::*;
use mono_proto::latest::api::{
    InputWebFileLocation, InputWebFileLocationConstructor, UploadGetWebFileRequest, UploadWebFile,
};
use mono_proto_runtime::{request_control, rpc::with_rpc_timeout_secs};
use mono_proto_types::dto::InlineWebThumbnailDto;
use std::io;

const PART: i32 = 64 * 1024;
const CAP: i32 = 2 * PART;

pub fn download_gif_web_thumbnail(
    handle: u64,
    dc: i32,
    thumbnail: &InlineWebThumbnailDto,
    cancel: &ExactPhotoCancellation,
) -> io::Result<Vec<u8>> {
    if dc <= 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    cancel.run(|| {
        let client = get_client(handle).map_err(io::Error::other)?;
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        let home = {
            let data = client.data.lock();
            data.user_id
                .zip(home_fork_source(&data))
                .ok_or(io::ErrorKind::NotFound)?
        };
        let session = home.1.session_id;
        let bytes = exact_photo::read_media_on_exact_lane(
            handle,
            &client,
            session,
            Some(&home),
            dc,
            false,
            0,
            |snapshot, api_id| with_rpc_timeout_secs(4, || fetch(snapshot, api_id, dc, thumbnail)),
        )?;
        request_control::check().map_err(io::Error::other)?;
        if !exact_photo::photo_home_current(&client.data.lock(), session, Some(&home)) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(bytes)
    })
}

fn fetch(
    snapshot: &mut Snapshot,
    api_id: i32,
    dc: i32,
    thumbnail: &InlineWebThumbnailDto,
) -> Result<Vec<u8>, MtprotoError> {
    let location = InputWebFileLocation::InputWebFileLocation(InputWebFileLocationConstructor {
        url: thumbnail.url.clone(),
        access_hash: thumbnail.access_hash,
    });
    let load = |snapshot: &mut Snapshot, offset| {
        request_control::check().map_err(|error| MtprotoError::Message(error.to_string()))?;
        let UploadWebFile::UploadWebFile(file) = api_invoke::invoke_api_without_updates(
            snapshot,
            api_id,
            UploadGetWebFileRequest {
                location: Box::new(location.clone()),
                offset,
                limit: PART,
            },
        )
        .inspect_err(|error| {
            media::note_transfer_flood(dc, media::TransferClass::Download, error)
        })?;
        Ok::<_, MtprotoError>(file)
    };
    let first = load(snapshot, 0)?;
    let invalid = || MtprotoError::Message("incomplete or oversized GIF web thumbnail".into());
    let size = first.size;
    if !(1..=CAP).contains(&size) || first.bytes.len() != size.min(PART) as usize {
        return Err(invalid());
    }
    let mut bytes = first.bytes;
    if size > PART {
        let second = load(snapshot, PART)?;
        if second.size != size || second.bytes.len() != (size - PART) as usize {
            return Err(invalid());
        }
        bytes.extend(second.bytes);
    }
    Ok(bytes)
}
