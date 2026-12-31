use super::fixtures::*;
use super::*;
use git_ai::model::repository::metrics_db::MetricsDatabase;
use git_ai::model::repository::sqlite::open_with_memory_limits;
use git_ai::operations::git::path_format::normalize_to_posix;
use std::path::Path;

const DAY: u64 = 86_400_000;

#[test]
fn backfill_counts_old_history_once_without_rebuilding_expired_detail() {
    let (tmp, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = tmp.path();
    let repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        40,
    );
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let rows = [
        assistant("expired", 32, now - 366 * DAY),
        assistant("archived", 8, now - 120 * DAY),
        assistant("live", 1, now),
    ];
    fs::write(path, rows.concat()).unwrap();
    for args in [
        vec!["backfill-tokens"],
        vec!["backfill-tokens", "--restart"],
    ] {
        repo.git_ai_with_env(&args, &env).unwrap();
        assert_eq!(ledger(&db), (2, 14, 9));
        let conn = open_with_memory_limits(&db).unwrap();
        let detail: (i64, i64) = conn
            .query_row(
                "SELECT count(*), sum(output) FROM token_usage_entries",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(detail, (1, 1));
        let saved = MetricsDatabase::open_at_path(Path::new(&db))
            .unwrap()
            .token_cursor(&start(Tool::Claude).source)
            .unwrap()
            .unwrap();
        assert_eq!(saved.offset, rows.concat().len() as u64);
    }
}

#[test]
fn backfill_rechecks_repository_consent_before_each_read() {
    let (tmp, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = tmp.path();
    let mut repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    let root = repo.canonical_path();
    let path = register(&repo, dir, "fixture-session", Some(root.clone()), 0);
    register(&repo, dir, "without-context", None, 0);
    register(&repo, dir, "missing-repo", Some(dir.join("gone")), 0);
    let run = |repo: &TestRepo| repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert!(run(&repo).contains("2 skipped"));
    assert_eq!(ledger(&db), (1, 7, 2));
    let saved = fs::metadata(&path).unwrap().len();
    let line = assistant("later", 6, chrono::Utc::now().timestamp_millis() as u64);
    File::options()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(line.as_bytes())
        .unwrap();

    // Exclude the otherwise allowed directory using the real config field.
    let config = repo.test_home_path().join(".git-ai/config.json");
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
    value["exclude_repositories"] = json!([normalize_to_posix(&root.to_string_lossy())]);
    fs::write(&config, value.to_string()).unwrap();
    assert!(run(&repo).contains("3 skipped"));
    assert_eq!(ledger(&db), (1, 7, 2));
    repo.patch_git_ai_config(|p| p.allowed_repositories = Some(vec![]));
    assert!(run(&repo).contains("3 skipped"));
    let cursor = MetricsDatabase::open_at_path(Path::new(&db))
        .unwrap()
        .token_cursor(&start(Tool::Claude).source)
        .unwrap()
        .unwrap();
    assert_eq!(cursor.offset, saved);
    assert_eq!(ledger(&db), (1, 7, 2));
    repo.allow_only_self_for_collection();
    assert!(run(&repo).contains("2 skipped"));
    assert_eq!(ledger(&db), (2, 14, 8));
}

#[test]
fn token_tables_omit_content_and_only_metrics_are_dequeued_after_reingest_all() {
    use git_ai::metrics::{EventAttributes, MetricEvent, PosEncoded, SessionEventValues};
    use rusqlite::types::ValueRef;
    let (tmp, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = tmp.path();
    let repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        0,
    );
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let prompt = json!({"type":"user","message":{"content":"private-question-string"}});
    let mut answer: serde_json::Value =
        serde_json::from_str(&assistant("private-message-id", 3, now)).unwrap();
    answer["message"]["content"] = json!([
        {"type":"text", "text":"private-answer-string"},
        {"type":"tool_use", "input":{"args":"private-tool-argument", "target":path}}
    ]);
    let old = assistant("retired-message-id", 6, now - 120 * DAY);
    fs::write(&path, format!("{prompt}\n{answer}\n{old}")).unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(&db), (2, 14, 9));

    let conn = open_with_memory_limits(&db).unwrap();
    let mut tables = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type='table' AND name GLOB 'token_usage_*'")
        .unwrap();
    let mut populated = 0;
    for name in tables.query_map([], |r| r.get::<_, String>(0)).unwrap() {
        let name = name.unwrap();
        let mut query = conn.prepare(&format!("SELECT * FROM {name}")).unwrap();
        let mut rows = query.query([]).unwrap();
        let mut seen = false;
        while let Some(row) = rows.next().unwrap() {
            seen = true;
            for index in 0..row.as_ref().column_count() {
                if let ValueRef::Blob(bytes) | ValueRef::Text(bytes) = row.get_ref(index).unwrap() {
                    let data = String::from_utf8_lossy(bytes);
                    for private in [
                        "private-question-string",
                        "private-answer-string",
                        "private-tool-argument",
                        "fixture-session",
                        "private-message-id",
                        "retired-message-id",
                        "never retain this",
                        "/private/prompt",
                        "projects/tokens",
                        ".jsonl",
                        "sessionId",
                        "input_tokens",
                        &repo.canonical_path().to_string_lossy(),
                    ] {
                        assert!(
                            !data.contains(private),
                            "unexpected content in {name} column {index}"
                        );
                    }
                }
            }
        }
        if seen {
            populated += 1;
        }
    }
    assert_eq!(populated, 4);

    let mut metrics = MetricsDatabase::open_at_path(Path::new(&db)).unwrap();
    let dequeue = |db: &mut MetricsDatabase| {
        db.dequeue_pending_batch_with_byte_limit(100, 1 << 20)
            .unwrap()
    };
    assert!(dequeue(&mut metrics).is_empty());
    let event = MetricEvent::from_values_with_timestamp(
        SessionEventValues::new(json!({"test":"ordinary-event"})),
        EventAttributes::with_version("test").to_sparse(),
        Some((now / 1000) as u32),
    );
    let payload = serde_json::to_string(&event).unwrap();
    metrics
        .insert_events_with_delivered_ts(std::slice::from_ref(&payload), Some(now / 1000))
        .unwrap();
    let result = repo.git_ai_with_env(&["reingest", "--all"], &env).unwrap();
    assert!(result.contains("reset 1 metric event(s)"), "{result}");
    let batch = dequeue(&mut metrics);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].event_json, payload);
    assert!(dequeue(&mut metrics).is_empty());
    assert_eq!(ledger(&db), (2, 14, 9));
}

#[test]
fn daemon_retires_old_detail_and_recognizes_an_unchanged_returning_file() {
    use std::time::{Duration, Instant};

    let (tmp, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = tmp.path();
    let mut repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        0,
    );
    repo.sync_daemon();
    repo.shutdown_dedicated_daemon_for_test();

    // Emulate a daemon that has been offline for 100 days.
    let time = chrono::Utc::now().timestamp_millis() as u64 - 100 * DAY;
    let original = assistant("archived", 4, time);
    let parsed = read(original.as_bytes(), &start(Tool::Claude));
    MetricsDatabase::open_at_path(Path::new(&db))
        .unwrap()
        .store_token_batch(&parsed.prepare(time).unwrap())
        .unwrap();
    fs::remove_file(&path).unwrap();
    let conn = open_with_memory_limits(&db).unwrap();
    conn.execute(
        "DELETE FROM schema_metadata WHERE key='token_cleanup_ms'",
        [],
    )
    .unwrap();
    let missing = || {
        conn.query_row(
            "SELECT missing_since_ms IS NOT NULL FROM token_usage_sources",
            [],
            |r| r.get::<_, bool>(0),
        )
        .unwrap()
    };
    assert!(!missing());
    repo.restart_dedicated_daemon_with_env_for_test(&env);
    let start = Instant::now();
    while !missing() && start.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(missing());
    assert_eq!(
        conn.query_row("SELECT count(*) FROM token_usage_entries", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(ledger(&db), (1, 7, 4));
    fs::write(&path, original).unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert!(!missing());
    repo.git_ai_with_env(&["backfill-tokens", "--restart"], &env)
        .unwrap();
    assert_eq!(ledger(&db), (1, 7, 4));
}
