use crate::model::stream_types::{StreamBatch, StreamError};
use crate::model::stream_watermark::{TimestampCursorWatermark, WatermarkStrategy};
use crate::operations::streams::agents::opencode::open_sqlite_readonly;
use serde_json::json;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

mod budget;
mod rows;
use rows::{SpanRow, read_attributes_for_spans, read_events_for_spans, read_spans_after};

#[cfg(test)]
mod budget_tests;

fn map_sqlite_error(e: rusqlite::Error, context: &str) -> StreamError {
    if let rusqlite::Error::SqliteFailure(ref err, _) = e
        && (err.code == rusqlite::ffi::ErrorCode::DatabaseBusy
            || err.code == rusqlite::ffi::ErrorCode::DatabaseLocked)
    {
        return StreamError::Transient {
            message: format!("{}: {}", context, e),
            retry_after: Duration::from_secs(2),
        };
    }
    StreamError::Fatal {
        message: format!("{}: {}", context, e),
    }
}

/// Read OTEL spans incrementally from a Copilot traces SQLite DB.
///
/// Uses keyset pagination on `(end_time_ms, span_id)` to prevent data loss
/// when multiple spans share the same `end_time_ms` at a batch boundary.
pub fn read_otel_spans_incremental(
    path: &Path,
    watermark: Box<dyn WatermarkStrategy>,
    batch_size: usize,
) -> Result<StreamBatch, StreamError> {
    let cursor = watermark
        .as_any()
        .downcast_ref::<TimestampCursorWatermark>()
        .ok_or_else(|| StreamError::Fatal {
            message: "OTEL stream requires TimestampCursorWatermark".to_string(),
        })?;

    let mut conn = open_sqlite_readonly(path)?;
    // The byte plan and all child rows must share one immutable read snapshot.
    let tx = conn
        .transaction()
        .map_err(|error| map_sqlite_error(error, "Failed to start OTEL read snapshot"))?;
    let count = budget::plan_count(&tx, cursor, batch_size)?;
    let spans = read_spans_after(&tx, cursor.timestamp_millis, &cursor.last_id, count)?;
    if spans.is_empty() {
        return Ok(StreamBatch {
            events: vec![],
            new_watermark: Box::new(cursor.clone()),
        });
    }

    let span_ids: Vec<&str> = spans.iter().map(|s| s.span_id.as_str()).collect();
    let mut attributes = read_attributes_for_spans(&tx, &span_ids)?;
    let mut events = read_events_for_spans(&tx, &span_ids)?;

    let last_span = spans.last().unwrap();
    let new_watermark =
        TimestampCursorWatermark::new(last_span.end_time_ms, last_span.span_id.clone());

    let json_events: Vec<serde_json::Value> = spans
        .into_iter()
        .map(|span| {
            let span_attrs = attributes.remove(&span.span_id).unwrap_or_default();
            let span_events = events.remove(&span.span_id).unwrap_or_default();
            build_span_event_json(span, span_attrs, span_events)
        })
        .collect();

    Ok(StreamBatch {
        events: json_events,
        new_watermark: Box::new(new_watermark),
    })
}

fn build_span_event_json(
    span: SpanRow,
    attributes: HashMap<String, String>,
    events: Vec<serde_json::Value>,
) -> serde_json::Value {
    json!({
        "span": {
            "span_id": span.span_id,
            "trace_id": span.trace_id,
            "parent_span_id": span.parent_span_id,
            "name": span.name,
            "start_time_ms": span.start_time_ms as i64,
            "end_time_ms": span.end_time_ms as i64,
            "status_code": span.status_code,
            "status_message": span.status_message,
            "operation_name": span.operation_name,
            "provider_name": span.provider_name,
            "agent_name": span.agent_name,
            "conversation_id": span.conversation_id,
            "request_model": span.request_model,
            "response_model": span.response_model,
            "input_tokens": span.input_tokens,
            "output_tokens": span.output_tokens,
            "cached_tokens": span.cached_tokens,
            "reasoning_tokens": span.reasoning_tokens,
            "tool_name": span.tool_name,
            "tool_call_id": span.tool_call_id,
            "tool_type": span.tool_type,
            "chat_session_id": span.chat_session_id,
            "turn_index": span.turn_index,
            "ttft_ms": span.ttft_ms,
        },
        "attributes": attributes,
        "events": events,
    })
}

/// Extract per-event IDs from an OTEL span event JSON.
/// Returns (event_id=span_id, parent_event_id=parent_span_id, tool_use_id=tool_call_id).
pub fn extract_otel_event_ids(
    event: &serde_json::Value,
) -> (Option<String>, Option<String>, Option<String>) {
    let span = event.get("span");
    let event_id = span
        .and_then(|s| s.get("span_id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let parent_event_id = span
        .and_then(|s| s.get("parent_span_id"))
        .and_then(|v| v.as_str())
        .map(String::from);
    let tool_use_id = span
        .and_then(|s| s.get("tool_call_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from);
    (event_id, parent_event_id, tool_use_id)
}

/// Extract timestamp (as Unix seconds u32) from an OTEL span event JSON.
pub fn extract_otel_event_timestamp(event: &serde_json::Value) -> Option<u32> {
    event
        .get("span")
        .and_then(|s| s.get("start_time_ms"))
        .and_then(|v| v.as_i64())
        .map(|ms| (ms / 1000) as u32)
}

#[cfg(test)]
mod extraction_tests;
#[cfg(test)]
mod tests;
