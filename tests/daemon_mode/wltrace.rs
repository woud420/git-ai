use super::*;

#[test]
fn wltrace_records_working_log_read_append_and_gc() {
    let trace_dir = tempfile::tempdir().expect("create WLTRACE directory");
    let trace_path = trace_dir.path().join("working-log.trace");
    let trace_path_string = trace_path.to_string_lossy().into_owned();
    let repo = TestRepo::new_with_daemon_env(&[("GIT_AI_WLTRACE", &trace_path_string)]);

    let mut file = repo.filename("traced.txt");
    file.set_contents(lines!["AI content".ai()]);
    repo.stage_all_and_commit("Trace working-log lifecycle")
        .expect("traced commit should succeed");
    file.assert_committed_lines(lines!["AI content".ai()]);

    let trace = fs::read_to_string(&trace_path).expect("read WLTRACE output");
    for operation in [
        "op=working_log.read",
        "op=working_log.append",
        "op=working_log.gc.archive",
    ] {
        assert!(
            trace.contains(operation),
            "WLTRACE output missing {operation}:\n{trace}"
        );
    }
}

/// Post-commit works from one parsed copy of the checkpoint journal. Every
/// extra read parses the whole journal again.
#[test]
fn commit_and_amend_read_the_checkpoint_journal_once() {
    let trace_dir = tempfile::tempdir().expect("create WLTRACE directory");
    let trace_path = trace_dir.path().join("working-log.trace");
    let trace_path_string = trace_path.to_string_lossy().into_owned();
    let repo = TestRepo::new_with_daemon_env(&[("GIT_AI_WLTRACE", &trace_path_string)]);
    let file_path = repo.path().join("traced.txt");
    let mut file = repo.filename("traced.txt");

    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Base").unwrap();
    let base = repo.git(&["rev-parse", "HEAD"]).unwrap();

    fs::write(&file_path, "base\nfirst\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "traced.txt"])
        .unwrap();
    fs::write(&file_path, "base\nfirst\nsecond\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "traced.txt"])
        .unwrap();
    repo.stage_all_and_commit("Commit").unwrap();
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "first".ai(),
        "second".human(),
    ]);
    let committed = repo.git(&["rev-parse", "HEAD"]).unwrap();

    fs::write(&file_path, "base\nfirst\nsecond\nthird\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "traced.txt"])
        .unwrap();
    repo.git(&["add", "."]).unwrap();
    repo.git(&["commit", "--amend", "-m", "Amended"]).unwrap();
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "first".ai(),
        "second".human(),
        "third".ai(),
    ]);

    let trace = fs::read_to_string(&trace_path).expect("read WLTRACE output");
    for (operation, working_log) in [("commit", base.trim()), ("amend", committed.trim())] {
        let events: Vec<&str> = trace
            .lines()
            .filter(|line| line.contains(working_log))
            .collect();
        let archived = events
            .iter()
            .position(|line| line.contains("op=working_log.gc.archive"))
            .unwrap_or_else(|| panic!("{operation} did not archive its working log:\n{trace}"));
        let last_append = events[..archived]
            .iter()
            .rposition(|line| line.contains("op=working_log.append.end"))
            .unwrap_or_else(|| panic!("{operation} had no checkpoints:\n{trace}"));
        let reads = events[last_append..archived]
            .iter()
            .filter(|line| line.contains("op=working_log.read "))
            .count();
        assert_eq!(reads, 1, "{operation} journal reads:\n{trace}");
    }
}
