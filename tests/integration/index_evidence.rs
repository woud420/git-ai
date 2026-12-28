mod merge_file;
mod merge_helpers;

use crate::repos::test_file::{ExpectedLineExt, TestFile};
use crate::repos::test_repo::{RawGitCommand, TestRepo, run_raw_git_plumbing};
use git_ai::operations::daemon::DaemonConfig;
use std::fs;

fn pending() -> TestRepo {
    let repo = TestRepo::new();
    fs::write(repo.path().join("f"), "base\n").unwrap();
    repo.stage_all_and_commit("base").unwrap();
    fs::write(repo.path().join("f"), "base\nfirst AI\nsecond AI\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "f"]).unwrap();
    repo.sync_daemon();
    repo
}

fn blob(repo: &TestRepo, text: &str) -> String {
    run_raw_git_plumbing(
        repo.path(),
        &["hash-object", "-w", "--stdin"],
        Some(text.as_bytes()),
    )
    .trim()
    .to_string()
}

fn tree(repo: &TestRepo, text: &str) -> String {
    let oid = blob(repo, text);
    run_raw_git_plumbing(
        repo.path(),
        &["mktree"],
        Some(format!("100644 blob {oid}\tf\n").as_bytes()),
    )
    .trim()
    .to_owned()
}

fn publish(repo: &TestRepo, expected: &str, ai_lines: &[u32]) {
    let commit = repo.commit("publish staged bytes").unwrap();
    assert_eq!(repo.git(&["show", "HEAD:f"]).unwrap().trim_end(), expected);
    let lines: Vec<_> = commit
        .authorship_log
        .attestations
        .iter()
        .filter(|f| f.file_path == "f")
        .flat_map(|f| &f.entries)
        .flat_map(|e| &e.line_ranges)
        .flat_map(|range| range.expand())
        .collect();
    assert_eq!(lines, ai_lines);
}

fn committed(repo: &TestRepo) -> String {
    repo.git_ai(&["blame", "--", "f"]).unwrap()
}

#[test]
fn cacheinfo_keeps_only_the_checkpointed_subset_of_the_committed_blob() {
    for flag in ["--cacheinfo", "--cache"] {
        publish_mixed_cache_entry(flag);
    }
}

fn publish_mixed_cache_entry(flag: &str) {
    let repo = pending();
    let oid = blob(&repo, "base\nfirst AI\nexternal\n");
    repo.git(&["update-index", flag, &format!("100644,{oid},f")])
        .unwrap();
    fs::write(repo.path().join("f"), "base\nfirst AI\nsecond AI\nlater\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "f"])
        .unwrap();
    publish(&repo, "base\nfirst AI\nexternal", &[2]);
    repo.stage_all_and_commit("rest of the edits").unwrap();
    TestFile::assert_committed_blame_output(
        &committed(&repo),
        crate::lines![
            "base".unattributed_human(),
            "first AI".ai(),
            "second AI".ai(),
            "later".human()
        ],
    );
}

#[test]
fn index_info_cannot_grant_unrelated_staged_content_the_live_checkpoint() {
    for flag in ["--index-info", "--index-i"] {
        publish_stdin_entry(flag);
    }
}

fn publish_stdin_entry(flag: &str) {
    let repo = pending();
    let oid = blob(&repo, "base\nunrelated\n");
    let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
    let before = repo.daemon_total_completion_count();
    let result = RawGitCommand::with_git_c(repo.path(), &["update-index", "-z", flag])
        .env("GIT_TRACE2_EVENT", target)
        .env("GIT_TRACE2_EVENT_NESTING", "0")
        .with_stdin(format!("100644 {oid}\tf\0").as_bytes())
        .output()
        .unwrap();
    assert!(result.status.success());
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    publish(&repo, "base\nunrelated", &[]);
    repo.stage_all_and_commit("still in the worktree").unwrap();
    TestFile::assert_committed_blame_output(
        &committed(&repo),
        crate::lines![
            "base".unattributed_human(),
            "first AI".ai(),
            "second AI".ai()
        ],
    );
}

#[test]
fn read_tree_replaces_the_index_without_claiming_the_unrelated_tree() {
    let repo = pending();
    let tree = tree(&repo, "base\nunrelated\n");
    repo.git(&["read-tree", tree.trim()]).unwrap();
    publish(&repo, "base\nunrelated", &[]);
    repo.stage_all_and_commit("later").unwrap();
    TestFile::assert_committed_blame_output(
        &committed(&repo),
        crate::lines![
            "base".unattributed_human(),
            "first AI".ai(),
            "second AI".ai()
        ],
    );
}

#[test]
fn read_tree_reset_u_replaces_live_bytes_without_lending_credit() {
    let repo = pending();
    let tree = tree(&repo, "base\nexternal\n");
    repo.git(&["read-tree", "--reset", "-u", tree.trim()])
        .unwrap();
    assert_eq!(
        fs::read_to_string(repo.path().join("f")).unwrap(),
        "base\nexternal\n"
    );
    repo.commit("reset the index and worktree").unwrap();
    TestFile::assert_committed_blame_output(
        &committed(&repo),
        crate::lines!["base".unattributed_human(), "external".unattributed_human()],
    );
}

#[test]
fn ordinary_staging_after_flag_only_or_alternate_writes_leaves_inference_alone() {
    for flag in [
        "--assume-unchanged",
        "--skip-worktree",
        "--refresh",
        "alternate",
    ] {
        let repo = pending();
        if flag == "alternate" {
            let alternate = repo.path().join(".git").join("alternate-index");
            let env = [("GIT_INDEX_FILE", alternate.to_str().unwrap())];
            repo.git_with_env(&["read-tree", "HEAD"], &env, None)
                .unwrap();
            let oid = blob(&repo, "base\nuntracked\n");
            repo.git_with_env(
                &["update-index", "--cacheinfo", "100644", &oid, "f"],
                &env,
                None,
            )
            .unwrap();
            assert_eq!(
                repo.git_with_env(&["show", ":f"], &env, None)
                    .unwrap()
                    .trim(),
                "base\nuntracked"
            );
        } else if flag == "--refresh" {
            assert!(repo.git(&["update-index", flag]).is_err());
        } else {
            repo.git(&["update-index", flag, "f"]).unwrap();
            repo.git(&["update-index", &flag.replacen("--", "--no-", 1), "f"])
                .unwrap();
        }
        fs::write(repo.path().join("f"), "base\nfirst AI\nsecond AI\nextra\n").unwrap();
        repo.git(&["add", "f"]).unwrap();
        // Ordinary, adjacent additions keep the established edge recovery policy.
        publish(&repo, "base\nfirst AI\nsecond AI\nextra", &[2, 3, 4]);
    }
}

#[test]
fn cacheinfo_in_one_file_does_not_change_inference_in_another() {
    let repo = pending();
    let oid = blob(&repo, "other\n");
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        "100644",
        &oid,
        "unrelated",
    ])
    .unwrap();
    fs::write(repo.path().join("f"), "base\nfirst AI\nsecond AI\nextra\n").unwrap();
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, "base\nfirst AI\nsecond AI\nextra", &[2, 3, 4]);
}

#[test]
fn one_two_and_three_tree_reads_do_not_transfer_credit_to_foreign_content() {
    for trees in 1..=3 {
        let repo = pending();
        let external = tree(&repo, "base\nforeign\n");
        let mut args = vec!["read-tree", "-m", "-i"];
        args.extend(std::iter::repeat_n("HEAD", trees - 1));
        args.push(&external);
        repo.git(&args).unwrap();
        publish(&repo, "base\nforeign", &[]);
    }
}

#[test]
fn refused_merge_preserves_both_the_existing_index_and_the_checkpoint() {
    let repo = pending();
    let external = tree(&repo, "base\nforeign\n");
    assert!(repo.git(&["read-tree", "-m", "HEAD", &external]).is_err());
    assert_eq!(repo.git(&["show", ":f"]).unwrap().trim(), "base");
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, "base\nfirst AI\nsecond AI", &[2, 3]);
}

#[test]
fn removed_entries_do_not_fabricate_notes_or_discard_unrelated_credit() {
    for empty in [false, true] {
        let repo = pending();
        if empty {
            repo.git(&["read-tree", "--empty"]).unwrap();
        } else {
            fs::remove_file(repo.path().join("f")).unwrap();
            repo.git(&["update-index", "--remove", "f"]).unwrap();
        }
        assert!(repo.git(&["ls-files"]).unwrap().is_empty());
        fs::write(repo.path().join("other"), "survives\n").unwrap();
        repo.git_ai(&["checkpoint", "mock_ai", "other"]).unwrap();
        repo.git(&["add", "other"]).unwrap();
        let commit = repo.commit("remove index entry and add other").unwrap();
        assert!(
            !commit
                .authorship_log
                .attestations
                .iter()
                .any(|f| f.file_path == "f")
        );
        repo.filename("other")
            .assert_committed_lines(crate::lines!["survives".ai()]);
    }
}

#[test]
fn denied_index_writes_do_not_initialize_worktree_storage() {
    for command in ["read-tree", "update-index"] {
        let mut repo = TestRepo::new_dedicated_daemon();
        repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(Vec::new()));
        let oid = blob(&repo, "fixture\n");
        let entry = format!("100644,{oid},f");
        let tree = tree(&repo, "fixture\n");
        let args: &[&str] = if command == "read-tree" {
            &[command, &tree]
        } else {
            &[command, "--add", "--cacheinfo", &entry]
        };
        let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
        // Resolve the harness family key before watching the fixture.
        let before = repo.daemon_total_completion_count();
        let metadata = repo.path().join(".git/ai");
        if metadata.exists() {
            fs::rename(&metadata, repo.test_home_path().join("fixture-metadata")).unwrap();
        }
        let result = RawGitCommand::with_git_c(repo.path(), args)
            .env("GIT_TRACE2_EVENT", target)
            .env("GIT_TRACE2_EVENT_NESTING", "0")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{command} {}",
            String::from_utf8_lossy(&result.stderr)
        );
        repo.wait_for_daemon_total_completion_count(before, before + 1);
        repo.sync_daemon_force();
        assert!(
            !metadata.exists(),
            "{command} created storage without consent"
        );
    }
}
