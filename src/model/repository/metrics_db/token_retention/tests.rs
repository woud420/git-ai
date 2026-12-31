use super::*;
use crate::model::repository::metrics_db::TokenBatch;
use crate::model::token_usage::{Counts, Cursor, Entry, Tool};

const T: u64 = 1_800_000_000_000; // Exactly on a five-minute boundary.

fn fixture(session: &str) -> Cursor {
    Cursor::new(Tool::Claude, session).unwrap()
}

fn append(
    db: &mut MetricsDatabase,
    source: &Cursor,
    ids: std::ops::Range<usize>,
    time: u64,
    now: u64,
) {
    let start = db
        .token_cursor(&source.source)
        .unwrap()
        .unwrap_or_else(|| source.clone());
    let mut end = start.clone();
    end.offset += ids.len() as u64;
    let entries = ids
        .map(|n| Entry {
            key: source.entry_key(b"assistant", &n.to_be_bytes()),
            timestamp_ms: time,
            model: "sample".into(),
            counts: Counts {
                input: 7,
                ..Counts::default()
            },
        })
        .collect();
    let batch =
        TokenBatch::prepare(start, None, end, entries, now, [1; 32], |_| Ok(Some(11))).unwrap();
    db.store_token_batch(&batch).unwrap();
    db.store_token_batch(&batch).unwrap(); // Simulate a lost acknowledgement.
}

fn counts(db: &MetricsDatabase) -> (usize, usize, usize, usize, usize) {
    db.conn
        .query_row(
            "SELECT (SELECT count(*) FROM token_usage_entries),
                (SELECT count(*) FROM token_usage_retired),
                (SELECT count(*) FROM token_usage_sources),
                coalesce(sum(messages),0), coalesce(sum(cost_micro_usd),0)
         FROM token_usage_buckets",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .unwrap()
}

#[test]
fn age_boundaries_protect_retained_buckets_across_replay_and_rediscovery() {
    let (mut db, _tmp) = MetricsDatabase::new_temp_for_tests().unwrap();
    let cursor = fixture("source");
    append(&mut db, &cursor, 0..1, T, T);
    let expiry = T + DETAIL_MS;
    assert!(!db.prune_token_history(expiry).unwrap());
    assert_eq!(counts(&db), (1, 0, 1, 1, 11));
    assert!(!db.prune_token_history(expiry + 1).unwrap());
    assert_eq!(counts(&db), (0, 1, 1, 1, 11));
    // The original entry is retired. The second one is new historical usage.
    append(&mut db, &cursor, 0..2, T, expiry + 2);
    assert_eq!(counts(&db), (0, 2, 1, 2, 22));
    let missing = expiry + DAY;
    db.finish_token_cleanup(missing, true).unwrap();
    db.finish_token_cleanup(missing + DETAIL_MS, true).unwrap();
    assert!(db.token_cursor(&cursor.source).unwrap().is_some());
    db.finish_token_cleanup(missing + DETAIL_MS + 1, true)
        .unwrap();
    assert_eq!(counts(&db), (0, 2, 0, 2, 22));
    // A rediscovered source with no cursor cannot duplicate old contributions.
    append(&mut db, &cursor, 0..2, T, T + 200 * DAY);
    assert_eq!(counts(&db), (0, 2, 1, 2, 22));
    db.prune_token_history(T + HISTORY_MS).unwrap();
    assert_eq!(counts(&db), (0, 2, 1, 2, 22));
    db.prune_token_history(T + HISTORY_MS + 1).unwrap();
    append(&mut db, &cursor, 0..2, T, T + HISTORY_MS + 1);
    assert_eq!(counts(&db), (0, 0, 1, 0, 0));
}

#[test]
fn cleanup_respects_the_limit_and_its_daily_clock_survives_restart() {
    let (mut db, tmp) = MetricsDatabase::new_temp_for_tests().unwrap();
    let source = fixture("backlog");
    append(&mut db, &source, 0..LIMIT, T, T);
    append(&mut db, &source, LIMIT..LIMIT + 3, T, T);
    let now = T + 100 * DAY;
    assert!(db.token_cleanup_in(now).unwrap().is_zero());
    assert!(db.prune_token_history(now).unwrap());
    assert_eq!(counts(&db), (3, LIMIT, 1, LIMIT + 3, 11 * (LIMIT + 3)));
    assert!(!db.prune_token_history(now).unwrap());
    assert_eq!(counts(&db).0, 0);
    assert!(!db.finish_token_cleanup(now, false).unwrap());
    drop(db);
    let db = MetricsDatabase::open_at_path(&tmp.path().join("metrics.db")).unwrap();
    assert_eq!(
        db.token_cleanup_in(now + DAY - 1).unwrap(),
        Duration::from_millis(1)
    );
    assert_eq!(db.token_cleanup_in(now + DAY).unwrap(), Duration::ZERO);
}

#[test]
fn idle_existing_sources_survive_and_rediscovery_restarts_the_missing_clock() {
    let (mut db, _tmp) = MetricsDatabase::new_temp_for_tests().unwrap();
    let source = fixture("idle");
    append(&mut db, &source, 0..1, T, T);
    let now = T + 110 * DAY;
    db.prune_token_history(now).unwrap();
    db.observe_token_sources(&[source.source], now).unwrap();
    db.finish_token_cleanup(now, true).unwrap();
    db.finish_token_cleanup(now + DAY, true).unwrap();
    let cursor = db.token_cursor(&source.source).unwrap();
    assert_eq!(cursor.as_ref().unwrap().offset, 1);
    db.observe_token_sources(&[source.source], now + 80 * DAY)
        .unwrap();
    db.finish_token_cleanup(now + 80 * DAY, true).unwrap();
    db.finish_token_cleanup(now + 100 * DAY, true).unwrap();
    assert_eq!(db.token_cursor(&source.source).unwrap(), cursor);
}

#[test]
fn failed_batch_rolls_back_and_retries_without_holding_up_ingestion() {
    let (mut writer, tmp) = MetricsDatabase::new_temp_for_tests().unwrap();
    let source = fixture("busy");
    append(&mut writer, &source, 0..1, T, T);
    let now = T + 100 * DAY;
    let mut cleanup = MetricsDatabase::open_at_path(&tmp.path().join("metrics.db")).unwrap();
    cleanup.conn.busy_timeout(Duration::ZERO).unwrap();
    let lock = writer
        .conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    assert!(cleanup.prune_token_history(now).is_err());
    lock.commit().unwrap();
    cleanup
        .conn
        .execute_batch(
            "CREATE TEMP TRIGGER interrupted BEFORE INSERT ON token_usage_retired
         BEGIN SELECT RAISE(ABORT, 'stop prune'); END;",
        )
        .unwrap();
    assert!(cleanup.prune_token_history(now).is_err());
    assert_eq!(counts(&writer), (1, 0, 1, 1, 11));
    assert_eq!(cleanup.token_cleanup_in(now).unwrap(), Duration::ZERO);
    append(&mut writer, &source, 1..2, now, now);
    cleanup
        .conn
        .execute_batch("DROP TRIGGER interrupted")
        .unwrap();
    assert!(!cleanup.prune_token_history(now).unwrap());
    assert_eq!(counts(&writer), (1, 1, 1, 2, 22));
}
