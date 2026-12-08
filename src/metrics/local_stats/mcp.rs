//! On-demand reports from session events and locally imported Codex skill turns.
use crate::error::GitAiError;
use crate::metrics::{attrs::attr_pos, types::MetricEventId};
use crate::model::repository::error::PersistenceError;
use crate::model::repository::metrics_db::{MetricHistoryRecord, MetricsDatabase};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Tool {
    pub agent: &'static str,
    pub server: String,
    pub tool: String,
}

impl Tool {
    fn new(agent: &'static str, server: &str, tool: &str) -> Option<Self> {
        if server.is_empty() || tool.is_empty() {
            return None;
        }
        Some(Self {
            agent,
            server: server.into(),
            tool: tool.into(),
        })
    }

    fn qualified(agent: &'static str, name: &str) -> Option<Self> {
        let (server, name) = name.strip_prefix("mcp__")?.split_once("__")?;
        Self::new(agent, server, name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Kind {
    SkillAttributedCall,
    McpAttributedSkillInvocation,
    SameTurn,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct Relationship {
    pub kind: Kind,
    #[serde(flatten)]
    pub tool: Tool,
    pub skill: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
}

#[derive(Default, Serialize)]
pub(crate) struct CallCounts {
    pub calls: usize,
    pub sessions: usize,
    pub completed: usize,
    pub failed: usize,
    pub unknown: usize,
}

#[derive(Serialize)]
pub(crate) struct ToolUsage {
    #[serde(flatten)]
    pub tool: Tool,
    #[serde(flatten)]
    pub counts: CallCounts,
}

#[derive(Serialize)]
pub(crate) struct RelationshipUsage {
    #[serde(flatten)]
    pub relationship: Relationship,
    pub count: usize,
}

#[derive(Serialize)]
pub(crate) struct Report {
    pub period_label: String,
    pub calls: Vec<ToolUsage>,
    pub relationships: Vec<RelationshipUsage>,
}

#[derive(Default)]
struct Session {
    calls: HashMap<String, Call>,
    results: HashMap<String, bool>,
    skill_invocations: HashMap<String, Relationship>,
}

struct Call {
    tool: Tool,
    success: Option<bool>,
    turn: Option<String>,
    attributed_skill: Option<String>,
}

fn text<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)?.as_str().filter(|s| !s.is_empty())
}

impl Session {
    fn claude(&mut self, event: &Value) {
        let Some(blocks) = event["message"]["content"].as_array() else {
            return;
        };
        for block in blocks {
            match (event["type"].as_str(), block["type"].as_str()) {
                (Some("assistant"), Some("tool_use")) => {
                    let (Some(id), Some(name)) = (text(block, "id"), text(block, "name")) else {
                        continue;
                    };
                    if let Some(tool) = Tool::qualified("claude", name) {
                        self.calls.insert(
                            id.into(),
                            Call {
                                tool,
                                success: None,
                                turn: None,
                                attributed_skill: text(event, "attributionSkill").map(String::from),
                            },
                        );
                    } else if name == "Skill"
                        && let (Some(server), Some(tool), Some(skill)) = (
                            text(event, "attributionMcpServer"),
                            text(event, "attributionMcpTool"),
                            text(&block["input"], "skill"),
                        )
                        && let Some(tool) = Tool::new("claude", server, tool)
                    {
                        self.skill_invocations.insert(
                            id.into(),
                            Relationship {
                                kind: Kind::McpAttributedSkillInvocation,
                                tool,
                                skill: skill.into(),
                                scope: None,
                            },
                        );
                    }
                }
                (Some("user"), Some("tool_result")) => {
                    if let Some(id) = text(block, "tool_use_id") {
                        self.results
                            .insert(id.into(), !block["is_error"].as_bool().unwrap_or(false));
                    }
                }
                _ => {}
            }
        }
    }

    fn codex(&mut self, session_id: &str, event: &Value) {
        let p = &event["payload"];
        let item = &p["item"];
        if event["type"] == "event_msg"
            && p["type"] == "item_completed"
            && p["thread_id"] == session_id
            && item["type"] == "McpToolCall"
            && let (Some(id), Some(server), Some(name)) =
                (text(item, "id"), text(item, "server"), text(item, "tool"))
            && let Some(tool) = Tool::new("codex", server, name)
        {
            self.calls.insert(
                id.into(),
                Call {
                    tool,
                    success: match item["status"].as_str() {
                        Some("completed") => Some(true),
                        Some("failed") => Some(false),
                        _ => None,
                    },
                    turn: text(p, "turn_id").map(String::from),
                    attributed_skill: None,
                },
            );
        } else if event["type"] == "response_item"
            && p["type"] == "function_call"
            && let (Some(id), Some(name)) = (text(p, "call_id"), text(p, "name"))
        {
            let tool = match text(p, "namespace") {
                Some(namespace) => namespace
                    .strip_prefix("mcp__")
                    .and_then(|server| Tool::new("codex", server, name)),
                None => Tool::qualified("codex", name),
            };
            if let Some(tool) = tool {
                // Completion records carry the canonical server, outcome and turn, even on replay.
                self.calls.entry(id.into()).or_insert(Call {
                    tool,
                    success: None,
                    turn: None,
                    attributed_skill: None,
                });
            }
        }
    }
}

pub(crate) fn report(since: u32, period_label: String) -> Result<Report, GitAiError> {
    let db = MetricsDatabase::global()?
        .lock()
        .map_err(|_| PersistenceError::LockPoisoned { what: "metrics DB" })?;
    let mut sessions = HashMap::new();
    db.visit_metric_history(
        since,
        None,
        &[MetricEventId::SessionEvent as u16],
        |record| {
            observe(&mut sessions, &record);
        },
    )?;
    let mut calls: BTreeMap<Tool, CallCounts> = BTreeMap::new();
    let mut relationships = BTreeMap::new();
    for ((_, session_id), session) in sessions {
        let mut used = BTreeSet::new();
        let mut turn_tools: BTreeMap<String, BTreeSet<Tool>> = BTreeMap::new();
        for (id, call) in session.calls {
            let counts = calls.entry(call.tool.clone()).or_default();
            counts.calls += 1;
            match call.success.or_else(|| session.results.get(&id).copied()) {
                Some(true) => counts.completed += 1,
                Some(false) => counts.failed += 1,
                None => counts.unknown += 1,
            }
            if used.insert(call.tool.clone()) {
                counts.sessions += 1;
            }
            if let Some(turn) = call.turn {
                turn_tools
                    .entry(turn)
                    .or_default()
                    .insert(call.tool.clone());
            }
            if let Some(skill) = call.attributed_skill {
                *relationships
                    .entry(Relationship {
                        kind: Kind::SkillAttributedCall,
                        tool: call.tool,
                        skill,
                        scope: None,
                    })
                    .or_default() += 1;
            }
        }
        for link in session.skill_invocations.into_values() {
            *relationships.entry(link).or_default() += 1;
        }
        for (turn, tools) in turn_tools {
            for (scope, skill) in db.codex_skills_for_turn(&session_id, &turn)? {
                for tool in &tools {
                    *relationships
                        .entry(Relationship {
                            kind: Kind::SameTurn,
                            tool: tool.clone(),
                            skill: skill.clone(),
                            scope: Some(scope.clone()),
                        })
                        .or_default() += 1;
                }
            }
        }
    }
    Ok(Report {
        period_label,
        calls: calls
            .into_iter()
            .map(|(tool, counts)| ToolUsage { tool, counts })
            .collect(),
        relationships: relationships
            .into_iter()
            .map(|(relationship, count)| RelationshipUsage {
                relationship,
                count,
            })
            .collect(),
    })
}

fn observe(sessions: &mut HashMap<(&'static str, String), Session>, record: &MetricHistoryRecord) {
    let attrs = &record.event.attrs;
    let attr = |k: usize| attrs.get(&k.to_string()).and_then(Value::as_str);
    let Some(session_id) = attr(attr_pos::EXTERNAL_SESSION_ID).filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(raw) = record.event.values.get(super::SESSION_RAW_JSON_KEY) else {
        return;
    };
    match attr(attr_pos::TOOL) {
        Some("codex") => sessions
            .entry(("codex", session_id.into()))
            .or_default()
            .codex(session_id, raw),
        Some("claude") if text(raw, "sessionId").is_none_or(|id| id == session_id) => {
            sessions
                .entry(("claude", session_id.into()))
                .or_default()
                .claude(raw);
        }
        _ => {}
    }
}
