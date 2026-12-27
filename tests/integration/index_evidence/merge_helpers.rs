use super::*;
use std::process::Output;

const OURS: &str = "base\nfirst AI\ncontext\ntail AI\n";
const RESULT: &str = "base\nfirst AI\ncontext\nexternal";

fn available(name: &str, repo: &TestRepo) -> bool {
    let dir = run_raw_git_plumbing(repo.path(), &["--exec-path"], None);
    std::path::Path::new(dir.trim())
        .join(format!("git-{name}"))
        .is_file()
}

fn unmerged(repo: &TestRepo, path: &str) -> [String; 3] {
    let ids = [
        blob(repo, "base\nold first\ncontext\ntail AI\n"),
        blob(repo, OURS),
        blob(repo, "base\nold first\ncontext\nexternal\n"),
    ];
    let rows: String = ids
        .iter()
        .enumerate()
        .map(|(i, oid)| format!("100644 {oid} {}\t{path}\n", i + 1))
        .collect();
    run_raw_git_plumbing(
        repo.path(),
        &["update-index", "--force-remove", "--", path],
        None,
    );
    run_raw_git_plumbing(
        repo.path(),
        &["update-index", "--index-info"],
        Some(rows.as_bytes()),
    );
    ids
}

fn stages(repo: &TestRepo) -> [String; 3] {
    fs::write(repo.path().join("f"), "base\n").unwrap();
    repo.stage_all_and_commit("base").unwrap();
    fs::write(repo.path().join("f"), OURS).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "f"]).unwrap();
    repo.sync_daemon();
    unmerged(repo, "f")
}

fn invoke(repo: &TestRepo, args: &[&str]) -> Output {
    let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
    let before = repo.daemon_total_completion_count();
    let output = RawGitCommand::with_git_c(repo.path(), args)
        .env("GIT_TRACE2_EVENT", target)
        .env("GIT_TRACE2_EVENT_NESTING", "1")
        .output()
        .unwrap();
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    repo.sync_daemon_force();
    output
}

fn merged(repo: &TestRepo, result: Output) {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        run_raw_git_plumbing(repo.path(), &["show", ":f"], None).trim_end(),
        RESULT
    );
    publish(repo, RESULT, &[2, 3]);
}

#[test]
fn merge_index_all_keeps_only_surviving_checkpoint_lines() {
    let repo = TestRepo::new();
    if !available("merge-one-file", &repo) {
        return;
    }
    stages(&repo);
    merged(
        &repo,
        invoke(&repo, &["merge-index", "git-merge-one-file", "-a"]),
    );
}

#[test]
fn merge_one_file_checks_the_same_output_once() {
    let repo = TestRepo::new();
    if !available("merge-one-file", &repo) {
        return;
    }
    let [base, ours, theirs] = stages(&repo);
    merged(
        &repo,
        invoke(
            &repo,
            &[
                "merge-one-file",
                &base,
                &ours,
                &theirs,
                "f",
                "100644",
                "100644",
                "100644",
            ],
        ),
    );
}

#[test]
fn mergetool_cannot_supply_authorship_or_read_later_edits() {
    let repo = TestRepo::new();
    if !available("mergetool", &repo) {
        return;
    }
    stages(&repo);
    let command = r#"printf 'base\nfirst AI\ncontext\nexternal\n' > "$MERGED""#;
    run_raw_git_plumbing(
        repo.path(),
        &["config", "mergetool.fixture.cmd", command],
        None,
    );
    run_raw_git_plumbing(
        repo.path(),
        &["config", "mergetool.fixture.trustExitCode", "true"],
        None,
    );
    run_raw_git_plumbing(
        repo.path(),
        &["config", "mergetool.keepBackup", "true"],
        None,
    );
    let result = invoke(
        &repo,
        &["mergetool", "--tool=fixture", "--no-prompt", "--", "f"],
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(
        fs::read_to_string(repo.path().join("f.orig")).unwrap(),
        OURS
    );
    fs::write(repo.path().join("f"), "later\n").unwrap();
    merged(&repo, result);
}

#[cfg(unix)]
#[test]
fn successful_custom_program_output_survives_another_paths_failure() {
    use std::os::unix::fs::PermissionsExt;
    let repo = TestRepo::new();
    stages(&repo);
    fs::write(repo.path().join("blocked"), OURS).unwrap();
    unmerged(&repo, "blocked");
    let tmp = tempfile::tempdir().unwrap();
    let program = tmp.path().join("resolve");
    fs::write(
        &program,
        r#"#!/bin/sh
[ "$4" = f ] || exit 5
printf 'base\nfirst AI\ncontext\nexternal\n' > "$4"
git add -- "$PWD/$4"
"#,
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let output = invoke(
        &repo,
        &["merge-index", "-o", program.to_str().unwrap(), "-a"],
    );
    assert!(!output.status.success());
    assert!(
        run_raw_git_plumbing(repo.path(), &["ls-files", "-u", "blocked"], None).contains("blocked")
    );
    run_raw_git_plumbing(
        repo.path(),
        &["update-index", "--force-remove", "blocked"],
        None,
    );
    publish(&repo, RESULT, &[2, 3]);
}

#[test]
fn alternate_merge_index_does_not_restrict_ordinary_staging() {
    let repo = TestRepo::new();
    if !available("merge-one-file", &repo) {
        return;
    }
    stages(&repo);
    let index = repo.path().join(".git/index");
    let alternate = repo.path().join(".git/other");
    fs::copy(&index, &alternate).unwrap();
    let env = [("GIT_INDEX_FILE", alternate.to_str().unwrap())];
    repo.git_with_env(&["merge-index", "git-merge-one-file", "-a"], &env, None)
        .unwrap();
    assert_eq!(
        repo.git_with_env(&["show", ":f"], &env, None)
            .unwrap()
            .trim_end(),
        RESULT
    );
    assert_eq!(
        repo.git(&["ls-files", "-u", "f"]).unwrap().lines().count(),
        3
    );
    fs::write(repo.path().join("f"), format!("{OURS}extra\n")).unwrap();
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, &format!("{OURS}extra"), &[2, 3, 4, 5]);
}

#[test]
fn merge_index_writer_read_after_the_parent_is_applied_once() {
    use std::io::Write;
    let repo = TestRepo::new();
    if !available("merge-one-file", &repo) {
        return;
    }
    stages(&repo);
    let trace = repo.path().join(".git/merge.trace");
    let output =
        RawGitCommand::with_git_c(repo.path(), &["merge-index", "git-merge-one-file", "-a"])
            .env("GIT_TRACE2_EVENT", trace.to_str().unwrap())
            .env("GIT_TRACE2_EVENT_NESTING", "1")
            .output()
            .unwrap();
    assert!(output.status.success());
    // Force the socket order that allows a successful wait to be read
    // before any of the writer's own frames. Replay actual Git payloads.
    let frames = fs::read_to_string(&trace).unwrap();
    let sid = frames
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|frame| frame["event"] == "start" && frame["argv"][1] == "update-index")
        .and_then(|frame| frame["sid"].as_str().map(str::to_owned))
        .expect("Git must have staged the merge");
    let (writer, parent): (Vec<_>, Vec<_>) = frames.lines().partition(|line| {
        let frame: serde_json::Value = serde_json::from_str(line).unwrap();
        frame["sid"] == sid
    });
    let before = repo.daemon_total_completion_count();
    for (index, part) in [parent, writer].iter().enumerate() {
        let mut socket = git_ai::operations::daemon::open_local_socket_stream_with_timeout(
            &repo.daemon_trace_socket_path(),
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        socket
            .write_all((part.join("\n") + "\n").as_bytes())
            .unwrap();
        socket.flush().unwrap();
        drop(socket);
        repo.wait_for_daemon_total_completion_count(before, before + index as u64 + 1);
        repo.sync_daemon_force();
    }
    assert_eq!(repo.daemon_total_completion_count(), before + 2);
    merged(&repo, output);
}
