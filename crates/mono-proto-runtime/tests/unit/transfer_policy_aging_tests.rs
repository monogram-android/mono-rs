use super::*;

#[test]
fn aging_preserves_fifo_and_never_overtakes_writes() {
    let start = std::time::Instant::now();
    let waiter = DownloadWaiter {
        ticket: 7,
        priority: 4,
        dc: 2,
        large: false,
        queued_at: start,
    };
    assert_eq!(
        waiter.order_at(start + std::time::Duration::from_secs(4)),
        (4, 7)
    );
    assert_eq!(
        waiter.order_at(start + std::time::Duration::from_secs(5)),
        (3, 7)
    );
    assert_eq!(
        waiter.order_at(start + std::time::Duration::from_secs(100)),
        (1, 7)
    );
}

#[test]
fn large_admission_honors_the_client_tier_lane_count_and_server_limit() {
    use crate::request_control;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    for (premium, lanes, server_limit, expected, extra_dc, extra_large) in [
        (false, 4, 4, 2, 2, true),
        (true, 4, 4, 4, 2, true),
        (true, 4, 8, 4, 3, false),
        (true, 4, 3, 3, 2, true),
        (true, 3, 4, 3, 2, true),
        (false, 1, 4, 1, 2, true),
    ] {
        let policy = Arc::new(TransferPolicy::stock());
        policy.assign_media_lanes(lanes);
        policy.premium.store(premium, Ordering::Relaxed);
        policy.queue_limits.lock().1 = server_limit;

        // Bound the entire test so a regression admitting fewer permits fails promptly.
        let id = request_control::create();
        let (outcome, result) = mpsc::channel();
        let (advance, next) = mpsc::channel();
        let worker_policy = policy.clone();
        let worker = std::thread::spawn(move || {
            request_control::with_shared_binding(id, || {
                let held = (0..expected)
                    .map(|_| worker_policy.admit_download(2, true))
                    .collect::<Result<Vec<_>, _>>();
                outcome.send(held.is_ok()).unwrap();
                let Ok(_held) = held else { return };
                if next.recv().is_ok() {
                    outcome
                        .send(worker_policy.admit_download(extra_dc, extra_large).is_ok())
                        .unwrap();
                }
            });
        });

        let timeout = Duration::from_secs(2);
        let reached_limit = result.recv_timeout(timeout);
        let queued = if reached_limit == Ok(true) {
            advance.send(()).unwrap();
            let deadline = Instant::now() + timeout;
            loop {
                if !policy.downloads.lock().waiters.is_empty() {
                    break true;
                }
                if Instant::now() >= deadline || result.try_recv().is_ok() {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        } else {
            false
        };
        request_control::cancel(id);
        drop(advance);
        worker.join().unwrap();
        request_control::release(id);
        assert_eq!(
            reached_limit,
            Ok(true),
            "allowed {expected} for {premium}/{lanes}/{server_limit}"
        );
        assert!(queued, "an extra large download bypassed the cap");
        assert_eq!(result.try_recv(), Ok(false));
        assert!(policy.downloads.lock().waiters.is_empty());
        let _released = policy.admit_download(2, true).unwrap();
    }
}
