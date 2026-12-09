//! On-demand reports from session events and locally imported Codex skill turns.
mod observed_order;
pub(crate) mod per_call;
use crate::error::GitAiError;
use crate::metrics::{attrs::attr_pos, types::MetricEventId};
use crate::model::repository::error::PersistenceError;
use crate::model::repository::metrics_db::{MetricHistoryRecord, MetricsDatabase};
use observed_order::{CodexReads, Interval, Turn};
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

    fn matches(&self, filter: Option<&str>, actions: &Actions) -> bool {
        filter.is_none_or(|name| {
            self.tool == name
                || actions
                    .get(self)
                    .is_some_and(|aliases| aliases.contains(name))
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
    SkillReadBeforeMcp,
    McpBeforeSkillRead,
    Undetermined,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<&'static str>,
    pub count: usize,
}

#[derive(Serialize)]
pub(crate) struct Report {
    pub period_label: String,
    pub calls: Vec<ToolUsage>,
    pub relationships: Vec<RelationshipUsage>,
    #[serde(skip)]
    actions: BTreeMap<Tool, BTreeSet<String>>,
}

#[derive(Default)]
struct Session {
    turns: BTreeMap<String, Turn>,
    codex_reads: CodexReads,
    claude_starts: HashMap<String, BTreeSet<Option<i64>>>,
    calls: HashMap<String, Call>,
    results: HashMap<String, ClaudeResult>,
    skill_names: HashMap<String, String>,
    skill_invocations: HashMap<String, Relationship>,
}

#[derive(Default)]
struct ClaudeResult {
    ends: BTreeSet<Option<i64>>,
    failed: bool,
    skill_load_failed: bool,
    prompts: BTreeSet<String>,
}

impl ClaudeResult {
    fn prompt(&self) -> Option<&String> {
        self.prompts.first().filter(|_| self.prompts.len() == 1)
    }
}

struct Call {
    tool: Tool,
    success: Option<bool>,
    turn: Option<String>,
    attributed_skill: Option<String>,
}

impl Call {
    fn outcome(&self, result: Option<&ClaudeResult>) -> Option<bool> {
        self.success.or_else(|| result.map(|r| !r.failed))
    }

    fn turn_id<'a>(&'a self, result: Option<&'a ClaudeResult>) -> Option<&'a String> {
        self.turn
            .as_ref()
            .or_else(|| result.and_then(ClaudeResult::prompt))
    }
}

fn text<'a>(obj: &'a Value, key: &str) -> Option<&'a str> {
    obj.get(key)?.as_str().filter(|s| !s.is_empty())
}

impl Session {
    fn claude(&mut self, event: &Value) {
        let Some(blocks) = event["message"]["content"].as_array() else {
            return;
        };
        let timestamp = text(event, "timestamp")
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.timestamp_millis());
        for block in blocks {
            match (event["type"].as_str(), block["type"].as_str()) {
                (Some("assistant"), Some("tool_use")) => {
                    let (Some(id), Some(name)) = (text(block, "id"), text(block, "name")) else {
                        continue;
                    };
                    if name == "Skill" || name.starts_with("mcp__") {
                        self.claude_starts
                            .entry(id.into())
                            .or_default()
                            .insert(timestamp);
                    }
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
                        && let Some(skill) = text(&block["input"], "skill")
                    {
                        self.skill_names.insert(id.into(), skill.into());
                        if let (Some(server), Some(name)) = (
                            text(event, "attributionMcpServer"),
                            text(event, "attributionMcpTool"),
                        ) && let Some(tool) = Tool::new("claude", server, name)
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
                }
                (Some("user"), Some("tool_result")) => {
                    if let Some(id) = text(block, "tool_use_id") {
                        let result = self.results.entry(id.into()).or_default();
                        result.ends.insert(timestamp);
                        result.failed |= block["is_error"] == true;
                        result.skill_load_failed |= event["toolUseResult"]["success"] == false;
                        if let Some(prompt) = text(event, "promptId") {
                            result.prompts.insert(prompt.into());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn codex(
        &mut self,
        session_id: &str,
        event: &Value,
        actions: &mut BTreeMap<Tool, BTreeSet<String>>,
    ) {
        let p = &event["payload"];
        let item = &p["item"];
        if event["type"] == "response_item" {
            self.codex_reads.catalog(p);
        }
        if event["type"] == "event_msg"
            && p["type"] == "item_completed"
            && p["thread_id"] == session_id
            && item["type"] == "CommandExecution"
            && let (Some(turn), Some(id)) = (text(p, "turn_id"), text(item, "id"))
        {
            self.codex_reads.command(turn, id, p);
            return;
        }
        if event["type"] == "event_msg"
            && p["type"] == "item_completed"
            && p["thread_id"] == session_id
            && item["type"] == "McpToolCall"
            && let (Some(id), Some(server), Some(name)) =
                (text(item, "id"), text(item, "server"), text(item, "tool"))
            && let Some(tool) = Tool::new("codex", server, name)
        {
            if item["status"] == "completed"
                && let Some(turn) = text(p, "turn_id")
            {
                self.turns
                    .entry(turn.into())
                    .or_default()
                    .tools
                    .entry(tool.clone())
                    .or_default()
                    .insert(Interval::codex(id, p));
            }
            if let Some(action) = text(item, "actionName") {
                actions
                    .entry(tool.clone())
                    .or_default()
                    .insert(action.into());
            }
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

type Sessions = HashMap<(&'static str, String), Session>;
type Actions = BTreeMap<Tool, BTreeSet<String>>;

fn load_sessions(
    db: &MetricsDatabase,
    since: u32,
    session_id: Option<&str>,
) -> Result<(Sessions, Actions), GitAiError> {
    let mut sessions = HashMap::new();
    let mut actions = BTreeMap::new();
    db.visit_metric_history(
        since,
        None,
        &[MetricEventId::SessionEvent as u16],
        session_id,
        |record| {
            observe(&mut sessions, &mut actions, &record);
        },
    )?;
    for session in sessions.values_mut() {
        session.collect_claude_order();
        std::mem::take(&mut session.codex_reads).resolve(&mut session.turns);
    }
    Ok((sessions, actions))
}

pub(crate) fn report(since: u32, period_label: String) -> Result<Report, GitAiError> {
    let db = MetricsDatabase::global()?
        .lock()
        .map_err(|_| PersistenceError::LockPoisoned { what: "metrics DB" })?;
    let (sessions, actions) = load_sessions(&db, since, None)?;
    let mut calls: BTreeMap<Tool, CallCounts> = BTreeMap::new();
    let mut relationships = BTreeMap::new();
    for ((agent, session_id), session) in sessions {
        for turn in session.turns.values() {
            turn.count(&mut relationships);
        }
        let mut turn_skills: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (id, skill) in session.skill_names {
            if let Some(result) = session.results.get(&id)
                && !result.failed
                && !result.skill_load_failed
                && let Some(prompt) = result.prompt()
            {
                turn_skills.entry(prompt.clone()).or_default().insert(skill);
            }
        }
        let mut used = BTreeSet::new();
        let mut turn_tools: BTreeMap<String, BTreeSet<Tool>> = BTreeMap::new();
        for (id, call) in session.calls {
            let counts = calls.entry(call.tool.clone()).or_default();
            counts.calls += 1;
            let result = session.results.get(&id);
            match call.outcome(result) {
                Some(true) => counts.completed += 1,
                Some(false) => counts.failed += 1,
                None => counts.unknown += 1,
            }
            if used.insert(call.tool.clone()) {
                counts.sessions += 1;
            }
            if let Some(turn) = call.turn_id(result).cloned() {
                if let Some(skill) = &call.attributed_skill {
                    turn_skills
                        .entry(turn.clone())
                        .or_default()
                        .insert(skill.clone());
                }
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
            let skills: Vec<_> = if agent == "codex" {
                let mut skills: Vec<_> = db
                    .codex_skills_for_turn(&session_id, &turn)?
                    .into_iter()
                    .map(|(scope, name)| (Some(scope), name))
                    .collect();
                if let Some(observed) = session.turns.get(&turn) {
                    for name in observed.skills.keys() {
                        if !skills.iter().any(|(_, skill)| skill == name) {
                            skills.push((None, name.clone()));
                        }
                    }
                }
                skills
            } else {
                turn_skills
                    .remove(&turn)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|name| (None, name))
                    .collect()
            };
            for (scope, skill) in skills {
                for tool in &tools {
                    *relationships
                        .entry(Relationship {
                            kind: Kind::SameTurn,
                            tool: tool.clone(),
                            skill: skill.clone(),
                            scope: scope.clone(),
                        })
                        .or_default() += 1;
                }
            }
        }
    }
    Ok(Report {
        period_label,
        actions,
        calls: calls
            .into_iter()
            .map(|(tool, counts)| ToolUsage { tool, counts })
            .collect(),
        relationships: relationships
            .into_iter()
            .map(|(relationship, count)| RelationshipUsage {
                evidence: match relationship.kind {
                    Kind::SkillReadBeforeMcp | Kind::McpBeforeSkillRead | Kind::Undetermined => {
                        Some("observed_order")
                    }
                    _ => None,
                },
                relationship,
                count,
            })
            .collect(),
    })
}

impl Report {
    pub(crate) fn filter(&mut self, skill: Option<&str>, tool: Option<&str>) {
        let matches_tool = |key: &Tool| key.matches(tool, &self.actions);
        self.calls
            .retain(|row| skill.is_none() && matches_tool(&row.tool));
        self.relationships.retain(|row| {
            matches_tool(&row.relationship.tool)
                && skill.is_none_or(|name| name == row.relationship.skill)
        });
    }
}

fn observe(
    sessions: &mut HashMap<(&'static str, String), Session>,
    actions: &mut BTreeMap<Tool, BTreeSet<String>>,
    record: &MetricHistoryRecord,
) {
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
            .codex(session_id, raw, actions),
        Some("claude") if text(raw, "sessionId").is_none_or(|id| id == session_id) => {
            sessions
                .entry(("claude", session_id.into()))
                .or_default()
                .claude(raw);
        }
        _ => {}
    }
}
