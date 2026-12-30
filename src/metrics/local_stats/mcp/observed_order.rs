use super::{Kind, Relationship, Session, Tool};
use crate::model::codex_skills;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Interval {
    pub(super) id: String,
    start: Option<i64>,
    end: Option<i64>,
}

impl Interval {
    pub(super) fn new(id: &str, start: Option<i64>, end: Option<i64>) -> Self {
        Self {
            id: id.into(),
            start,
            end,
        }
    }

    pub(super) fn bounds(&self) -> Option<(i64, i64)> {
        codex_skills::bounds(self.start, self.end)
    }

    pub(super) fn codex(id: &str, payload: &Value) -> Self {
        Self::new(
            id,
            payload["started_at_ms"].as_i64(),
            payload["completed_at_ms"].as_i64(),
        )
    }
}

#[derive(Default)]
pub(super) struct Turn {
    pub skills: BTreeMap<String, BTreeSet<Interval>>,
    pub tools: BTreeMap<Tool, BTreeSet<Interval>>,
}

impl Turn {
    pub(super) fn count(&self, relationships: &mut BTreeMap<Relationship, usize>) {
        for (skill, reads) in &self.skills {
            for (tool, calls) in &self.tools {
                let link = Relationship {
                    kind: order(reads, calls),
                    tool: tool.clone(),
                    skill: skill.clone(),
                    scope: None,
                };
                *relationships.entry(link).or_default() += 1;
            }
        }
    }
}

fn bounds(items: &BTreeSet<Interval>) -> Option<(i64, i64)> {
    if items.len() != 1 {
        return None;
    }
    items.first()?.bounds()
}

fn order(reads: &BTreeSet<Interval>, calls: &BTreeSet<Interval>) -> Kind {
    compare(bounds(reads), bounds(calls))
}

pub(super) fn compare(read: Option<(i64, i64)>, call: Option<(i64, i64)>) -> Kind {
    match codex_skills::compare(read, call) {
        Some(std::cmp::Ordering::Less) => Kind::SkillReadBeforeMcp,
        Some(std::cmp::Ordering::Greater) => Kind::McpBeforeSkillRead,
        _ => Kind::Undetermined,
    }
}

#[derive(Default)]
pub(super) struct CodexReads {
    manifests: BTreeMap<String, BTreeSet<String>>,
    reads: BTreeMap<(String, String), BTreeSet<Interval>>,
}

impl CodexReads {
    pub(super) fn catalog(&mut self, payload: &Value) {
        codex_skills::catalog(payload, |path, name| {
            self.manifests.entry(path).or_default().insert(name);
        });
    }

    pub(super) fn command(&mut self, turn: &str, id: &str, payload: &Value) {
        codex_skills::command(payload, |path| {
            self.reads
                .entry((turn.into(), path))
                .or_default()
                .insert(Interval::codex(id, payload));
        });
    }

    pub(super) fn resolve(self, turns: &mut BTreeMap<String, Turn>) {
        for ((turn, path), reads) in self.reads {
            if let Some(names) = self.manifests.get(&path)
                && names.len() == 1
                && let Some(name) = names.first()
            {
                turns
                    .entry(turn)
                    .or_default()
                    .skills
                    .entry(name.clone())
                    .or_default()
                    .extend(reads);
            }
        }
    }
}

impl Session {
    pub(super) fn collect_claude_order(&mut self) {
        for (id, starts) in &self.claude_starts {
            let Some(result) = self.results.get(id) else {
                continue;
            };
            let Some(prompt) = result.prompt().filter(|_| !result.failed) else {
                continue;
            };
            let unique = |times: &BTreeSet<Option<i64>>| {
                times
                    .first()
                    .copied()
                    .flatten()
                    .filter(|_| times.len() == 1)
            };
            let interval = Interval::new(id, unique(starts), unique(&result.ends));
            let turn = self.turns.entry(prompt.clone()).or_default();
            if let Some(call) = self.calls.get(id) {
                turn.tools
                    .entry(call.tool.clone())
                    .or_default()
                    .insert(interval);
            } else if !result.skill_load_failed
                && let Some(skill) = self.skill_names.get(id)
            {
                turn.skills
                    .entry(skill.clone())
                    .or_default()
                    .insert(interval);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn codex_command_requires_a_successful_literal_manifest_read() {
        let mut reads = CodexReads::default();
        for (cmd, exit) in [
            ("cat /skills/review/SKILL.md", 1),
            ("echo cat /skills/review/SKILL.md", 0),
            ("cat /skills/review/SKILL.md | head", 0),
            ("cat /skills/*/SKILL.md", 0),
            ("cat /skills/review/SKILL.md > /dev/null", 0),
            ("cat /skills/review/SKILL.md relative", 0),
        ] {
            reads.command("turn","id",&json!({"item":{"status":"completed","exit_code":exit,"command":["/bin/sh","-c",cmd]}}));
        }
        assert!(reads.reads.is_empty());
    }

    #[test]
    fn missing_or_inconsistent_bounds_leave_the_order_undetermined() {
        let calls = BTreeSet::from([Interval::new("call", Some(20), Some(30))]);
        for (start, end) in [
            (None, Some(10)),
            (Some(5), None),
            (Some(10), Some(5)),
            (Some(10), Some(21)),
        ] {
            let reads = BTreeSet::from([Interval::new("read", start, end)]);
            assert_eq!(order(&reads, &calls), Kind::Undetermined);
        }
    }
}
