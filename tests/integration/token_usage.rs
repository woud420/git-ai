mod backfill;
mod fixtures;
mod retention;
mod storage;
mod usage;
mod worker;

use crate::repos::test_repo::TestRepo;
use git_ai::model::token_usage::{Change, Cursor, Tool};
use git_ai::operations::streams::token_usage::{MAX_DIAGNOSTICS, Stop, parse_batch};
use serde_json::json;
use std::fs::{self, File};
use std::io::{BufReader, Write};

fn start(tool: Tool) -> Cursor {
    Cursor::new(tool, "fixture-session").unwrap()
}

fn read(bytes: &[u8], cursor: &Cursor) -> git_ai::operations::streams::token_usage::Batch {
    parse_batch(&mut std::io::Cursor::new(bytes), cursor).unwrap()
}

fn assistant(id: &str, output: u64, time: u64) -> String {
    format!(
        "{}\n",
        json!({
            "type": "assistant", "timestamp": time, "sessionId": "fixture-session",
            "message": {"id": id, "role": "assistant", "model": "claude-fixture",
                "content": [{"text":"never retain this", "input":{"path":"/private/prompt"}}],
                "usage": {"input_tokens": 7, "output_tokens": output,
                    "cache_read_input_tokens": 2, "cache_creation_input_tokens": 3}}
        })
    )
}

#[test]
fn token_usage_claude_copy_rename_append_restart_truncate_and_correct() {
    let repo = TestRepo::new();
    let path = repo.path().join("fixture.jsonl");
    let copy = repo.path().join("copy.jsonl");
    let file = |at: &std::path::Path, state: &Cursor| {
        parse_batch(&mut BufReader::new(File::open(at).unwrap()), state).unwrap()
    };
    let first = assistant("stable-message", 9, 1_800_000_000_000);
    let next = assistant("other", 6, 1_800_000_000_001);
    fs::write(&path, format!("{first}{}", &next[..12])).unwrap();
    let a = file(&path, &start(Tool::Claude));
    assert_eq!(a.stop, Stop::Partial);
    assert_eq!(a.cursor.offset, first.len() as u64);
    let entry = &a.entries[0];
    assert_eq!(entry.counts.cache_read, 2);
    assert_eq!(entry.counts.cache_write, 3);
    assert_eq!(entry.model, "claude-fixture");
    assert_eq!(entry.timestamp_ms, 1_800_000_000_000);
    let saved = serde_json::to_string(&(&a.cursor, &a.entries)).unwrap();
    for private in [
        "never retain",
        "stable-message",
        "fixture-session",
        "/private/prompt",
        "fixture.jsonl",
    ] {
        assert!(!saved.contains(private));
    }

    fs::copy(&path, &copy).unwrap();
    assert_eq!(file(&copy, &start(Tool::Claude)).entries, a.entries);
    let renamed = repo.path().join("resumed.jsonl");
    fs::rename(&copy, &renamed).unwrap();
    File::options()
        .append(true)
        .open(&renamed)
        .unwrap()
        .write_all(&next.as_bytes()[12..])
        .unwrap();
    let restored = serde_json::from_str(&serde_json::to_string(&a.cursor).unwrap()).unwrap();
    let b = file(&renamed, &restored);
    assert_eq!(b.entries.len(), 1);
    assert_eq!(b.entries[0].counts.output, 6);
    assert_ne!(b.entries[0].key, entry.key);
    assert_eq!(entry.change_from(Some(entry)), Change::Replay);
    assert_eq!(entry.change_from(None), Change::Insert);

    fs::write(&renamed, assistant("stable-message", 4, 1_800_000_600_000)).unwrap();
    let corrected = file(&renamed, &b.cursor);
    assert_eq!(
        corrected.entries[0].change_from(Some(entry)),
        Change::Replace
    );
    assert_eq!(corrected.entries[0].counts.output, 4);
    assert_eq!(corrected.entries[0].key, entry.key);
}

fn report(ordinal: u64, input: u64, cached: u64, output: u64, reasoning: u64) -> String {
    format!(
        "{}\n",
        json!({
            "type":"event_msg", "ordinal":ordinal, "timestamp":"2026-01-01T00:00:00.125Z",
            "payload":{"type":"token_count","info":{"total_token_usage":{
                "input_tokens":input,"cached_input_tokens":cached,"output_tokens":output,
                "reasoning_output_tokens":reasoning}}}
        })
    )
}

#[test]
fn token_usage_codex_delta_replay_correction_and_every_counter_reset() {
    let context = "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-fixture\"}}\n";
    let initial = report(1, 10, 3, 6, 2);
    let next = report(2, 17, 5, 9, 3);
    let base = format!("{context}{initial}");
    let a = read(base.as_bytes(), &start(Tool::Codex));
    let cursor = serde_json::from_str(&serde_json::to_string(&a.cursor).unwrap()).unwrap();
    let correction = report(2, 16, 5, 8, 3);
    let b = read(
        format!("{base}{next}{next}{correction}").as_bytes(),
        &cursor,
    );
    assert_eq!(b.entries.len(), 3);
    let first = &b.entries[0];
    assert_eq!(first.model, "gpt-fixture");
    assert_eq!(first.timestamp_ms, 1_767_225_600_125);
    assert_eq!(first.counts.input, 5);
    assert_eq!(first.counts.cache_read, 2);
    assert_eq!(first.counts.output, 3);
    assert_eq!(first.counts.reasoning, 1);
    assert_eq!(b.entries[1].change_from(Some(first)), Change::Replay);
    assert_eq!(b.entries[2].change_from(Some(first)), Change::Replace);
    assert_eq!(b.entries[2].counts.input, 4);
    assert_eq!(b.entries[2].counts.output, 2);
    assert_ne!(a.entries[0].key, first.key);

    for (input, cached, output, reasoning) in [
        (9, 3, 6, 2),
        (10, 2, 6, 2),
        (10, 3, 5, 2),
        (10, 3, 6, 1),
        (0, 0, 0, 0),
    ] {
        let reset = report(2, input, cached, output, reasoning);
        let after = report(3, input + 4, cached + 1, output + 2, reasoning + 1);
        let batch = read(format!("{base}{reset}{after}").as_bytes(), &cursor);
        assert_eq!(batch.cursor.epoch(), 1);
        assert_eq!(batch.entries[0].counts.input, input - cached);
        assert_eq!(batch.entries[0].counts.output, output);
        assert_eq!(batch.entries[1].counts.input, 3);
        assert_eq!(batch.entries[1].counts.output, 2);
    }
}

#[test]
fn token_usage_skips_malformed_rows_but_never_steps_past_missing_identity() {
    let malformed = "invalid\n".repeat(MAX_DIAGNOSTICS + 12);
    let no_id = assistant("", 4, 1_800_000_000_000);
    let valid = assistant("safe", 4, 1_800_000_000_000);
    let batch = read(
        format!("{malformed}{no_id}{valid}").as_bytes(),
        &start(Tool::Claude),
    );
    assert_eq!(batch.diagnostics.len(), MAX_DIAGNOSTICS);
    assert_eq!(batch.stop, Stop::MissingIdentity);
    assert_eq!(batch.cursor.offset, malformed.len() as u64);
    assert!(batch.entries.is_empty());
    assert!(Cursor::new(Tool::Codex, "").is_none());

    let missing = report(7, 10, 2, 4, 1).replace("\"ordinal\":7,", "");
    let blocked = read(missing.as_bytes(), &start(Tool::Codex));
    assert_eq!(blocked.stop, Stop::MissingIdentity);
    assert_eq!(blocked.cursor.offset, 0);
    let malformed = report(7, 10, 2, 4, 1).replace("\"input_tokens\":10", "\"input_tokens\":-1");
    let cleaned = read(
        format!("{malformed}{}", report(8, 14, 2, 5, 1)).as_bytes(),
        &start(Tool::Codex),
    );
    assert_eq!(cleaned.entries.len(), 1);
    assert_eq!(cleaned.entries[0].counts.input, 12);
    assert_eq!(cleaned.diagnostics.len(), 1);
}

fn identified_report(id: &str, input: u64) -> String {
    let mut event: serde_json::Value = serde_json::from_str(&report(1, input, 0, 0, 0)).unwrap();
    event.as_object_mut().unwrap().remove("ordinal");
    event["id"] = json!(id);
    format!("{event}\n")
}

#[test]
fn token_usage_repeated_codex_id_after_another_report_requires_replay() {
    let first = identified_report("first", 10);
    let second = identified_report("second", 20);
    let correction = identified_report("first", 12);
    let history = format!("{first}{second}");
    let source = start(Tool::Codex);
    let expected = read(history.as_bytes(), &source);
    let batch = read(format!("{history}{correction}").as_bytes(), &source);
    assert_eq!(batch.stop, Stop::OutOfOrder);
    assert_eq!(batch.cursor, expected.cursor);
    assert_eq!(batch.entries, expected.entries);

    let resumed = read(first.as_bytes(), &source);
    let late = read(format!("{history}{correction}").as_bytes(), &resumed.cursor);
    assert_eq!(late.stop, Stop::OutOfOrder);
    assert_eq!(late.cursor, expected.cursor);

    let mixed = format!(
        "{}{second}{}",
        report(3, 10, 0, 0, 0),
        report(2, 12, 0, 0, 0)
    );
    assert_eq!(read(mixed.as_bytes(), &source).stop, Stop::OutOfOrder);

    let adjacent = read(format!("{first}{correction}").as_bytes(), &source);
    assert_eq!(adjacent.stop, Stop::End);
    assert_eq!(adjacent.entries[1].counts.input, 12);
    assert_eq!(
        adjacent.entries[1].change_from(Some(&adjacent.entries[0])),
        Change::Replace
    );
}

#[test]
fn token_usage_replaying_a_corrected_history_revises_both_deltas() {
    let first = report(1, 10, 2, 5, 1);
    let second = report(2, 20, 3, 8, 1);
    let correction = report(1, 11, 2, 6, 1);
    let start = start(Tool::Codex);
    let original = read(format!("{first}{second}").as_bytes(), &start);
    let late = read(
        format!("{first}{second}{correction}").as_bytes(),
        &original.cursor,
    );
    assert_eq!(late.cursor, original.cursor);
    assert!(late.entries.is_empty());
    assert_eq!(late.stop, Stop::OutOfOrder);
    let revised = read(format!("{correction}{second}").as_bytes(), &start);
    assert_eq!(revised.entries.len(), 2);
    for (new, old) in revised.entries.iter().zip(&original.entries) {
        assert_eq!(new.change_from(Some(old)), Change::Replace);
    }
    assert_eq!(revised.entries[0].counts.output, 6);
    assert_eq!(revised.entries[1].counts.output, 2);
    assert_eq!(revised.cursor.epoch(), 0);
}

#[test]
fn token_usage_session_version_and_privacy_boundaries() {
    for (tool, data) in [
        (
            Tool::Codex,
            format!(
                "{}\n",
                json!({"type":"session_meta","payload":{"session_id":"other"}})
            ),
        ),
        (
            Tool::Codex,
            String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"other\"}}\n"),
        ),
        (
            Tool::Claude,
            assistant("same", 3, 1).replace("fixture-session", "other"),
        ),
    ] {
        let cursor = start(tool);
        let result = read(data.as_bytes(), &cursor);
        assert_eq!(result.stop, Stop::SourceMismatch);
        assert_eq!(result.cursor, cursor);
        let mut invalid = serde_json::to_value(&cursor).unwrap();
        invalid["parser"] = json!("future");
        let invalid = serde_json::from_value(invalid).unwrap();
        assert!(parse_batch(&mut std::io::Cursor::new(&data), &invalid).is_err());
    }
    let session = json!({"type":"session_meta","payload":{"session_id":"fixture-session","model":"gpt-fixture"}});
    let report = report(4, 20, 5, 8, 2);
    let batch = read(
        format!("{session}\n{report}").as_bytes(),
        &start(Tool::Codex),
    );
    assert_eq!(batch.entries[0].model, "gpt-fixture");
    let second_session = Cursor::new(Tool::Codex, "another-session").unwrap();
    assert_ne!(
        batch.entries[0].key,
        read(report.as_bytes(), &second_session).entries[0].key
    );
    let bad_model = assistant("msg", 9, 9).replace("claude-fixture", "/private/model.json");
    assert_eq!(
        read(bad_model.as_bytes(), &start(Tool::Claude)).entries[0].model,
        "unknown"
    );
}

#[test]
fn token_usage_bounds_invalid_bytes_and_retries_incomplete_utf8() {
    use git_ai::operations::streams::token_usage::{MAX_BYTES, MAX_RECORDS};
    let cursor = start(Tool::Claude);
    let valid = assistant("ok", 6, 1);
    let bytes = [b"\xff\n".as_slice(), valid.as_bytes(), b"\xc3"].concat();
    let batch = read(&bytes, &cursor);
    assert_eq!(batch.diagnostics, vec![0]);
    assert_eq!(batch.cursor.offset, 2 + valid.len() as u64);
    assert_eq!(batch.entries.len(), 1);
    assert_eq!(batch.stop, Stop::Partial);
    let limit = "{}\n".repeat(MAX_RECORDS);
    let file = format!("{limit}{valid}");
    let batch = read(file.as_bytes(), &cursor);
    assert_eq!(batch.stop, Stop::Limit);
    assert_eq!(batch.cursor.offset, limit.len() as u64);
    assert_eq!(read(file.as_bytes(), &batch.cursor).entries.len(), 1);
    let oversized = read(&vec![b'x'; MAX_BYTES + 1], &cursor);
    assert_eq!(oversized.stop, Stop::Oversized);
    assert_eq!(oversized.cursor, cursor);
}
