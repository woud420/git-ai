//! One bounded read of a registered transcript. The stream watermark belongs
//! to session events and is never used as a token cursor.
use super::agents::get_agent;
use super::token_usage::{Stop, parse_batch};
use super::{StreamRecord, transcript_collection_allowed};
use crate::error::GitAiError;
use crate::model::checkpoint_request::{StreamFormat, StreamSource};
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::token_usage::{Cursor, Tool};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

#[derive(Debug, PartialEq)]
pub(crate) enum Progress {
    Skipped,
    More,
    Complete,
    Blocked,
}

pub(crate) fn ingest(
    db: &mut MetricsDatabase,
    record: StreamRecord,
    lookback_days: Option<u32>,
) -> Result<Progress, GitAiError> {
    // A stream may have been registered before the user revoked collection.
    // Even host validation can read metadata from the first JSONL record.
    let work_dir = record.repo_work_dir.as_deref().map(Path::new);
    if !transcript_collection_allowed(work_dir.filter(|dir| dir.is_absolute() && dir.is_dir())) {
        return Ok(Progress::Skipped);
    }
    let (tool, format) = match record.tool.as_str() {
        "claude" => (Tool::Claude, StreamFormat::ClaudeJsonl),
        "codex" => (Tool::Codex, StreamFormat::CodexJsonl),
        _ => return Ok(Progress::Skipped),
    };
    let Some(initial) = Cursor::new(tool, &record.external_session_id) else {
        return Ok(Progress::Skipped);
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
    let saved = db.token_cursor(&initial.source)?;
    // Resume partial work at any age. Leave inactive, unstarted history
    // outside the streaming lookback to explicit backfill.
    if saved.is_none()
        && let Some(days) = lookback_days
        && let Ok(age) = source.stream_path.metadata()?.modified()?.elapsed()
        && age > std::time::Duration::from_secs(u64::from(days) * 86400)
    {
        return Ok(Progress::Skipped);
    }
    let cursor = saved.unwrap_or(initial);
    let mut reader = BufReader::new(File::open(source.stream_path)?);
    let batch = parse_batch(&mut reader, &cursor)?;
    let progress = match batch.stop {
        Stop::Limit => Progress::More,
        Stop::End | Stop::Partial => Progress::Complete,
        Stop::SourceMismatch => return Ok(Progress::Blocked),
        _ => Progress::Blocked,
    };
    if batch.cursor != cursor {
        let prepared = batch.prepare(chrono::Utc::now().timestamp_millis() as u64)?;
        db.store_token_batch(&prepared)?;
    }
    Ok(progress)
}
