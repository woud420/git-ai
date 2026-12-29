//! Join native Codex skill events to turn evidence in their own rollout.
use super::CodexAgent;
use crate::config::Config;
use crate::model::repository::metrics_db::skill_turns::{
    ExportedTool, SkillDefinition, SkillExport, SkillTurn,
};
use crate::model::stream_types::StreamError;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(crate) const STREAM_KIND: &str = "codex_skill_logs";

fn parse_error(message: impl ToString) -> StreamError {
    StreamError::Parse {
        line: 0,
        message: message.to_string(),
    }
}

// One exporter file may contain consecutive OTLP requests. Rollout JSONL is
// also a sequence of JSON values. Never construct a tree for the whole file.
fn visit_records(path: &Path, mut visit: impl FnMut(Value)) -> Result<(), StreamError> {
    let limit = Config::get().max_transcript_file_bytes() as u64;
    if !path
        .symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= limit)
    {
        return Err(parse_error(
            "Expected a regular Codex capture within the transcript file budget",
        ));
    }
    let file = File::open(path).map_err(|e| StreamError::Transient {
        message: format!("Unable to open {}: {e}", path.display()),
        retry_after: Duration::from_secs(5),
    })?;
    let mut input = BufReader::new(file.take(limit.saturating_add(1)));
    for doc in serde_json::Deserializer::from_reader(&mut input).into_iter::<Value>() {
        visit(doc.map_err(parse_error)?);
    }
    if input.into_inner().limit() == 0 {
        return Err(parse_error(
            "Codex skill capture exceeds the transcript file budget",
        ));
    }
    Ok(())
}

#[derive(Default)]
struct Turn {
    cwd: HashSet<PathBuf>,
    prompts: HashSet<String>,
    calls: HashSet<String>,
    definitions: HashMap<String, Option<SkillDefinition>>,
    complete: bool,
}

fn definition(text: &str) -> Option<(String, SkillDefinition)> {
    let (name, rest) = text
        .strip_prefix("<skill>\n<name>")?
        .split_once("</name>\n<path>")?;
    let (location, body) = rest.split_once("</path>\n")?;
    let body = body.strip_suffix("\n</skill>")?;
    if name.is_empty() || location.rsplit(['/', '\\']).next() != Some("SKILL.md") {
        return None;
    }
    let normalized = body.replace("\r\n", "\n");
    let version = normalized
        .strip_prefix("---\n")
        .and_then(|s| s.split_once("\n---\n").map(|(yaml, _)| yaml))
        .and_then(|yaml| serde_yaml_ng::from_str::<serde_yaml_ng::Value>(yaml).ok())
        .and_then(|yaml| yaml["metadata"]["version"].as_str().map(str::to_owned));
    Some((
        name.into(),
        SkillDefinition {
            location: location.into(),
            sha256: crate::hex::encode(&Sha256::digest(body.as_bytes())),
            version,
        },
    ))
}

fn observe_injection(turns: &mut HashMap<String, Turn>, payload: &Value) {
    let meta = &payload["internal_chat_message_metadata_passthrough"];
    let Some(id) = meta["turn_id"].as_str() else {
        return;
    };
    for (i, block) in array(&payload["content"]).iter().enumerate() {
        if meta["content_item_kinds"][i] != "skills.selected_skill_instructions"
            || meta["content_item_metadata"][i]["provenance"]["type"] != "skills"
            || block["type"] != "input_text"
        {
            continue;
        }
        if let Some((name, def)) = block["text"].as_str().and_then(definition) {
            turns
                .entry(id.into())
                .or_default()
                .definitions
                .entry(name)
                .and_modify(|known| {
                    if known.as_ref() != Some(&def) {
                        *known = None;
                    }
                })
                .or_insert(Some(def));
        }
    }
}

fn array(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn rollout_turns(
    path: &Path,
    session: &str,
    capture_context: bool,
) -> Result<HashMap<String, Turn>, StreamError> {
    let mut turns: HashMap<String, Turn> = HashMap::new();
    let mut session_matches = false;
    visit_records(path, |record| {
        let p = &record["payload"];
        match record["type"].as_str() {
            Some("session_meta") => {
                session_matches = p["id"] == session;
            }
            Some("turn_context") if session_matches => {
                if let (Some(id), Some(cwd)) = (p["turn_id"].as_str(), p["cwd"].as_str()) {
                    turns.entry(id.into()).or_default().cwd.insert(cwd.into());
                }
            }
            Some("event_msg") if session_matches => {
                let Some(id) = p["turn_id"].as_str() else {
                    return;
                };
                match p["type"].as_str() {
                    Some("item_completed")
                        if p["thread_id"] == session && p["item"]["type"] == "UserMessage" =>
                    {
                        if let Some(prompt) = p["item"]["id"].as_str() {
                            turns
                                .entry(id.into())
                                .or_default()
                                .prompts
                                .insert(prompt.into());
                        }
                    }
                    Some("item_completed")
                        if capture_context
                            && p["thread_id"] == session
                            && matches!(
                                p["item"]["type"].as_str(),
                                Some("CommandExecution" | "FileChange")
                            ) =>
                    {
                        if let Some(call) = p["item"]["id"].as_str() {
                            turns
                                .entry(id.into())
                                .or_default()
                                .calls
                                .insert(call.into());
                        }
                    }
                    Some("task_complete" | "turn_aborted") => {
                        turns.entry(id.into()).or_default().complete = true
                    }
                    _ => {}
                }
            }
            Some("response_item")
                if session_matches && p["role"] == "user" && p["type"] == "message" =>
            {
                observe_injection(&mut turns, p)
            }
            _ => {}
        }
    })?;
    Ok(turns)
}

struct Invocation<'a> {
    turn: &'a str,
    name: &'a str,
    scope: &'a str,
    explicit: bool,
    timestamp_ms: Option<i64>,
}

fn attribute<'a>(log: &'a Value, key: &str) -> Option<&'a str> {
    let mut matches = array(&log["attributes"]).iter().filter(|a| a["key"] == key);
    let value = matches.next()?["value"]["stringValue"].as_str()?;
    (!value.is_empty() && matches.next().is_none()).then_some(value)
}

fn timestamp_ms(log: &Value) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(attribute(log, "event.timestamp")?)
        .ok()
        .map(|time| time.timestamp_millis())
        .filter(|ms| *ms > 0)
}

fn invocation(log: &Value) -> Option<Invocation<'_>> {
    let attr = |key| attribute(log, key);
    Some(Invocation {
        turn: attr("turn.id")?,
        name: attr("skill.name")?,
        scope: attr("skill.scope")?,
        explicit: match attr("skill.invocation_type")? {
            "explicit" => true,
            "implicit" => false,
            _ => return None,
        },
        timestamp_ms: timestamp_ms(log),
    })
}

pub(crate) fn read_skill_turns(
    rollout: &Path,
    export: &Path,
    capture_context: bool,
    mut eligible_context: impl FnMut(&Path) -> Option<(String, String)>,
) -> Result<SkillExport, StreamError> {
    let session = CodexAgent::external_session_id_from_rollout_path(rollout)
        .ok_or_else(|| parse_error("Invalid Codex rollout filename"))?;
    let turns = rollout_turns(rollout, &session, capture_context)?;
    let mut tools = HashMap::new();
    let mut malformed = false;
    let mut contexts = HashMap::new();
    let mut rows: HashMap<(String, String, String), SkillTurn> = HashMap::new();
    visit_records(export, |doc| {
        let logs = array(&doc["resourceLogs"])
            .iter()
            .flat_map(|r| array(&r["scopeLogs"]))
            .flat_map(|s| array(&s["logRecords"]));
        for log in logs {
            if attribute(log, "conversation.id") != Some(session.as_str()) {
                continue;
            }
            match attribute(log, "event.name") {
                Some("codex.tool_result") if capture_context => {
                    if let (Some(call), Some(ts)) = (attribute(log, "call_id"), timestamp_ms(log)) {
                        tools.entry(call.to_owned()).or_insert(ts);
                    }
                    continue;
                }
                Some("codex.skill_invocation") => {}
                _ => continue,
            }
            let Some(event) = invocation(log) else {
                malformed = true;
                continue;
            };
            if event.timestamp_ms.is_none() && !capture_context {
                continue;
            }
            let Some(turn) = turns.get(event.turn) else {
                continue;
            };
            if turn.cwd.len() != 1 {
                continue;
            }
            let cwd = turn.cwd.iter().next().unwrap();
            let Some((workspace, project)) =
                contexts.entry(cwd).or_insert_with(|| eligible_context(cwd))
            else {
                continue;
            };
            let key = (
                event.turn.to_owned(),
                event.scope.to_owned(),
                event.name.to_owned(),
            );
            let row = rows.entry(key).or_insert_with(|| SkillTurn {
                conversation: session.clone(),
                turn: event.turn.into(),
                scope: event.scope.into(),
                name: event.name.into(),
                timestamp_ms: event.timestamp_ms,
                last_timestamp_ms: event.timestamp_ms,
                workspace: workspace.clone(),
                project: project.clone(),
                prompt_id: (turn.complete && turn.prompts.len() == 1)
                    .then(|| turn.prompts.iter().next().unwrap().clone()),
                explicit: false,
                implicit: false,
                definition: None,
            });
            // Keep the first dated event for frequency reports. A single
            // undated observation invalidates the span for edit ordering.
            if let Some(at) = event.timestamp_ms {
                row.timestamp_ms = Some(row.timestamp_ms.map_or(at, |first| first.min(at)));
            }
            row.last_timestamp_ms = row
                .last_timestamp_ms
                .zip(event.timestamp_ms)
                .map(|(a, b)| a.max(b));
            row.explicit |= event.explicit;
            row.implicit |= !event.explicit;
            if event.explicit {
                row.definition = turn.definitions.get(event.name).cloned().flatten();
            }
        }
    })?;
    // An injection names the skill but carries no scope. A second observed
    // scope with the same name makes this definition join ambiguous.
    let mut scopes_per_name = HashMap::new();
    for (turn, _, name) in rows.keys() {
        *scopes_per_name
            .entry((turn.clone(), name.clone()))
            .or_insert(0) += 1;
    }
    for row in rows.values_mut() {
        if scopes_per_name[&(row.turn.clone(), row.name.clone())] > 1 {
            row.definition = None;
        }
    }
    // Tool result logs have conversation and call IDs but no turn. Require
    // a completed rollout turn and recheck the exact call at lookup time.
    let mut covered = Vec::new();
    if !tools.is_empty() && !malformed {
        let observed: HashSet<_> = rows.values().map(|row| &row.turn).collect();
        for (turn_id, turn) in &turns {
            if !turn.complete || turn.cwd.len() != 1 || observed.contains(turn_id) {
                continue;
            }
            let cwd = turn.cwd.iter().next().unwrap();
            for call in &turn.calls {
                let Some(&timestamp_ms) = tools.get(call) else {
                    continue;
                };
                let Some((workspace, project)) =
                    contexts.entry(cwd).or_insert_with(|| eligible_context(cwd))
                else {
                    continue;
                };
                covered.push(ExportedTool {
                    workspace: workspace.clone(),
                    project: project.clone(),
                    conversation: session.clone(),
                    turn: turn_id.clone(),
                    call: call.clone(),
                    timestamp_ms,
                });
            }
        }
    }
    Ok(SkillExport {
        skills: rows.into_values().collect(),
        covered,
    })
}

#[cfg(test)]
mod tests;
