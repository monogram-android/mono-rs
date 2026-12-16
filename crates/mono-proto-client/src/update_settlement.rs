use crate::access::interactive_request_pending;
use crate::lanes::SessionIo;
use crate::registry::CLIENTS;
use crate::state::ClientData;
use mono_proto_transport::Connection;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// Age of the current home connection's completed global difference in milliseconds.
///
/// Returns `None` when the snapshot is busy, work is pending, or the 60-second
/// global safety deadline has passed. The age is monotonic. This checks local
/// state only, so the caller must still handle foreground, push and network wakes.
pub fn background_update_settled_age_ms(handle: u64) -> Option<u64> {
    with_idle_updates(handle, |data, io| settled_age(data, io, Instant::now()))
}

/// Retires the parked home transport if the account is still settled, returning
/// the age of its completed difference in milliseconds. Callers must serialize
/// suspension with application wakes and requests.
///
/// The handle, authentication and committed cursors stay available. The next
/// eligible drain sees no transport boundary and recovers via getDifference.
pub fn suspend_settled_background_updates(handle: u64) -> Option<u64> {
    with_idle_updates(handle, |data, io| {
        let age = settled_age(data, io, Instant::now())?;
        if !io.snapshot.pending_acknowledgements.is_empty() {
            return None;
        }
        let mut transport = io.transport.take()?;
        // Shutdown reaches borrowed readiness descriptors as well as our socket.
        let _ = transport.conn.close();
        Some(age)
    })
}

/// Makes a full difference due on the next eligible drain. A deferred or
/// preempted drain leaves it due until the normal recovery path completes it.
///
/// Returns false when the request could not be recorded. Keep the wake pending
/// and retry in that case. This call does not start a drain or open a connection.
pub fn request_background_update_difference(handle: u64) -> bool {
    with_idle_updates(handle, |_, io| {
        if let Some(transport) = io.transport.as_mut() {
            transport.updates_caught_up_at = None;
        }
        if let Some(mux) = io.mux.as_ref() {
            mux.set_updates_caught_up_at(None);
        }
        Some(())
    })
    .is_some()
}

fn with_idle_updates<T>(
    handle: u64,
    access: impl FnOnce(&ClientData, &mut SessionIo) -> Option<T>,
) -> Option<T> {
    let clients = LazyLock::get(&CLIENTS)?.try_lock()?;
    let client = clients.get(&handle)?;
    if interactive_request_pending(client) {
        return None;
    }
    let mut io = client.main.try_lock()?;
    let active = client.active_update_request.try_lock()?;
    if active.request != 0 || active.protected {
        return None;
    }
    let data = client.data.try_lock()?;
    if data.user_id.is_none()
        || !data.updates_started
        || data.session_dead
        || interactive_request_pending(client)
    {
        return None;
    }
    access(&data, &mut io)
}

fn settled_age(data: &ClientData, io: &SessionIo, now: Instant) -> Option<u64> {
    let home_key = data.home_auth_key.as_ref()?;
    let same_home = match &io.perm_key {
        Some(bound_from) => {
            bound_from == home_key
                && crate::bind_temp::temp_key_valid(&io.snapshot, io.temp_expires_at)
        }
        None => {
            io.snapshot.session_id == data.home_session_id
                && io.snapshot.auth_key.as_ref() == Some(home_key)
        }
    };
    if !same_home {
        return None;
    }
    let boundary = if let Some(transport) = io.transport.as_ref() {
        if transport.dc_id != data.home_dc
            || !transport.updates.is_empty()
            || !transport.input.is_empty()
        {
            return None;
        }
        transport.updates_caught_up_at?
    } else if let Some(mux) = io.mux.as_ref() {
        if mux.is_dead() || mux.dc_id() != data.home_dc || mux.has_buffered_updates() {
            return None;
        }
        mux.updates_caught_up_at()?
    } else {
        return None;
    };
    completed_difference_age(data, io, boundary, now)
}

fn completed_difference_age(
    data: &ClientData,
    io: &SessionIo,
    boundary: Instant,
    now: Instant,
) -> Option<u64> {
    let age = now.checked_duration_since(boundary)?;
    // Match the global safety difference deadline in the normal drain.
    if age >= Duration::from_secs(60)
        || data.updates.is_none()
        || data.is_syncing
        || !io.pending_push.is_empty()
        || !data.journal.batches.is_empty()
        || data.persisted_epoch < data.persist_epoch
        || data
            .difference_flood_wait
            .is_some_and(|(start, wait)| now.saturating_duration_since(start) < wait)
        || !data.channel_recovery.is_empty()
        || (data.lazy_channel_updates && !data.lazy_channel_recovery.is_empty())
        || mono_proto_types::peers::channel_id_from_chat_id(data.last_history_chat_id).is_some()
    {
        return None;
    }
    Some(age.as_millis() as u64)
}

#[cfg(test)]
#[path = "../tests/unit/update_settlement_tests.rs"]
mod tests;
