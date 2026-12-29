use super::{TestRepo, assert_session_attests_lines, file_mtime_secs, insert_session_event};
use git_ai::model::repository::sqlite::open_with_memory_limits;
use git_ai::operations::daemon::{
    ControlRequest, TelemetryEnvelope, send_control_request, send_control_request_with_timeout,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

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
    let socket = repo.daemon_control_socket_path();
    for i in 0..count {
        let event = serde_json::from_value(serde_json::json!({
            "t": chrono::Utc::now().timestamp(), "e": 5,
            "a": {"20": "codex", "24": format!("vacuum-{i}")}, "v": {}
        }))
        .unwrap();
        let reply = send_control_request(
            &socket,
            &ControlRequest::SubmitTelemetry {
                envelopes: vec![TelemetryEnvelope::Metrics {
                    events: vec![event],
                }],
            },
        )
        .unwrap();
        assert!(reply.ok, "{:?}", reply.error);
    }
}

fn check_reopened(path: &Path, count: usize) {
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
    let deadline = Instant::now() + Duration::from_secs(5);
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
    check_reopened(&path, batches);
}

#[test]
fn retained_attribution_during_vacuum() {
    recover_during_vacuum(0);
}

#[test]
fn retained_attribution_during_vacuum_with_a_burst() {
    // Separate requests exercise the shared blocking pool. One large batch cannot.
    recover_during_vacuum(24);
}

#[test]
fn accepted_batches_survive_vacuum() {
    let dir = tempfile::tempdir().unwrap();
    let (repo, path) = fixture(dir.path());
    let (gate, task) = start(&repo, &path);
    submit(&repo, 24);
    assert!(!task.is_finished());
    drop(gate);
    task.join().unwrap().unwrap();
    check_reopened(&path, 24);
}

#[test]
fn commit_discovers_fresh_transcript_inside_vacuum() {
    discover_transcript_during_vacuum(0);
}

#[test]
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
    check_reopened(&path, batches);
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
fn vacuum_yields_to_new_recovery_evidence() {
    recover_fresh(false);
}

#[test]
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
