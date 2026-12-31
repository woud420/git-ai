//! A prepared token batch owns normalized values only. No transcript or
//! pricing lookup can take place inside the metrics write transaction.
use super::MetricsDatabase;
use super::token_retention::{DETAIL_MS, HISTORY_MS};
use crate::error::GitAiError;
use crate::model::token_usage::{Counts, Cursor, Entry, Key, MAX_RECORDS, Tool, valid_model};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::io;

pub(super) const BUCKET_MS: u64 = 300_000;

#[derive(Debug)]
pub struct TokenBatch {
    start: Cursor,
    next: Vec<u8>,
    observed_ms: i64,
    rows: Vec<Contribution>,
}

#[derive(Debug)]
struct Contribution {
    entry: Entry,
    catalog: Key,
    cost: Option<i64>,
    preceding_report: Option<Key>,
}

fn invalid(message: &'static str) -> GitAiError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

fn validate(cursor: &Cursor) -> Result<(), GitAiError> {
    if cursor.parser != cursor.tool.parser()
        || cursor.model.as_deref().is_some_and(|id| !valid_model(id))
    {
        return Err(invalid("invalid token cursor"));
    }
    Ok(())
}

impl TokenBatch {
    // Two different replacements may end at the same byte offset. Check
    // the last contribution per key before acknowledging a retried commit.
    fn already_committed(
        &self,
        tx: &Transaction<'_>,
        current: &Cursor,
    ) -> Result<bool, GitAiError> {
        if serde_json::to_vec(current)? != self.next {
            return Ok(false);
        }
        let mut seen = std::collections::HashSet::new();
        for row in self.rows.iter().rev() {
            if seen.insert(row.entry.key)
                && !row.closed(tx, self.observed_ms as u64)?
                && row
                    .previous(tx, &self.start.source)?
                    .is_none_or(|stored| stored.entry != row.entry)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(crate) fn prepare(
        start: Cursor,
        mut last_report: Option<Key>,
        next: Cursor,
        entries: Vec<Entry>,
        observed_ms: u64,
        catalog: Key,
        price: impl Fn(&Entry) -> io::Result<Option<i64>>,
    ) -> Result<Self, GitAiError> {
        validate(&start)?;
        validate(&next)?;
        if start.source != next.source || start.tool != next.tool || entries.len() > MAX_RECORDS {
            return Err(invalid("invalid token batch"));
        }
        let mut rows = Vec::with_capacity(entries.len());
        for entry in entries {
            if !valid_model(&entry.model) || entry.counts.reasoning > entry.counts.output {
                return Err(invalid("invalid token entry"));
            }
            let cost = price(&entry)?;
            let preceding_report = match start.tool {
                Tool::Codex => last_report.replace(entry.key),
                Tool::Claude => None,
            };
            rows.push(Contribution {
                preceding_report,
                entry,
                catalog,
                cost,
            });
        }
        Ok(Self {
            start,
            next: serde_json::to_vec(&next)?,
            rows,
            observed_ms: i64::try_from(observed_ms)
                .map_err(|_| invalid("token observation timestamp out of range"))?,
        })
    }
}

fn cursor(conn: &Connection, source: &Key) -> Result<Option<(Cursor, bool)>, GitAiError> {
    let row: Option<(Vec<u8>, String, String, bool)> = conn
        .query_row(
            "SELECT cursor,parser,tool,missing_since_ms IS NOT NULL FROM token_usage_sources WHERE source=?1",
            [source.as_slice()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((data, parser, tool, missing)) = row else {
        return Ok(None);
    };
    Ok(Some((
        decode_cursor(source, &data, &parser, &tool)?,
        missing,
    )))
}

pub(super) fn decode_cursor(
    source: &Key,
    data: &[u8],
    parser: &str,
    tool: &str,
) -> Result<Cursor, GitAiError> {
    let value: Cursor = serde_json::from_slice(data)?;
    validate(&value)?;
    if &value.source != source || parser != value.parser || tool != tool_name(value.tool) {
        return Err(invalid("mismatched token source"));
    }
    Ok(value)
}

fn tool_name(tool: Tool) -> &'static str {
    match tool {
        Tool::Claude => "claude",
        Tool::Codex => "codex",
    }
}

impl MetricsDatabase {
    pub fn token_cursor(&self, source: &Key) -> Result<Option<Cursor>, GitAiError> {
        Ok(cursor(&self.conn, source)?.map(|(value, _)| value))
    }

    /// Called after validating a registered source. Even an unchanged file
    /// can be a rediscovered tombstone.
    pub(crate) fn resume_token_source(
        &mut self,
        source: &Key,
    ) -> Result<Option<Cursor>, GitAiError> {
        let Some((value, missing)) = cursor(&self.conn, source)? else {
            return Ok(None);
        };
        if missing {
            self.observe_token_sources(&[*source], crate::model::clock::now_millis() as u64)?;
        }
        Ok(Some(value))
    }

    pub fn store_token_batch(&mut self, batch: &TokenBatch) -> Result<(), GitAiError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let start = &batch.start;
        let source = start.source.as_slice();
        let tool = tool_name(start.tool);
        match cursor(&tx, &start.source)? {
            None if start.offset == 0 => {
                tx.execute(
                    "INSERT INTO token_usage_sources(source,tool,parser,cursor,observed_ms)
                     VALUES(?1,?2,?3,?4,?5)",
                    params![source, tool, start.parser, batch.next, batch.observed_ms],
                )?;
            }
            Some((existing, _)) if existing == *start => {}
            Some((existing, _)) if batch.already_committed(&tx, &existing)? => return Ok(()),
            _ => return Err(invalid("stale token batch")),
        }
        let now = batch.observed_ms as u64;
        for row in &batch.rows {
            if !row.closed(&tx, now)? {
                row.apply(&tx, source, tool)?;
            }
        }
        // Allow corrections within a historical batch before retiring its
        // final values. No expired detail is visible outside this transaction.
        let before = now.saturating_sub(DETAIL_MS);
        for row in &batch.rows {
            if row.entry.timestamp_ms < before {
                tx.prepare_cached(
                    "DELETE FROM token_usage_entries WHERE entry=?1 AND timestamp_ms < ?2",
                )?
                .execute(params![row.entry.key.as_slice(), before])?;
            }
        }
        let updated = tx.execute(
            "UPDATE token_usage_sources SET cursor=?1, observed_ms=?2, missing_since_ms=NULL, retries=0, retry_after_ms=NULL
             WHERE source=?3",
            params![batch.next, batch.observed_ms, source],
        )?;
        if updated != 1 {
            return Err(invalid("missing token source"));
        }
        tx.commit()?;
        Ok(())
    }
}

impl Contribution {
    fn bucket(&self) -> u64 {
        self.entry.timestamp_ms / BUCKET_MS * BUCKET_MS
    }

    fn closed(&self, tx: &Transaction<'_>, now: u64) -> rusqlite::Result<bool> {
        if self.bucket() < now.saturating_sub(HISTORY_MS) {
            return Ok(true);
        }
        tx.prepare_cached("SELECT 1 FROM token_usage_retired WHERE entry=?1")?
            .exists([self.entry.key.as_slice()])
    }

    fn previous(&self, tx: &Transaction<'_>, source: &[u8]) -> Result<Option<Self>, GitAiError> {
        let mut query = tx.prepare_cached(
            "SELECT source,timestamp_ms,model,catalog,
                 input,cache_read,cache_write,output,reasoning,cost_micro_usd,preceding_report
             FROM token_usage_entries WHERE entry=?1",
        )?;
        let mut rows = query.query([self.entry.key.as_slice()])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        if row.get_ref(0)?.as_blob().ok() != Some(source) {
            return Err(invalid("token entry belongs to another source"));
        }
        Ok(Some(Self {
            entry: Entry {
                key: self.entry.key,
                timestamp_ms: row.get(1)?,
                model: row.get(2)?,
                counts: Counts {
                    input: row.get(4)?,
                    cache_read: row.get(5)?,
                    cache_write: row.get(6)?,
                    output: row.get(7)?,
                    reasoning: row.get(8)?,
                },
            },
            catalog: row.get(3)?,
            cost: row.get(9)?,
            preceding_report: row.get(10)?,
        }))
    }

    fn apply(&self, tx: &Transaction<'_>, source: &[u8], tool: &str) -> Result<(), GitAiError> {
        if let Some(old) = self.previous(tx, source)? {
            // The parser only remembers IDs within a batch. Across batches,
            // a cumulative report can repeat immediately or be replayed after
            // its original predecessor. Any other delta would corrupt totals.
            if self.preceding_report != Some(self.entry.key)
                && self.preceding_report != old.preceding_report
            {
                return Err(invalid("out-of-order token report requires replay"));
            }
            // Replaying the same logical record must not reprice history.
            if old.entry == self.entry {
                return Ok(());
            }
            old.remove(tx, tool)?;
        }

        let e = &self.entry;
        let c = e.counts;
        tx.prepare_cached(
            "INSERT INTO token_usage_entries
                (entry,source,timestamp_ms,bucket_ms,model,catalog,
                 input,cache_read,cache_write,output,reasoning,cost_micro_usd,revision,preceding_report)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,1,?13)
             ON CONFLICT(entry) DO UPDATE SET timestamp_ms=excluded.timestamp_ms,bucket_ms=excluded.bucket_ms,
                model=excluded.model,catalog=excluded.catalog,input=excluded.input,cache_read=excluded.cache_read,
                cache_write=excluded.cache_write,output=excluded.output,reasoning=excluded.reasoning,
                cost_micro_usd=excluded.cost_micro_usd,revision=revision+1"
        )?
        .execute(params![
            e.key.as_slice(),
            source,
            e.timestamp_ms,
            self.bucket(),
            e.model,
            self.catalog.as_slice(),
            c.input,
            c.cache_read,
            c.cache_write,
            c.output,
            c.reasoning,
            self.cost,
            self.preceding_report,
        ])?;
        // STRICT integer columns reject SQLite's promotion of overflow to REAL.
        // NULL cost distinguishes an unknown price from a zero-dollar estimate.
        tx.prepare_cached(
            "INSERT INTO token_usage_buckets
                (bucket_ms,tool,model,catalog,
                 input,cache_read,cache_write,output,reasoning,cost_micro_usd,messages,revision)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,1,1)
             ON CONFLICT(bucket_ms,tool,model,catalog) DO UPDATE SET
                input=input+excluded.input,cache_read=cache_read+excluded.cache_read,
                cache_write=cache_write+excluded.cache_write,output=output+excluded.output,
                reasoning=reasoning+excluded.reasoning,cost_micro_usd=cost_micro_usd+excluded.cost_micro_usd,
                messages=messages+1,revision=revision+1"
        )?
        .execute(params![
            self.bucket(),
            tool,
            e.model,
            self.catalog.as_slice(),
            c.input,
            c.cache_read,
            c.cache_write,
            c.output,
            c.reasoning,
            self.cost,
        ])?;
        Ok(())
    }

    fn remove(&self, tx: &Transaction<'_>, tool: &str) -> Result<(), GitAiError> {
        let c = self.entry.counts;
        // Keep empty buckets so the revision never goes backwards.
        let count = tx.prepare_cached(
            "UPDATE token_usage_buckets SET input=input-?1,cache_read=cache_read-?2,cache_write=cache_write-?3,
                output=output-?4,reasoning=reasoning-?5,cost_micro_usd=cost_micro_usd-?6,
                messages=messages-1,revision=revision+1
             WHERE bucket_ms=?7 AND tool=?8 AND model=?9 AND catalog=?10"
        )?
        .execute(params![
            c.input,
            c.cache_read,
            c.cache_write,
            c.output,
            c.reasoning,
            self.cost,
            self.bucket(),
            tool,
            self.entry.model,
            self.catalog.as_slice(),
        ])?;
        if count != 1 {
            return Err(invalid("missing token bucket"));
        }
        Ok(())
    }
}
