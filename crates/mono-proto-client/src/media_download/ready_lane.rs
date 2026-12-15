use super::*;

/// Inspect open lanes under their gates; never claim a cold lane to prepare it.
pub(super) fn lock_ready_download_lane<'a>(
    client: &'a Client,
    dc: i32,
    home_key: Option<&[u8]>,
) -> Result<LaneLease<'a>, MtprotoError> {
    lock_exact_photo_lane(client, dc, home_key, false, || Ok(())).map(|(lease, _)| lease)
}

/// Reserve one lane, preferring an already bound origin over any preparation.
pub(super) fn lock_exact_photo_lane<'a>(
    client: &'a Client,
    dc: i32,
    home_key: Option<&[u8]>,
    prepare_origin: bool,
    validate: impl Fn() -> Result<(), MtprotoError>,
) -> Result<(LaneLease<'a>, bool), MtprotoError> {
    let class = scheduler::RequestClass::InteractiveMedia;
    let try_lease = |lane: &'a Lane| {
        let gate = lane.gate.try_acquire(class)?;
        let io = lane.io.try_lock()?;
        Some(LaneLease { _gate: gate, io })
    };
    let waiter = client.media_gate.enqueue(class)?;
    loop {
        mono_proto_runtime::request_control::check()
            .map_err(|e| MtprotoError::Message(e.to_string()))?;
        validate()?;
        if waiter.is_next() {
            let cap = client.policy.account_media_lanes().min(client.media.len());
            let open = client.media_open.load(Ordering::Acquire).min(cap);
            let mut busy = false;
            let mut cold = None;
            let mut other = None;
            for lane in client.media.iter().take(open) {
                if let Some(lease) = try_lease(lane) {
                    if download_temp_ready(&lease, client, dc, home_key) {
                        return Ok((lease, false));
                    }
                    if prepare_origin {
                        if download_temp_ready(&lease, client, lease.snapshot.dc_id, home_key) {
                            other.get_or_insert(lane);
                        } else {
                            cold.get_or_insert(lane);
                        }
                    }
                } else {
                    busy = true;
                }
            }
            if prepare_origin {
                if let Some(lease) = cold.and_then(try_lease) {
                    let needs_preparation = !download_temp_ready(&lease, client, dc, home_key);
                    return Ok((lease, needs_preparation));
                }
                if open < cap {
                    if let Some(lease) = try_lease(&client.media[open]) {
                        client.media_open.fetch_max(open + 1, Ordering::AcqRel);
                        let needs_preparation = !download_temp_ready(&lease, client, dc, home_key);
                        return Ok((lease, needs_preparation));
                    }
                } else if let Some(lease) = other.and_then(try_lease) {
                    let needs_preparation = !download_temp_ready(&lease, client, dc, home_key);
                    return Ok((lease, needs_preparation));
                }
            } else if !busy {
                return Err(MtprotoError::Message("no authorized photo lane".into()));
            }
        }
        waiter.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ready_download_lane_skips_wrong_dc_first() {
        let path = std::env::temp_dir().join(format!("mono-ready-lane-{}", std::process::id()));
        let handle =
            crate::construct::create_client(1, "test".into(), path.to_string_lossy().into());
        let client = get_client(handle).unwrap();
        let perm = vec![1; 256];
        let dc = {
            let mut data = client.data.lock();
            data.home_auth_key = Some(perm.clone());
            data.home_dc
        };
        client.policy.own_media_lanes(2);
        client.media_open.store(2, Ordering::Release);
        for (lane, id) in client.media.iter().zip([dc + 1, dc]) {
            let mut io = lane.io.lock();
            io.snapshot.dc_id = id;
            io.snapshot.auth_key = Some(vec![2; 256]);
            io.perm_key = Some(perm.clone());
            io.temp_expires_at = crate::bind_temp::unix_now() + 3600;
        }
        let lease = lock_ready_download_lane(&client, dc, Some(&perm)).unwrap();
        assert_eq!(lease.snapshot.dc_id, dc);
        let class = scheduler::RequestClass::InteractiveMedia;
        assert!(client.media[0].gate.try_acquire(class).is_some());
        assert!(client.media[1].gate.try_acquire(class).is_none());
        drop(lease);
        crate::registry::destroy_client(handle);
        let _ = std::fs::remove_file(path);
    }
}
