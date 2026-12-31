use super::*;
use std::io;

pub fn download_document_poster(
    handle: u64,
    peer: i64,
    message: i32,
    expected: DocumentPosterRevision,
    cancel: &ExactPhotoCancellation,
) -> io::Result<Vec<u8>> {
    cancel.run(|| {
        let client = get_client(handle).map_err(io::Error::other)?;
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        let home = {
            let data = client.data.lock();
            data.user_id.zip(home_fork_source(&data))
        }
        .ok_or(io::ErrorKind::NotFound)?;
        let lease = home.1.session_id;
        let home = Some(home);
        let current = || exact_photo::photo_home_current(&client.data.lock(), lease, home.as_ref());
        let lookup = || {
            scheduler::with_class(scheduler::RequestClass::InteractiveRead, || {
                with_client_mut(handle, |state| {
                    if !home_lease_ok(state, lease) || !current() {
                        return Err(expired_session_lease());
                    }
                    dialogs::fetch_document_poster(
                        &mut state.snapshot,
                        state.api_id,
                        &state.peers,
                        peer,
                        message,
                        expected,
                    )
                })
            })
            .map_err(io::Error::other)
        };
        let origin = lookup()?.ok_or(io::ErrorKind::NotFound)?;
        let bytes = peer_poster::receive_capped(256 * 1024, |offset, limit| {
            exact_photo::read_exact_media_chunk(
                handle,
                &client,
                lease,
                home.as_ref(),
                &origin,
                false,
                offset,
                limit,
            )
        })?;
        mono_proto_runtime::request_control::check().map_err(io::Error::other)?;
        if lookup()?.as_ref() != Some(&origin) || !current() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(bytes)
    })
}
