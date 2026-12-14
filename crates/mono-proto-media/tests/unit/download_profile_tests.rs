use super::*;

#[test]
fn configured_windows_honor_app_pipeline_and_keep_background_small() {
    use crate::transfer_policy::{TransferPolicy, bind};
    use std::sync::Arc;

    let policy = Arc::new(TransferPolicy::stock());
    let _policy = bind(policy.clone());
    for chunk in [256 * 1024, 512 * 1024] {
        policy.assign_chunk_size(chunk);
        policy.assign_pipeline_parts(8);
        for (profile, bytes) in [
            (DownloadProfile::Visible, 4 * 1024 * 1024),
            (DownloadProfile::Ordinary, 1024 * 1024),
            (DownloadProfile::Background, 512 * 1024),
            (DownloadProfile::Thumb, 128 * 1024),
        ] {
            let window = configured_download_window(profile);
            assert_eq!(window.chunk as usize * window.in_flight, bytes);
        }
    }
}

#[test]
fn nested_profile_and_temporary_chunk_restore_the_previous_window() {
    assert!(bound_download_window().is_none());
    let outer = bind_download_profile(DownloadProfile::Ordinary);
    let original = bound_download_window().unwrap();
    assert_eq!(forced_chunk(), original.chunk);
    {
        let _inner = bind_download_profile(DownloadProfile::User);
        let inner = bound_download_window().unwrap();
        assert_eq!(forced_chunk(), inner.chunk);
        {
            let _restore = preserve_download_window();
            set_forced_chunk(17);
        }
        assert_eq!(forced_chunk(), inner.chunk);
    }
    assert_eq!(bound_download_window(), Some(original));
    assert_eq!(forced_chunk(), original.chunk);
    drop(outer);
    assert!(bound_download_window().is_none());
    assert_eq!(forced_chunk(), 0);
}
