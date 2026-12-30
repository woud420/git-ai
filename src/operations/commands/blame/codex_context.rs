//! Resolve only surviving, real Codex attestations. Session identity alone
//! cannot distinguish edits within a turn, or turns within a conversation.
use crate::model::authorship_log::LineRange;
use crate::model::authorship_log_serialization::generate_session_id;
use crate::model::codex_skills::{bounds, compare};
use crate::model::working_log::AgentId;
use crate::operations::codex_turns::{self, Resolution, SkillCoverage, TurnLink};
use serde::Serialize;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::Path;

#[derive(Default)]
pub(super) struct CodexLines(BTreeMap<String, Vec<u32>>);

impl CodexLines {
    pub(super) fn record(&mut self, key: &str, agent: &AgentId, line: u32) {
        if agent.tool == "codex"
            && let Some((session, trace)) = key.split_once("::")
            && codex_turns::valid_trace(trace)
            && session == generate_session_id(&agent.id, "codex")
        {
            self.0.entry(key.into()).or_default().push(line);
        }
    }

    pub(super) fn resolve(self, worktree: &Path) -> CodexContext {
        if self.0.is_empty() {
            return CodexContext::default();
        }
        let keys: Vec<_> = self.0.keys().map(|k| k.split_once("::").unwrap()).collect();
        let results = codex_turns::lookup(worktree, &keys)
            .unwrap_or_else(|_| vec![Resolution::Unavailable; keys.len()]);
        CodexContext(
            self.0
                .into_iter()
                .zip(results)
                .map(|((key, mut lines), resolution)| {
                    lines.sort_unstable();
                    lines.dedup();
                    (
                        key,
                        Entry {
                            lines,
                            detail: resolution.into(),
                        },
                    )
                })
                .collect(),
        )
    }
}

#[derive(Debug, Default, Serialize)]
pub(super) struct CodexContext(BTreeMap<String, Entry>);

#[derive(Debug, Serialize)]
struct Entry {
    #[serde(skip)]
    lines: Vec<u32>,
    #[serde(flatten)]
    detail: Detail,
}

#[derive(Debug, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Detail {
    Verified {
        conversation_id: String,
        turn_id: String,
        tool_use_id: String,
        prompt_id: Option<String>,
        started_at_ms: Option<i64>,
        completed_at_ms: Option<i64>,
        skill_coverage: &'static str,
        native: Vec<Invocation>,
        reads: Vec<Read>,
    },
    Missing,
    Ambiguous,
    Unavailable,
}

#[derive(Debug, Serialize)]
struct Invocation {
    scope: String,
    name: String,
    explicit: bool,
    implicit: bool,
    declared_version: Option<String>,
    content_sha256: Option<String>,
    order: &'static str,
}

#[derive(Debug, Serialize)]
struct Read {
    name: String,
    tool_use_id: String,
    order: &'static str,
}

fn order(observation: Option<(i64, i64)>, edit: Option<(i64, i64)>) -> &'static str {
    match compare(observation, edit) {
        Some(Ordering::Less) => "before",
        Some(Ordering::Greater) => "after",
        _ => "undetermined",
    }
}

impl From<Resolution> for Detail {
    fn from(resolution: Resolution) -> Self {
        let link = match resolution {
            Resolution::Missing => return Self::Missing,
            Resolution::Ambiguous => return Self::Ambiguous,
            Resolution::Unavailable => return Self::Unavailable,
            Resolution::Verified(link) => link,
        };
        Self::verified(*link)
    }
}

impl Detail {
    fn verified(link: TurnLink) -> Self {
        let edit = bounds(link.started_at_ms, link.completed_at_ms);
        // A native row summarizes a distinct turn/skill pair. Only order it
        // when the entire span of observations lies on one side of the edit.
        let native = link
            .skills
            .into_iter()
            .map(|s| Invocation {
                scope: s.scope,
                name: s.name,
                explicit: s.explicit,
                implicit: s.implicit,
                declared_version: s.declared_version,
                content_sha256: s.content_sha256,
                order: order(bounds(s.observed_at_ms, s.last_observed_at_ms), edit),
            })
            .collect();
        let reads = link
            .reads
            .into_iter()
            .map(|r| Read {
                name: r.name,
                tool_use_id: r.call,
                order: order(bounds(r.started_at_ms, r.completed_at_ms), edit),
            })
            .collect();
        Self::Verified {
            conversation_id: link.conversation_id,
            turn_id: link.turn_id,
            tool_use_id: link.tool_use_id,
            prompt_id: link
                .prompt_id
                .filter(|id| crate::operations::commit_links::native_id(id)),
            started_at_ms: link.started_at_ms,
            completed_at_ms: link.completed_at_ms,
            skill_coverage: match link.coverage {
                SkillCoverage::Observed => "observed",
                SkillCoverage::Covered => "covered",
                SkillCoverage::Unknown => "unknown",
            },
            native,
            reads,
        }
    }
}

impl CodexContext {
    pub(super) fn render(&self, output: &mut String) {
        if self.0.is_empty() {
            return;
        }
        output.push_str(
            "\nCodex turn context · Skill observations do not establish line authorship.\n",
        );
        let mut entries: Vec<_> = self.0.iter().collect();
        entries.sort_unstable_by_key(|(_, entry)| entry.lines[0]);
        for (key, entry) in entries {
            let ranges = LineRange::compress_lines(&entry.lines)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(output, "  {ranges}  {key}");
            match &entry.detail {
                Detail::Missing => {
                    output.push_str("    No matching checkpoint or completed edit\n")
                }
                Detail::Ambiguous => output.push_str("    Ambiguous checkpoint or edit evidence\n"),
                Detail::Unavailable => {
                    output.push_str("    Local context unavailable or disabled\n")
                }
                Detail::Verified {
                    conversation_id,
                    turn_id,
                    tool_use_id,
                    prompt_id,
                    skill_coverage,
                    native,
                    reads,
                    ..
                } => {
                    let _ = writeln!(
                        output,
                        "    Conversation {}  Turn {}  Edit {}",
                        conversation_id.escape_debug(),
                        turn_id.escape_debug(),
                        tool_use_id.escape_debug()
                    );
                    if let Some(prompt) = prompt_id {
                        let _ = writeln!(output, "    Prompt {}", prompt.escape_debug());
                    }
                    if *skill_coverage == "unknown" {
                        output.push_str("    Native skill capture unavailable\n");
                    } else if native.is_empty() {
                        output.push_str(
                            "    Exporter observed · No native skill invocations observed\n",
                        );
                    }
                    for skill in native {
                        let _ = write!(
                            output,
                            "    Invoked {}/{} ({})",
                            skill.scope.escape_debug(),
                            skill.name.escape_debug(),
                            skill.order
                        );
                        if let Some(version) = &skill.declared_version {
                            let _ = write!(output, "  version {}", version.escape_debug());
                        }
                        if let Some(hash) = &skill.content_sha256 {
                            let _ = write!(output, "  SHA-256 {}", hash.escape_debug());
                        }
                        output.push('\n');
                    }
                    for read in reads {
                        let _ = writeln!(
                            output,
                            "    Read {} ({})",
                            read.name.escape_debug(),
                            read.order
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_keys_synthetic_ids_and_other_agents_are_never_looked_up() {
        let mut lines = CodexLines::default();
        let mut agent = AgentId {
            tool: "codex".into(),
            id: "thread".into(),
            model: "unknown".into(),
        };
        let id = generate_session_id(&agent.id, &agent.tool);
        let key = format!("{id}::t_0123456789abcd");
        lines.record(&id, &agent, 1);
        lines.record(&format!("{id}::t_00000000000000"), &agent, 2);
        lines.record("s_wrong::t_0123456789abcd", &agent, 3);
        agent.tool = "other".into();
        lines.record(&key, &agent, 4);
        assert!(lines.0.is_empty());
        agent.tool = "codex".into();
        lines.record(&key, &agent, 5);
        assert_eq!(lines.0[&key], [5]);
    }

    #[test]
    fn only_strictly_disjoint_intervals_are_ordered() {
        let edit = Some((20, 30));
        assert_eq!(order(Some((10, 19)), edit), "before");
        assert_eq!(order(Some((31, 31)), edit), "after");
        for observed in [
            None,
            Some((10, 20)),
            Some((30, 31)),
            Some((10, 31)),
            Some((21, 29)),
            bounds(Some(24), Some(12)),
            bounds(Some(0), Some(9)),
        ] {
            assert_eq!(order(observed, edit), "undetermined");
        }
        assert_eq!(order(Some((31, 31)), None), "undetermined");
    }
}
