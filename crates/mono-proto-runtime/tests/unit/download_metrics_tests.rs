use super::*;
use crate::api_invoke::{wrap_init_connection_without_updates, wrap_without_updates};
use crate::rpc::encode_boxed_bytes;
use mono_proto::latest::api::*;

fn request(limit: i32) -> UploadGetFileRequest {
    UploadGetFileRequest {
        flags: 0,
        precise: None,
        cdn_supported: None,
        location: Box::new(InputFileLocation::InputDocumentFileLocation(
            InputDocumentFileLocationConstructor {
                id: 1,
                access_hash: 2,
                file_reference: vec![],
                thumb_size: String::new(),
            },
        )),
        offset: 0,
        limit,
    }
}

#[test]
fn origin_payload_scope_tracks_lanes_retries_cancellation_and_recording_epochs() {
    const ISOLATED: &str = "MONO_DOWNLOAD_METRICS_ISOLATED";
    if std::env::var_os(ISOLATED).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "download_metrics::tests::origin_payload_scope_tracks_lanes_retries_cancellation_and_recording_epochs"])
            .env(ISOLATED, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    crate::perf::set_enabled(false);
    {
        let _scope = scope();
        assert!(current().is_none());
        Attempt::new().sent(1, &encode_boxed_bytes(&request(128)).unwrap());
    }
    assert!(!crate::perf::snapshot_json(true).contains("peak_requested_payload_bytes"));
    crate::perf::set_enabled(true);
    {
        let _scope = scope();
        let measurement = current().unwrap();
        let raw = encode_boxed_bytes(&request(128)).unwrap();
        let wrapped = encode_boxed_bytes(&wrap_without_updates(request(256))).unwrap();
        let initialized =
            encode_boxed_bytes(&wrap_init_connection_without_updates(1, request(512))).unwrap();
        assert_eq!(requested_bytes(&raw), Some(128));
        assert_eq!(requested_bytes(&wrapped), Some(256));
        assert_eq!(requested_bytes(&initialized), Some(512));
        for body in [
            encode_boxed_bytes(&UploadGetCdnFileRequest {
                file_token: vec![],
                offset: 0,
                limit: 512,
            })
            .unwrap(),
            encode_boxed_bytes(&UploadSaveFilePartRequest {
                file_id: 1,
                file_part: 0,
                bytes: vec![0; 512],
            })
            .unwrap(),
            encode_boxed_bytes(&HelpGetConfigRequest {}).unwrap(),
            encode_boxed_bytes(&request(0)).unwrap(),
            encode_boxed_bytes(&request(-1)).unwrap(),
            raw[..raw.len() - 1].to_vec(),
            [raw.clone(), vec![0; 4]].concat(),
        ] {
            assert_eq!(requested_bytes(&body), None);
        }
        let mut first = Attempt::new();
        first.sent(1, &raw);
        first.sent(1, &raw);
        first.completed(999);
        assert_eq!(measurement.totals.lock().current, 128);
        std::thread::scope(|threads| {
            threads
                .spawn(|| {
                    let _binding = bind(Some(measurement.clone()));
                    let _nested = scope();
                    let mut second = Attempt::new();
                    // The same message id on another lane is independently outstanding.
                    second.sent(1, &wrapped);
                    assert_eq!(measurement.totals.lock().current, 384);
                    second.resent(1, 5);
                    second.sent(5, &wrapped);
                    second.completed(1);
                    assert_eq!(measurement.totals.lock().current, 384);
                    second.completed(5);
                    second.completed(5);
                    second.sent(6, &initialized);
                    assert_eq!(measurement.totals.lock().current, 640);
                    // Dropping an attempt releases unresolved requests on failure/cancel.
                })
                .join()
                .unwrap();
        });
        assert_eq!(measurement.totals.lock().current, 128);
        drop(first);
        assert_eq!(measurement.totals.lock().current, 0);
        let mut retry = Attempt::new();
        retry.sent(1, &initialized);
        assert_eq!(measurement.totals.lock().current, 512);
        drop(retry);
        assert_eq!(measurement.totals.lock().peak, 640);
        assert!(!crate::perf::snapshot_json(false).contains("peak_requested_payload_bytes"));
    }
    let snapshot: serde_json::Value =
        serde_json::from_str(&crate::perf::snapshot_json(true)).unwrap();
    let op = &snapshot["ops"][0];
    assert_eq!(op["op"], "media.origin.peak_requested_payload_bytes");
    assert_eq!(op["count"], 1);
    assert_eq!(op["max_us"], 640);
    assert_eq!(op["samples"][0]["us"], 640);
    {
        let _scope = scope();
        Attempt::new().sent(1, &encode_boxed_bytes(&request(128)).unwrap());
        crate::perf::set_enabled(false);
        crate::perf::set_enabled(true);
        Attempt::new().sent(2, &encode_boxed_bytes(&request(512)).unwrap());
    }
    assert!(!crate::perf::snapshot_json(true).contains("peak_requested_payload_bytes"));
    {
        let _scope = scope();
        Attempt::new().sent(1, &encode_boxed_bytes(&HelpGetConfigRequest {}).unwrap());
    }
    assert!(!crate::perf::snapshot_json(true).contains("peak_requested_payload_bytes"));
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|threads| {
        let workers: Vec<_> = [128, 256]
            .into_iter()
            .map(|limit| {
                let barrier = &barrier;
                threads.spawn(move || {
                    let _scope = scope();
                    let mut attempt = Attempt::new();
                    attempt.sent(1, &encode_boxed_bytes(&request(limit)).unwrap());
                    barrier.wait();
                    assert_eq!(current().unwrap().totals.lock().current, limit as u64);
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
    });
    let snapshot: serde_json::Value =
        serde_json::from_str(&crate::perf::snapshot_json(true)).unwrap();
    let op = &snapshot["ops"][0];
    assert_eq!(op["count"], 2);
    let mut peaks: Vec<_> = op["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sample| sample["us"].as_u64().unwrap())
        .collect();
    peaks.sort_unstable();
    assert_eq!(peaks, [128, 256]);
    crate::perf::set_enabled(false);
}
