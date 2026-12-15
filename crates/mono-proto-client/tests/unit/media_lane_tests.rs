use super::*;
use mono_proto_runtime::{request_control, scheduler::RequestClass, transfer_policy};
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn compact_playing_ranges_never_lease_a_second_lane() {
    let policy = std::sync::Arc::new(transfer_policy::TransferPolicy::stock());
    policy.assign_media_lanes(2);
    let _policy = transfer_policy::bind(policy.clone());
    let _profile = media::bind_download_profile(media::DownloadProfile::Playing);

    for width in [1, 8] {
        policy.assign_pipeline_parts(width);
        assert_eq!(media::download_in_flight(), width);
        for offset in (0..4).map(|part| part * i64::from(media::FAST_CHUNK)) {
            assert!(!should_open_second_media_lane(&policy, 1, Some(offset)));
        }
        assert_eq!(should_open_second_media_lane(&policy, 1, None), width > 1);
    }
}

#[test]
fn independent_ranges_share_bounded_lanes_and_cancel_while_waiting_for_admission() {
    let path = std::env::temp_dir().join(format!("mono-playing-admission-{}", std::process::id()));
    let handle =
        crate::construct::create_client(1, "test".into(), path.to_string_lossy().into_owned());
    let client = get_client(handle).unwrap();
    client.policy.assign_media_lanes(2);
    client.policy.assign_pipeline_parts(1);
    let class = RequestClass::InteractiveMedia;
    let wait = Duration::from_secs(3);

    std::thread::scope(|scope| {
        let (started, ready) = mpsc::channel();
        let (cancelled, stopped) = mpsc::channel();
        let mut releases = Vec::new();
        let ids: Vec<_> = (0..4).map(|_| request_control::create()).collect();
        for (part, &id) in ids.iter().enumerate() {
            let (release, hold) = mpsc::channel();
            releases.push(release);
            let (client, started, cancelled) = (&client, started.clone(), cancelled.clone());
            scope.spawn(move || {
                request_control::with_shared_binding(id, || {
                    scheduler::with_class(class, || {
                        let _policy = transfer_policy::bind(client.policy.clone());
                        let _playing =
                            media::bind_download_profile(media::DownloadProfile::Playing);
                        let Ok(_permit) = client.policy.admit_download(1, true) else {
                            cancelled.send(part).unwrap();
                            return;
                        };
                        let _lane = lock_media_lane(client).unwrap();
                        let offset = part as i64 * i64::from(media::FAST_CHUNK);
                        assert_eq!(media::download_in_flight(), 1);
                        assert!(!should_open_second_media_lane(
                            &client.policy,
                            1,
                            Some(offset)
                        ));
                        started.send(part).unwrap();
                        let _ = hold.recv();
                    });
                });
            });
        }

        let first = ready.recv_timeout(wait).unwrap();
        let second = ready.recv_timeout(wait).unwrap();
        assert_ne!(first, second);
        // Both large permits are held by separate range RPCs. Cancelling a queued one
        // cannot interrupt either owner or consume the permit that the other waiter needs.
        let pending: Vec<_> = (0..4)
            .filter(|&part| part != first && part != second)
            .collect();
        request_control::cancel(ids[pending[0]]);
        assert_eq!(stopped.recv_timeout(wait).unwrap(), pending[0]);
        assert!(ready.try_recv().is_err());

        releases[first].send(()).unwrap();
        assert_eq!(ready.recv_timeout(wait).unwrap(), pending[1]);
        releases[second].send(()).unwrap();
        releases[pending[1]].send(()).unwrap();
        for id in ids {
            request_control::release(id);
        }
    });

    drop(client);
    crate::registry::destroy_client(handle);
    let _ = std::fs::remove_file(path);
}

#[test]
fn a_foreground_primary_waiter_keeps_the_free_lane_from_an_optional_second_lease() {
    let path = std::env::temp_dir().join(format!("mono-playing-foreground-{}", std::process::id()));
    let handle =
        crate::construct::create_client(1, "test".into(), path.to_string_lossy().into_owned());
    let client = get_client(handle).unwrap();
    client.policy.assign_media_lanes(2);
    let class = RequestClass::InteractiveMedia;

    scheduler::with_class(class, || {
        let _policy = transfer_policy::bind(client.policy.clone());
        let first = lock_media_lane(&client).unwrap();
        let foreground = client.media_gate.enqueue(class).unwrap();
        assert!(try_lock_second_media_lane(&client).is_none());
        drop(foreground);
        let second = try_lock_second_media_lane(&client).expect("the other lane is free");
        drop(second);
        let foreground = lock_media_lane(&client).expect("foreground can use the other lane");
        drop((foreground, first));
    });

    drop(client);
    crate::registry::destroy_client(handle);
    let _ = std::fs::remove_file(path);
}
