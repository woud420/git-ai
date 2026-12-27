use super::native_id;
use crate::model::authorship_log_serialization::generate_session_id;
use crate::model::repository::commit_links::{Link, Pending};
use crate::model::repository::sqlite::open_with_flags_and_memory_limits;
use rusqlite::{OpenFlags, params};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

/// Resolve only child -> parent mappings from trusted streams for the same
/// repository. Never guess a child when a note names only its parent.
pub(super) fn attach_parents(path: &Path, worktree: &str, links: &mut [Link]) {
    if !path.is_file() {
        return;
    }
    let Ok(conn) = open_with_flags_and_memory_limits(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return;
    };
    let keys: Vec<_> = links
        .iter()
        .map(|link| {
            let tool = if link.agent == "claude-code" {
                "claude"
            } else {
                &link.agent
            };
            generate_session_id(&link.session, tool)
        })
        .collect();
    let Ok(mut stmt) = conn.prepare(
        "SELECT tool,external_session_id,min(external_parent_session_id)
         FROM tracked_streams WHERE stream_kind='transcript' AND repo_work_dir=?1
         AND session_id IN (SELECT value FROM json_each(?2))
         GROUP BY tool, external_session_id HAVING count(DISTINCT external_parent_session_id)=1",
    ) else {
        return;
    };
    let Ok(rows) = stmt.query_map(params![worktree, json!(keys).to_string()], |row| {
        Ok((
            (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
            row.get::<_, String>(2)?,
        ))
    }) else {
        return;
    };
    let Ok(parents) = rows.collect::<rusqlite::Result<HashMap<_, _>>>() else {
        return;
    };
    for link in links {
        let tool = if link.agent == "claude-code" {
            "claude"
        } else {
            &link.agent
        };
        if let Some(parent) = parents.get(&(tool.to_string(), link.session.clone()))
            && native_id(parent)
            && parent != &link.session
        {
            link.parent = Some(parent.clone());
        }
    }
}

const EVENT: &str = "git_ai.session.linked_commit";

fn attribute(key: &str, value: &str) -> Value {
    json!({"key":key, "value":{"stringValue":value}})
}

/// A note association makes no claim about surviving lines or token allocation.
pub(super) fn record(row: &Pending, repository: &str, patch: Option<&str>) -> String {
    let mut attributes = vec![
        attribute("event.name", EVENT),
        attribute("git_ai.schema_version", "1"),
        attribute("git_ai.agent", &row.link.agent),
        attribute("session.id", &row.link.session),
        attribute("git_ai.commit.sha", &row.link.sha),
    ];
    if let Some(remote) = repository.strip_prefix("remote:") {
        attributes.push(attribute("git_ai.repository.sha256", remote));
    }
    if let Some(parent) = &row.link.parent {
        attributes.push(attribute("session.parent_id", parent));
    }
    if let Some(patch) = patch.filter(|id| crate::model::git_oid::is_non_zero_oid(id)) {
        attributes.push(attribute("git_ai.commit.patch_id", patch));
    }
    json!({"eventName":EVENT,
      "timeUnixNano":row.event_time,
      "body":{"stringValue":EVENT},
      "attributes":attributes})
    .to_string()
}

pub(super) fn body(rows: &[Pending]) -> Option<String> {
    let records = rows
        .iter()
        .map(|row| serde_json::from_str::<Value>(row.payload.as_deref()?).ok())
        .collect::<Option<Vec<_>>>()?;
    Some(
        json!({"resourceLogs":[{"scopeLogs":[{
            "scope":{"name":"git-ai"}, "logRecords":records
        }]}]})
        .to_string(),
    )
}
