use super::*;

const CHECKPOINT: &str = "base\nfirst AI\nsecond AI\n";
const REPLACED: &str = "base\nfirst AI\nexternal\n";

fn merge(
    repo: &TestRepo,
    options: &[&str],
    ours: &std::path::Path,
    original: &str,
    incoming: &str,
) -> std::process::Output {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let other = dir.path().join("other");
    fs::write(&base, original).unwrap();
    fs::write(&other, incoming).unwrap();
    let mut args = vec!["merge-file"];
    args.extend_from_slice(options);
    args.extend([
        ours.to_str().unwrap(),
        base.to_str().unwrap(),
        other.to_str().unwrap(),
    ]);
    let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
    let before = repo.daemon_total_completion_count();
    let result = RawGitCommand::with_git_c(repo.path(), &args)
        .env("GIT_TRACE2_EVENT", target)
        .env("GIT_TRACE2_EVENT_NESTING", "0")
        .output()
        .unwrap();
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    repo.sync_daemon_force();
    result
}

#[test]
fn identical_input_then_clean_merge_keeps_only_the_survivor() {
    let repo = pending();
    let ours = repo.path().join("f");
    let output = merge(&repo, &[], &ours, CHECKPOINT, REPLACED);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(&ours).unwrap(), REPLACED);
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, REPLACED.trim_end(), &[2]);
}

#[test]
fn conflict_keeps_our_lines_and_leaves_delimiters_and_theirs_unclaimed() {
    let repo = pending();
    let ours = repo.path().join("f");
    let output = merge(
        &repo,
        &["-L", "our", "-L", "base", "-L", "incoming"],
        &ours,
        "base\nfirst AI\nold\n",
        REPLACED,
    );
    assert_eq!(output.status.code(), Some(1));
    repo.git(&["add", "f"]).unwrap();
    publish(
        &repo,
        "base\nfirst AI\n<<<<<<< our\nsecond AI\n=======\nexternal\n>>>>>>> incoming",
        &[2, 4],
    );
}

#[test]
fn stdout_and_binary_rejection_leave_checkpointed_bytes_and_lines_alone() {
    let repo = pending();
    let ours = repo.path().join("f");
    let output = merge(&repo, &["-p"], &ours, CHECKPOINT, REPLACED);
    assert!(output.status.success());
    assert_eq!(String::from_utf8(output.stdout).unwrap(), REPLACED);
    let output = merge(&repo, &[], &ours, CHECKPOINT, "binary\0file\n");
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(&ours).unwrap(), CHECKPOINT);
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, CHECKPOINT.trim_end(), &[2, 3]);
}

#[test]
fn explicit_root_and_repeated_content_do_not_duplicate_the_original_claim() {
    let repo = pending();
    let result = "base\nfirst AI\nfirst AI\nsecond AI\n";
    let output = merge(
        &repo,
        &["--"],
        std::path::Path::new("f"),
        CHECKPOINT,
        result,
    );
    assert!(output.status.success());
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, result.trim_end(), &[2, 4]);
}

#[test]
fn output_outside_the_checkout_and_stdout_do_not_tighten_an_unrelated_commit() {
    let repo = pending();
    let temp = tempfile::tempdir().unwrap();
    let outside = temp.path().join("f");
    fs::write(&outside, CHECKPOINT).unwrap();
    let output = merge(&repo, &[], &outside, CHECKPOINT, REPLACED);
    assert!(output.status.success());
    assert_eq!(fs::read_to_string(outside).unwrap(), REPLACED);
    let ours = repo.path().join("f");
    let output = merge(&repo, &["--stdout"], &ours, CHECKPOINT, REPLACED);
    assert!(output.status.success());
    let result = "base\nfirst AI\nsecond AI\nextra\n";
    fs::write(ours, result).unwrap();
    repo.git(&["add", "f"]).unwrap();
    publish(&repo, result.trim_end(), &[2, 3, 4]);
}

#[test]
fn a_later_checkpoint_survives_publishing_the_earlier_merge() {
    let repo = pending();
    let ours = repo.path().join("f");
    assert!(
        merge(&repo, &[], &ours, CHECKPOINT, REPLACED)
            .status
            .success()
    );
    repo.git(&["add", "f"]).unwrap();
    // Record an unclaimed boundary before the known-human edit.
    repo.git_ai(&["checkpoint", "human", "f"]).unwrap();
    fs::write(ours, format!("{REPLACED}later\n")).unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "f"])
        .unwrap();
    publish(&repo, REPLACED.trim_end(), &[2]);
    repo.stage_all_and_commit("later edit").unwrap();
    TestFile::assert_committed_blame_output(
        &committed(&repo),
        crate::lines![
            "base".unattributed_human(),
            "first AI".ai(),
            "external".unattributed_human(),
            "later".human()
        ],
    );
}
