use super::observed_order::{Interval, compare};
use super::{
    Actions, GitAiError, Kind, MetricsDatabase, PersistenceError, Session, Tool, load_sessions,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
pub(crate) struct Report {
    pub period_label: String,
    pub calls: Vec<CallDetail>,
}

#[derive(Serialize)]
pub(crate) struct CallDetail {
    #[serde(flatten)]
    pub tool: Tool,
    pub call_id: String,
    pub turn_id: Option<String>,
    pub status: &'static str,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub attributed_skill: Option<String>,
    pub skill_reads: Vec<SkillRead>,
}

#[derive(Serialize)]
pub(crate) struct SkillRead {
    pub skill: String,
    pub read_id: String,
    pub started_at_ms: Option<i64>,
    pub completed_at_ms: Option<i64>,
    pub order: Kind,
}

type Bounds = Option<(i64, i64)>;

fn bounds_by_id(intervals: &BTreeSet<Interval>) -> BTreeMap<&str, Bounds> {
    let mut by_id = BTreeMap::new();
    for interval in intervals {
        // Identical replays were deduplicated. Different intervals for one ID conflict.
        by_id
            .entry(interval.id.as_str())
            .and_modify(|b| *b = None)
            .or_insert(interval.bounds());
    }
    by_id
}

impl Session {
    fn collect_call_details(
        &self,
        actions: &Actions,
        skill_filter: Option<&str>,
        tool_filter: Option<&str>,
        rows: &mut Vec<CallDetail>,
    ) {
        let mut call_bounds = BTreeMap::new();
        let mut turn_reads = BTreeMap::new();
        for (turn_id, turn) in &self.turns {
            for (tool, intervals) in &turn.tools {
                for (id, bounds) in bounds_by_id(intervals) {
                    call_bounds.insert((turn_id, tool, id), bounds);
                }
            }
            let mut reads = Vec::new();
            for (skill, intervals) in &turn.skills {
                if skill_filter.is_none_or(|name| name == skill) {
                    reads.extend(
                        bounds_by_id(intervals)
                            .into_iter()
                            .map(|(id, b)| (skill, id, b)),
                    );
                }
            }
            reads.sort_by_key(|(skill, id, b)| (b.is_none(), *b, *skill, *id));
            turn_reads.insert(turn_id, reads);
        }
        for (id, call) in &self.calls {
            if !call.tool.matches(tool_filter, actions) {
                continue;
            }
            let result = self.results.get(id);
            let turn = call.turn_id(result);
            let bounds = turn.and_then(|turn| {
                call_bounds
                    .get(&(turn, &call.tool, id.as_str()))
                    .copied()
                    .flatten()
            });
            let skill_reads: Vec<_> = turn
                .and_then(|t| turn_reads.get(t))
                .into_iter()
                .flatten()
                .map(|&(skill, id, b)| SkillRead {
                    skill: skill.clone(),
                    read_id: id.into(),
                    started_at_ms: b.map(|v| v.0),
                    completed_at_ms: b.map(|v| v.1),
                    order: compare(b, bounds),
                })
                .collect();
            if skill_filter.is_some()
                && call.attributed_skill.as_deref() != skill_filter
                && skill_reads.is_empty()
            {
                continue;
            }
            rows.push(CallDetail {
                tool: call.tool.clone(),
                call_id: id.clone(),
                turn_id: turn.cloned(),
                status: match call.outcome(result) {
                    Some(true) => "completed",
                    Some(false) => "failed",
                    None => "unknown",
                },
                started_at_ms: bounds.map(|v| v.0),
                completed_at_ms: bounds.map(|v| v.1),
                attributed_skill: call.attributed_skill.clone(),
                skill_reads,
            });
        }
    }
}

pub(crate) fn report(
    since: u32,
    period_label: String,
    session_id: &str,
    skill_filter: Option<&str>,
    tool_filter: Option<&str>,
) -> Result<Report, GitAiError> {
    let db = MetricsDatabase::global()?
        .lock()
        .map_err(|_| PersistenceError::LockPoisoned { what: "metrics DB" })?;
    let (sessions, actions) = load_sessions(&db, since, Some(session_id))?;
    drop(db);
    let mut calls = Vec::new();
    for session in sessions.values() {
        session.collect_call_details(&actions, skill_filter, tool_filter, &mut calls);
    }
    calls.sort_by(|a, b| {
        let time = |c: &CallDetail| (c.started_at_ms.is_none(), c.started_at_ms);
        (time(a), &a.tool, &a.call_id).cmp(&(time(b), &b.tool, &b.call_id))
    });
    Ok(Report {
        period_label,
        calls,
    })
}
