use super::*;
use serial_test::serial;

pub(super) fn set_test_cache_dir(dir: &tempfile::TempDir) {
    unsafe {
        std::env::set_var("GIT_AI_TEST_CACHE_DIR", dir.path());
    }
}

pub(super) fn clear_test_cache_dir() {
    unsafe {
        std::env::remove_var("GIT_AI_TEST_CACHE_DIR");
    }
}

#[test]
#[serial]
fn test_run_impl_with_url() {
    let temp_dir = tempfile::tempdir().unwrap();
    set_test_cache_dir(&temp_dir);

    let mock_url = |body: &str| format!("mock://{}", body);
    let current = env!("CARGO_PKG_VERSION");
    let test_checksum = "a".repeat(64); // Valid SHA256 length

    // Newer version available - should upgrade
    let action = run_impl_with_url(
        false,
        &mock_url(&format!(
            r#"{{"channels":{{"latest":{{"version":"v999.0.0","checksum":"{}"}},"next":{{"version":"v999.0.0-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::Latest,
        true,
    );
    assert_eq!(action, UpgradeAction::UpgradeAvailable);

    // Same version without --force - already latest
    let same_version_payload = format!(
        "{{\"channels\":{{\"latest\":{{\"version\":\"v{}\",\"checksum\":\"{}\"}},\"next\":{{\"version\":\"v{}-next-deadbeef\",\"checksum\":\"{}\"}}}}}}",
        current, test_checksum, current, test_checksum
    );
    let action = run_impl_with_url(
        false,
        &mock_url(&same_version_payload),
        UpdateChannel::Latest,
        true,
    );
    assert_eq!(action, UpgradeAction::AlreadyLatest);

    // Same version with --force - force reinstall
    let action = run_impl_with_url(
        true,
        &mock_url(&same_version_payload),
        UpdateChannel::Latest,
        true,
    );
    assert_eq!(action, UpgradeAction::ForceReinstall);

    // Older version without --force - running newer version
    let action = run_impl_with_url(
        false,
        &mock_url(&format!(
            r#"{{"channels":{{"latest":{{"version":"v1.0.9","checksum":"{}"}},"next":{{"version":"v1.0.9-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::Latest,
        true,
    );
    assert_eq!(action, UpgradeAction::RunningNewerVersion);

    // Older version with --force - force reinstall
    let action = run_impl_with_url(
        true,
        &mock_url(&format!(
            r#"{{"channels":{{"latest":{{"version":"v1.0.9","checksum":"{}"}},"next":{{"version":"v1.0.9-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::Latest,
        true,
    );
    assert_eq!(action, UpgradeAction::ForceReinstall);

    clear_test_cache_dir();
}

#[test]
#[serial]
fn test_run_impl_with_url_enterprise_channels() {
    let temp_dir = tempfile::tempdir().unwrap();
    set_test_cache_dir(&temp_dir);

    let mock_url = |body: &str| format!("mock://{}", body);
    let current = env!("CARGO_PKG_VERSION");
    let test_checksum = "a".repeat(64); // Valid SHA256 length

    // Newer version available - should upgrade
    let action = run_impl_with_url(
        false,
        &mock_url(&format!(
            r#"{{"channels":{{"enterprise-latest":{{"version":"v999.0.0","checksum":"{}"}},"enterprise-next":{{"version":"v999.0.0-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::EnterpriseLatest,
        true,
    );
    assert_eq!(action, UpgradeAction::UpgradeAvailable);

    // Same version without --force - already latest
    let same_version_payload = format!(
        "{{\"channels\":{{\"enterprise-latest\":{{\"version\":\"v{}\",\"checksum\":\"{}\"}},\"enterprise-next\":{{\"version\":\"v{}-next-deadbeef\",\"checksum\":\"{}\"}}}}}}",
        current, test_checksum, current, test_checksum
    );
    let action = run_impl_with_url(
        false,
        &mock_url(&same_version_payload),
        UpdateChannel::EnterpriseLatest,
        true,
    );
    assert_eq!(action, UpgradeAction::AlreadyLatest);

    // Same version with --force - force reinstall
    let action = run_impl_with_url(
        true,
        &mock_url(&same_version_payload),
        UpdateChannel::EnterpriseLatest,
        true,
    );
    assert_eq!(action, UpgradeAction::ForceReinstall);

    // Older version without --force - running newer version
    let action = run_impl_with_url(
        false,
        &mock_url(&format!(
            r#"{{"channels":{{"enterprise-latest":{{"version":"v1.0.9","checksum":"{}"}},"enterprise-next":{{"version":"v1.0.9-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::EnterpriseLatest,
        true,
    );
    assert_eq!(action, UpgradeAction::RunningNewerVersion);

    // Older version with --force - force reinstall
    let action = run_impl_with_url(
        true,
        &mock_url(&format!(
            r#"{{"channels":{{"enterprise-latest":{{"version":"v1.0.9","checksum":"{}"}},"enterprise-next":{{"version":"v1.0.9-next-deadbeef","checksum":"{}"}}}}}}"#,
            test_checksum, test_checksum
        )),
        UpdateChannel::EnterpriseLatest,
        true,
    );
    assert_eq!(action, UpgradeAction::ForceReinstall);

    clear_test_cache_dir();
}

#[test]
fn test_daemon_update_check_result_debug() {
    // Verify that DaemonUpdateCheckResult derives Debug and PartialEq correctly.
    assert_eq!(
        DaemonUpdateCheckResult::NoUpdate,
        DaemonUpdateCheckResult::NoUpdate
    );
    assert_eq!(
        DaemonUpdateCheckResult::UpdateReady,
        DaemonUpdateCheckResult::UpdateReady
    );
    assert_ne!(
        DaemonUpdateCheckResult::NoUpdate,
        DaemonUpdateCheckResult::UpdateReady
    );
}
