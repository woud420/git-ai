use crate::error::GitAiError;
use crate::model::repository::error::PersistenceError;
use rusqlite::{Connection, params};
use std::path::PathBuf;

use super::MetricsDatabase;

/// Current schema version (must match MIGRATIONS.len())
pub(super) const SCHEMA_VERSION: usize = 11;
const FALLBACK_NAME: &str = "git-ai-metrics-db-failed";

// This value is part of the metrics retry index schema. Changing it requires a
// migration that rebuilds `metrics_retryable` with the same literal used by
// the retry queries below; SQLite cannot prove a parameterized predicate
// implies a partial-index predicate.
pub(crate) const MAX_METRIC_UPLOAD_ATTEMPTS: u32 = 6;

/// Database migrations - each migration upgrades the schema by one version
pub(super) const MIGRATIONS: &[&str] = &[
    // Migration 0 -> 1: Initial schema with metrics table
    r#"
    CREATE TABLE IF NOT EXISTS metrics (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        event_json TEXT NOT NULL
    );
    "#,
    // Migration 1 -> 2: Persistent rate limiter state for agent_usage events
    r#"
    CREATE TABLE IF NOT EXISTS agent_usage_throttle (
        prompt_id TEXT PRIMARY KEY,
        last_sent_ts INTEGER NOT NULL
    );
    "#,
    // Migration 2 -> 3: Keep delivered metrics and add row-level retry state.
    r#"
    CREATE INDEX IF NOT EXISTS metrics_pending_retry
        ON metrics (delivered_ts, next_retry_at, id)
        WHERE delivered_ts IS NULL;

    CREATE INDEX IF NOT EXISTS metrics_processing_started_at
        ON metrics (processing_started_at)
        WHERE delivered_ts IS NULL AND processing_started_at IS NOT NULL;
    "#,
    // Migration 3 -> 4: Cache event metadata for efficient history/backfill queries.
    r#"
    CREATE INDEX IF NOT EXISTS metrics_event_ts_kind
        ON metrics (event_ts, event_kind, id)
        WHERE event_ts IS NOT NULL AND event_kind IS NOT NULL;

    CREATE INDEX IF NOT EXISTS metrics_session_kind_ts
        ON metrics (session_id, event_kind, event_ts, id)
        WHERE session_id IS NOT NULL
            AND event_kind IS NOT NULL
            AND event_ts IS NOT NULL;

    CREATE INDEX IF NOT EXISTS metrics_parent_session_kind_ts
        ON metrics (parent_session_id, event_kind, event_ts, id)
        WHERE parent_session_id IS NOT NULL
            AND event_kind IS NOT NULL
            AND event_ts IS NOT NULL;
    "#,
    // Migration 4 -> 5: Keep terminal history out of retry lookups. The
    // predicate and ordering intentionally match dequeue/count queries.
    r#"
    CREATE INDEX IF NOT EXISTS metrics_retryable
        ON metrics (next_retry_at ASC, id DESC)
        WHERE delivered_ts IS NULL
            AND processing_started_at IS NULL
            AND attempts < 6;

    DROP INDEX IF EXISTS metrics_pending_retry;
    "#,
    r#"
    CREATE TABLE IF NOT EXISTS skill_turns (
        agent TEXT NOT NULL, conversation_id TEXT NOT NULL, turn_id TEXT NOT NULL,
        skill_scope TEXT NOT NULL, skill_name TEXT NOT NULL,
        observed_at_ms INTEGER NOT NULL,
        workspace TEXT NOT NULL, project TEXT NOT NULL, prompt_id TEXT,
        explicit INTEGER NOT NULL, implicit INTEGER NOT NULL,
        location TEXT, content_sha256 TEXT, declared_version TEXT,
        PRIMARY KEY (agent, conversation_id, turn_id, skill_scope, skill_name)
    ) WITHOUT ROWID;
    "#,
    // Migration 6 -> 7: local-only token accounting.
    include_str!("token_usage.sql"),
    // Migration 7 -> 8: local Codex edit evidence. Old metric envelopes lack
    // a verified worktree and delivery identity, so never infer a backfill.
    include_str!("checkpoint_turns.sql"),
    // Migration 8 -> 9: check supplied hook turns against rollout completions.
    include_str!("codex_hook_turn.sql"),
    // Migration 9 -> 10: local skill context for verified edits.
    include_str!("codex_context.sql"),
    // Migration 10 -> 11: local token expiry and replay protection.
    include_str!("token_retention.sql"),
];

#[cfg(any(test, feature = "test-support"))]
pub(super) fn database_path_from_test_overrides(
    metrics_db_path: Option<PathBuf>,
    daemon_home: Option<PathBuf>,
) -> Option<PathBuf> {
    metrics_db_path.or_else(|| daemon_home.map(default_database_path))
}

/// Metrics database for an isolated test daemon home.
#[cfg(any(test, feature = "test-support"))]
pub(super) fn default_database_path(home: PathBuf) -> PathBuf {
    home.join(".git-ai").join("internal").join("metrics-db")
}

impl MetricsDatabase {
    #[cfg(test)]
    pub(super) const METRICS_RETENTION_SECS: u64 =
        crate::config::metrics_retention::DEFAULT_DAYS as u64 * 86_400;
    /// Minimum interval between prune passes (24 hours).
    pub(super) const METRICS_PRUNE_INTERVAL_SECS: u64 = 24 * 3600;

    /// Create a new database connection
    pub(crate) fn new() -> Result<Self, GitAiError> {
        Self::open_at_path_impl(&Self::database_path()?)
    }

    pub(super) fn new_fallback() -> Result<Self, GitAiError> {
        let temp_path = std::env::temp_dir().join(FALLBACK_NAME);
        Self::new_fallback_at_path(&temp_path)
    }

    pub(super) fn new_fallback_at_path(path: &std::path::Path) -> Result<Self, GitAiError> {
        Self::open_at_path_impl(path)
    }

    pub(super) fn is_fallback(&self) -> bool {
        self.conn
            .path()
            .is_some_and(|path| std::path::Path::new(path).ends_with(FALLBACK_NAME))
    }

    fn open_at_path_impl(path: &std::path::Path) -> Result<Self, GitAiError> {
        crate::model::repository::sqlite::open_at_path_before_wal(
            path,
            |conn| {
                // Changing an existing layout needs VACUUM. Never do that on open.
                if conn.pragma_query_value(None, "page_count", |r| r.get::<_, i64>(0))? == 0 {
                    conn.pragma_update(None, "auto_vacuum", "FULL")?;
                }
                Ok(())
            },
            |conn| {
                let mut db = Self { conn };
                db.initialize_schema()?;
                Ok(db)
            },
        )
    }

    /// Create a fixture with the actual migrations shipped before an upgrade.
    #[cfg(any(test, feature = "test-support"))]
    pub fn open_at_version_for_test(
        path: &std::path::Path,
        version: usize,
    ) -> Result<Connection, GitAiError> {
        use crate::model::repository::sqlite;
        let mut conn = sqlite::open_with_memory_limits(path)?;
        sqlite::apply_migrations(
            &mut conn,
            "metrics",
            version,
            &MIGRATIONS[..version],
            prepare_columns,
        )?;
        Ok(conn)
    }

    #[cfg(test)]
    pub(crate) fn new_temp_for_tests() -> Result<(Self, tempfile::TempDir), GitAiError> {
        let temp_dir = tempfile::TempDir::new()?;
        let db_path = temp_dir.path().join("metrics.db");
        Ok((Self::open_at_path_impl(&db_path)?, temp_dir))
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn open_at_path(path: &std::path::Path) -> Result<Self, GitAiError> {
        Self::open_at_path_impl(path)
    }

    /// Get database path: ~/.git-ai/internal/metrics-db
    pub(super) fn database_path() -> Result<PathBuf, GitAiError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(test_path) = database_path_from_test_overrides(
            std::env::var("GIT_AI_TEST_METRICS_DB_PATH")
                .ok()
                .map(PathBuf::from),
            std::env::var("GIT_AI_DAEMON_HOME").ok().map(PathBuf::from),
        ) {
            // Keep the metrics-specific override as the event-recording opt-in;
            // the daemon-home fallback only isolates otherwise-disabled test storage.
            return Ok(test_path);
        }

        let internal_dir =
            crate::config::internal_dir_path().ok_or_else(PersistenceError::home_dir_not_found)?;
        Ok(internal_dir.join("metrics-db"))
    }

    /// Initialize schema and handle migrations
    pub(super) fn initialize_schema(&mut self) -> Result<(), GitAiError> {
        self.conn.pragma_update(None, "foreign_keys", true)?;
        crate::model::repository::sqlite::apply_migrations(
            &mut self.conn,
            "metrics",
            SCHEMA_VERSION,
            MIGRATIONS,
            // Columns these two migrations' SQL relies on are added first.
            prepare_columns,
        )
    }
}

fn prepare_columns(conn: &Connection, from_version: usize) -> Result<(), GitAiError> {
    match from_version {
        2 => add_row_level_retry_columns(conn),
        3 => add_event_metadata_columns(conn),
        _ => Ok(()),
    }
}

fn add_row_level_retry_columns(conn: &Connection) -> Result<(), GitAiError> {
    for (name, sql) in [
        (
            "delivered_ts",
            "ALTER TABLE metrics ADD COLUMN delivered_ts INTEGER",
        ),
        (
            "attempts",
            "ALTER TABLE metrics ADD COLUMN attempts INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "last_sync_error",
            "ALTER TABLE metrics ADD COLUMN last_sync_error TEXT",
        ),
        (
            "last_sync_at",
            "ALTER TABLE metrics ADD COLUMN last_sync_at INTEGER",
        ),
        (
            "next_retry_at",
            "ALTER TABLE metrics ADD COLUMN next_retry_at INTEGER NOT NULL DEFAULT 0",
        ),
        (
            "processing_started_at",
            "ALTER TABLE metrics ADD COLUMN processing_started_at INTEGER",
        ),
    ] {
        add_column_if_missing(conn, "metrics", name, sql)?;
    }
    Ok(())
}

fn add_event_metadata_columns(conn: &Connection) -> Result<(), GitAiError> {
    for (name, sql) in [
        (
            "event_ts",
            "ALTER TABLE metrics ADD COLUMN event_ts INTEGER DEFAULT NULL",
        ),
        (
            "event_kind",
            "ALTER TABLE metrics ADD COLUMN event_kind INTEGER DEFAULT NULL",
        ),
        (
            "trace_id",
            "ALTER TABLE metrics ADD COLUMN trace_id TEXT DEFAULT NULL",
        ),
        (
            "session_id",
            "ALTER TABLE metrics ADD COLUMN session_id TEXT DEFAULT NULL",
        ),
        (
            "parent_session_id",
            "ALTER TABLE metrics ADD COLUMN parent_session_id TEXT DEFAULT NULL",
        ),
        (
            "tool",
            "ALTER TABLE metrics ADD COLUMN tool TEXT DEFAULT NULL",
        ),
        (
            "external_session_id",
            "ALTER TABLE metrics ADD COLUMN external_session_id TEXT DEFAULT NULL",
        ),
        (
            "external_parent_session_id",
            "ALTER TABLE metrics ADD COLUMN external_parent_session_id TEXT DEFAULT NULL",
        ),
        (
            "external_event_id",
            "ALTER TABLE metrics ADD COLUMN external_event_id TEXT DEFAULT NULL",
        ),
        (
            "external_parent_event_id",
            "ALTER TABLE metrics ADD COLUMN external_parent_event_id TEXT DEFAULT NULL",
        ),
        (
            "external_tool_use_id",
            "ALTER TABLE metrics ADD COLUMN external_tool_use_id TEXT DEFAULT NULL",
        ),
    ] {
        add_column_if_missing(conn, "metrics", name, sql)?;
    }
    Ok(())
}

pub(super) fn add_column_if_missing(
    conn: &Connection,
    table: &str,
    column: &str,
    alter_sql: &str,
) -> Result<(), GitAiError> {
    if column_exists(conn, table, column)? {
        return Ok(());
    }

    match conn.execute(alter_sql, []) {
        Ok(_) => Ok(()),
        Err(rusqlite::Error::SqliteFailure(_, Some(message)))
            if message.contains("duplicate column name") =>
        {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn column_exists(
    conn: &Connection,
    table: &str,
    column: &str,
) -> Result<bool, GitAiError> {
    let count: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM pragma_table_info('{table}') WHERE name = ?1"),
        params![column],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::repository::sqlite;

    fn previous_database(version: usize) -> (tempfile::TempDir, PathBuf, Connection) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("metrics.db");
        let conn = MetricsDatabase::open_at_version_for_test(&path, version).unwrap();
        (dir, path, conn)
    }

    #[test]
    fn migrating_ten_preserves_live_tokens_until_their_actual_expiry() {
        let (_dir, path, conn) = previous_database(10);
        conn.execute_batch(
            "INSERT INTO token_usage_sources(source,tool,parser,cursor,observed_ms)
             VALUES(zeroblob(32),'claude','claude-jsonl/v1',x'01',0);
             INSERT INTO token_usage_entries VALUES(zeroblob(32),zeroblob(32),NULL,0,0,'test',
                zeroblob(32),1,0,0,0,0,2,1);
             INSERT INTO token_usage_buckets VALUES(0,'claude','test',zeroblob(32),1,0,0,0,0,2,1,1);"
        ).unwrap();
        drop(conn);
        let mut db = MetricsDatabase::open_at_path(&path).unwrap();
        let state = |db: &MetricsDatabase| {
            db.conn
                .query_row(
                    "SELECT (SELECT count(*) FROM token_usage_entries),
                    (SELECT count(*) FROM token_usage_retired),
                    (SELECT sum(cost_micro_usd) FROM token_usage_buckets),
                    missing_since_ms IS NULL FROM token_usage_sources",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, bool>(3)?,
                        ))
                    },
                )
                .unwrap()
        };
        assert_eq!(state(&db), (1, 0, 2, true));
        db.prune_token_history(91 * 86_400_000).unwrap();
        assert_eq!(state(&db), (0, 1, 2, true));
    }

    #[test]
    fn migrating_eight_preserves_links_without_inventing_hook_ids() {
        assert_migrated_link(8, None);
    }

    #[test]
    fn migrating_nine_keeps_hook_evidence_without_guessing_skill_timing() {
        assert_migrated_link(9, Some("turn"));
    }

    fn assert_migrated_link(version: usize, expected_hook: Option<&str>) {
        use super::super::checkpoint_turns::{Resolution, Scope, SkillCoverage};
        let (_dir, path, conn) = previous_database(version);
        conn.execute_batch(
            "INSERT INTO metrics(id, event_json, event_ts) VALUES (1, 'retained', 100);
             INSERT INTO codex_checkpoints(project, workspace, session_id, trace_id, delivery_id,
                 conversation_id, tool_use_id, edit_kind, observed_ts, conflict) VALUES
                ('p','w','session','trace','delivery','thread','call','file_edit',100,0);
             INSERT INTO codex_completed_items VALUES
                ('p','w','thread','call','turn','file_edit',120,130,1,100,0);
             INSERT INTO skill_turns(agent, conversation_id, turn_id, skill_scope, skill_name,
                 observed_at_ms, workspace, project, explicit, implicit)
             VALUES ('codex','thread','turn','repo','alpha',99,'w','p',1,0);",
        )
        .unwrap();
        if let Some(turn) = expected_hook {
            conn.execute("UPDATE codex_checkpoints SET hook_turn = ?1", [turn])
                .unwrap();
        }
        drop(conn);
        let db = MetricsDatabase::open_at_path(&path).unwrap();
        sqlite::assert_persisted_schema_version(&db.conn, "11");
        let scope = Scope {
            project: "p".into(),
            workspace: "w".into(),
        };
        let results = db
            .codex_checkpoint_turns(&scope, &[("session", "trace")], 0)
            .unwrap();
        let Resolution::Verified(link) = &results[0] else {
            panic!("{results:?}")
        };
        assert_eq!(link.turn_id, "turn");
        assert_eq!(link.started_at_ms, Some(120));
        assert_eq!(link.coverage, SkillCoverage::Observed);
        let hook: Option<String> = db
            .conn
            .query_row("SELECT hook_turn FROM codex_checkpoints", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(hook.as_deref(), expected_hook);
        assert_eq!(link.skills[0].last_observed_at_ms, None);
        assert!(link.reads.is_empty());
        assert!(link.prompt_id.is_none());
    }

    #[test]
    fn migrating_seven_preserves_history_without_guessing_codex_checkpoint_turns() {
        let (_dir, path, conn) = previous_database(7);
        conn.execute_batch(
            "INSERT INTO metrics(event_json) VALUES ('retained');
             INSERT INTO skill_turns(agent, conversation_id, turn_id, skill_scope, skill_name,
                 observed_at_ms, workspace, project, explicit, implicit)
             VALUES ('codex', 'thread', 'turn', 'repo', 'alpha', 1, '/repo', '/repo/.git', 1, 0);",
        )
        .unwrap();
        sqlite::assert_persisted_schema_version(&conn, "7");
        drop(conn);

        let mut db = MetricsDatabase::open_at_path(&path).unwrap();
        db.initialize_schema().unwrap();
        sqlite::assert_persisted_schema_version(&db.conn, "11");
        assert_eq!(
            db.codex_turn_skills("thread", "turn").unwrap()[0].name,
            "alpha"
        );
        assert_eq!(
            db.conn
                .query_row("SELECT event_json FROM metrics", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            "retained"
        );
        for table in [
            "codex_checkpoints",
            "codex_completed_items",
            "codex_turn_scopes",
            "codex_checkpoint_turns",
        ] {
            assert_eq!(
                db.conn
                    .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                        .get::<_, i64>(0))
                    .unwrap(),
                0
            );
        }
    }

    #[test]
    fn migrating_six_keeps_metrics_and_installs_local_token_tables() {
        let (_dir, path, conn) = previous_database(6);
        conn.execute("INSERT INTO metrics(event_json) VALUES ('retained')", [])
            .unwrap();
        sqlite::assert_persisted_schema_version(&conn, "6");
        drop(conn);

        let db = MetricsDatabase::open_at_path(&path).unwrap();
        sqlite::assert_persisted_schema_version(&db.conn, "11");
        for table in [
            "token_usage_sources",
            "token_usage_entries",
            "token_usage_buckets",
        ] {
            let count: i64 = db
                .conn
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0);
        }
        let value: String = db
            .conn
            .query_row("SELECT event_json FROM metrics", [], |r| r.get(0))
            .unwrap();
        assert_eq!(value, "retained");
        let enabled: bool = db
            .conn
            .pragma_query_value(None, "foreign_keys", |r| r.get(0))
            .unwrap();
        assert!(enabled);
    }
}
