//! One bounded read of a registered transcript. The stream watermark belongs
//! to session events and is never used as a token cursor.
use super::agents::get_agent;
use super::token_usage::{Stop, read_at};
use super::{StreamRecord, transcript_collection_allowed};
use crate::error::GitAiError;
use crate::model::checkpoint_request::{StreamFormat, StreamSource};
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::token_usage::{Cursor, Tool};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(Clone, Copy)]
pub(crate) enum Mode {
    Stream { lookback_days: Option<u32> },
    Resume,
    Restart,
}

pub(crate) enum Progress {
    Skipped,
    Truncated(u64),
    Read { from: u64, saved: u64, stop: Stop },
}

pub(crate) fn collection_allowed(record: &StreamRecord) -> bool {
    let work_dir = record.repo_work_dir.as_deref().map(Path::new);
    transcript_collection_allowed(work_dir.filter(|dir| dir.is_absolute() && dir.is_dir()))
}

pub(crate) fn identity(record: &StreamRecord) -> Option<Cursor> {
    let tool = match record.tool.as_str() {
        "claude" => Tool::Claude,
        "codex" => Tool::Codex,
        _ => return None,
    };
    Cursor::new(tool, &record.external_session_id)
}

pub(crate) fn ingest(
    db: &mut MetricsDatabase,
    record: StreamRecord,
    mode: Mode,
) -> Result<Progress, GitAiError> {
    // A stream may have been registered before the user revoked collection.
    // Even host validation can read metadata from the first JSONL record.
    if !collection_allowed(&record) {
        return Ok(Progress::Skipped);
    }
    let Some(initial) = identity(&record) else {
        return Ok(Progress::Skipped);
    };
    let format = match initial.tool {
        Tool::Claude => StreamFormat::ClaudeJsonl,
        Tool::Codex => StreamFormat::CodexJsonl,
    };
    let claim = StreamSource {
        path: record.stream_path.into(),
        format,
        session_id: record.session_id,
        external_session_id: record.external_session_id,
        external_parent_session_id: record.external_parent_session_id,
    };
    let Some(source) = get_agent(&record.tool)
        .and_then(|agent| agent.validate_checkpoint_stream(&claim).ok())
        .filter(|source| source.stream_path == claim.path)
    else {
        return Ok(Progress::Skipped);
    };
    let saved = db.resume_token_source(&initial.source)?;
    // Resume partial work at any age. Leave inactive, unstarted history
    // outside the streaming lookback to explicit backfill.
    if saved.is_none()
        && let Mode::Stream {
            lookback_days: Some(days),
        } = mode
        && let Ok(age) = source.stream_path.metadata()?.modified()?.elapsed()
        && age > std::time::Duration::from_secs(u64::from(days) * 86400)
    {
        return Ok(Progress::Skipped);
    }
    let cursor = saved.unwrap_or(initial);
    let file = File::open(source.stream_path)?;
    let shortened = file.metadata()?.len() < cursor.offset;
    let restart = match mode {
        Mode::Stream { .. } => shortened,
        Mode::Restart => true,
        Mode::Resume if shortened => return Ok(Progress::Truncated(cursor.offset)),
        Mode::Resume => false,
    };
    let from = if restart { 0 } else { cursor.offset };
    let mut batch = read_at(&mut BufReader::new(file), &cursor, restart)?;
    let saved = batch.cursor.offset;
    // A failed identity check or an incomplete first record cannot
    // establish a new position for a replay.
    if batch.stop == Stop::SourceMismatch || (restart && saved == 0 && batch.stop != Stop::End) {
        return Ok(Progress::Read {
            from: cursor.offset,
            saved: cursor.offset,
            stop: batch.stop,
        });
    }
    batch.cursor.at_end = batch.stop == Stop::End;
    let outcome = Progress::Read {
        from,
        saved,
        stop: batch.stop,
    };
    if batch.cursor != cursor || (restart && !batch.entries.is_empty()) {
        let prepared = batch.prepare(chrono::Utc::now().timestamp_millis() as u64)?;
        db.store_token_batch(&prepared)?;
    }
    Ok(outcome)
}
