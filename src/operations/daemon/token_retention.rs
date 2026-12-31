//! Yield between fixed-size cleanup batches, including during initial catch-up.
//! This task never shares the ingestion connection or opens a transcript.
use super::ActorDaemonCoordinator;
use crate::error::GitAiError;
use crate::model::clock::now_millis;
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::operations::streams::StreamsDatabase;
use crate::operations::streams::token_ingest::{collection_allowed, identity};
use std::path::Path;
use std::time::Duration;

const SOURCES: usize = 32;
const YIELD: Duration = Duration::from_millis(50);
const RETRY: Duration = Duration::from_secs(60);

struct Cleanup {
    db: MetricsDatabase,
    started: u64,
    phase: Phase,
}

enum Phase {
    History,
    Scan(i64),
    Finish,
}

pub(super) async fn run(coordinator: &ActorDaemonCoordinator) {
    let mut current = None;
    while !coordinator.is_shutting_down() {
        let streams = coordinator.streams_db.clone();
        let result = tokio::task::spawn_blocking(move || {
            advance(current, streams.as_deref(), now_millis() as u64)
        })
        .await;
        let (next, delay) = match result {
            Ok(Ok(step)) => step,
            _ => {
                tracing::warn!("token retention deferred");
                (None, RETRY)
            }
        };
        current = next;
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = coordinator.wait_for_shutdown() => return,
        }
    }
}

fn advance(
    current: Option<Cleanup>,
    streams: Option<&StreamsDatabase>,
    now: u64,
) -> Result<(Option<Cleanup>, Duration), GitAiError> {
    let mut job = match current {
        Some(job) => job,
        None => {
            let db = MetricsDatabase::token_maintenance_connection()?;
            let wait = db.token_cleanup_in(now)?;
            if !wait.is_zero() {
                return Ok((None, wait));
            }
            Cleanup {
                db,
                started: now,
                phase: Phase::History,
            }
        }
    };
    match job.step(streams) {
        Ok(true) => Ok((None, job.db.token_cleanup_in(now)?)),
        Ok(false) => Ok((Some(job), YIELD)),
        // Keep our place across contention. A persistent source failure
        // must not prevent the next day's history cleanup.
        Err(_) if now.saturating_sub(job.started) < 86_400_000 => {
            tracing::warn!("token retention batch deferred");
            Ok((Some(job), RETRY))
        }
        Err(error) => Err(error),
    }
}

impl Cleanup {
    fn step(&mut self, streams: Option<&StreamsDatabase>) -> Result<bool, GitAiError> {
        self.phase = match self.phase {
            Phase::History if self.db.prune_token_history(self.started)? => Phase::History,
            Phase::History => Phase::Scan(1),
            Phase::Scan(first) => match streams {
                Some(registry) => self.scan(registry, first)?,
                None => Phase::Finish,
            },
            Phase::Finish => {
                return Ok(!self
                    .db
                    .finish_token_cleanup(self.started, streams.is_some())?);
            }
        };
        Ok(false)
    }

    fn scan(&mut self, registry: &StreamsDatabase, mut first: i64) -> Result<Phase, GitAiError> {
        let mut present = Vec::with_capacity(SOURCES);
        let mut next = Phase::Finish;
        for _ in 0..SOURCES {
            let Some((key, source)) = registry.token_stream(first, i64::MAX)? else {
                next = Phase::Finish;
                break;
            };
            // An inaccessible location is not evidence of deletion. Never
            // probe the transcript path without current collection consent.
            if let Some(cursor) = identity(&source)
                && (!collection_allowed(&source)
                    || Path::new(&source.stream_path).try_exists().unwrap_or(true))
            {
                present.push(cursor.source);
            }
            let Some(after) = key.checked_add(1) else {
                next = Phase::Finish;
                break;
            };
            first = after;
            next = Phase::Scan(first);
        }
        self.db.observe_token_sources(&present, self.started)?;
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::repository::sqlite::open_with_memory_limits;

    #[test]
    fn a_failed_cleanup_retries_the_same_page_without_streaming() {
        let (db, dir) = MetricsDatabase::new_temp_for_tests().unwrap();
        let conn = open_with_memory_limits(dir.path().join("metrics.db")).unwrap();
        let now = 1_800_000_000_000;
        assert!(!db.token_cleanup_in(now).unwrap().is_zero());
        conn.execute_batch(
            "INSERT INTO token_usage_buckets VALUES(0,'claude','test',zeroblob(32),1,0,0,0,0,1,1,1);
             CREATE TRIGGER fail_cleanup BEFORE DELETE ON token_usage_buckets
             BEGIN SELECT RAISE(ABORT,'transient failure'); END;"
        ).unwrap();
        assert!(db.token_cleanup_in(now).unwrap().is_zero());
        let job = Cleanup {
            db,
            started: now,
            phase: Phase::History,
        };
        let (pending, retry) = advance(Some(job), None, now).unwrap();
        assert_eq!(retry, RETRY);
        assert!(matches!(pending.as_ref().unwrap().phase, Phase::History));
        conn.execute_batch("DROP TRIGGER fail_cleanup").unwrap();
        let mut next = pending;
        for _ in 0..3 {
            (next, _) = advance(next, None, now + 60_000).unwrap();
        }
        assert!(next.is_none());
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM token_usage_buckets", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}
