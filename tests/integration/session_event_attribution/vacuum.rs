use super::{
    MetricEvent, TestRepo, assert_session_attests_lines, file_mtime_secs, insert_session_event,
};
use git_ai::model::repository::sqlite::open_with_memory_limits;
use git_ai::operations::daemon::{
    ControlRequest, ControlResponse, DAEMON_CONTROL_RESPONSE_TIMEOUT, TelemetryEnvelope,
    send_control_request, send_control_request_with_timeout,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

// These fixtures run private daemons with a writer held inside VACUUM.
// On Windows, concurrent fixtures can exhaust the control pipe response budget.
// Use one named lock across fixtures and keep the races within each test.
struct Gate(PathBuf);

impl Drop for Gate {
    fn drop(&mut self) {
        let _ = fs::create_dir(self.0.join("release"));
    }
}

fn fixture(dir: &Path) -> (TestRepo, PathBuf) {
    fixture_with_sweep(dir, false)
}

fn fixture_with_sweep(dir: &Path, sweep: bool) -> (TestRepo, PathBuf) {
    let path = dir.join("metrics.db");
    let db = open_with_memory_limits(&path).unwrap();
    db.execute_batch("PRAGMA auto_vacuum=NONE; CREATE TABLE legacy (id INTEGER);")
        .unwrap();
    let repo = TestRepo::new_with_daemon_env_and_patch(
        &[
            ("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap()),
            ("GIT_AI_TEST_VACUUM_GATE", dir.to_str().unwrap()),
            ("GIT_AI_METRICS_RETENTION_DAYS", "30"),
            ("CODEX_HOME", dir.to_str().unwrap()),
        ],
        |patch| {
            if sweep {
                patch.feature_flags = Some(serde_json::json!({
                    "transcript_streaming": true,
                    "transcript_sweep": true
                }));
            }
        },
    );
    // Plenty of live rows for the VM progress callback. No competing sessions.
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<4096)
         INSERT INTO metrics(event_json,event_ts,event_kind)
         SELECT '{}',unixepoch()-86400,1 FROM n;
         INSERT OR REPLACE INTO schema_metadata VALUES('metrics_last_prune_ts',unixepoch());
         INSERT INTO metrics(event_json,event_ts) VALUES ('expired',1);",
    )
    .unwrap();
    (repo, path)
}

fn start(repo: &TestRepo, path: &Path) -> (Gate, thread::JoinHandle<Result<(), String>>) {
    let dir = path.parent().unwrap();
    let gate = Gate(dir.to_owned());
    let socket = repo.daemon_control_socket_path();
    let task = thread::spawn(move || {
        let r = send_control_request_with_timeout(
            &socket,
            &ControlRequest::CompactMetrics,
            Duration::from_secs(30),
        )
        .map_err(|e| e.to_string())?;
        if r.ok {
            Ok(())
        } else {
            Err(r.error.unwrap_or_default())
        }
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !dir.join("entered").exists() {
        assert!(!task.is_finished() && Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
    let db = open_with_memory_limits(path).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    let expired: i64 = db
        .query_row("SELECT count(*) FROM metrics WHERE event_ts=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(expired, 0);
    let error = db.execute_batch("BEGIN IMMEDIATE").unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy)
    );
    (gate, task)
}

fn submit(repo: &TestRepo, count: usize) {
    submit_range(repo, 0..count);
}

#[track_caller]
fn submit_metric(socket: &Path, event: MetricEvent) -> ControlResponse {
    // On Windows the durable write can outlast the default two-second pipe read.
    // Wait for one definitive reply. A retry after a timeout could duplicate it.
    send_control_request_with_timeout(
        socket,
        &ControlRequest::SubmitTelemetry {
            envelopes: vec![TelemetryEnvelope::Metrics {
                events: vec![event],
            }],
        },
        Duration::from_secs(10),
    )
    .expect("waiting for the daemon to acknowledge or reject the metric")
}

fn submit_range(repo: &TestRepo, ids: std::ops::Range<usize>) {
    let socket = repo.daemon_control_socket_path();
    for i in ids {
        let event = serde_json::from_value(serde_json::json!({
            "t": chrono::Utc::now().timestamp(), "e": 5,
            "a": {"20": "codex", "24": format!("vacuum-{i}")}, "v": {}
        }))
        .unwrap();
        let reply = submit_metric(&socket, event);
        assert!(reply.ok, "{:?}", reply.error);
    }
}

fn await_replay(socket: &Path) -> bool {
    let reply = send_control_request(socket, &ControlRequest::Await { timeout_secs: 10 }).unwrap();
    assert!(reply.ok, "{:?}", reply.error);
    let data = reply.data.unwrap();
    assert_eq!(data["timed_out"], false, "daemon await timed out: {data}");
    // A failed inbox transfer also returns a response without timing out.
    data["done"].as_bool().expect("missing completion status")
}

fn check_after_vacuum(repo: &TestRepo, path: &Path, count: usize) {
    // Joining compaction releases the writer. The accepted batches can still
    // be in the inbox, so wait for replay before inspecting the database.
    if count > 0 {
        assert!(
            await_replay(&repo.daemon_control_socket_path()),
            "replay of {count} acknowledged batches did not complete"
        );
    }
    check_batches(path, count, Duration::ZERO);
}

fn check_reopened(path: &Path, count: usize) {
    // Observe background progress without requesting a flush during recovery.
    check_batches(path, count, Duration::from_secs(5));
}

fn check_batches(path: &Path, count: usize, timeout: Duration) {
    let db = open_with_memory_limits(path).unwrap();
    let integrity: String = db
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
    let mut stmt = db
        .prepare("SELECT session_id FROM metrics WHERE session_id GLOB 'vacuum-*' ORDER BY 1")
        .unwrap();
    let mut expected: Vec<_> = (0..count).map(|i| format!("vacuum-{i}")).collect();
    expected.sort();
    let deadline = Instant::now() + timeout;
    loop {
        let got: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        if got.len() >= count || Instant::now() >= deadline {
            assert_eq!(got, expected);
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn recover_during_vacuum(batches: usize) {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let url = "https://github.com/acme/session-event-recovery";
    repo.git(&["remote", "add", "origin", url]).unwrap();
    repo.git(&["commit", "--allow-empty", "-m", "initial"])
        .unwrap();
    let file = repo.path().join("generated.txt");
    fs::write(&file, "generated before hooks\n").unwrap();
    let id = insert_session_event(
        path.to_str().unwrap(),
        file_mtime_secs(&file),
        "retained",
        "tool-use-retained",
        Some(url),
    );
    let (gate, task) = start(&repo, &path);
    submit(&repo, batches);
    let commit = repo
        .stage_all_and_commit("recover retained session")
        .unwrap();
    assert_session_attests_lines(&commit.authorship_log, "generated.txt", &id, &[1]);
    assert!(!task.is_finished(), "commit must finish inside VACUUM");
    drop(gate);
    task.join().unwrap().unwrap();
    check_after_vacuum(&repo, &path, batches);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn retained_attribution_during_vacuum() {
    recover_during_vacuum(0);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn retained_attribution_during_vacuum_with_a_burst() {
    // Separate requests exercise the shared blocking pool. One large batch cannot.
    recover_during_vacuum(24);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn slow_metric_submission_waits_for_a_durable_reply() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let db = open_with_memory_limits(&path).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();

    // Keep the writer busy past a normal pipe read but within SQLite's busy timeout.
    let hold = DAEMON_CONTROL_RESPONSE_TIMEOUT + Duration::from_millis(500);
    thread::scope(|scope| {
        scope.spawn(move || {
            thread::sleep(hold);
            db.execute_batch("ROLLBACK").unwrap();
        });
        submit(&repo, 1);
        // A reply must already correspond to a committed row.
        check_batches(&path, 1, Duration::ZERO);
    });
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn accepted_batches_survive_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 24);
    assert!(!task.is_finished());
    drop(gate);
    task.join().unwrap().unwrap();
    check_after_vacuum(&repo, &path, 24);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn commit_discovers_fresh_transcript_inside_vacuum() {
    discover_transcript_during_vacuum(0);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn commit_discovers_fresh_transcript_with_a_burst_inside_vacuum() {
    discover_transcript_during_vacuum(24);
}

fn discover_transcript_during_vacuum(batches: usize) {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture_with_sweep(dir.path(), true);
    let url = "https://github.com/acme/session-event-recovery";
    repo.git(&["remote", "add", "origin", url]).unwrap();
    let (gate, task) = start(&repo, &path);
    submit(&repo, batches);
    assert!(!task.is_finished());
    let file = repo.path().join("swept.txt");
    fs::write(&file, "only the transcript can recover this line\n").unwrap();
    let id = "01a00000-0000-7000-8000-0000000000b1";
    let ts = chrono::DateTime::from_timestamp(i64::from(file_mtime_secs(&file)), 0).unwrap();
    let sessions = dir
        .path()
        .join("sessions")
        .join(ts.format("%Y/%m/%d").to_string());
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join(format!(
        "rollout-{}-{id}.jsonl",
        ts.format("%Y-%m-%dT%H-%M-%S")
    ));
    let meta = serde_json::json!({
        "timestamp": ts.to_rfc3339(), "type": "session_meta",
        "payload": {"id": id, "cwd": repo.canonical_path(), "model": "gpt-5"}
    });
    fs::write(rollout, format!("{meta}\n")).unwrap();

    // No checkpoint, direct submission of this session or explicit sweep.
    let commit = repo.stage_all_and_commit("discover on commit").unwrap();
    let session = super::generate_session_id(id, "codex");
    assert_session_attests_lines(&commit.authorship_log, "swept.txt", &session, &[1]);
    let error = task.join().unwrap().unwrap_err();
    assert!(error.contains("recovery"), "{error}");
    drop(gate);
    check_after_vacuum(&repo, &path, batches);
    let db = open_with_memory_limits(path).unwrap();
    let copies: i64 = db
        .query_row(
            "SELECT count(*) FROM metrics WHERE event_kind=5 AND session_id=?1",
            [&session],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(copies, 1);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn vacuum_yields_to_new_recovery_evidence() {
    recover_fresh(false);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn pinned_checkpoint_yields_to_new_recovery_evidence() {
    recover_fresh(true);
}

fn recover_fresh(pin_checkpoint: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let url = "https://github.com/acme/session-event-recovery";
    repo.git(&["remote", "add", "origin", url]).unwrap();
    let file = repo.path().join("fresh.txt");
    fs::write(&file, "new evidence\n").unwrap();
    let id = super::generate_session_id("incoming", "codex");
    let event = serde_json::from_value(serde_json::json!({
        "t": file_mtime_secs(&file), "e": 5,
        "a": {"1":url,"20":"codex","21":"gpt-5","23":"incoming","24":id,"25":"trace"},
        "v": {"0":{"type":"assistant"},"1":"event","3":"call"}
    }))
    .unwrap();
    let (gate, task) = start(&repo, &path);
    let db = open_with_memory_limits(&path).unwrap();
    let snapshot = open_with_memory_limits(&path).unwrap();
    let mut gate = Some(gate);
    if pin_checkpoint {
        // Pin the pre-rebuild WAL snapshot. Wait until FULL auto_vacuum is
        // visible to prove the rebuild committed before submitting evidence.
        snapshot
            .execute_batch("BEGIN; SELECT count(*) FROM metrics;")
            .unwrap();
        drop(gate.take());
        let limit = Instant::now() + Duration::from_secs(10);
        while open_with_memory_limits(&path)
            .unwrap()
            .pragma_query_value(None, "auto_vacuum", |r| r.get::<_, i64>(0))
            .unwrap()
            != 1
        {
            assert!(!task.is_finished() && Instant::now() < limit);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!task.is_finished());
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let reply = send_control_request(
        &repo.daemon_control_socket_path(),
        &ControlRequest::SubmitTelemetry {
            envelopes: vec![TelemetryEnvelope::Metrics {
                events: vec![event],
            }],
        },
    )
    .unwrap();
    assert!(reply.ok, "{:?}", reply.error);
    let error = task.join().unwrap().unwrap_err();
    if pin_checkpoint {
        assert!(error.contains("WAL is busy"), "{error}");
    } else {
        assert!(error.contains("recovery"), "{error}");
    }
    drop(gate);
    // Recovery also emits a checkpoint with the same session ID. Only
    // duplicate copies of the incoming session event violate admission.
    let submitted = || {
        db.query_row(
            "SELECT count(*) FROM metrics WHERE session_id=?1
             AND event_kind=5 AND external_event_id='event'",
            [&id],
            |r| r.get::<_, i64>(0),
        )
        .unwrap()
    };
    while submitted() == 0 {
        assert!(Instant::now() < deadline, "fresh evidence stayed invisible");
        thread::sleep(Duration::from_millis(5));
    }
    assert!(Instant::now() < deadline, "recovery preflight expired");
    drop(snapshot);
    let commit = repo.stage_all_and_commit("recover fresh session").unwrap();
    assert_session_attests_lines(&commit.authorship_log, "fresh.txt", &id, &[1]);
    assert_eq!(submitted(), 1);
}

fn restart(repo: &mut TestRepo, path: &Path) {
    repo.restart_dedicated_daemon_with_env_for_test(&[
        ("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap()),
        ("GIT_AI_METRICS_RETENTION_DAYS", "30"),
    ]);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn await_during_vacuum_does_not_block_later_submissions() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 1);
    let socket = repo.daemon_control_socket_path();
    let flush = thread::spawn(move || await_replay(&socket));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !dir.path().join("awaiting").exists() {
        assert!(Instant::now() < deadline && !flush.is_finished());
        thread::sleep(Duration::from_millis(5));
    }
    submit_range(&repo, 1..2);
    assert!(!flush.is_finished() && !task.is_finished());
    drop(gate);
    task.join().unwrap().unwrap();
    assert!(flush.join().unwrap(), "replay did not complete");
    check_reopened(&path, 2);
}

fn graceful_stop(repo: &TestRepo) {
    use git_ai::model::repository::lock_file::LockFile;
    use git_ai::operations::daemon::{DaemonConfig, read_daemon_pid};

    // TestRepo's normal cleanup can forcibly stop a stuck daemon. Prove
    // ownership and PID metadata are released before allowing any cleanup.
    let config = DaemonConfig::from_home(&repo.daemon_home_path());
    assert!(LockFile::try_acquire(&config.lock_path).is_none());
    assert!(read_daemon_pid(&config).is_ok());
    let reply = send_control_request(
        &repo.daemon_control_socket_path(),
        &ControlRequest::Shutdown,
    )
    .unwrap();
    assert!(reply.ok, "{:?}", reply.error);
    let _lock = LockFile::acquire_with_timeout(&config.lock_path, Duration::from_secs(5))
        .expect("graceful shutdown failed to release daemon ownership");
    assert!(read_daemon_pid(&config).is_err());
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn shutdown_does_not_wait_for_blocked_inbox_retirement() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 2);
    // A reader permits the transfer but prevents DELETE from committing.
    let inbox = open_with_memory_limits(dir.path().join("metrics.db.pending")).unwrap();
    inbox
        .execute_batch("BEGIN; SELECT count(*) FROM pending;")
        .unwrap();
    drop(gate);
    task.join().unwrap().unwrap();
    check_reopened(&path, 1);
    graceful_stop(&repo);
    drop(inbox);
    restart(&mut repo, &path);
    check_reopened(&path, 2);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn accepted_batches_survive_restart_inside_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 8);
    assert!(!task.is_finished());
    graceful_stop(&repo);
    drop(gate);
    assert!(task.join().unwrap().is_err());
    restart(&mut repo, &path);
    check_reopened(&path, 8);
    repo.git_ai(&["metrics-db", "compact"]).unwrap();
    check_reopened(&path, 8);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn vacuum_replay_survives_failure_after_metrics_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 2);
    let inbox = open_with_memory_limits(dir.path().join("metrics.db.pending")).unwrap();
    // Simulate failure between destination commit and retiring the FIFO head.
    inbox
        .execute_batch(
            "CREATE TRIGGER fail_retire BEFORE DELETE ON pending
             BEGIN SELECT RAISE(ABORT, 'cannot retire'); END;",
        )
        .unwrap();
    drop(gate);
    task.join().unwrap().unwrap();
    let db = open_with_memory_limits(&path).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let count: i64 = db
            .query_row(
                "SELECT count(*) FROM metrics WHERE session_id='vacuum-0'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        if count == 1 {
            break;
        }
        assert!(Instant::now() < deadline, "first batch did not commit");
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !await_replay(&repo.daemon_control_socket_path()),
        "replay reported completion despite failed inbox retirement"
    );
    restart(&mut repo, &path);
    inbox.execute_batch("DROP TRIGGER fail_retire").unwrap();
    check_reopened(&path, 2);
    restart(&mut repo, &path);
    check_reopened(&path, 2);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn vacuum_rejects_submission_when_spill_cannot_commit() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 1);
    let inbox = open_with_memory_limits(dir.path().join("metrics.db.pending")).unwrap();
    inbox
        .execute_batch(
            "CREATE TRIGGER fail_insert BEFORE INSERT ON pending
             BEGIN SELECT RAISE(ABORT, 'cannot stage'); END;",
        )
        .unwrap();
    let event = serde_json::from_value(serde_json::json!({
        "t": chrono::Utc::now().timestamp(), "e":5, "a":{"24":"vacuum-failed"}, "v":{}
    }))
    .unwrap();
    let reply = submit_metric(&repo.daemon_control_socket_path(), event);
    assert!(!reply.ok && reply.error.unwrap().contains("cannot stage"));
    drop(gate);
    task.join().unwrap().unwrap();
    check_reopened(&path, 1);
}

#[cfg(unix)]
#[test]
fn acknowledged_batch_survives_hard_stop_inside_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let (mut repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 3);
    assert!(!task.is_finished());
    // TestRepo supplies this fixture's private home and daemon sockets.
    repo.git_ai_without_pre_sync_for_test(&["bg", "shutdown", "--hard"])
        .unwrap();
    drop(gate);
    assert!(task.join().unwrap().is_err());
    restart(&mut repo, &path);
    check_reopened(&path, 3);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn vacuum_inbox_full_refuses_acknowledgement_and_accepts_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    // Reach the inbox's real 16,384-page ceiling on an isolated 512-byte
    // page database. No filesystem limits or host disk exhaustion required.
    let inbox = open_with_memory_limits(dir.path().join("metrics.db.pending")).unwrap();
    inbox
        .execute_batch(
            "PRAGMA page_size=512;
             CREATE TABLE pressure(payload BLOB);
             INSERT INTO pressure VALUES(zeroblob(8388608));",
        )
        .unwrap();
    let event: MetricEvent = serde_json::from_value(serde_json::json!({
        "t": chrono::Utc::now().timestamp(), "e":5, "a":{"24":"vacuum-0"}, "v":{}
    }))
    .unwrap();
    let socket = repo.daemon_control_socket_path();
    let refused = submit_metric(&socket, event.clone());
    assert!(!refused.ok);
    let error = refused.error.unwrap();
    assert!(error.contains("full"), "{error}");
    inbox.execute_batch("DROP TABLE pressure;").unwrap();
    let retry = submit_metric(&socket, event);
    assert!(retry.ok, "{:?}", retry.error);
    drop(gate);
    task.join().unwrap().unwrap();
    check_reopened(&path, 1);
}

#[test]
#[cfg_attr(windows, serial_test::serial(metrics_vacuum))]
fn refused_metric_batch_rolls_back_before_retry() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let db = open_with_memory_limits(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER refuse_second BEFORE INSERT ON metrics
         WHEN NEW.session_id='vacuum-1'
         BEGIN SELECT RAISE(ABORT, 'refused second row'); END;",
    )
    .unwrap();

    // External session evidence goes to the live writer even under contention.
    let events = (0..2)
        .map(|i| {
            serde_json::from_value(serde_json::json!({
                "t": chrono::Utc::now().timestamp(), "e": 5,
                "a": {"20":"codex", "23":"incoming", "24":format!("vacuum-{i}")}, "v": {}
            }))
            .unwrap()
        })
        .collect();
    let request = ControlRequest::SubmitTelemetry {
        envelopes: vec![TelemetryEnvelope::Metrics { events }],
    };
    let socket = repo.daemon_control_socket_path();
    let refused = send_control_request(&socket, &request).unwrap();
    assert!(!refused.ok, "acknowledged a rejected batch");
    let error = refused.error.unwrap();
    assert!(error.contains("refused second row"), "{error}");
    check_reopened(&path, 0);

    db.execute_batch("DROP TRIGGER refuse_second").unwrap();
    let retry = send_control_request(&socket, &request).unwrap();
    assert!(retry.ok, "{:?}", retry.error);
    check_reopened(&path, 2);
}
