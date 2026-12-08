//! Join native Codex skill events to turn evidence in their own rollout.
use super::CodexAgent;
use crate::config::Config;
use crate::model::repository::metrics_db::skill_turns::{SkillDefinition, SkillTurn};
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

fn rollout_turns(path: &Path, session: &str) -> Result<HashMap<String, Turn>, StreamError> {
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
    timestamp_ms: i64,
}

fn invocation<'a>(log: &'a Value, session: &str) -> Option<Invocation<'a>> {
    let attrs = array(&log["attributes"]);
    let attr = |key: &str| {
        attrs
            .iter()
            .find(|a| a["key"] == key)
            .and_then(|a| a["value"]["stringValue"].as_str())
            .filter(|s| !s.is_empty())
    };
    if attr("event.name")? != "codex.skill_invocation" || attr("conversation.id")? != session {
        return None;
    }
    Some(Invocation {
        turn: attr("turn.id")?,
        name: attr("skill.name")?,
        scope: attr("skill.scope")?,
        explicit: match attr("skill.invocation_type")? {
            "explicit" => true,
            "implicit" => false,
            _ => return None,
        },
        timestamp_ms: chrono::DateTime::parse_from_rfc3339(attr("event.timestamp")?)
            .ok()?
            .timestamp_millis(),
    })
}

pub(crate) fn read_skill_turns(
    rollout: &Path,
    export: &Path,
    mut eligible_context: impl FnMut(&Path) -> Option<(String, String)>,
) -> Result<Vec<SkillTurn>, StreamError> {
    let session = CodexAgent::external_session_id_from_rollout_path(rollout)
        .ok_or_else(|| parse_error("Invalid Codex rollout filename"))?;
    let turns = rollout_turns(rollout, &session)?;
    let mut contexts = HashMap::new();
    let mut rows: HashMap<(String, String, String), SkillTurn> = HashMap::new();
    visit_records(export, |doc| {
        let logs = array(&doc["resourceLogs"])
            .iter()
            .flat_map(|r| array(&r["scopeLogs"]))
            .flat_map(|s| array(&s["logRecords"]));
        for event in logs.filter_map(|log| invocation(log, &session)) {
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
                workspace: workspace.clone(),
                project: project.clone(),
                prompt_id: (turn.complete && turn.prompts.len() == 1)
                    .then(|| turn.prompts.iter().next().unwrap().clone()),
                explicit: false,
                implicit: false,
                definition: None,
            });
            row.timestamp_ms = row.timestamp_ms.min(event.timestamp_ms);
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
    Ok(rows.into_values().collect())
}

#[cfg(test)]
mod tests;
