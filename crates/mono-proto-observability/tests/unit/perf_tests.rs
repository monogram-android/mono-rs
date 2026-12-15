use super::*;

/// One body: the recorder is process-global, so parallel tests would race.
#[test]
fn records_windows_bounded_samples_and_noops_when_disabled() {
    set_enabled(false);
    span("off").with(|| ());
    count("off");
    gauge("off", 123);
    let disabled: serde_json::Value = serde_json::from_str(&snapshot_json(true)).expect("json");
    assert_eq!(disabled["gauges"], serde_json::json!([]));
    assert_eq!(disabled["ops"], serde_json::json!([]));

    set_enabled(true);
    let first_epoch = recording_epoch().expect("enabled epoch");
    set_enabled(true);
    assert_eq!(recording_epoch(), Some(first_epoch));
    set_enabled(false);
    assert_eq!(recording_epoch(), None);
    set_enabled(true);
    assert_ne!(recording_epoch(), Some(first_epoch));
    record_for_epoch(first_epoch, "stale", 5);
    record_aggregate_for_epoch(first_epoch, "stale_aggregate", 5);
    count_for_epoch(first_epoch, "stale_counter");
    assert!(!snapshot_json(false).contains("stale"));
    let epoch = recording_epoch().unwrap();
    record_aggregate_for_epoch(epoch, "aggregate", 10);
    record_aggregate_for_epoch(epoch, "aggregate", 30);
    count_for_epoch(epoch, "outcome");
    span("unit").with(|| std::thread::sleep(std::time::Duration::from_millis(1)));
    count("fallback");
    count("fallback");
    for _ in 0..MAX_SAMPLES + 10 {
        span("unit").with(|| ());
    }
    let snapshot = snapshot_json(true);
    let parsed: serde_json::Value = serde_json::from_str(&snapshot).expect("json");
    let ops = parsed["ops"].as_array().expect("ops");
    assert!(ops.contains(&serde_json::json!({
        "op": "aggregate", "count": 2, "sum_us": 40, "max_us": 30, "samples": []
    })));
    assert!(
        parsed["counters"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!(["outcome", 1]))
    );
    let unit = ops
        .iter()
        .find(|entry| entry["op"] == "unit")
        .unwrap_or_else(|| panic!("unit span missing: {snapshot}"));
    assert_eq!(unit["count"].as_u64(), Some(MAX_SAMPLES as u64 + 11));
    let samples = unit["samples"].as_array().expect("samples");
    assert!(samples.len() <= MAX_SAMPLES, "{snapshot}");
    assert!(unit["max_us"].as_u64().unwrap_or(0) >= 1000, "{snapshot}");
    let fallback = parsed["counters"]
        .as_array()
        .expect("counters")
        .iter()
        .find(|entry| entry[0] == "fallback")
        .unwrap_or_else(|| panic!("counter missing: {snapshot}"));
    assert!(fallback[1].as_u64().unwrap_or(0) >= 2, "{snapshot}");

    let emptied = snapshot_json(true);
    assert!(!emptied.contains("\"op\":\"unit\""), "{emptied}");
    span("kept").with(|| ());
    gauge("session_save.bytes", 100);
    gauge("session_save.bytes", 120);
    for reset in [false, true] {
        let json = snapshot_json(reset);
        let snapshot: serde_json::Value = serde_json::from_str(&json).expect("json");
        assert!(json.contains("\"op\":\"kept\""), "{json}");
        assert_eq!(
            snapshot["gauges"],
            serde_json::json!([["session_save.bytes", 120]])
        );
    }
    let cleared: serde_json::Value = serde_json::from_str(&snapshot_json(false)).expect("json");
    assert_eq!(cleared["gauges"], serde_json::json!([]));
    set_enabled(false);
}
