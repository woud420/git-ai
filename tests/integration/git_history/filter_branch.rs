use super::*;
use crate::repos::test_repo::RawGitCommand;
use git_ai::operations::daemon::{DaemonConfig, open_local_socket_stream_with_timeout};
use std::io::Write;

fn available(repo: &TestRepo) -> bool {
    let output = RawGitCommand::with_git_c(repo.path(), &["--exec-path"])
        .output()
        .unwrap();
    assert!(output.status.success());
    std::path::Path::new(std::str::from_utf8(&output.stdout).unwrap().trim())
        .join("git-filter-branch")
        .is_file()
}

fn filter(repo: &TestRepo, options: &[&str]) -> std::process::Output {
    run_filter(repo, options, None)
}

fn run_filter(
    repo: &TestRepo,
    options: &[&str],
    ordered_trace: Option<&std::path::Path>,
) -> std::process::Output {
    let branch = format!("refs/heads/{}", repo.current_branch());
    let mut args = vec!["filter-branch"];
    args.extend_from_slice(options);
    args.extend(["--", &branch]);
    let socket = repo.daemon_trace_socket_path();
    let target = match ordered_trace {
        Some(file) => file.as_os_str().to_owned(),
        None => DaemonConfig::trace2_event_target_for_path(&socket).into(),
    };
    let before = repo.daemon_total_completion_count();
    let output = RawGitCommand::with_git_c(repo.path(), &args)
        .env("FILTER_BRANCH_SQUELCH_WARNING", "1")
        .env("GIT_TRACE2_EVENT", target)
        .env("GIT_TRACE2_EVENT_NESTING", "1")
        .output()
        .unwrap();
    if let Some(file) = ordered_trace {
        // Isolate the process count from socket ordering. The daemon skips
        // a rewrite if the root finishes before the last update-ref arrives.
        let mut stream =
            open_local_socket_stream_with_timeout(&socket, std::time::Duration::from_secs(5))
                .unwrap();
        stream.write_all(&fs::read(file).unwrap()).unwrap();
        stream.flush().unwrap();
    }
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    repo.sync_daemon_force();
    output
}

fn verify_message_rewrite(state: bool) {
    let repo = TestRepo::new();
    if !available(&repo) {
        return;
    }
    let [root, a, b] = ai_history(&repo);
    let mut options = vec!["--msg-filter", "sed 's/^add /reworded /'"];
    if state {
        options.extend(["--state-branch", "refs/heads/filter-state"]);
    }
    let output = filter(&repo, &options);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(subject(&repo, "HEAD"), "reworded b");
    let original = format!("refs/original/refs/heads/{}", repo.current_branch());
    assert_eq!(rev_parse(&repo, &original), b);
    if state {
        let rows = repo
            .git(&["show", "refs/heads/filter-state:filter.map"])
            .unwrap();
        assert_eq!(rows.lines().count(), 3);
        assert!(
            repo.read_authorship_note(&rev_parse(&repo, "filter-state"))
                .is_none()
        );
    }
    assert_note_moved(&repo, &root, &rev_parse(&repo, "HEAD~2"));
    assert_note_moved(&repo, &a, &rev_parse(&repo, "HEAD~1"));
    assert_note_moved(&repo, &b, &rev_parse(&repo, "HEAD"));
    repo.filename("a.txt")
        .assert_committed_lines(crate::lines!["a1".ai(), "a2".ai()]);
    repo.filename("b.txt")
        .assert_committed_lines(crate::lines!["b1".ai()]);
}

#[test]
fn message_filter_carries_exact_commit_evidence() {
    verify_message_rewrite(false);
}

#[test]
fn message_filter_validates_the_published_state_map() {
    verify_message_rewrite(true);
}

#[test]
fn tree_changes_and_failed_filters_do_not_move_credit() {
    let repo = TestRepo::new();
    if !available(&repo) {
        return;
    }
    let [_, _, old] = ai_history(&repo);
    let before = repo.require_authorship_log(&old);
    let failed = filter(&repo, &["--msg-filter", "exit 12"]);
    assert!(!failed.status.success());
    assert_eq!(rev_parse(&repo, "HEAD"), old);
    let changed = filter(&repo, &["--tree-filter", "echo external > b.txt"]);
    assert!(
        changed.status.success(),
        "{}",
        String::from_utf8_lossy(&changed.stderr)
    );
    let new = rev_parse(&repo, "HEAD");
    assert_ne!(new, old);
    assert!(repo.read_authorship_note(&new).is_none());
    assert_eq!(repo.require_authorship_log(&old), before);
}

#[test]
fn verified_filter_does_not_spawn_per_rewritten_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let mut counts = Vec::new();
    for n in [1, 5] {
        let log = tmp.path().join(format!("filter-{n}.log"));
        let repo = TestRepo::new_with_daemon_env(&[
            ("GIT_AI_SPAWN_LOG", log.to_str().unwrap()),
            ("GIT_AI_REWRITE_METRICS_EVENTS", "false"),
        ]);
        if !available(&repo) {
            return;
        }
        let mut old = String::new();
        for i in 0..n {
            old = commit_ai_file(&repo, &format!("{i}.txt"), "ai\n", "seed");
        }
        repo.sync_daemon();
        fs::write(&log, "").unwrap();
        let trace = tmp.path().join(format!("filter-{n}.trace"));
        let result = run_filter(
            &repo,
            &[
                "--state-branch",
                "refs/heads/filter-state",
                "--msg-filter",
                "sed s/seed/new/",
            ],
            Some(&trace),
        );
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        counts.push(fs::read_to_string(&log).unwrap().lines().count());
        assert_note_moved(&repo, &old, &rev_parse(&repo, "HEAD"));
    }
    assert!(counts[0] > 0);
    assert_eq!(counts[0], counts[1], "filter daemon spawns: {counts:?}");
    println!("Daemon Git process counts for one and five commits: {counts:?}");
}

#[test]
fn disabled_repository_retains_only_the_old_note() {
    let mut repo = TestRepo::new_dedicated_daemon();
    if !available(&repo) {
        return;
    }
    let old = commit_ai_file(&repo, "a.txt", "ai\n", "before");
    let record = repo.require_authorship_log(&old);
    repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(Vec::new()));
    let result = filter(&repo, &["--msg-filter", "sed s/before/after/"]);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let new = rev_parse(&repo, "HEAD");
    assert_ne!(new, old);
    assert!(repo.read_authorship_note(&new).is_none());
    assert_eq!(repo.require_authorship_log(&old), record);
}
