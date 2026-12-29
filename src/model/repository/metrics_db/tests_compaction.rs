use super::test_support::*;
use super::*;
use std::sync::mpsc;
use std::time::Duration;

#[test]
fn reader_recovers_retained_sessions_while_the_writer_is_compacting() {
    let (mut db, dir) = create_test_db();
    let ts = seconds_ago(10);
    let event = session_event_json(ts, "keep", "external", "codex", None);
    db.insert_events(&[event]).unwrap();
    let reader = db
        .open_recovery_reader(&dir.path().join("test-metrics.db"))
        .unwrap();
    assert!(reader.conn.is_readonly(rusqlite::MAIN_DB).unwrap());
    let (arrive, arrived) = mpsc::channel();
    let (release, wait) = mpsc::channel();
    let writer = Mutex::new(db);
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            writer.lock().unwrap().compact_with(30, move |conn| {
                arrive.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
                conn.execute_batch("VACUUM")
            })
        });
        arrived.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(writer.try_lock().is_err());
        let hits = reader
            .session_event_candidates_near_timestamps(
                &[u128::from(ts) * 1_000_000_000],
                3_000_000_000,
            )
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].session_id, "keep");
        release.send(()).unwrap();
        assert_eq!(task.join().unwrap().unwrap().deleted, 0);
    });
}

#[test]
fn disk_full_during_vacuum_keeps_the_store_usable() {
    let (mut db, _dir) = create_test_db();
    let ts = seconds_ago(10);
    let event = session_event_json(ts, "kept", "external", "codex", None);
    db.insert_events(std::slice::from_ref(&event)).unwrap();
    db.conn
        .execute(
            "INSERT INTO metrics(event_json,event_ts) VALUES ('{}',1)",
            [],
        )
        .unwrap();
    db.conn.pragma_update(None, "temp_store", "MEMORY").unwrap();
    let temp_store =
        |conn: &Connection| conn.pragma_query_value(None, "temp_store", |row| row.get::<_, i64>(0));
    let error = db
        .compact_with(30, |conn| {
            assert_eq!(temp_store(conn)?, 1);
            Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL),
                None,
            ))
        })
        .unwrap_err();
    assert_eq!(temp_store(&db.conn).unwrap(), 2);
    assert!(
        error.contains("twice") && error.contains("1 event"),
        "{error}"
    );
    assert_eq!(
        db.conn
            .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))
            .unwrap(),
        "ok"
    );
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM metrics", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(db.insert_events(&[event]).unwrap().len(), 1);
    assert_eq!(
        db.compact_with(30, |conn| conn.execute_batch("VACUUM"))
            .unwrap()
            .deleted,
        0
    );
    assert_eq!(temp_store(&db.conn).unwrap(), 2);
}

#[test]
fn refuse_to_compact_a_fallback_database() {
    let (db, dir) = create_test_db();
    let other = dir.path().join("other.db");
    assert!(db.open_recovery_reader(&other).is_err());
    assert!(!other.exists());
}

#[test]
fn busy_checkpoint_restores_writer_timeout() {
    let (mut db, dir) = create_test_db();
    let reader = db
        .open_recovery_reader(&dir.path().join("test-metrics.db"))
        .unwrap();
    db.conn.busy_timeout(Duration::from_millis(125)).unwrap();
    reader
        .conn
        .execute_batch("BEGIN; SELECT count(*) FROM metrics;")
        .unwrap();
    let error = db
        .compact_with(30, |conn| conn.execute_batch("VACUUM"))
        .unwrap_err();
    assert!(error.contains("WAL is busy"), "{error}");
    let timeout: i64 = db
        .conn
        .pragma_query_value(None, "busy_timeout", |r| r.get(0))
        .unwrap();
    assert_eq!(timeout, 125);
}
