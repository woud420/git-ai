use super::*;
use repos::test_repo::RawGitCommand;

// Create an existing, unrelated branch whose tree happens to contain the
// pending bytes. Pointing HEAD at it must never publish a new authorship note.
fn staged() -> (TestRepo, String, String) {
    let repo = TestRepo::new();
    setup_initial_commit(&repo);
    let before = head_sha(&repo);
    fs::write(repo.path().join("pending"), "checkpointed\n").unwrap();
    raw_untraced_git(&repo, &["add", "pending"]);
    let tree = raw_untraced_git(&repo, &["write-tree"]);
    let tip = raw_untraced_git(
        &repo,
        &[
            "commit-tree",
            tree.trim(),
            "-p",
            &before,
            "-m",
            "independent",
        ],
    )
    .trim()
    .to_owned();
    raw_untraced_git(&repo, &["branch", "existing", &tip]);
    repo.git_ai(&["checkpoint", "mock_ai", "pending"]).unwrap();
    repo.sync_daemon();
    assert!(open_repo(&repo).storage.has_working_log(&before));
    assert!(repo.read_authorship_note(&tip).is_none());
    (repo, before, tip)
}

fn run_stdin(repo: &TestRepo, args: &[&str], data: &str) -> String {
    let baseline = repo.daemon_total_completion_count();
    let output = raw_traced_git_stdin(repo, args, data);
    repo.wait_for_daemon_total_completion_count(baseline, baseline + 1);
    repo.sync_daemon();
    output
}

fn untouched(repo: &TestRepo, before: &str, tip: &str) {
    let note = repo.read_authorship_note(tip);
    if let Some(note) = note {
        let log = AuthorshipLog::deserialize_from_string(&note).unwrap();
        assert!(
            ai_attested_lines_for_file(&log, "pending").is_empty(),
            "credited pending line without reliable publication evidence"
        );
    }
    assert!(
        open_repo(repo).storage.has_working_log(before),
        "consumed pending evidence"
    );
}

fn supported(repo: &TestRepo, args: &[&str], input: &str) -> bool {
    let output = RawGitCommand::with_git_c(repo.path(), args)
        .with_stdin(input.as_bytes())
        .output()
        .unwrap();
    if output.status.success() {
        return true;
    }
    let err = String::from_utf8_lossy(&output.stderr);
    assert!(
        err.contains("unknown option")
            || err.contains("unknown command")
            || err.contains("unknown switch"),
        "{err}"
    );
    false
}

#[test]
fn stdin_symbolic_update_is_not_a_new_commit() {
    let (repo, before, tip) = staged();
    if !supported(
        &repo,
        &["update-ref", "--no-deref", "--stdin"],
        "start\nsymref-verify HEAD refs/heads/main\nabort\n",
    ) {
        return;
    }
    run_stdin(
        &repo,
        &["update-ref", "--stdin"],
        "start\nsymref-update HEAD refs/heads/existing\nprepare\ncommit\n",
    );
    assert_eq!(head_sha(&repo), tip);
    assert_eq!(repo.current_branch(), "existing");
    untouched(&repo, &before, &tip);
}

#[test]
fn aborted_stdin_must_not_consume_a_preceding_symbolic_ref_change() {
    let (repo, before, tip) = staged();
    raw_traced_git(&repo, &["symbolic-ref", "HEAD", "refs/heads/existing"]);
    repo.sync_daemon();
    run_stdin(&repo, &["update-ref", "--stdin"], "start\nabort\n");
    assert_eq!(head_sha(&repo), tip);
    untouched(&repo, &before, &tip);
}

#[test]
fn partial_batch_cannot_import_the_rejected_head_transition() {
    let (repo, before, tip) = staged();
    if !supported(&repo, &["update-ref", "--batch-updates", "--stdin"], "") {
        return;
    }
    let output = run_stdin(
        &repo,
        &["update-ref", "--batch-updates", "--stdin"],
        &format!("update HEAD {tip} {tip}\ncreate refs/heads/accepted {before}\n"),
    );
    assert!(output.contains("rejected"), "{output}");
    assert_eq!(head_sha(&repo), before);
    assert_eq!(
        raw_untraced_git(&repo, &["rev-parse", "accepted"]).trim(),
        before
    );
    untouched(&repo, &before, &tip);
}

#[test]
fn fabricated_head_row_must_not_become_commit_evidence_for_a_later_aborted_transaction() {
    let (repo, before, tip) = staged();
    let help = RawGitCommand::with_git_c(repo.path(), &["reflog", "-h"])
        .output()
        .unwrap();
    if !combined_output(
        String::from_utf8_lossy(&help.stdout).into_owned(),
        String::from_utf8_lossy(&help.stderr).into_owned(),
    )
    .contains("reflog write ")
    {
        return;
    }
    raw_traced_git(
        &repo,
        &["reflog", "write", "HEAD", &before, &tip, "commit: invented"],
    );
    assert_eq!(head_sha(&repo), before);
    run_stdin(&repo, &["update-ref", "--stdin"], "start\nabort\n");
    untouched(&repo, &before, &tip);
}

#[test]
fn nul_delimited_update_still_publishes_unambiguous_new_content() {
    publish_with_reason("publish");
}

#[test]
fn an_option_like_reflog_reason_does_not_enable_batch_mode() {
    publish_with_reason("--batch-updates");
}

fn new_publication() -> (TestRepo, String, String) {
    let (repo, before, _) = staged();
    let tree = raw_untraced_git(&repo, &["write-tree"]);
    let tip = raw_untraced_git(
        &repo,
        &[
            "commit-tree",
            tree.trim(),
            "-p",
            &before,
            "-m",
            "new publication",
        ],
    )
    .trim()
    .to_owned();
    (repo, before, tip)
}

#[test]
fn abbreviated_batch_cannot_publish_an_unidentified_subset() {
    let (repo, before, tip) = new_publication();
    let args = ["update-ref", "--stdin", "--batch"];
    if !supported(&repo, &args, "") {
        return;
    }
    let output = run_stdin(
        &repo,
        &args,
        &format!("update HEAD {tip} {before}\ncreate refs/heads/existing {before}\n"),
    );
    assert!(output.contains("rejected"), "{output}");
    assert_eq!(head_sha(&repo), tip);
    untouched(&repo, &before, &tip);
}

fn publish_with_reason(reason: &str) {
    let (repo, before, tip) = new_publication();
    run_stdin(
        &repo,
        &["update-ref", "-z", "--stdin", "-m", reason],
        &format!("update HEAD\0{tip}\0{before}\0"),
    );
    assert_eq!(head_sha(&repo), tip);
    let note = repo.require_authorship_log(&tip);
    assert_eq!(ai_attested_lines_for_file(&note, "pending"), [1].into());
}

#[test]
fn same_oid_switch_then_publication_keeps_credit_without_rewriting_the_base() {
    let (repo, before, existing) = staged();
    let old = repo.read_authorship_note(&before);
    raw_untraced_git(&repo, &["branch", "equal", &before]);
    repo.git(&[
        "symbolic-ref",
        "-m",
        "point at equal",
        "HEAD",
        "refs/heads/equal",
    ])
    .unwrap();
    assert_eq!(
        repo.git(&["symbolic-ref", "-q", "HEAD"]).unwrap().trim(),
        "refs/heads/equal"
    );
    let commit = repo.commit("after switch").unwrap();
    assert_eq!(repo.read_authorship_note(&before), old);
    assert_eq!(
        ai_attested_lines_for_file(&commit.authorship_log, "pending"),
        [1].into()
    );
    assert!(repo.read_authorship_note(&existing).is_none());
}

#[test]
fn no_deref_symbolic_switch_does_not_publish_an_existing_commit() {
    let (repo, before, tip) = staged();
    if !supported(
        &repo,
        &["update-ref", "--no-deref", "--stdin"],
        "start\nsymref-verify HEAD refs/heads/main\nabort\n",
    ) {
        return;
    }
    run_stdin(
        &repo,
        &["update-ref", "--no-deref", "--stdin"],
        "symref-update HEAD refs/heads/existing\n",
    );
    assert_eq!(repo.current_branch(), "existing");
    assert_eq!(head_sha(&repo), tip);
    untouched(&repo, &before, &tip);
}

#[test]
fn aborted_stdin_never_consumes_a_later_named_commit() {
    let (repo, before, tip) = staged();
    let trace = tempfile::NamedTempFile::new().unwrap();
    let output = RawGitCommand::with_git_c(repo.path(), &["update-ref", "--stdin"])
        .env("GIT_TRACE2_EVENT", trace.path().to_str().unwrap())
        .with_stdin(b"start\nabort\n")
        .output()
        .unwrap();
    assert!(output.status.success());
    let commit_trace = tempfile::NamedTempFile::new().unwrap();
    raw_git_trace_to_file(&repo, &["commit", "-m", "later"], commit_trace.path());
    let actual = head_sha(&repo);
    let baseline = repo.daemon_total_completion_count();
    replay_trace_file_to_daemon(&repo, trace.path());
    repo.wait_for_daemon_total_completion_count(baseline, baseline + 1);
    repo.sync_daemon();
    untouched(&repo, &before, &tip);
    assert!(repo.read_authorship_note(&actual).is_none());
    let baseline = repo.daemon_total_completion_count();
    replay_trace_file_to_daemon(&repo, commit_trace.path());
    repo.wait_for_daemon_total_completion_count(baseline, baseline + 1);
    repo.sync_daemon();
    let note = repo.require_authorship_log(&actual);
    assert_eq!(ai_attested_lines_for_file(&note, "pending"), [1].into());
}
