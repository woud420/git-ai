//! Bounded JSONL accounting independent of the session-event watermark.
//! The caller authorizes and opens the source, then commits the returned
//! entries and cursor together. No raw source record is returned.
use crate::model::stream_types::{JsonlLineState, read_jsonl_bytes};
use crate::model::token_usage::{Counts, Cursor, Entry, Key, Snapshot, Tool, Totals};
use serde_json::Value;
use std::collections::HashSet;
use std::io::{self, BufRead, Seek, SeekFrom};

pub const MAX_DIAGNOSTICS: usize = 8;
pub use crate::model::token_usage::MAX_RECORDS;
pub const MAX_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stop {
    End,
    Limit,
    Partial,
    MissingIdentity,
    SourceMismatch,
    /// A historical correction requires replay from a known predecessor.
    OutOfOrder,
    Oversized,
}

#[derive(Debug)]
pub struct Batch {
    start: Cursor,
    predecessor: Option<Key>,
    pub entries: Vec<Entry>,
    pub cursor: Cursor,
    /// Byte offsets only. Even a syntax error can contain transcript text.
    pub diagnostics: Vec<u64>,
    pub stop: Stop,
}

impl Batch {
    /// Finish pricing and serialization before the caller takes the database lock.
    pub fn prepare(
        self,
        observed_ms: u64,
    ) -> Result<crate::model::repository::metrics_db::TokenBatch, crate::error::GitAiError> {
        use crate::metrics::model_pricing::token_cost::{catalog_id, micro_usd};
        crate::model::repository::metrics_db::TokenBatch::prepare(
            self.start,
            self.predecessor,
            self.cursor,
            self.entries,
            observed_ms,
            catalog_id(),
            micro_usd,
        )
    }
}

pub fn parse_batch(reader: &mut (impl BufRead + Seek), cursor: &Cursor) -> io::Result<Batch> {
    let truncated = reader.seek(SeekFrom::End(0))? < cursor.offset;
    read_at(reader, cursor, truncated)
}

// A replay uses fresh parser state, but still commits against the cursor
// observed before the read. A competing worker cannot lose a later advance.
pub(super) fn read_at(
    reader: &mut (impl BufRead + Seek),
    saved: &Cursor,
    restart: bool,
) -> io::Result<Batch> {
    if saved.parser != saved.tool.parser() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "token parser version mismatch",
        ));
    }
    let mut cursor = saved.clone();
    if restart {
        cursor.rewind();
    }
    reader.seek(SeekFrom::Start(cursor.offset))?;
    let mut batch = Batch {
        start: saved.clone(),
        predecessor: cursor.last_key,
        cursor,
        entries: Vec::new(),
        diagnostics: Vec::new(),
        stop: Stop::Limit,
    };
    let mut reports = HashSet::from_iter(batch.cursor.last_key);
    let mut line = Vec::new();
    let mut remaining = MAX_BYTES;
    for _ in 0..MAX_RECORDS {
        if remaining == 0 {
            break;
        }
        let bytes = match read_jsonl_bytes(reader, &mut line, remaining)? {
            JsonlLineState::Complete(n) => n,
            JsonlLineState::Partial => {
                batch.stop = Stop::Partial;
                break;
            }
            JsonlLineState::Eof => {
                batch.stop = Stop::End;
                break;
            }
            JsonlLineState::Oversized => {
                if remaining == MAX_BYTES {
                    batch.stop = Stop::Oversized;
                }
                break;
            }
        };
        remaining -= bytes;
        let row = serde_json::from_slice(&line)
            .map_err(|_| Invalid::Malformed)
            .and_then(|value| match batch.cursor.tool {
                Tool::Claude => claude_v1(&value, &batch.cursor),
                Tool::Codex => codex_v1(&value, &mut batch.cursor, &mut reports),
            });
        match row {
            Ok(Some(entry)) => batch.entries.push(entry),
            Ok(None) => {}
            Err(Invalid::Malformed) => {
                if batch.diagnostics.len() < MAX_DIAGNOSTICS {
                    batch.diagnostics.push(batch.cursor.offset);
                }
            }
            Err(Invalid::Blocked(reason)) => {
                batch.stop = reason;
                break;
            }
        }
        batch.cursor.offset = batch
            .cursor
            .offset
            .checked_add(bytes as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "token offset overflow"))?;
    }
    Ok(batch)
}

enum Invalid {
    Malformed,
    Blocked(Stop),
}

fn check_session(cursor: &Cursor, supplied: Option<&Value>) -> Result<(), Invalid> {
    if let Some(id) = supplied {
        let raw = id.as_str().ok_or(Invalid::Blocked(Stop::MissingIdentity))?;
        if Cursor::source_key(cursor.tool, raw) != cursor.source {
            return Err(Invalid::Blocked(Stop::SourceMismatch));
        }
    }
    Ok(())
}

fn timestamp_ms(event: &Value) -> Result<u64, Invalid> {
    let timestamp = &event["timestamp"];
    timestamp
        .as_u64()
        .or_else(|| {
            let time = chrono::DateTime::parse_from_rfc3339(timestamp.as_str()?).ok()?;
            u64::try_from(time.timestamp_millis()).ok()
        })
        .ok_or(Invalid::Malformed)
}

fn model(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|id| crate::model::token_usage::valid_model(id))
        .map(str::to_owned)
}

fn count(usage: &Value, field: &str) -> Result<u64, Invalid> {
    usage
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(Invalid::Malformed)
}

fn optional(usage: &Value, field: &str) -> Result<u64, Invalid> {
    usage
        .get(field)
        .map(|_| count(usage, field))
        .unwrap_or(Ok(0))
}

fn stable_id(value: &Value) -> Option<&[u8]> {
    value
        .as_str()
        .filter(|id| !id.trim().is_empty() && !matches!(*id, "unknown" | "null" | "undefined"))
        .map(str::as_bytes)
}

fn claude_v1(event: &Value, cursor: &Cursor) -> Result<Option<Entry>, Invalid> {
    let message = &event["message"];
    if message["role"] != "assistant" || message.get("usage").is_none() {
        return Ok(None);
    }
    check_session(cursor, event.get("sessionId"))?;
    let id = stable_id(&message["id"]).ok_or(Invalid::Blocked(Stop::MissingIdentity))?;
    let usage = &message["usage"];
    Ok(Some(Entry {
        key: cursor.entry_key(b"assistant", id),
        timestamp_ms: timestamp_ms(event)?,
        model: model(&message["model"]).unwrap_or_else(|| "unknown".into()),
        counts: Counts {
            input: count(usage, "input_tokens")?,
            output: count(usage, "output_tokens")?,
            cache_read: optional(usage, "cache_read_input_tokens")?,
            cache_write: optional(usage, "cache_creation_input_tokens")?,
            reasoning: 0,
        },
    }))
}

fn report_key(event: &Value, cursor: &Cursor) -> Result<Key, Invalid> {
    // A source-provided ordinal is part of the event. Never infer it from a
    // filename, byte offset, timestamp or position in the current read.
    if let Some(id) = stable_id(&event["id"]).or_else(|| stable_id(&event["payload"]["id"])) {
        Ok(cursor.entry_key(b"report", id))
    } else if let Some(ordinal) = event["ordinal"].as_u64() {
        Ok(cursor.entry_key(b"ordinal", &ordinal.to_be_bytes()))
    } else {
        Err(Invalid::Blocked(Stop::MissingIdentity))
    }
}

fn codex_v1(
    event: &Value,
    cursor: &mut Cursor,
    reports: &mut HashSet<Key>,
) -> Result<Option<Entry>, Invalid> {
    let payload = &event["payload"];
    match event["type"].as_str() {
        Some("session_meta") => {
            check_session(cursor, payload.get("id"))?;
            check_session(cursor, payload.get("session_id"))?;
            if let Some(id) = model(&payload["model"]) {
                cursor.model = Some(id);
            }
        }
        Some("turn_context") => cursor.model = model(&payload["model"]),
        Some("event_msg") if payload["type"] == "token_count" => {}
        _ => return Ok(None),
    }
    if event["type"] != "event_msg" || payload["info"].is_null() {
        return Ok(None);
    }
    let key = report_key(event, cursor)?;
    let ordinal = event["ordinal"].as_u64();
    if let (Some(last), Some(next)) = (cursor.last_ordinal, ordinal)
        && (next < last || (next == last && cursor.last_key != Some(key)))
    {
        return Err(Invalid::Blocked(Stop::OutOfOrder));
    }
    let timestamp_ms = timestamp_ms(event)?;
    let usage = &payload["info"]["total_token_usage"];
    let totals = Totals {
        input: count(usage, "input_tokens")?,
        cached: optional(usage, "cached_input_tokens")?,
        output: count(usage, "output_tokens")?,
        reasoning: optional(usage, "reasoning_output_tokens")?,
    };
    if totals.cached > totals.input || totals.reasoning > totals.output {
        return Err(Invalid::Malformed);
    }

    // Repeated or corrected reports share their original predecessor. Using
    // the last emitted totals here would turn a correction into a reset.
    let before = if cursor.last_key == Some(key) {
        cursor.previous
    } else {
        cursor.current
    };
    let previous = before.totals;
    let reset = totals.input < previous.input
        || totals.cached < previous.cached
        || totals.output < previous.output
        || totals.reasoning < previous.reasoning;
    let start = if reset { Totals::default() } else { previous };
    let cache_read = totals.cached - start.cached;
    let counts = Counts {
        input: (totals.input - start.input)
            .checked_sub(cache_read)
            .ok_or(Invalid::Malformed)?,
        cache_read,
        cache_write: 0,
        output: totals.output - start.output,
        reasoning: totals.reasoning - start.reasoning,
    };
    let epoch = before
        .epoch
        .checked_add(u64::from(reset))
        .ok_or(Invalid::Malformed)?;
    if counts.reasoning > counts.output {
        return Err(Invalid::Malformed);
    }
    // A provider ID can recur without an ordinal. Only the most recent
    // report still has the predecessor needed to recompute its delta.
    if !reports.insert(key) && cursor.last_key != Some(key) {
        return Err(Invalid::Blocked(Stop::OutOfOrder));
    }
    cursor.last_ordinal = ordinal.or(cursor.last_ordinal);
    cursor.previous = before;
    cursor.current = Snapshot { totals, epoch };
    cursor.last_key = Some(key);
    Ok(Some(Entry {
        key,
        timestamp_ms,
        model: cursor.model.clone().unwrap_or_else(|| "unknown".into()),
        counts,
    }))
}
