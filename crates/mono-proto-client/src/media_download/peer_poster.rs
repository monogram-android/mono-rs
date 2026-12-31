use super::*;
use exact_photo::exact_photo_rpc;
use mono_proto_media::location::{self, MediaLocation};
use mono_proto_runtime::request_control;
use std::io::{self, Write};

const PART: usize = 64 * 1024;
const CAP: usize = 128 * 1024;

/// Recheck the current session's indexed peer and revision before using cached pixels.
pub fn peer_poster_is_current(handle: u64, peer: i64, photo: i64) -> bool {
    let Ok(client) = get_client(handle) else {
        return false;
    };
    let data = client.data.lock();
    home_fork_source(&data)
        .is_some_and(|home| current_origin(&data, home.session_id, peer, photo).is_some())
}

/// Fetch the indexed Display avatar directly from its authorized still-image origin.
/// `publish` runs only for a complete bounded transfer, with the current session
/// and poster identity held stable. It must not re-enter the client.
pub fn download_peer_poster<T>(
    handle: u64,
    peer: i64,
    photo: i64,
    cancel: &ExactPhotoCancellation,
    publish: impl FnOnce(&[u8]) -> io::Result<T>,
) -> io::Result<T> {
    cancel.run(|| {
        request_control::check().map_err(io::Error::other)?;
        let client = get_client(handle).map_err(io::Error::other)?;
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        let (api_id, owner, home, origin) = {
            let data = client.data.lock();
            let home = home_fork_source(&data).ok_or_else(stale)?;
            let origin = current_origin(&data, home.session_id, peer, photo).ok_or_else(stale)?;
            (data.api_id, data.user_id, home, origin)
        };
        let current = |data: &ClientData| {
            data.user_id == owner
                && current_origin(data, home.session_id, peer, photo).as_ref() == Some(&origin)
        };
        let dc = location::media_dc(&origin).ok_or_else(stale)?;
        let bytes = receive(|offset, limit| {
            if !current(&client.data.lock()) {
                return Err(stale());
            }
            scheduler::with_class(scheduler::RequestClass::InteractiveMedia, || {
                media::check_transfer_flood(dc, media::TransferClass::Download)?;
                let _permit = client.policy.admit_download(dc, false)?;
                let mut lane = lock_media_lane(&client)?;
                prepare_download_lane(handle, &client, &mut lane, &home, dc)?;
                if !current(&client.data.lock()) {
                    return Err(expired_session_lease());
                }
                let invoke = |snapshot: &mut Snapshot| {
                    exact_photo_rpc(dc, &origin, offset, limit, |request| {
                        api_invoke::invoke_api_without_updates(snapshot, api_id, request)
                    })
                };
                if dc == home.dc_id && lane.snapshot.auth_key == home.auth_key {
                    drop(lane);
                    return with_client_mut(handle, |state| {
                        if !home_lease_ok(state, home.session_id) || !current(&client.data.lock()) {
                            return Err(expired_session_lease());
                        }
                        ensure_ready(state)?;
                        invoke(&mut state.snapshot)
                    });
                }
                let mut transport = lane.transport.take();
                let result =
                    with_client_transport(&client, &mut transport, || invoke(&mut lane.snapshot));
                if let Err(error) = &result {
                    let temporary = expire_temporary_lane(&client, &mut lane, error);
                    drop(lane);
                    if !temporary && mark_lane_session_dead(&client, home.session_id, error) {
                        let _ = persist_updates_data(&client, home.session_id);
                    }
                } else {
                    lane.transport = transport;
                }
                result
            })
            .map_err(io::Error::other)
        })?;
        tcp::with_connection_control(&client.connections, || {
            tcp::while_client_open(|| publish_current(&client, current, &bytes, publish))
                .map_err(io::Error::other)?
        })
    })
}

pub(super) fn receive(fetch: impl FnMut(u64, usize) -> io::Result<Vec<u8>>) -> io::Result<Vec<u8>> {
    receive_capped(CAP, fetch)
}

pub(super) fn receive_capped(
    cap: usize,
    fetch: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    transfer_capped(cap, &mut bytes, fetch)?;
    if bytes.is_empty() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

fn publish_current<T>(
    client: &Client,
    current: impl FnOnce(&ClientData) -> bool,
    bytes: &[u8],
    publish: impl FnOnce(&[u8]) -> io::Result<T>,
) -> io::Result<T> {
    request_control::while_active(|| {
        let data = client.data.lock();
        if !current(&data) {
            return Err(stale());
        }
        publish(bytes)
    })
    .map_err(io::Error::other)?
}

fn stale() -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        "peer poster is no longer current or authorized",
    )
}

fn current_origin(data: &ClientData, lease: i64, peer: i64, photo: i64) -> Option<MediaLocation> {
    if peer == 0 || photo == 0 || !session_lease_valid(data, lease) || data.user_id.is_none() {
        return None;
    }
    let authorized = peers::usable_cached_peer(&data.peers, peer);
    let indexed = data.media.get(&(peer, 0))?;
    if indexed.cache_key != mono_proto_media::index::avatar_cache_key(peer, photo, false)
        && indexed.cache_key != mono_proto_media::index::avatar_cache_key(peer, photo, true)
    {
        return None;
    }
    let display = media::media_for_download(indexed, media::MediaDownloadKind::Display).ok()?;
    match display.location {
        ref location @ MediaLocation::Photo {
            id,
            dc_id,
            ref thumb_size,
            ..
        } if id == photo
            && dc_id > 0
            && (data.user_id == Some(peer) || authorized.is_some())
            && mono_proto_media::media_thumbs::is_getfile_thumb_size(thumb_size) =>
        {
            Some(location.clone())
        }
        MediaLocation::PeerPhoto {
            peer_kind,
            peer_id,
            photo_id,
            big: false,
            dc_id,
            ..
        } => {
            let authorized = authorized?;
            if peer_kind != authorized.kind
                || peer_id != authorized.id
                || photo_id != photo
                || dc_id <= 0
            {
                return None;
            }
            // Use the current full access hash, never a min or stale hash from the index.
            Some(MediaLocation::PeerPhoto {
                peer_kind,
                peer_id,
                access_hash: authorized.access_hash,
                photo_id,
                big: false,
                dc_id,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
fn transfer(
    out: impl Write,
    fetch: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    transfer_capped(CAP, out, fetch)
}

fn transfer_capped(
    cap: usize,
    mut out: impl Write,
    mut fetch: impl FnMut(u64, usize) -> io::Result<Vec<u8>>,
) -> io::Result<()> {
    let mut offset = 0usize;
    loop {
        request_control::check().map_err(io::Error::other)?;
        let bytes = fetch(offset as u64, PART)?;
        request_control::check().map_err(io::Error::other)?;
        if bytes.len() > PART || bytes.len() > cap - offset {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "thumbnail exceeds transfer limit",
            ));
        }
        out.write_all(&bytes)?;
        if bytes.len() < PART {
            return Ok(());
        }
        offset += bytes.len();
        // A full part at `cap` is not EOF. Probe once more without writing any excess.
    }
}

#[cfg(test)]
mod tests;
