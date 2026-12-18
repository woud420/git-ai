//! Attribution for Git commands that `git submodule` runs inside a submodule.
//!
//! `git submodule` runs Git in each submodule as a child process of the
//! superproject's command. These tests cover what a developer or a coding
//! agent does: AI edits inside a submodule, committed directly, through
//! `foreach`, or carried across `git submodule update`. The superproject's own
//! attribution must not change.
//!
//! A command `git submodule` runs has no command-start reflog offsets, so the
//! daemon attributes it only once the submodule's family holds a reflog
//! cursor: after a command run directly in the submodule. Each test that
//! expects credit starts with such a command (`warm_up`); a cold submodule
//! fails closed.

use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use git_ai::operations::git::path_format::normalize_to_posix;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;

/// A superproject with one submodule `sub` cloned from `source`.
/// `source` has two commits: `base` adds `lib.txt`, `target` changes only
/// `other.txt`. The superproject records `target` and the submodule is
/// checked out at `target` on `main`. Setup runs without Trace2, so the
/// daemon has seen no command in either repository.
struct Submodule {
    // Dropped before the superproject that contains it.
    sub: TestRepo,
    superproject: TestRepo,
    _source: TestRepo,
    base: String,
    target: String,
}

fn rev(repo: &TestRepo, revision: &str) -> String {
    repo.git_og(&["rev-parse", revision])
        .unwrap()
        .trim()
        .to_string()
}

fn add_submodule(superproject: &TestRepo, source: &Path, path: &str) {
    superproject
        .git_og(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            source.to_str().unwrap(),
            path,
        ])
        .unwrap();
    superproject
        .git_og(&["commit", "-qm", &format!("add {path}")])
        .unwrap();
}

fn submodule() -> Submodule {
    let source = TestRepo::new();
    source.commit_untracked_file("lib.txt", "base", "base");
    let base = rev(&source, "HEAD");
    source.commit_untracked_file("other.txt", "target", "target");
    let target = rev(&source, "HEAD");

    let superproject = TestRepo::new();
    superproject.commit_untracked_file("README.md", "superproject", "init");
    add_submodule(&superproject, source.path(), "sub");
    let sub = TestRepo::new_at_path(&superproject.path().join("sub"));
    Submodule {
        sub,
        superproject,
        _source: source,
        base,
        target,
    }
}

/// Waits for the daemon to process commands that `git submodule` ran in `repo`.
/// Test sync cannot track them, so poll for the note within a bound.
fn note_after_submodule_command(repo: &TestRepo, commit: &str) -> Option<String> {
    for delay_ms in [0, 50, 100, 200, 400, 800, 1600] {
        thread::sleep(Duration::from_millis(delay_ms));
        repo.sync_daemon_force();
        if let Some(note) = repo.read_authorship_note(commit) {
            return Some(note);
        }
    }
    None
}

fn ai_edit_lib(sub: &TestRepo) {
    sub.ai_edit("lib.txt", "base\n", "base\nai line\n");
}

/// `-c core.hooksPath=...` for a command that gives `repo`'s family a reflog
/// cursor. The daemon seeds that cursor only when it reads the command's start
/// before Git writes the command's reflog entry. On a busy machine a fast
/// command can win that race, so a `reference-transaction` hook holds each ref
/// update back.
fn seeds_cursor(repo: &TestRepo) -> String {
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
    fs::write(
        &hook,
        "#!/bin/sh\ncat >/dev/null\n[ \"$1\" = prepared ] && sleep 0.5\nexit 0\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    format!(
        "core.hooksPath={}",
        normalize_to_posix(&hooks.to_string_lossy())
    )
}

/// Runs `args` directly in `repo`, which gives its family a reflog cursor.
fn warm_up(repo: &TestRepo, args: &[&str]) {
    let config = seeds_cursor(repo);
    let mut warm = vec!["-c", config.as_str()];
    warm.extend_from_slice(args);
    repo.git(&warm).unwrap();
}

fn start_branch(repo: &TestRepo) {
    warm_up(repo, &["checkout", "-q", "-b", "work"]);
}

#[test]
fn direct_commit_in_submodule_keeps_ai_credit() {
    let fixture = submodule();
    ai_edit_lib(&fixture.sub);

    fixture.sub.stage_all_and_commit("sub ai").unwrap();

    fixture
        .sub
        .filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn foreach_commit_in_submodule_keeps_ai_credit() {
    let fixture = submodule();
    start_branch(&fixture.sub);
    ai_edit_lib(&fixture.sub);

    fixture
        .superproject
        .git(&["submodule", "foreach", "-q", "git commit -qam 'sub ai'"])
        .unwrap();

    let head = rev(&fixture.sub, "HEAD");
    assert!(
        note_after_submodule_command(&fixture.sub, &head).is_some(),
        "the commit made through foreach should have an authorship note"
    );
    fixture
        .sub
        .filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

fn update_moves_pending_ai_edit(mode: &str) {
    let fixture = submodule();
    // The submodule is behind the commit the superproject records.
    warm_up(
        &fixture.sub,
        &["checkout", "-q", "-B", "main", &fixture.base],
    );
    ai_edit_lib(&fixture.sub);

    fixture
        .superproject
        .git(&["submodule", "update", mode])
        .unwrap();
    assert_eq!(rev(&fixture.sub, "HEAD"), fixture.target);
    fixture.sub.sync_daemon_force();
    thread::sleep(Duration::from_millis(200));

    fixture.sub.stage_all_and_commit("sub ai").unwrap();
    fixture
        .sub
        .filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn update_checkout_keeps_pending_ai_edit() {
    update_moves_pending_ai_edit("--checkout");
}

#[test]
fn update_merge_fast_forward_keeps_pending_ai_edit() {
    update_moves_pending_ai_edit("--merge");
}

fn update_rewrites_local_ai_commit(mode: &str) -> Submodule {
    let fixture = submodule();
    warm_up(
        &fixture.sub,
        &["checkout", "-q", "-b", "work", &fixture.base],
    );
    ai_edit_lib(&fixture.sub);
    fixture.sub.stage_all_and_commit("sub ai").unwrap();

    fixture
        .superproject
        .git(&["submodule", "update", mode])
        .unwrap();
    fixture
}

#[test]
fn update_rebase_keeps_ai_credit_of_local_commit() {
    let fixture = update_rewrites_local_ai_commit("--rebase");
    let head = rev(&fixture.sub, "HEAD");
    assert_eq!(rev(&fixture.sub, "HEAD~1"), fixture.target);

    assert!(
        note_after_submodule_command(&fixture.sub, &head).is_some(),
        "the rebased commit should carry the original commit's note"
    );
    fixture
        .sub
        .filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn update_merge_keeps_ai_credit_of_local_commit() {
    let fixture = update_rewrites_local_ai_commit("--merge");
    assert_eq!(rev(&fixture.sub, "HEAD^2"), fixture.target);
    fixture.sub.sync_daemon_force();

    fixture
        .sub
        .filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn recursive_foreach_commit_in_nested_submodule_keeps_ai_credit() {
    let nested_source = TestRepo::new();
    nested_source.commit_untracked_file("nested.txt", "base", "nested base");
    let source = TestRepo::new();
    source.commit_untracked_file("lib.txt", "base", "base");
    add_submodule(&source, nested_source.path(), "nested");

    let superproject = TestRepo::new();
    superproject.commit_untracked_file("README.md", "superproject", "init");
    add_submodule(&superproject, source.path(), "sub");
    superproject
        .git_og(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "update",
            "-q",
            "--init",
            "--recursive",
        ])
        .unwrap();
    let nested = TestRepo::new_at_path(&superproject.path().join("sub/nested"));
    start_branch(&nested);
    nested.ai_edit("nested.txt", "base\n", "base\nai line\n");

    superproject
        .git(&[
            "submodule",
            "foreach",
            "-q",
            "--recursive",
            "git diff --quiet --ignore-submodules || git commit -qam 'nested ai'",
        ])
        .unwrap();

    let head = rev(&nested, "HEAD");
    assert!(
        note_after_submodule_command(&nested, &head).is_some(),
        "the nested commit made through foreach should have an authorship note"
    );
    nested
        .filename("nested.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn foreach_commit_in_cold_submodule_fails_closed() {
    let fixture = submodule();
    ai_edit_lib(&fixture.sub);

    fixture
        .superproject
        .git(&["submodule", "foreach", "-q", "git commit -qam 'sub ai'"])
        .unwrap();

    let head = rev(&fixture.sub, "HEAD");
    thread::sleep(Duration::from_millis(500));
    fixture.sub.sync_daemon_force();
    assert_eq!(fixture.sub.read_authorship_note(&head), None);
}

#[test]
fn superproject_attribution_is_unchanged_by_submodule_commands() {
    let fixture = submodule();
    start_branch(&fixture.sub);
    ai_edit_lib(&fixture.sub);
    fixture
        .superproject
        .ai_edit("README.md", "superproject\n", "superproject\nsuper ai\n");

    fixture
        .superproject
        .git(&["submodule", "foreach", "-q", "git commit -qam 'sub ai'"])
        .unwrap();
    let sub_head = rev(&fixture.sub, "HEAD");
    note_after_submodule_command(&fixture.sub, &sub_head);

    let commit = fixture
        .superproject
        .stage_all_and_commit("super ai")
        .unwrap();
    fixture
        .superproject
        .filename("README.md")
        .assert_committed_lines(lines!["superproject".unattributed_human(), "super ai".ai()]);
    let files = commit
        .authorship_log
        .attestations
        .iter()
        .map(|file| file.file_path.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        files,
        vec!["README.md"],
        "the gitlink change is not line-level evidence"
    );
}

#[test]
fn submodule_outside_the_allowlist_gets_no_note_from_foreach_commit() {
    const REMOTE: &str = "https://example.invalid/superproject.git";
    let fixture = submodule();
    let mut superproject = fixture.superproject;
    superproject
        .git_og(&["remote", "add", "origin", REMOTE])
        .unwrap();
    // The superproject is allowed by its remote; the submodule's path and
    // remote match nothing.
    superproject.patch_git_ai_config(|patch| {
        patch.allowed_repositories = Some(vec![REMOTE.to_string()]);
    });
    // Give the submodule's family a cursor in this test's own daemon.
    let config = seeds_cursor(&fixture.sub);
    superproject
        .git_without_test_sync_from_working_dir_for_test(
            fixture.sub.path(),
            &["-c", &config, "checkout", "-q", "-b", "work"],
            &[],
        )
        .unwrap();
    fixture.sub.write_file("lib.txt", "base\nai line\n");

    superproject
        .git(&["submodule", "foreach", "-q", "git commit -qam 'sub edit'"])
        .unwrap();
    let sub_head = rev(&fixture.sub, "HEAD");

    superproject.ai_edit("README.md", "superproject\n", "superproject\nsuper ai\n");
    superproject.stage_all_and_commit("super ai").unwrap();
    superproject
        .filename("README.md")
        .assert_committed_lines(lines!["superproject".unattributed_human(), "super ai".ai()]);
    assert_eq!(fixture.sub.read_authorship_note(&sub_head), None);
}

#[test]
fn foreach_commit_follows_the_submodule_allowlist() {
    let fixture = submodule();
    let superproject = fixture.superproject.path().clone();
    let mut sub = fixture.sub;
    // Only the submodule is allowed, and only this test's daemon sees it.
    let sub_root = normalize_to_posix(&sub.canonical_path().to_string_lossy());
    sub.patch_git_ai_config(|patch| {
        patch.allowed_repositories = Some(vec![sub_root]);
    });
    start_branch(&sub);
    ai_edit_lib(&sub);

    sub.git_from_working_dir(
        &superproject,
        &["submodule", "foreach", "-q", "git commit -qam 'sub ai'"],
    )
    .unwrap();

    let head = rev(&sub, "HEAD");
    assert!(
        note_after_submodule_command(&sub, &head).is_some(),
        "an allowed submodule is collected under a superproject that is not"
    );
    sub.filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}

#[test]
fn absorbgitdirs_keeps_pending_ai_edit() {
    let source = TestRepo::new();
    source.commit_untracked_file("lib.txt", "base", "base");
    let superproject = TestRepo::new();
    superproject.commit_untracked_file("README.md", "superproject", "init");
    // A repository cloned inside the superproject keeps its own .git directory
    // when it is added as a submodule.
    superproject
        .git_og(&["clone", "-q", source.path().to_str().unwrap(), "sub"])
        .unwrap();
    add_submodule(&superproject, source.path(), "sub");
    let sub_path = superproject.path().join("sub");
    let before = TestRepo::new_at_path(&sub_path);
    ai_edit_lib(&before);
    before.sync_daemon_force();

    superproject.git(&["submodule", "absorbgitdirs"]).unwrap();

    assert!(sub_path.join(".git").is_file());
    // The repository's family now lives under the superproject's .git.
    let sub = TestRepo::new_at_path(&sub_path);
    sub.stage_all_and_commit("sub ai").unwrap();
    sub.filename("lib.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "ai line".ai()]);
}
