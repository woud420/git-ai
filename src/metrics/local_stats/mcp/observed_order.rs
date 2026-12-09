use super::{Kind, Relationship, Session, Tool, text};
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
        let (start, end) = (self.start?, self.end?);
        (0 < start && start <= end).then_some((start, end))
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
    match (read, call) {
        (Some((_, end)), Some((start, _))) if end < start => Kind::SkillReadBeforeMcp,
        (Some((start, _)), Some((_, end))) if end < start => Kind::McpBeforeSkillRead,
        _ => Kind::Undetermined,
    }
}

#[derive(Default)]
pub(super) struct CodexReads {
    manifests: BTreeMap<String, BTreeSet<String>>,
    reads: BTreeMap<(String, String), BTreeSet<Interval>>,
}

impl CodexReads {
    // The historical catalog preserves the advertised name even after a skill moves or is removed.
    pub(super) fn catalog(&mut self, payload: &Value) {
        if payload["type"] != "message" || payload["role"] != "developer" {
            return;
        }
        for block in payload["content"].as_array().into_iter().flatten() {
            if block["type"] != "input_text" {
                continue;
            }
            let Some((_, catalog)) =
                text(block, "text").and_then(|s| s.split_once("<skills_instructions>"))
            else {
                continue;
            };
            let Some((catalog, _)) = catalog.split_once("</skills_instructions>") else {
                continue;
            };
            let mut roots = BTreeMap::new();
            let mut section = "";
            for line in catalog.lines() {
                if line.starts_with('#') {
                    section = line;
                    continue;
                }
                if section == "### Skill roots"
                    && let Some((key, root)) = line
                        .strip_prefix("- `")
                        .and_then(|s| s.strip_suffix('`'))
                        .and_then(|s| s.split_once("` = `"))
                {
                    roots.insert(key, root);
                }
                if section != "### Available skills" {
                    continue;
                }
                let Some((entry, path)) = line
                    .strip_prefix("- ")
                    .and_then(|s| s.strip_suffix(')'))
                    .and_then(|s| s.rsplit_once(" (file: "))
                else {
                    continue;
                };
                let Some((name, _)) = entry.split_once(": ") else {
                    continue;
                };
                if name.is_empty() || !path.ends_with("/SKILL.md") {
                    continue;
                }
                let path = if path.starts_with('/') {
                    path.to_owned()
                } else if let Some((key, rest)) = path.split_once('/')
                    && let Some(root) = roots.get(key)
                {
                    format!("{root}/{rest}")
                } else {
                    continue;
                };
                self.manifests.entry(path).or_default().insert(name.into());
            }
        }
    }

    pub(super) fn command(&mut self, turn: &str, id: &str, payload: &Value) {
        let item = &payload["item"];
        if item["status"] != "completed"
            || item
                .get("exit_code")
                .or_else(|| item.get("exitCode"))
                .and_then(Value::as_i64)
                != Some(0)
        {
            return;
        }
        let Some(command) = item["command"].as_array() else {
            return;
        };
        let [shell, flag, script] = command.as_slice() else {
            return;
        };
        if !matches!(
            shell.as_str().and_then(|s| s.rsplit('/').next()),
            Some("bash" | "zsh" | "sh")
        ) || !matches!(flag.as_str(), Some("-c" | "-lc"))
        {
            return;
        }
        let Some(script) = script.as_str().filter(|s| s.contains("/SKILL.md")) else {
            return;
        };
        // Restrict the shell grammar before splitting quotes. Expansions, redirects and pipelines
        // could make an apparent filename refer to something the command never read.
        if !script
            .chars()
            .all(|c| c.is_alphanumeric() || "._/'\"+- \t".contains(c))
        {
            return;
        }
        let Some(words) = shlex::split(script) else {
            return;
        };
        let Some((program, files)) = words.split_first() else {
            return;
        };
        if !matches!(program.as_str(), "cat" | "/bin/cat")
            || !files.iter().all(|s| s.starts_with('/'))
        {
            return;
        }
        for path in files.iter().filter(|s| s.ends_with("/SKILL.md")) {
            self.reads
                .entry((turn.into(), path.clone()))
                .or_default()
                .insert(Interval::codex(id, payload));
        }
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
