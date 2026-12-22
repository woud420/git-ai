use super::*;

#[test]
fn test_is_newer_version() {
    assert!(!is_newer_version("1.0.0", "1.0.0"));
    assert!(!is_newer_version("1.0.10", "1.0.10"));

    assert!(is_newer_version("1.0.1", "1.0.0"));
    assert!(is_newer_version("1.0.11", "1.0.10"));
    assert!(!is_newer_version("1.0.0", "1.0.1"));
    assert!(!is_newer_version("1.0.10", "1.0.11"));

    assert!(is_newer_version("1.1.0", "1.0.0"));
    assert!(!is_newer_version("1.0.0", "1.1.0"));

    assert!(is_newer_version("2.0.0", "1.0.0"));
    assert!(is_newer_version("2.0.0", "1.9.9"));
    assert!(!is_newer_version("1.9.9", "2.0.0"));

    assert!(is_newer_version("1.0.0.1", "1.0.0"));
    assert!(!is_newer_version("1.0.0", "1.0.0.1"));

    assert!(is_newer_version("1.10.0", "1.9.0"));
    assert!(is_newer_version("1.0.100", "1.0.99"));
    assert!(is_newer_version("100.200.300", "100.200.299"));
}

#[test]
fn test_semver_from_tag_strips_prefix_and_suffix() {
    assert_eq!(semver_from_tag("v1.2.3"), "1.2.3");
    assert_eq!(semver_from_tag("1.2.3"), "1.2.3");
    assert_eq!(semver_from_tag("v1.2.3-next-abc"), "1.2.3");
    assert_eq!(semver_from_tag("enterprise-v1.2.3"), "1.2.3");
    assert_eq!(semver_from_tag("enterprise-v1.2.3-next-abc"), "1.2.3");
}

#[test]
fn test_determine_action_force() {
    let release = ChannelRelease {
        tag: "v1.0.0".to_string(),
        semver: "1.0.0".to_string(),
        checksum: "abc".to_string(),
    };
    let action = determine_action(true, &release, "1.0.0");
    assert_eq!(action, UpgradeAction::ForceReinstall);
}

#[test]
fn test_determine_action_already_latest() {
    let release = ChannelRelease {
        tag: "v1.0.0".to_string(),
        semver: "1.0.0".to_string(),
        checksum: "abc".to_string(),
    };
    let action = determine_action(false, &release, "1.0.0");
    assert_eq!(action, UpgradeAction::AlreadyLatest);
}

#[test]
fn test_determine_action_upgrade_available() {
    let release = ChannelRelease {
        tag: "v2.0.0".to_string(),
        semver: "2.0.0".to_string(),
        checksum: "abc".to_string(),
    };
    let action = determine_action(false, &release, "1.0.0");
    assert_eq!(action, UpgradeAction::UpgradeAvailable);
}

#[test]
fn test_determine_action_running_newer() {
    let release = ChannelRelease {
        tag: "v1.0.0".to_string(),
        semver: "1.0.0".to_string(),
        checksum: "abc".to_string(),
    };
    let action = determine_action(false, &release, "2.0.0");
    assert_eq!(action, UpgradeAction::RunningNewerVersion);
}

#[test]
fn test_upgrade_action_to_string() {
    assert_eq!(
        UpgradeAction::UpgradeAvailable.to_string(),
        "upgrade_available"
    );
    assert_eq!(UpgradeAction::AlreadyLatest.to_string(), "already_latest");
    assert_eq!(
        UpgradeAction::RunningNewerVersion.to_string(),
        "running_newer_version"
    );
    assert_eq!(UpgradeAction::ForceReinstall.to_string(), "force_reinstall");
}

#[test]
fn test_semver_from_tag_enterprise_prefix() {
    assert_eq!(semver_from_tag("enterprise-v1.2.3"), "1.2.3");
    assert_eq!(semver_from_tag("enterprise-1.2.3"), "1.2.3");
}

#[test]
fn test_semver_from_tag_with_build_metadata() {
    assert_eq!(semver_from_tag("v1.2.3+build123"), "1.2.3");
    assert_eq!(semver_from_tag("1.2.3+build123"), "1.2.3");
}

#[test]
fn test_semver_from_tag_empty() {
    assert_eq!(semver_from_tag(""), "");
    assert_eq!(semver_from_tag("v"), "");
    assert_eq!(semver_from_tag("enterprise-v"), "");
}

#[test]
fn test_is_newer_version_major() {
    assert!(is_newer_version("2.0.0", "1.9.9"));
    assert!(!is_newer_version("1.9.9", "2.0.0"));
}

#[test]
fn test_is_newer_version_minor() {
    assert!(is_newer_version("1.2.0", "1.1.9"));
    assert!(!is_newer_version("1.1.9", "1.2.0"));
}

#[test]
fn test_is_newer_version_patch() {
    assert!(is_newer_version("1.0.1", "1.0.0"));
    assert!(!is_newer_version("1.0.0", "1.0.1"));
}

#[test]
fn test_is_newer_version_empty_parts() {
    assert!(is_newer_version("1", "0.9.9"));
    assert!(!is_newer_version("0.9.9", "1"));
}

#[test]
fn test_is_newer_version_equal() {
    assert!(!is_newer_version("1.0.0", "1.0.0"));
    assert!(!is_newer_version("2.5.10", "2.5.10"));
}

#[test]
fn test_release_from_response_missing_channel() {
    let releases = ReleasesResponse {
        channels: HashMap::new(),
    };
    let result = release_from_response(releases, UpdateChannel::Latest);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not found"));
}

#[test]
fn test_release_from_response_empty_tag() {
    let mut channels = HashMap::new();
    channels.insert(
        "latest".to_string(),
        ChannelInfo {
            version: "".to_string(),
            checksum: "abc123".to_string(),
        },
    );
    let releases = ReleasesResponse { channels };
    let result = release_from_response(releases, UpdateChannel::Latest);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not found"));
}

#[test]
fn test_release_from_response_empty_checksum() {
    let mut channels = HashMap::new();
    channels.insert(
        "latest".to_string(),
        ChannelInfo {
            version: "v1.0.0".to_string(),
            checksum: "".to_string(),
        },
    );
    let releases = ReleasesResponse { channels };
    let result = release_from_response(releases, UpdateChannel::Latest);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Checksum"));
}

#[test]
fn test_release_from_response_invalid_semver() {
    let mut channels = HashMap::new();
    channels.insert(
        "latest".to_string(),
        ChannelInfo {
            version: "v-invalid-version".to_string(),
            checksum: "abc123".to_string(),
        },
    );
    let releases = ReleasesResponse { channels };
    let result = release_from_response(releases, UpdateChannel::Latest);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("semver"));
}

#[test]
fn test_release_from_response_success() {
    let mut channels = HashMap::new();
    channels.insert(
        "latest".to_string(),
        ChannelInfo {
            version: "v1.2.3".to_string(),
            checksum: "abc123def456".to_string(),
        },
    );
    let releases = ReleasesResponse { channels };
    let result = release_from_response(releases, UpdateChannel::Latest);
    assert!(result.is_ok());
    let release = result.unwrap();
    assert_eq!(release.tag, "v1.2.3");
    assert_eq!(release.semver, "1.2.3");
    assert_eq!(release.checksum, "abc123def456");
}
