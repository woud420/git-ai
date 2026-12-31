//! Snapshot for local usage. Session metrics supply activity and repo identity.
//! Only the durable ledger supplies covered token counts and prices.
use super::token_retention::DETAIL_MS;
use super::token_usage::{BUCKET_MS, decode_cursor};
use super::{MetricHistoryRecord, MetricsDatabase};
use crate::error::GitAiError;
use crate::model::token_usage::{Counts, Key};
use rusqlite::{Connection, params};
use std::collections::HashMap;

pub(crate) const WEEK: u32 = 7 * 86_400;

pub(crate) struct TokenWindow {
    pub entries: HashMap<Key, Detail>,
    pub buckets: Vec<Bucket>,
}

pub(crate) struct Detail {
    pub source: Key,
    pub model: String,
    pub cost: Option<u64>,
}

pub(crate) struct Bucket {
    pub ts: u32,
    pub model: String,
    pub counts: Counts,
    pub cost: Option<u64>,
    messages: u64,
}

impl MetricsDatabase {
    pub(crate) fn usage_history(
        &self,
        since: u32,
        now: u32,
        repo_filter: Option<&str>,
        event_ids: &[u16],
    ) -> Result<(Vec<MetricHistoryRecord>, Option<TokenWindow>), GitAiError> {
        let tx = self.conn.unchecked_transaction()?;
        let records = self.get_metric_history(since, repo_filter, event_ids)?;
        // Buckets are global. Exact time boundaries and distinct session
        // counts also require the retained detail for this entire window.
        let window = if repo_filter.is_none() && millis(now.saturating_sub(since)) < DETAIL_MS {
            read_window(&tx, since, now)?
        } else {
            None
        };
        tx.commit()?;
        Ok((records, window))
    }
}

fn millis(seconds: u32) -> u64 {
    u64::from(seconds) * 1000
}

fn sources_complete(conn: &Connection, start: u64) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT source, cursor, parser, tool FROM token_usage_sources
         WHERE source IN (SELECT DISTINCT source FROM token_usage_entries WHERE timestamp_ms>=?1)",
    )?;
    let mut rows = stmt.query([start])?;
    while let Some(row) = rows.next()? {
        let cursor = decode_cursor(
            &row.get(0)?,
            &row.get::<_, Vec<u8>>(1)?,
            &row.get::<_, String>(2)?,
            &row.get::<_, String>(3)?,
        );
        if !cursor.is_ok_and(|c| c.at_end) {
            return Ok(false);
        }
    }
    Ok(true)
}

// Only the buckets straddling a period or week boundary need finer detail.
// An aligned boundary requires no special handling (negative sentinel).
fn split_at(ts: u32) -> i64 {
    let time = millis(ts);
    if time.is_multiple_of(BUCKET_MS) {
        -1
    } else {
        (time / BUCKET_MS * BUCKET_MS) as i64
    }
}

fn read_window(conn: &Connection, since: u32, now: u32) -> rusqlite::Result<Option<TokenWindow>> {
    let start = millis(since);
    if !sources_complete(conn, start)? {
        return Ok(None);
    }
    let entries = conn.prepare(
        "SELECT entry,source,model,cost_micro_usd FROM token_usage_entries WHERE timestamp_ms>=?1"
    )?.query_map([start], |row| {
        Ok((row.get(0)?, Detail {
            source: row.get(1)?,
            model: row.get(2)?,
            cost: row.get(3)?,
        }))
    })?.collect::<rusqlite::Result<HashMap<Key, Detail>>>()?;
    if entries.is_empty() {
        return Ok(None);
    }

    let buckets = conn
        .prepare(
            "SELECT bucket_ms,model,input,output,cache_read,cache_write,cost_micro_usd,messages
         FROM token_usage_buckets WHERE bucket_ms>=?1 AND messages>0
           AND bucket_ms NOT IN (?2,?3,?4)
         UNION ALL
         SELECT timestamp_ms,model,input,output,cache_read,cache_write,cost_micro_usd,1
         FROM token_usage_entries WHERE timestamp_ms>=?1 AND bucket_ms IN (?2,?3,?4)",
        )?
        .query_map(
            params![
                start,
                split_at(since),
                split_at(now.saturating_sub(WEEK)),
                split_at(now.saturating_sub(2 * WEEK))
            ],
            |row| {
                Ok(Bucket {
                    ts: (row.get::<_, u64>(0)? / 1000).min(u64::from(u32::MAX)) as u32,
                    model: row.get(1)?,
                    counts: Counts {
                        input: row.get(2)?,
                        output: row.get(3)?,
                        cache_read: row.get(4)?,
                        cache_write: row.get(5)?,
                        reasoning: 0,
                    },
                    cost: row.get(6)?,
                    messages: row.get(7)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let complete = buckets.iter().map(|row| row.messages).sum::<u64>() == entries.len() as u64;
    Ok(complete.then_some(TokenWindow { entries, buckets }))
}
