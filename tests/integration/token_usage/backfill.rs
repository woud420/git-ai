use super::fixtures::*;
use super::*;
use git_ai::model::repository::metrics_db::MetricsDatabase;
use git_ai::model::repository::sqlite::open_with_memory_limits;
use git_ai::operations::streams::{StreamsDatabase, token_usage::MAX_RECORDS};
use std::io::BufRead;
use std::path::Path;
use std::process::Stdio;

fn local_repo(dir: &Path, db: &str) -> TestRepo {
    TestRepo::new_with_daemon_env_and_patch(&claude_env(dir, db), |patch| {
        patch.feature_flags = Some(json!({"transcript_sweep": false}));
        patch.telemetry = Some("off".into());
    })
}

fn saved(db: &str, id: &str) -> u64 {
    let source = Cursor::new(Tool::Claude, id).unwrap().source;
    MetricsDatabase::open_at_path(Path::new(db))
        .unwrap()
        .token_cursor(&source)
        .unwrap()
        .expect("expected a durable source position")
        .offset
}

// These files predate the streaming lookback and have independent watermarks.
fn history(repo: &TestRepo, dir: &Path, batches: usize) -> u64 {
    let mut end = 0;
    for id in ["first-private", "middle-private", "last-private"] {
        let path = register(repo, dir, id, Some(repo.canonical_path()), 32);
        if id == "middle-private" {
            let mut file = File::options().append(true).open(&path).unwrap();
            let tail = assistant("next", 4, chrono::Utc::now().timestamp_millis() as u64);
            writeln!(
                file,
                "{}{}",
                "{}\n".repeat(MAX_RECORDS * batches),
                tail.replace("fixture-session", id).trim_end()
            )
            .unwrap();
            end = file.metadata().unwrap().len();
            file.set_modified(
                std::time::SystemTime::now() - std::time::Duration::from_secs(32 * 86400),
            )
            .unwrap();
        }
    }
    end
}

fn resume_and_compare(repo: &TestRepo, dir: &Path, db: &str, end: u64) {
    let cursor = saved(db, "middle-private");
    assert!(cursor > 0 && cursor < end);
    let env = claude_env(dir, db);
    let run = repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert!(run.contains(&format!("from byte {cursor}")), "{run}");
    assert!(
        !run.contains("middle-private") && !run.contains("jsonl"),
        "{run}"
    );
    assert_eq!(saved(db, "middle-private"), end);
    assert_eq!(ledger(db), (4, 28, 10));
    let clean = dir.join("clean.db");
    let clean = clean.to_str().unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &claude_env(dir, clean))
        .unwrap();
    assert_eq!(ledger(db), ledger(clean));
    let conn = open_with_memory_limits(db).unwrap();
    conn.execute("ATTACH DATABASE ?1 AS clean", [clean])
        .unwrap();
    for table in ["token_usage_entries", "token_usage_buckets"] {
        let diff = format!(
            "SELECT EXISTS(SELECT * FROM main.{table} EXCEPT SELECT * FROM clean.{table})
                        OR EXISTS(SELECT * FROM clean.{table} EXCEPT SELECT * FROM main.{table})"
        );
        assert!(
            !conn.query_row(&diff, [], |r| r.get::<_, bool>(0)).unwrap(),
            "{table}"
        );
    }
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(db), ledger(clean));
}

#[test]
fn bounded_backfill_persists_only_token_progress_and_never_queues_uploads() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = dir.path();
    let repo = local_repo(dir, &db);
    let end = history(&repo, dir, 2);
    let registry = StreamsDatabase::open(registry_path(&repo)).unwrap();
    let before = registry.all_streams().unwrap();
    let conn = open_with_memory_limits(&db).unwrap();
    conn.execute_batch(
        "INSERT INTO metrics(event_json,event_kind,event_ts,delivered_ts,attempts)
                          VALUES ('{}',1,unixepoch(),unixepoch(),3);",
    )
    .unwrap();
    assert_eq!(ledger(&db), (0, 0, 0));
    let run = repo
        .git_ai_with_env(
            &["backfill-tokens", "--max-batches", "2"],
            &claude_env(dir, &db),
        )
        .unwrap();
    assert_eq!(ledger(&db), (2, 14, 4));
    assert!(run.contains("Paused"), "{run}");
    assert!(
        run.contains(&format!("saved byte {}", saved(&db, "middle-private"))),
        "{run}"
    );
    resume_and_compare(&repo, dir, &db, end);
    assert_eq!(registry.all_streams().unwrap(), before);
    let counts: (i64, i64) = conn
        .query_row(
            "SELECT count(*), sum(delivered_ts IS NOT NULL AND attempts=3) FROM metrics",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, 1));
}

#[test]
fn killed_multi_source_command_resumes_from_the_committed_batch() {
    interrupt_after_progress(|child| child.kill().unwrap());
}

#[cfg(unix)]
#[test]
fn ctrl_c_resumes_from_the_committed_batch() {
    interrupt_after_progress(|child| {
        // The child has not been reaped, so the PID still identifies this command.
        assert_eq!(
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) },
            0
        );
    });
}

fn interrupt_after_progress(interrupt: impl FnOnce(&mut std::process::Child)) {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = dir.path();
    let repo = local_repo(dir, &db);
    let end = history(&repo, dir, 256);
    let mut child = repo
        .git_ai_command_without_pre_sync_for_test(&["backfill-tokens"], &claude_env(dir, &db))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut progress = BufReader::new(child.stdout.take().unwrap()).lines();
    let boundary = progress.any(|line| {
        let line = line.unwrap();
        line.contains("Source 2 ") && line.contains("saved byte")
    });
    if boundary {
        interrupt(&mut child);
    }
    let status = child.wait().unwrap();
    assert!(
        boundary && !status.success(),
        "no interruption at a saved boundary"
    );
    resume_and_compare(&repo, dir, &db, end);
}

#[test]
fn restart_replays_corrections_without_losing_totals_or_advancing_on_failure() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = dir.path();
    let repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    let path = register(&repo, dir, "edit", Some(repo.canonical_path()), 32);
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(&db), (1, 7, 2));
    let original = saved(&db, "edit");
    let first = fs::read_to_string(&path).unwrap();
    let corrected = first.replace("\"output_tokens\":2", "\"output_tokens\":5");
    assert_ne!(first, corrected);
    fs::write(&path, &corrected).unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(&db), (1, 7, 2));

    let conn = open_with_memory_limits(&db).unwrap();
    conn.execute_batch(
        "CREATE TRIGGER fault BEFORE UPDATE ON token_usage_entries
        BEGIN SELECT RAISE(ABORT, 'private path or session'); END;",
    )
    .unwrap();
    let error = repo
        .git_ai_with_env(&["backfill-tokens", "--restart"], &env)
        .unwrap_err();
    assert!(!error.contains("private path or session"));
    assert_eq!(ledger(&db), (1, 7, 2));
    assert_eq!(saved(&db, "edit"), original);
    conn.execute_batch("DROP TRIGGER fault").unwrap();
    repo.git_ai_with_env(&["backfill-tokens", "--restart"], &env)
        .unwrap();
    assert_eq!(ledger(&db), (1, 7, 5));
    // A forced replay must not clear an existing cursor when the first
    // record cannot be authenticated or has only partially arrived.
    for (incomplete, partial) in [
        (corrected.replace("\"id\":\"sample\"", "\"id\":\"\""), false),
        (
            corrected.replace("\"sessionId\":\"edit\"", "\"sessionId\":\"other\""),
            false,
        ),
        (corrected[..corrected.len() / 2].to_string(), true),
    ] {
        fs::write(&path, incomplete).unwrap();
        let result = repo.git_ai_with_env(&["backfill-tokens", "--restart"], &env);
        let output = if partial {
            result.unwrap()
        } else {
            result.unwrap_err()
        };
        assert!(
            output.contains(&format!("saved byte {original}")),
            "{output}"
        );
        assert_eq!(saved(&db, "edit"), original);
        assert_eq!(ledger(&db), (1, 7, 5));
    }
    fs::write(&path, "{}\n").unwrap();
    let error = repo
        .git_ai_with_env(&["backfill-tokens"], &env)
        .unwrap_err();
    assert!(error.contains("--restart"), "{error}");
    assert_eq!(saved(&db, "edit"), original);
    assert_eq!(ledger(&db), (1, 7, 5));
}

#[test]
fn backfill_respects_current_policy_and_explicit_scope() {
    let (dir, db) = crate::test_utils::isolated_metrics_db_path();
    let dir = dir.path();
    let mut repo = local_repo(dir, &db);
    let env = claude_env(dir, &db);
    register(&repo, dir, "context", Some(repo.canonical_path()), 45);
    register(&repo, dir, "missing-context", None, 45);
    for args in [
        vec!["backfill-tokens", "--all"],
        vec!["backfill-tokens", "--max-batches", "0"],
        vec!["backfill-tokens", "--restart", "--restart"],
        vec!["backfill-tokens", "--max-batches"],
    ] {
        assert!(repo.git_ai_with_env(&args, &env).is_err());
    }
    let help = repo
        .git_ai_with_env(&["backfill-tokens", "--help"], &env)
        .unwrap();
    assert!(help.contains("--restart") && help.contains("Ctrl+C"));
    assert_eq!(ledger(&db), (0, 0, 0));
    repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(vec![]));
    let output = repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert!(output.contains("2 skipped"), "{output}");
    assert_eq!(ledger(&db), (0, 0, 0));
}
