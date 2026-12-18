use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::TraceNormalizer;
use super::is_submodule_child;
use super::tests_lifecycle::{MockBackend, atexit_payload};
use crate::model::domain::NormalizedCommand;

const ROOT: &str = "20261217T000000.000000Z-Hdeadbeef-P00020000";
const HELPER: &str =
    "20261217T000000.000000Z-Hdeadbeef-P00020000/20261217T000000.000001Z-Hdeadbeef-P00020001";
const CHILD: &str = "20261217T000000.000000Z-Hdeadbeef-P00020000/20261217T000000.000001Z-Hdeadbeef-P00020001/20261217T000000.000002Z-Hdeadbeef-P00020002";
const GRANDCHILD: &str = "20261217T000000.000000Z-Hdeadbeef-P00020000/20261217T000000.000001Z-Hdeadbeef-P00020001/20261217T000000.000002Z-Hdeadbeef-P00020002/20261217T000000.000003Z-Hdeadbeef-P00020003";

fn superproject_and_submodule() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let temp = tempfile::tempdir().expect("create tempdir");
    let superproject = temp.path().join("super");
    let sub = superproject.join("sub");
    crate::operations::git::test_utils::seed_valid_git_dir(&superproject.join(".git"));
    crate::operations::git::test_utils::seed_valid_git_dir(&sub.join(".git"));
    (temp, superproject, sub)
}

fn start(sid: &str, ts: u64, argv: &[&str]) -> serde_json::Value {
    serde_json::json!({"event": "start", "sid": sid, "ts": ts, "argv": argv})
}

fn def_repo(sid: &str, ts: u64, worktree: &Path) -> serde_json::Value {
    serde_json::json!({"event": "def_repo", "sid": sid, "ts": ts, "repo": 1, "worktree": worktree})
}

fn cmd_name(sid: &str, ts: u64, name: &str) -> serde_json::Value {
    serde_json::json!({"event": "cmd_name", "sid": sid, "ts": ts, "name": name})
}

/// Frames of `git submodule foreach 'git commit -m msg'`, root frames first.
/// The commit runs a detached `git maintenance` that outlives it.
fn foreach_commit_frames(superproject: &Path, sub: &Path) -> Vec<serde_json::Value> {
    vec![
        start(
            ROOT,
            1,
            &["git", "submodule", "foreach", "git commit -m msg"],
        ),
        cmd_name(ROOT, 2, "_run_dashed_"),
        start(HELPER, 3, &["git", "submodule--helper", "foreach"]),
        def_repo(HELPER, 4, superproject),
        cmd_name(HELPER, 5, "submodule--helper"),
        start(CHILD, 6, &["git", "commit", "-m", "msg"]),
        def_repo(CHILD, 7, sub),
        cmd_name(CHILD, 8, "commit"),
        start(GRANDCHILD, 9, &["git", "maintenance", "run", "--auto"]),
        def_repo(GRANDCHILD, 10, sub),
        cmd_name(GRANDCHILD, 11, "maintenance"),
        atexit_payload(CHILD, 12),
        atexit_payload(GRANDCHILD, 13),
        atexit_payload(HELPER, 14),
    ]
}

fn ingest(
    normalizer: &mut TraceNormalizer<MockBackend>,
    frames: &[serde_json::Value],
) -> Vec<NormalizedCommand> {
    frames
        .iter()
        .filter_map(|frame| normalizer.ingest_payload(frame).unwrap())
        .collect()
}

#[test]
fn submodule_child_commit_is_normalized_in_its_own_repository() {
    let (_temp, superproject, sub) = superproject_and_submodule();
    let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));

    let children = ingest(&mut normalizer, &foreach_commit_frames(&superproject, &sub));
    let root = ingest(&mut normalizer, &[atexit_payload(ROOT, 15)]);

    let [child] = children.as_slice() else {
        panic!("expected one child command, got {children:?}");
    };
    assert_eq!(child.root_sid, CHILD);
    assert!(is_submodule_child(child));
    assert_eq!(child.primary_command.as_deref(), Some("commit"));
    assert_eq!(child.raw_argv, ["git", "commit", "-m", "msg"]);
    assert_eq!(child.worktree.as_deref(), Some(sub.as_path()));
    assert_eq!(child.started_at_ns, 6);
    assert_eq!(child.observed_child_commands, ["maintenance"]);

    let [root] = root.as_slice() else {
        panic!("expected the root command, got {root:?}");
    };
    assert!(!is_submodule_child(root));
    assert_eq!(root.worktree.as_deref(), Some(superproject.as_path()));
    assert_eq!(root.observed_child_commands, ["submodule--helper"]);
    assert!(normalizer.state().submodule_children.is_empty());
}

#[test]
fn other_roots_keep_their_children() {
    let (_temp, superproject, sub) = superproject_and_submodule();
    let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));
    let mut frames = foreach_commit_frames(&superproject, &sub);
    frames[0] = start(ROOT, 1, &["git", "pull", "--recurse-submodules"]);
    frames[1] = cmd_name(ROOT, 2, "pull");
    frames.push(atexit_payload(ROOT, 15));

    let commands = ingest(&mut normalizer, &frames);

    let [root] = commands.as_slice() else {
        panic!("expected only the root command, got {commands:?}");
    };
    assert_eq!(root.root_sid, ROOT);
    assert!(
        root.observed_child_commands
            .iter()
            .any(|name| name == "commit")
    );
}

#[test]
fn unfinished_submodule_child_is_dropped_with_its_root() {
    let (_temp, superproject, sub) = superproject_and_submodule();
    let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));
    let frames = foreach_commit_frames(&superproject, &sub);
    // The commit's atexit never arrives before the root's.
    let unfinished = frames
        .iter()
        .filter(|frame| frame != &&atexit_payload(CHILD, 12))
        .cloned()
        .collect::<Vec<_>>();

    let commands = ingest(&mut normalizer, &unfinished);
    let root = ingest(&mut normalizer, &[atexit_payload(ROOT, 15)]);
    let late = ingest(&mut normalizer, &[atexit_payload(CHILD, 16)]);

    assert!(commands.is_empty());
    assert_eq!(root.len(), 1);
    assert!(late.is_empty());
    assert!(normalizer.state().pending.is_empty());
    assert!(normalizer.state().submodule_children.is_empty());
}
