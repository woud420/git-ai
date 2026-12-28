//! Git launched by an explicit dispatcher has its own worktree and exit
//! status. The launching process can fail even after a child has committed.
use crate::repos::{test_file::ExpectedLineExt, test_repo::TestRepo, write_executable_script};
use git_ai::operations::git::path_format::normalize_to_posix;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// Waits for the daemon to process a command that Git ran as a child in `repo`.
/// Test sync cannot track them, so poll for the note within a bound.
pub(super) fn note_after_child(repo: &TestRepo, commit: &str) -> Option<String> {
    for delay_ms in [0, 50, 100, 200, 400, 800, 1600] {
        thread::sleep(Duration::from_millis(delay_ms));
        repo.sync_daemon_force();
        if let Some(note) = repo.read_authorship_note(commit) {
            return Some(note);
        }
    }
    None
}

/// `-c core.hooksPath=...` for a command that gives `repo`'s family a reflog
/// cursor. The daemon seeds that cursor only when it reads the command's start
/// before Git writes the command's reflog entry. On a busy machine a fast
/// command can win that race, so a `reference-transaction` hook holds each ref
/// update back.
pub(super) fn seeds_cursor(repo: &TestRepo) -> String {
    let hooks = repo
        .git_og(&[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "seed-hooks",
        ])
        .unwrap();
    let hooks = Path::new(hooks.trim());
    fs::create_dir_all(hooks).unwrap();
    let hook = hooks.join("reference-transaction");
    write_executable_script(
        &hook,
        b"#!/bin/sh\ncat >/dev/null\n[ \"$1\" = prepared ] && sleep 0.5\nexit 0\n",
    )
    .unwrap();
    format!(
        "core.hooksPath={}",
        normalize_to_posix(&hooks.to_string_lossy())
    )
}

/// Runs `args` directly in `repo`, which gives its family a reflog cursor.
pub(super) fn warm_up(repo: &TestRepo, args: &[&str]) {
    let config = seeds_cursor(repo);
    let mut warm = vec!["-c", config.as_str()];
    warm.extend_from_slice(args);
    repo.git(&warm).unwrap();
}

fn prepared(name: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit_untracked_file(name, "base", "seed");
    warm_up(&repo, &["checkout", "-qb", "prepared"]);
    repo.ai_edit(name, "base\n", "base\nAI\n");
    repo
}

fn head(repo: &TestRepo) -> String {
    repo.git_og(&["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_owned()
}

fn assert_child_credit(repo: &TestRepo, name: &str) {
    let commit = head(repo);
    assert!(
        note_after_child(repo, &commit).is_some(),
        "missing child note for {name}"
    );
    repo.filename(name)
        .assert_committed_lines(lines!["base".unattributed_human(), "AI".ai()]);
}

fn each(
    launcher: &TestRepo,
    cwd: &Path,
    children: &[&TestRepo],
    keep_going: bool,
) -> Result<String, String> {
    let mut args = Vec::new();
    for child in children {
        args.push("-c".to_owned());
        args.push(format!(
            "fixture.repo={}",
            normalize_to_posix(&child.canonical_path().to_string_lossy())
        ));
    }
    args.extend(["for-each-repo", "--config=fixture.repo"].map(str::to_owned));
    if keep_going {
        args.push("--keep-going".to_owned());
    }
    args.extend(["commit", "-a", "-m", "child edit"].map(str::to_owned));
    launcher.git_from_working_dir(cwd, &args.iter().map(String::as_str).collect::<Vec<_>>())
}

#[test]
fn for_each_repo_tracks_two_children_without_a_launcher_repository() {
    let a = prepared("first.txt");
    let b = prepared("second.txt");
    let outside = tempfile::tempdir().unwrap();
    each(&a, outside.path(), &[&a, &b], false).unwrap();
    assert_child_credit(&a, "first.txt");
    assert_child_credit(&b, "second.txt");
}

#[test]
fn for_each_repo_keeps_successes_around_a_repeated_child_failure() {
    let launcher = prepared("local.txt");
    let a = prepared("first.txt");
    let b = prepared("second.txt");
    let before = head(&launcher);
    // The second visit to a has nothing to commit. Git must still return
    // failure and --keep-going must allow b to finish.
    each(&launcher, launcher.path(), &[&a, &a, &b], true).unwrap_err();
    assert_eq!(head(&launcher), before);
    assert_child_credit(&a, "first.txt");
    assert_child_credit(&b, "second.txt");
    launcher.stage_all_and_commit("launcher").unwrap();
    assert_child_credit(&launcher, "local.txt");
}

fn run_hook(repo: &TestRepo, script: &[u8]) -> Result<String, String> {
    let hooks = tempfile::tempdir().unwrap();
    write_executable_script(&hooks.path().join("post-checkout"), script).unwrap();
    let config = format!(
        "core.hooksPath={}",
        normalize_to_posix(&hooks.path().to_string_lossy())
    );
    repo.git(&["-c", &config, "hook", "run", "post-checkout"])
}

#[test]
fn hook_run_attributes_a_successful_commit_even_when_the_hook_fails() {
    let repo = prepared("first.txt");
    let before = head(&repo);
    let result = run_hook(
        &repo,
        b"#!/bin/sh\ngit commit -am 'child edit' || exit 1\necho hook-failed >&2\nexit 7\n",
    );
    assert!(result.unwrap_err().contains("hook-failed"));
    assert_ne!(head(&repo), before);
    assert_child_credit(&repo, "first.txt");
}

#[test]
fn hook_run_does_not_claim_a_plain_file_edit_or_a_failed_commit() {
    let repo = prepared("first.txt");
    let before = head(&repo);
    let output = run_hook(
        &repo,
        b"#!/bin/sh\nprintf 'unclaimed\\n' > plain.txt\ngit commit -m fail -- missing.txt\n",
    );
    assert!(output.is_err());
    assert_eq!(head(&repo), before);
    repo.git(&["hook", "run", "--ignore-missing", "post-checkout"])
        .unwrap();
    repo.stage_all_and_commit("real commit").unwrap();
    assert_child_credit(&repo, "first.txt");
    repo.filename("plain.txt")
        .assert_committed_lines(lines!["unclaimed".unattributed_human()]);
}

#[test]
fn hook_list_does_not_run_parallel_hooks_and_run_tracks_each_child() {
    let a = prepared("first.txt");
    let options = a
        .git_og(&["hook", "run", "-h"])
        .unwrap_or_else(std::convert::identity);
    if !options.contains("--jobs") {
        // Older versions have only the single-hook form covered above.
        return;
    }
    let b = prepared("second.txt");
    let prior = (head(&a), head(&b));
    let invoke = |action: &[&str]| {
        let mut args = vec![
            "-c",
            "hook.one.event=post-merge",
            "-c",
            "hook.one.command=git commit -am first",
            "-c",
            "hook.two.event=post-merge",
            "-c",
            "hook.two.command=git -C \"$SECOND_REPO\" commit -am second",
            "hook",
        ];
        args.extend_from_slice(action);
        a.git_with_env(
            &args,
            &[(
                "SECOND_REPO",
                &normalize_to_posix(&b.canonical_path().to_string_lossy()),
            )],
            None,
        )
        .unwrap()
    };
    let listing = invoke(&["list", "post-merge"]);
    assert!(listing.contains("one") && listing.contains("two"));
    assert_eq!((head(&a), head(&b)), prior);
    invoke(&["run", "--jobs=2", "post-merge"]);
    assert_child_credit(&a, "first.txt");
    assert_child_credit(&b, "second.txt");
}

#[test]
fn for_each_repo_does_not_guess_the_transition_in_a_cold_family() {
    let launcher = TestRepo::new_dedicated_daemon();
    // The checkpoint exists on disk, but only the other daemon saw its setup.
    let child = prepared("cold.txt");
    let before = head(&child);
    each(&launcher, launcher.path(), &[&child], false).unwrap();
    let after = head(&child);
    assert_ne!(before, after);
    assert!(note_after_child(&child, &after).is_none());
}

#[test]
fn for_each_repo_checks_each_child_against_the_launching_daemons_policy() {
    let mut launcher = TestRepo::new_dedicated_daemon();
    launcher.allow_only_self_for_collection();
    launcher.commit_untracked_file("local.txt", "base", "seed");
    warm_up(&launcher, &["checkout", "-qb", "prepared"]);
    launcher.ai_edit("local.txt", "base\n", "base\nAI\n");
    let denied = prepared("denied.txt");
    let config = seeds_cursor(&denied);
    launcher
        .git_without_test_sync_from_working_dir_for_test(
            denied.path(),
            &["-c", &config, "checkout", "-qb", "other"],
            &[],
        )
        .unwrap();
    let prior = head(&denied);
    each(&launcher, launcher.path(), &[&denied, &launcher], false).unwrap();
    assert_child_credit(&launcher, "local.txt");
    let denied_commit = head(&denied);
    assert_ne!(prior, denied_commit);
    launcher.sync_daemon_force();
    assert!(denied.read_authorship_note(&denied_commit).is_none());
}
