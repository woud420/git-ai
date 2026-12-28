use crate::repos::test_repo::{RawGitCommand, TestRepo};
use git_ai::operations::daemon::DaemonConfig;
use std::fs;
use std::os::unix::fs::PermissionsExt;

const ORIGINAL: &str = "base\nfirst AI\nsecond AI\n";
const EDITED: &str = "base\nfirst AI\nexternal\n";

fn fixture() -> TestRepo {
    let repo = TestRepo::new();
    fs::write(repo.path().join("f"), "base\n").unwrap();
    repo.stage_all_and_commit("base").unwrap();
    fs::write(repo.path().join("f"), ORIGINAL).unwrap();
    fs::write(repo.path().join("other"), "other AI\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai"]).unwrap();
    repo.sync_daemon();
    repo
}

fn tool(repo: &TestRepo, mode: &str, flag: &str) -> Result<(), i32> {
    let tmp = tempfile::tempdir().unwrap();
    let tool = tmp.path().join("diff-fixture");
    fs::write(
        &tool,
        r#"#!/bin/sh
set -eu
test -d "$1"
test -d "$2"
test -f "$2/f"
test ! -e "$2/other"
case "$LINKS" in
  --symlinks) test -L "$2/f";;
  --no-symlinks) test ! -L "$2/f";;
esac
case "$MODE" in
  noop) exit 0;;
  edit|concurrent|fail|high) printf 'base\nfirst AI\nexternal\n' > "$2/f";;
esac
case "$MODE" in
  concurrent) printf 'base\nfirst AI\nconcurrent\n' > "$ORIGINAL/f";;
  fail) exit 7;;
  high) exit 255;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
    let before = repo.daemon_total_completion_count();
    let output = RawGitCommand::with_git_c(
        repo.path(),
        &[
            "difftool",
            "--dir-diff",
            flag,
            &format!("--extcmd={}", tool.display()),
            "HEAD",
            "--",
            "f",
        ],
    )
    .env("MODE", mode)
    .env("LINKS", flag)
    .env("ORIGINAL", repo.path())
    .env("TMPDIR", tmp.path())
    .env("GIT_TRACE2_EVENT", target)
    .env("GIT_TRACE2_EVENT_NESTING", "1")
    .output()
    .unwrap();
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    repo.sync_daemon_force();
    match output.status.code().unwrap() {
        0 => Ok(()),
        code => Err(code),
    }
}

fn check(repo: &TestRepo, expected: &str, lines: &[u32]) {
    assert_eq!(fs::read_to_string(repo.path().join("f")).unwrap(), expected);
    repo.git(&["add", "f", "other"]).unwrap();
    let commit = repo.commit("publish").unwrap();
    let ranges = |name: &str| {
        let mut result = commit
            .authorship_log
            .attestations
            .iter()
            .filter(|file| file.file_path == name)
            .flat_map(|file| &file.entries)
            .flat_map(|entry| &entry.line_ranges)
            .flat_map(|range| range.expand())
            .collect::<Vec<_>>();
        result.sort_unstable();
        result
    };
    assert_eq!(ranges("other"), [1]);
    assert_eq!(ranges("f"), lines);
}

#[test]
fn directory_copy_back_does_not_credit_external_text() {
    let repo = fixture();
    tool(&repo, "edit", "--no-symlinks").unwrap();
    check(&repo, EDITED, &[2]);
}

#[test]
fn symlink_edit_does_not_credit_external_text() {
    let repo = fixture();
    tool(&repo, "edit", "--symlinks").unwrap();
    check(&repo, EDITED, &[2]);
}

#[test]
fn inspecting_copies_preserves_attribution() {
    let repo = fixture();
    for flag in ["--no-symlinks", "--symlinks"] {
        tool(&repo, "noop", flag).unwrap();
    }
    check(&repo, ORIGINAL, &[2, 3]);
}

#[test]
fn tool_failure_can_still_leave_an_external_edit() {
    for flag in ["--no-symlinks", "--symlinks"] {
        for (mode, code) in [("fail", 7), ("high", 255)] {
            let repo = fixture();
            assert_eq!(tool(&repo, mode, flag), Err(code));
            check(&repo, EDITED, &[2]);
        }
    }
}

#[test]
fn concurrent_write_wins_the_copy_back_conflict() {
    let repo = fixture();
    assert_eq!(tool(&repo, "concurrent", "--no-symlinks"), Err(1));
    check(&repo, "base\nfirst AI\nconcurrent\n", &[2]);
}

#[test]
fn a_later_checkpoint_supplies_its_own_evidence() {
    let repo = fixture();
    tool(&repo, "edit", "--no-symlinks").unwrap();
    repo.git_ai(&["checkpoint", "human", "f"]).unwrap();
    let later = format!("{EDITED}later AI\n");
    fs::write(repo.path().join("f"), &later).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "f"]).unwrap();
    check(&repo, &later, &[2, 4]);
}

#[test]
fn no_comparison_means_no_change_to_ordinary_edge_recovery() {
    let repo = fixture();
    fs::write(repo.path().join("f"), "base\n").unwrap();
    // No worktree difference, so Git never invokes the failing tool.
    tool(&repo, "fail", "--no-symlinks").unwrap();
    let ordinary = format!("{ORIGINAL}extra\n");
    fs::write(repo.path().join("f"), &ordinary).unwrap();
    check(&repo, &ordinary, &[2, 3, 4]);
}
