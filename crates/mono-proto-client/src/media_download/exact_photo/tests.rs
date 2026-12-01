use super::*;
use std::fs;

#[test]
fn exact_photo_cancels_queued_admission() {
    use mono_proto_runtime::transfer_policy::TransferPolicy;
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    let policy = Arc::new(TransferPolicy::stock());
    policy.queue_limits.lock().0 = 1;
    let permit = policy.admit_download(1, false).unwrap();
    let token = ExactPhotoCancellation::default();
    let (started, ready) = mpsc::channel();
    let (finished, result) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let outcome = token.run(|| {
                started.send(()).unwrap();
                policy.admit_download(1, false).map_err(io::Error::other)?;
                Ok(())
            });
            finished.send(outcome).unwrap();
        });
        ready.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        token.cancel();
        let outcome = result.recv_timeout(Duration::from_secs(5));
        drop(permit); // Unblock the worker even if cancellation regresses.
        assert_eq!(
            outcome.unwrap().unwrap_err().kind(),
            io::ErrorKind::Interrupted
        );
    });
}

#[test]
fn exact_photo_viewer_lane_policy() {
    for (case, expected_prepares, expected_reads) in [
        ("ready-after-cold", 0, 2),
        ("inline-cold", 0, 0),
        ("inline-wrong-dc", 0, 0),
        ("inline-oversize", 0, 0),
        ("viewer-cold", 1, 2),
        ("viewer-lost-lane", 1, 1),
        ("wrong-dc", 1, 0),
        ("owner-changed", 1, 0),
        ("lease-changed", 1, 0),
        ("cancelled", 1, 0),
        ("flooded", 1, 0),
        ("ineligible", 0, 0),
        ("oversize", 0, 0),
    ] {
        let dest = std::env::temp_dir().join(format!("mono-photo-{}-{case}", std::process::id()));
        let handle = crate::construct::create_client(
            1,
            "test".into(),
            dest.with_extension("session").to_string_lossy().into(),
        );
        let client = get_client(handle).unwrap();
        let (owner, home) = {
            let mut data = client.data.lock();
            data.user_id = Some(10);
            data.home_auth_key = Some(vec![1; 256]);
            (10, home_fork_source(&data).unwrap())
        };
        let dc = home.dc_id;
        let session = home.session_id;
        let bind = |lane: &mut SessionIo, dc| {
            lane.snapshot.dc_id = dc;
            lane.snapshot.auth_key = Some(vec![2; 256]);
            lane.perm_key = home.auth_key.clone();
            lane.temp_expires_at = crate::bind_temp::unix_now() + 3600;
        };
        client.policy.own_media_lanes(2);
        client.media_open.store(2, Ordering::Release);
        if case == "ready-after-cold" {
            bind(&mut client.media[1].io.lock(), dc);
        } else if case == "inline-wrong-dc" {
            bind(&mut client.media[0].io.lock(), dc + 1);
        }
        let _policy = mono_proto_runtime::transfer_policy::bind(client.policy.clone());
        let viewer = (owner, home.clone());
        let viewer = (!case.starts_with("inline")).then_some(&viewer);
        let cap = if viewer.is_some() {
            EXACT_PHOTO_VIEWER_CAP
        } else {
            256 * 1024
        };
        let cancel = ExactPhotoCancellation::default();
        let mut prepares = 0;
        let mut reads = 0;
        let result = cancel.run(|| {
            stage(
                &dest,
                cap,
                || {
                    Ok((case != "ineligible").then(|| dialogs::EligiblePhoto {
                        chat_id: 1,
                        message_id: 2,
                        photo_id: 3,
                        thumb_size: "y".into(),
                        file_size: if case.ends_with("oversize") {
                            cap as i64 + 1
                        } else {
                            WIRE as i64 + 1
                        },
                        location: location::MediaLocation::Photo {
                            id: 3,
                            access_hash: 8,
                            dc_id: dc,
                            file_reference: vec![1],
                            thumb_size: "y".into(),
                        },
                    }))
                },
                || request_control::check().is_err(),
                |photo, offset, _| {
                    let origin = location::media_dc(&photo.location).unwrap();
                    let (mut lane, _) = acquire_photo_lane(
                        &client,
                        session,
                        origin,
                        offset,
                        viewer,
                        |lane, permanent| {
                            prepares += 1;
                            assert_eq!(permanent.session_id, session);
                            assert_eq!(permanent.auth_key, home.auth_key);
                            assert!(client.media[1].io.try_lock().is_some());
                            bind(lane, if case == "wrong-dc" { dc + 1 } else { dc });
                            match case {
                                "owner-changed" => client.data.lock().user_id = Some(owner + 1),
                                "lease-changed" => client.data.lock().home_session_id ^= 1,
                                "cancelled" => cancel.cancel(),
                                "flooded" => media::note_transfer_flood(
                                    dc,
                                    media::TransferClass::Download,
                                    &MtprotoError::Message("FLOOD_WAIT_60".into()),
                                ),
                                _ => {}
                            }
                            Ok(())
                        },
                    )
                    .map_err(io::Error::other)?;
                    reads += 1;
                    if case == "viewer-lost-lane" {
                        lane.temp_expires_at = 0;
                    }
                    Ok(vec![7; if offset == 0 { WIRE } else { 1 }])
                },
            )
        });
        assert_eq!(
            (prepares, reads),
            (expected_prepares, expected_reads),
            "{case}"
        );
        if expected_reads == 2 {
            result.unwrap();
            assert_eq!(fs::read(&dest).unwrap(), vec![7; WIRE + 1]);
            fs::remove_file(&dest).unwrap();
        } else {
            assert!(result.is_err(), "{case}");
            assert!(!dest.exists(), "{case}");
            if case == "cancelled" {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            }
        }
        crate::registry::destroy_client(handle);
    }
}

#[test]
fn scripted_exact_photo() {
    let dir = std::env::temp_dir().join(format!(
        "mono-exact-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let dest = dir.join("photo");
    for case in ["policy", "identity", "length", "short", "long", "success"] {
        let mut lookups = 0;
        let mut offsets = Vec::new();
        let result = stage(
            &dest,
            WIRE as u64 + 1,
            || {
                lookups += 1;
                if case == "policy" && lookups == 2 {
                    return Ok(None);
                }
                Ok(Some(dialogs::EligiblePhoto {
                    chat_id: 1,
                    message_id: 2,
                    photo_id: 3,
                    thumb_size: "y".into(),
                    file_size: WIRE as i64
                        + if case == "length" && lookups == 2 {
                            2
                        } else {
                            1
                        },
                    location: location::MediaLocation::Photo {
                        id: 3,
                        access_hash: if case == "identity" && lookups == 2 {
                            9
                        } else {
                            8
                        },
                        dc_id: 1,
                        file_reference: vec![1],
                        thumb_size: "y".into(),
                    },
                }))
            },
            || false,
            |_, off, limit| {
                offsets.push(off);
                assert_eq!(limit, WIRE);
                Ok(vec![
                    7;
                    if off == 0 {
                        WIRE
                    } else {
                        match case {
                            "short" => 0,
                            "long" => 2,
                            _ => 1,
                        }
                    }
                ])
            },
        );
        assert_eq!(offsets, [0, WIRE as u64]);
        assert_eq!(result.is_ok(), case == "success");
        if result.is_ok() {
            assert_eq!(fs::read(&dest).unwrap(), vec![7; WIRE + 1]);
            fs::remove_file(&dest).unwrap();
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    }
    fs::remove_dir(dir).unwrap();
}
