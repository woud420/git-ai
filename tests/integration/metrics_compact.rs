use crate::repos::test_repo::TestRepo;
use git_ai::model::repository::sqlite::open_with_memory_limits;

#[test]
fn compact_uses_daemon_policy_and_reclaims_existing_storage() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    let db = open_with_memory_limits(&path).unwrap();
    db.execute_batch("PRAGMA auto_vacuum=NONE; CREATE TABLE existing (id INTEGER);")
        .unwrap();
    let repo = TestRepo::new_with_daemon_env(&[
        ("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap()),
        ("GIT_AI_METRICS_RETENTION_DAYS", "30"),
    ]);
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<256)
         INSERT INTO metrics(event_json, event_ts)
         SELECT hex(zeroblob(4096)), unixepoch()-31*86400 FROM n;
         INSERT INTO metrics(event_json, event_ts) VALUES ('{}',unixepoch()-29*86400);
         INSERT OR REPLACE INTO schema_metadata(key,value) VALUES('metrics_last_prune_ts',unixepoch());
         PRAGMA wal_checkpoint(TRUNCATE);"
    ).unwrap();
    let before = path.metadata().unwrap().len();
    let report = repo
        .git_ai_with_env(
            &["metrics-db", "compact"],
            &[("GIT_AI_METRICS_RETENTION_DAYS", "1")],
        )
        .unwrap();
    assert!(
        report.contains("256") && report.contains("30 days"),
        "{report}"
    );
    assert!(path.metadata().unwrap().len() < before);
    assert_eq!(
        dir.path()
            .join("metrics.db-wal")
            .metadata()
            .map(|m| m.len())
            .unwrap_or(0),
        0
    );
    let remaining: i64 = db
        .query_row(
            "SELECT count(*) FROM metrics WHERE event_json='{}'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 1);
    let mode: i64 = db
        .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
        .unwrap();
    assert_eq!(mode, 1);
    let again = repo.git_ai(&["metrics-db", "compact"]).unwrap();
    assert!(again.contains("deleted 0 "), "{again}");
}

#[test]
fn compact_requires_an_explicit_command_and_a_running_daemon() {
    let repo = TestRepo::new_dedicated_daemon();
    let help = repo.git_ai(&["metrics-db", "--help"]).unwrap();
    assert!(help.contains("never uploaded"));
    assert!(repo.git_ai(&["metrics-db", "compact", "--force"]).is_err());
    repo.shutdown_dedicated_daemon_for_test();
    let error = repo
        .git_ai_without_pre_sync_for_test(&["metrics-db", "compact"])
        .unwrap_err();
    assert!(error.contains("git-ai bg start"), "{error}");
}

#[test]
fn compact_preserves_pending_events_on_policy_errors() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    let repo = TestRepo::new_with_daemon_env(&[
        ("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap()),
        ("GIT_AI_METRICS_RETENTION_DAYS", "0"),
    ]);
    let db = open_with_memory_limits(&path).unwrap();
    db.execute(
        "INSERT INTO metrics(event_json, event_ts) VALUES ('{}', 1)",
        [],
    )
    .unwrap();
    let error = repo.git_ai(&["metrics-db", "compact"]).unwrap_err();
    assert!(error.contains("GIT_AI_METRICS_RETENTION_DAYS"), "{error}");
    assert_eq!(
        db.query_row("SELECT count(*) FROM metrics WHERE event_ts=1", [], |r| r
            .get::<_, i64>(
            0
        ))
        .unwrap(),
        1
    );
}

#[test]
fn daemon_persists_submissions_while_compaction_holds_the_writer() {
    use git_ai::model::telemetry::TelemetryEnvelope;
    use git_ai::operations::daemon::{ControlRequest, send_control_request};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap())]);
    let observer = open_with_memory_limits(&path).unwrap();
    observer
        .execute(
            "INSERT INTO metrics(event_json,event_ts) VALUES ('expired',1)",
            [],
        )
        .unwrap();
    // Pin a real WAL snapshot. The daemon can commit its prune and vacuum,
    // but cannot finish TRUNCATE until this reader releases the old pages.
    let snapshot = open_with_memory_limits(&path).unwrap();
    snapshot
        .execute_batch("BEGIN; SELECT count(*) FROM metrics;")
        .unwrap();
    let mut command =
        repo.git_ai_command_without_pre_sync_for_test(&["metrics-db", "compact"], &[]);
    let mut compact = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while observer
        .query_row("SELECT count(*) FROM metrics WHERE event_ts=1", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
        != 0
    {
        assert!(
            Instant::now() < deadline && compact.try_wait().unwrap().is_none(),
            "prune did not commit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let socket = repo.daemon_control_socket_path();
    let busy = send_control_request(&socket, &ControlRequest::CompactMetrics).unwrap();
    assert!(!busy.ok && busy.error.unwrap().contains("already running"));
    let event: git_ai::metrics::MetricEvent = serde_json::from_value(serde_json::json!({
        "t": chrono::Utc::now().timestamp(), "e":5, "a":{"20":"codex","24":"during-compact"}, "v":{}
    }))
    .unwrap();
    let response = send_control_request(
        &socket,
        &ControlRequest::SubmitTelemetry {
            envelopes: vec![TelemetryEnvelope::Metrics {
                events: vec![event],
            }],
        },
    )
    .unwrap();
    assert!(response.ok);
    assert!(
        compact.try_wait().unwrap().is_none(),
        "reader should still hold the checkpoint"
    );
    snapshot.execute_batch("COMMIT").unwrap();
    let output = compact.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let count = observer
            .query_row(
                "SELECT count(*) FROM metrics WHERE session_id='during-compact'",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap();
        if count != 0 {
            assert_eq!(count, 1);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "submitted event did not reach disk"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
#[test]
fn compact_large_live_store_bounds_daemon_peak_memory() {
    use git_ai::operations::daemon::{DaemonConfig, read_daemon_pid};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap())]);
    let pid = read_daemon_pid(&DaemonConfig::from_home(&repo.daemon_home_path())).unwrap();
    let peak_kib = || {
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("VmHWM:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    };
    // Populate from the test process. A mostly expired fixture would hide
    // a copy of the entire retained store in the daemon's address space.
    let db = open_with_memory_limits(&path).unwrap();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<16384)
         INSERT INTO metrics(event_json,event_ts,event_kind)
         SELECT hex(zeroblob(1600)),unixepoch(),1 FROM n;
         INSERT INTO token_usage_sources(source,tool,parser,cursor,observed_ms)
         VALUES(zeroblob(32),'test','test',x'01',1);
         PRAGMA wal_checkpoint(TRUNCATE);",
    )
    .unwrap();
    let before = peak_kib();
    repo.git_ai(&["metrics-db", "compact"]).unwrap();
    let growth = peak_kib().saturating_sub(before);
    assert!(growth < 32 * 1024, "daemon peak grew by {growth} KiB");
    let count = |sql: &str| db.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(
        count("SELECT count(*) FROM metrics WHERE length(event_json)=3200"),
        16384
    );
    assert_eq!(
        count("SELECT count(*) FROM token_usage_sources WHERE tool='test'"),
        1
    );
    assert_eq!(
        count("SELECT count(*) FROM pragma_integrity_check WHERE integrity_check!='ok'"),
        0
    );
}
