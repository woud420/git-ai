use super::*;
use git_ai::model::repository::{metrics_db::MetricsDatabase, sqlite::open_with_memory_limits};
use std::path::Path;

// Keep the observation clock in the same retention window as the Codex fixture.
const START: u64 = 1_767_225_600_000;

fn ledger(path: &Path) -> (i64, i64, i64, i64) {
    open_with_memory_limits(path)
        .unwrap()
        .query_row(
            "SELECT count(*), coalesce(sum(messages),0),coalesce(sum(output),0),
                coalesce(sum(cost_micro_usd),0)
         FROM token_usage_buckets WHERE messages>0",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap()
}

fn priced(id: &str, n: u64, time: u64) -> String {
    assistant(id, n, time).replace("claude-fixture", "claude-fable-5")
}

#[test]
fn corrections_across_five_minute_boundaries_are_atomic_and_local() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metrics");
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let first = priced("message", 9, START + 299_999);
    let correction = priced("message", 1, START + 300_000);
    let cursor = start(Tool::Claude);
    let parsed = read(first.as_bytes(), &cursor);
    let after = parsed.cursor.clone();
    let batch = parsed.prepare(START).unwrap();
    db.store_token_batch(&batch).unwrap();
    // 7*10 + 2*1 + 3*12.5 + 9*50 = 559.5 micro-USD, rounded once.
    assert_eq!(ledger(&path), (1, 1, 9, 560));
    assert_eq!(
        db.token_cursor(&cursor.source).unwrap(),
        Some(after.clone())
    );
    let updated = format!("{first}{correction}{correction}");
    let parsed = read(updated.as_bytes(), &after);
    let after_correction = parsed.cursor.clone();
    db.store_token_batch(&parsed.prepare(START + 1).unwrap())
        .unwrap();
    assert_eq!(ledger(&path), (1, 1, 1, 160));
    assert!(db.store_token_batch(&batch).is_err(), "stale batch");
    assert_eq!(
        db.token_cursor(&cursor.source).unwrap(),
        Some(after_correction)
    );
    assert!(
        db.dequeue_pending_batch_with_byte_limit(10, 4096)
            .unwrap()
            .is_empty()
    );
    let conn = open_with_memory_limits(&path).unwrap();
    let record: (i64, i64, i64) = conn
        .query_row(
            "SELECT bucket_ms, revision, (SELECT count(*) FROM token_usage_entries)
         FROM token_usage_entries",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(record, ((START + 300_000) as i64, 2, 1));
}

#[test]
fn each_fault_rolls_back_then_replay_after_daemon_restart_converges() {
    // The real daemon also runs retention on restart.
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let first = priced("event", 9, now);
    let full = format!("{first}{}", priced("event", 1, now + 300_000));
    for (stage, seed) in [
        ("INSERT ON token_usage_sources", false),
        ("UPDATE ON token_usage_buckets", true),
        ("UPDATE ON token_usage_entries", true),
        ("INSERT ON token_usage_entries", false),
        ("INSERT ON token_usage_buckets", true),
        ("UPDATE ON token_usage_sources", true),
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("metrics");
        let env = [("GIT_AI_TEST_METRICS_DB_PATH", path.to_str().unwrap())];
        let mut repo = TestRepo::new_with_daemon_env(&env);
        let mut db = MetricsDatabase::open_at_path(&path).unwrap();
        let mut before = start(Tool::Claude);
        if seed {
            let batch = read(first.as_bytes(), &before);
            before = batch.cursor.clone();
            db.store_token_batch(&batch.prepare(now).unwrap()).unwrap();
        }
        let batch = read(full.as_bytes(), &before);
        let final_cursor = batch.cursor.clone();
        let pending = batch.prepare(now + 1).unwrap();
        let conn = open_with_memory_limits(&path).unwrap();
        conn.execute_batch(&format!(
            "CREATE TRIGGER fault BEFORE {stage}
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;"
        ))
        .unwrap();
        let err = db.store_token_batch(&pending).expect_err(stage);
        assert!(
            err.to_string().contains("simulated failure"),
            "{stage}: {err}"
        );
        conn.execute_batch("DROP TRIGGER fault").unwrap();
        drop(conn);
        drop(db);
        repo.sync_daemon();
        repo.restart_dedicated_daemon_with_env_for_test(&env);
        let mut db = MetricsDatabase::open_at_path(&path).unwrap();
        assert_eq!(
            db.token_cursor(&before.source).unwrap(),
            seed.then_some(before.clone())
        );
        assert_eq!(
            ledger(&path),
            if seed { (1, 1, 9, 560) } else { (0, 0, 0, 0) }
        );
        let retry = read(full.as_bytes(), &before);
        db.store_token_batch(&retry.prepare(now + 1).unwrap())
            .unwrap();
        assert_eq!(db.token_cursor(&before.source).unwrap(), Some(final_cursor));
        assert_eq!(ledger(&path), (1, 1, 1, 160));
    }
}

#[test]
fn codex_history_cannot_be_replaced_using_the_wrong_predecessor() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metrics");
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let source = start(Tool::Codex);
    let history = format!(
        "{}{}",
        identified_report("a", 10),
        identified_report("b", 20)
    );
    let first = read(history.as_bytes(), &source);
    let cursor = first.cursor.clone();
    db.store_token_batch(&first.prepare(START).unwrap())
        .unwrap();

    // A correction of the latest report can still use its original predecessor.
    let updated = format!("{history}{}", identified_report("b", 25));
    let latest = read(updated.as_bytes(), &cursor);
    db.store_token_batch(&latest.prepare(START + 1).unwrap())
        .unwrap();
    drop(db);
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let cursor = db.token_cursor(&source.source).unwrap().unwrap();
    let total = || {
        open_with_memory_limits(&path)
            .unwrap()
            .query_row("SELECT sum(input) FROM token_usage_buckets", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap()
    };
    assert_eq!(total(), 25);

    // The parser cannot remember every ID across batches. Reject the entire
    // write, including a valid preceding report, before moving the cursor.
    let late = format!(
        "{updated}{}{}",
        identified_report("c", 30),
        identified_report("a", 12)
    );
    let batch = read(late.as_bytes(), &cursor);
    assert_eq!(batch.entries.len(), 2);
    let error = db
        .store_token_batch(&batch.prepare(START + 2).unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("out-of-order token report"));
    assert_eq!(
        db.token_cursor(&source.source).unwrap().as_ref(),
        Some(&cursor)
    );
    assert_eq!(total(), 25);

    // Truncation rewinds parsing. Replaying the corrected chain is safe.
    let replay = format!(
        "{}{}",
        identified_report("a", 12),
        identified_report("b", 22)
    );
    let batch = read(replay.as_bytes(), &cursor);
    db.store_token_batch(&batch.prepare(START + 3).unwrap())
        .unwrap();
    assert_eq!(total(), 22);
}

#[test]
fn codex_resume_keeps_cumulative_state_and_global_uniqueness() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metrics");
    let original = start(Tool::Codex);
    let first = report(1, 10, 3, 6, 2);
    let full = format!("{first}{}", report(2, 17, 5, 9, 3));
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let batch = read(first.as_bytes(), &original);
    let expected = batch.cursor.clone();
    db.store_token_batch(&batch.prepare(START).unwrap())
        .unwrap();
    drop(db);
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let resumed = db.token_cursor(&original.source).unwrap().unwrap();
    assert_eq!(resumed, expected);
    let parsed = read(full.as_bytes(), &resumed);
    assert_eq!(parsed.entries[0].counts.output, 3);
    db.store_token_batch(&parsed.prepare(START + 1).unwrap())
        .unwrap();
    let conn = open_with_memory_limits(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    assert!(
        conn.execute(
            "INSERT INTO token_usage_entries SELECT * FROM token_usage_entries",
            []
        )
        .is_err()
    );
    assert!(
        conn.execute("UPDATE token_usage_entries SET source=zeroblob(32)", [])
            .is_err()
    );
    let totals: (i64, i64, i64, i64, i64) = conn
        .query_row(
            "SELECT input,cache_read,output,reasoning,messages FROM token_usage_buckets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap();
    assert_eq!(totals, (12, 5, 9, 3, 2));
}

#[test]
fn overflow_rolls_back_the_whole_batch_and_unpriced_usage_stays_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metrics");
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let cursor = start(Tool::Claude);
    let unpriced =
        |id, output| assistant(id, output, START).replace("claude-fixture", "unknown-fixture");
    let first = unpriced("first", i64::MAX as u64);
    let parsed = read(first.as_bytes(), &cursor);
    let expected = parsed.cursor.clone();
    db.store_token_batch(&parsed.prepare(START).unwrap())
        .unwrap();
    let full = format!(
        "{first}{}{}",
        priced("okay", 1, START),
        unpriced("overflow", 1)
    );
    let parsed = read(full.as_bytes(), &expected);
    assert!(
        db.store_token_batch(&parsed.prepare(START + 1).unwrap())
            .is_err()
    );
    assert_eq!(db.token_cursor(&cursor.source).unwrap(), Some(expected));
    let conn = open_with_memory_limits(&path).unwrap();
    let counts: (i64, i64, i64) = conn
        .query_row(
            "SELECT (SELECT count(*) FROM token_usage_entries), count(*), count(cost_micro_usd)
         FROM token_usage_buckets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(counts, (1, 1, 0));
    assert_eq!(ledger(&path), (1, 1, i64::MAX, 0));
    let too_expensive = priced("new", u64::MAX, START);
    assert!(
        read(too_expensive.as_bytes(), &cursor)
            .prepare(START)
            .is_err()
    );
}

#[test]
fn an_acknowledgement_lost_after_commit_is_safe_to_retry() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("metrics");
    let text = format!(
        "{}{}",
        priced("event", 9, START),
        priced("event", 1, START + 300_000)
    );
    let parsed = read(text.as_bytes(), &start(Tool::Claude));
    let batch = parsed.prepare(START).unwrap();
    MetricsDatabase::open_at_path(&path)
        .unwrap()
        .store_token_batch(&batch)
        .unwrap();
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    db.store_token_batch(&batch).unwrap();
    assert_eq!(ledger(&path), (1, 1, 1, 160));
    let conn = open_with_memory_limits(&path).unwrap();
    let revision: i64 = conn
        .query_row("SELECT revision FROM token_usage_entries", [], |r| r.get(0))
        .unwrap();
    assert_eq!(revision, 2);
    // A different correction with the very same end offset must not win.
    let conflicting = text.replace("\"output_tokens\":1", "\"output_tokens\":2");
    assert_ne!(text, conflicting);
    assert_eq!(text.len(), conflicting.len());
    let conflict = read(conflicting.as_bytes(), &start(Tool::Claude))
        .prepare(START)
        .unwrap();
    assert!(db.store_token_batch(&conflict).is_err());
    assert_eq!(ledger(&path), (1, 1, 1, 160));
}

#[test]
fn preparation_rejects_oversized_or_invalid_normalized_data() {
    use git_ai::operations::streams::token_usage::MAX_RECORDS;
    let text = priced("event", 1, START);
    let parse = || read(text.as_bytes(), &start(Tool::Claude));
    let mut oversized = parse();
    oversized
        .entries
        .resize(MAX_RECORDS + 1, oversized.entries[0].clone());
    assert!(oversized.prepare(START).is_err());
    let mut invalid = parse();
    invalid.entries[0].model = "not/a/model".into();
    assert!(invalid.prepare(START).is_err());
    let mut mismatched = parse();
    mismatched.cursor.source = [0; 32];
    assert!(mismatched.prepare(START).is_err());
}
