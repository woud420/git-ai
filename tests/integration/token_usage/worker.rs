use super::*;
use git_ai::model::repository::sqlite::open_with_memory_limits;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn ledger(path: &str) -> (i64, i64, i64) {
    open_with_memory_limits(path)
        .unwrap()
        .query_row(
            "SELECT coalesce(sum(messages),0), coalesce(sum(input),0), coalesce(sum(output),0)
         FROM token_usage_buckets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap()
}

const SESSION: &str = "01a00000-0000-7000-8000-0000000000aa";

fn rollout(repo: &TestRepo) -> PathBuf {
    let dir = repo.daemon_home_path().join(".codex/sessions/2026/08/31");
    fs::create_dir_all(&dir).unwrap();
    dir.join(format!("rollout-2026-08-31T15-00-01-{SESSION}.jsonl"))
}

fn report(ordinal: u64, input: u64, output: u64) -> String {
    format!(
        "{}\n",
        json!({
            "type": "event_msg",
            "ordinal": ordinal,
            "timestamp": chrono::Utc::now().to_rfc3339(),
            "payload": {"type": "token_count", "info": {
                "total_token_usage": {"input_tokens": input, "output_tokens": output}
            }}
        })
    )
}

fn checkpoint(repo: &TestRepo, path: &Path, n: u64) {
    let file = repo.path().join("tracked.txt");
    for event in ["PreToolUse", "PostToolUse"] {
        let input = json!({
            "cwd": repo.canonical_path(),
            "hook_event_name": event,
            "tool_name": "apply_patch",
            "tool_use_id": format!("call_{n}"),
            "session_id": SESSION,
            "transcript_path": path,
            "tool_input": {"patch": format!("*** Update File: {}\n@@ base\n+edit {n}\n",file.display())}
        });
        repo.git_ai(&["checkpoint", "codex", "--hook-input", &input.to_string()])
            .unwrap();
        if event == "PreToolUse" {
            fs::write(&file, format!("base\nedit {n}\n")).unwrap();
        }
    }
    repo.sync_daemon();
}

fn drain(repo: &TestRepo) {
    repo.git_ai(&["await", "--timeout", "30"]).unwrap();
}

#[test]
fn checkpoint_drains_tokens_across_batches_and_resumes_after_restart() {
    let (_dir, db) = crate::test_utils::isolated_metrics_db_path();
    let env = [("GIT_AI_TEST_METRICS_DB_PATH", db.as_str())];
    let mut repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep":false,"transcript_streaming":true}));
    });
    fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
    repo.stage_all_and_commit("seed").unwrap();
    let path = rollout(&repo);
    let meta = json!({
        "type": "session_meta",
        "payload": {"id": SESSION, "cwd": repo.canonical_path(), "model":"gpt-5"}
    });
    let limit = git_ai::operations::streams::token_usage::MAX_RECORDS;
    let fixture = format!(
        "{meta}\n{}{}{}",
        report(1, 5, 3),
        "{}\n".repeat(limit),
        report(2, 7, 8)
    );
    fs::write(&path, &fixture).unwrap();
    checkpoint(&repo, &path, 1);
    drain(&repo);
    assert_eq!(ledger(&db), (2, 7, 8));
    repo.restart_dedicated_daemon_with_env_for_test(&env);
    fs::write(&path, format!("{fixture}{}", report(3, 9, 12))).unwrap();
    checkpoint(&repo, &path, 2);
    drain(&repo);
    assert_eq!(ledger(&db), (3, 9, 12));
    let start = Instant::now();
    repo.shutdown_dedicated_daemon_for_test();
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn failed_write_is_retried_after_await_without_a_second_checkpoint() {
    let (_dir, db) = crate::test_utils::isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env_and_patch(&[("GIT_AI_TEST_METRICS_DB_PATH", &db)], |patch| {
            patch.feature_flags = Some(json!({"transcript_sweep": false}));
        });
    let conn = open_with_memory_limits(&db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER reject_token BEFORE INSERT ON token_usage_entries
        BEGIN SELECT RAISE(ABORT, 'injected batch failure'); END",
    )
    .unwrap();
    fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
    repo.stage_all_and_commit("seed").unwrap();
    let path = rollout(&repo);
    let meta = json!({
        "type": "session_meta",
        "payload": {"id": SESSION, "cwd": repo.canonical_path(), "model":"gpt-5"}
    });
    fs::write(&path, format!("{meta}\n{}", report(1, 12, 4))).unwrap();
    checkpoint(&repo, &path, 1);
    drain(&repo);
    assert_eq!(ledger(&db), (0, 0, 0));
    assert_eq!(
        conn.query_row("SELECT count(*) FROM token_usage_sources", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    conn.execute_batch("DROP TRIGGER reject_token").unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while ledger(&db) != (1, 12, 4) {
        assert!(Instant::now() < deadline, "failed batch was never retried");
        std::thread::sleep(Duration::from_millis(30));
    }
}

// Windows resolves the Claude home from a known folder independently of HOME.
fn claude_env<'a>(dir: &'a Path, db: &'a str) -> [(&'static str, &'a str); 2] {
    [
        ("GIT_AI_TEST_METRICS_DB_PATH", db),
        ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
    ]
}

fn claude_hook(repo: &TestRepo, dir: &Path, transcript: &Path, event: &str) {
    let input = json!({
        "cwd": repo.canonical_path(),
        "session_id": "fixture-session",
        "hook_event_name": event,
        "tool_name": "Edit",
        "tool_use_id": "edit-file",
        "transcript_path": transcript,
        "tool_input": {"file_path": repo.path().join("tracked.txt")},
    });
    repo.git_ai_with_env(
        &["checkpoint", "claude", "--hook-input", &input.to_string()],
        &[("CLAUDE_CONFIG_DIR", dir.to_str().unwrap())],
    )
    .unwrap();
}

#[test]
fn checkpoint_supplies_missing_repository_before_first_token_read() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let env = claude_env(dir.path(), &db);
    let repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep": false}));
    });
    let file = repo.path().join("tracked.txt");
    fs::write(&file, "base\n").unwrap();
    repo.stage_all_and_commit("seed").unwrap();
    let path = register(&repo, dir.path(), "fixture-session", None, 0);
    claude_hook(&repo, dir.path(), &path, "PreToolUse");
    fs::write(&file, "base\nedit\n").unwrap();
    claude_hook(&repo, dir.path(), &path, "PostToolUse");
    repo.sync_daemon();
    drain(&repo);
    assert_eq!(ledger(&db), (1, 7, 2));
}

#[test]
fn checkpoint_survives_full_queue_and_await_recovers_overflow() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let env = claude_env(dir.path(), &db);
    let repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep": false}));
    });
    let file = repo.path().join("tracked.txt");
    fs::write(&file, "base\n").unwrap();
    repo.stage_all_and_commit("seed").unwrap();
    let root = dir.path().join("projects/tokens");
    let agents = root.join("fixture-session/subagents");
    fs::create_dir_all(&agents).unwrap();
    let parent = root.join("fixture-session.jsonl");
    let sample = assistant("m", 1, chrono::Utc::now().timestamp_millis() as u64);
    fs::write(&parent, &sample).unwrap();
    // Hold the only writer while one checkpoint registers more than 64 work keys.
    const CHILDREN: i64 = 72;
    for i in 0..CHILDREN {
        fs::write(
            agents.join(format!("agent-{i}.jsonl")),
            sample.replace("fixture-session", &format!("agent-{i}")),
        )
        .unwrap();
    }
    claude_hook(&repo, dir.path(), &parent, "PreToolUse");
    fs::write(&file, "base\nedit\n").unwrap();
    let registry = open_with_memory_limits(registry_path(&repo)).unwrap();
    let writer = open_with_memory_limits(&db).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    claude_hook(&repo, dir.path(), &parent, "PostToolUse");
    repo.sync_daemon();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let registered = registry
            .query_row(
                "SELECT count(*) FROM tracked_streams WHERE tool='claude' AND stream_kind='transcript'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        if registered == CHILDREN + 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "only {registered} streams registered"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ledger(&db), (0, 0, 0));
    writer.execute_batch("ROLLBACK").unwrap();
    drain(&repo);
    assert_eq!(
        ledger(&db),
        (CHILDREN + 1, 7 * (CHILDREN + 1), CHILDREN + 1)
    );
}

fn registry_path(repo: &TestRepo) -> PathBuf {
    repo.daemon_home_path()
        .join(".git-ai/internal/transcripts-db")
}

// Register a source that needs no further session work. A token sweep still
// needs to read it from its own cursor.
fn register(
    repo: &TestRepo,
    dir: &Path,
    id: &str,
    work_dir: Option<PathBuf>,
    age_days: u64,
) -> PathBuf {
    use git_ai::model::authorship_log_serialization::generate_session_id;
    use git_ai::operations::streams::{
        StreamRecord, StreamsDatabase, WatermarkType, sweep::StreamFormat,
    };

    let root = dir.join("projects/tokens");
    fs::create_dir_all(&root).unwrap();
    let path = root.join(format!("{id}.jsonl"));
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let line = assistant("sample", 2, now).replace("fixture-session", id);
    fs::write(&path, &line).unwrap();
    let modified = std::time::SystemTime::now() - Duration::from_secs(age_days * 86400);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let path = path.canonicalize().unwrap();
    let seconds = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let registry = StreamsDatabase::open(registry_path(repo)).unwrap();
    registry
        .insert_stream(&StreamRecord {
            session_id: generate_session_id(id, "claude"),
            stream_kind: "transcript".into(),
            tool: "claude".into(),
            stream_path: path.display().to_string(),
            stream_format: StreamFormat::ClaudeJsonl,
            watermark_type: WatermarkType::ByteOffset,
            watermark_value: line.len().to_string(),
            external_session_id: id.into(),
            external_parent_session_id: None,
            first_seen_at: seconds,
            last_processed_at: seconds,
            last_known_size: line.len() as i64,
            last_modified: Some(seconds),
            processing_errors: 0,
            last_error: None,
            repo_work_dir: work_dir.map(|dir| dir.display().to_string()),
        })
        .unwrap();
    path
}

#[test]
fn startup_sweep_only_catches_up_recent_authorized_sources() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let env = claude_env(dir.path(), &db);
    let mut repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep": true}));
    });
    repo.sync_daemon();
    drain(&repo);
    register(&repo, dir.path(), "recent", Some(repo.canonical_path()), 0);
    register(
        &repo,
        dir.path(),
        "history",
        Some(repo.canonical_path()),
        32,
    );
    register(&repo, dir.path(), "no-context", None, 0);
    register(
        &repo,
        dir.path(),
        "missing",
        Some(repo.path().join("unavailable")),
        0,
    );
    assert_eq!(ledger(&db), (0, 0, 0));
    repo.restart_dedicated_daemon_with_env_for_test(&env);
    drain(&repo);
    let conn = open_with_memory_limits(&db).unwrap();
    for id in ["recent", "history", "no-context", "missing"] {
        let source = Cursor::new(Tool::Claude, id).unwrap().source;
        let present: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM token_usage_sources WHERE source=?1)",
                [&source],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            present,
            id == "recent",
            "unexpected collection state for {id}"
        );
    }
    assert_eq!(ledger(&db), (1, 7, 2));
}
