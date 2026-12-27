use std::{fs, path::Path};

const SETUP: &str = "uses: ./.github/actions/setup-rust";

#[test]
fn callers_preserve_toolchain_selection() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (relative, expected) in [
        (
            "actions/setup-performance-benchmarks/action.yml",
            vec!["stable"],
        ),
        ("workflows/coverage.yml", vec!["msrv"]),
        ("workflows/e2e-tests.yml", vec!["stable"]),
        ("workflows/git-core-compat.yml", vec!["stable"]),
        ("workflows/github-integration-tests.yml", vec!["stable"]),
        (
            "workflows/install-scripts-local.yml",
            vec!["stable", "stable"],
        ),
        ("workflows/lint-format.yml", vec!["msrv", "msrv", "msrv"]),
        (
            "workflows/nightly-agent-integration.yml",
            vec!["msrv", "msrv"],
        ),
        ("workflows/release.yml", vec!["msrv", "msrv", "stable"]),
        ("workflows/test.yml", vec!["stable", "stable"]),
    ] {
        let contents = fs::read_to_string(root.join(".github").join(relative)).unwrap();
        assert!(
            !contents.contains("uses: dtolnay/rust-toolchain@"),
            "{relative}"
        );
        assert_eq!(
            contents.matches(SETUP).count(),
            expected.len(),
            "{relative}"
        );
        let actual: Vec<_> = contents
            .lines()
            .filter_map(|line| line.trim().strip_prefix("toolchain:").map(str::trim))
            .collect();
        assert_eq!(actual, expected, "{relative}");
    }
}

#[test]
fn setup_forwards_inputs_and_owns_the_installer_pin() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let action = fs::read_to_string(root.join(".github/actions/setup-rust/action.yml")).unwrap();
    let pin = action
        .lines()
        .find_map(|line| line.trim().strip_prefix("- uses: dtolnay/rust-toolchain@"))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap();
    assert_eq!(pin.len(), 40);
    assert!(pin.bytes().all(|byte| byte.is_ascii_hexdigit()));
    for mapping in [
        "TOOLCHAIN_POLICY: ${{ inputs.toolchain }}",
        "toolchain: ${{ steps.resolve.outputs.toolchain }}",
        "components: ${{ inputs.components }}",
        "targets: ${{ inputs.targets }}",
    ] {
        assert!(action.contains(mapping), "missing {mapping}");
    }
}

#[test]
fn filtered_workflows_watch_shared_setup() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for (workflow, count) in [
        ("lint-format", 1),
        ("test", 1),
        ("git-core-compat", 2),
        ("install-scripts-local", 1),
    ] {
        let contents =
            fs::read_to_string(root.join(format!(".github/workflows/{workflow}.yml"))).unwrap();
        if matches!(workflow, "lint-format" | "test") {
            // Only push has a trigger filter. Pull requests decide after checkout.
            let selector = fs::read_to_string(root.join("scripts/ci/pr_paths.py")).unwrap();
            assert!(selector.contains("\".github/actions/setup-rust/\""));
            assert!(contents.contains("python3 scripts/ci/pr_paths.py"));
            assert!(
                contents
                    .replace("\r\n", "\n")
                    .contains("\n  pull_request:\n  push:\n")
            );
        }
        assert_eq!(
            contents.matches("'.github/actions/setup-rust/**'").count(),
            count,
            "{workflow}"
        );
    }
    let benchmarks =
        fs::read_to_string(root.join(".github/workflows/performance-benchmarks.yml")).unwrap();
    assert!(benchmarks.contains("'.github/actions/**'"));
}
