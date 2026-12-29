use super::{DEFAULT_PERIOD, resolve_period};
use crate::cli::fail::print_stdout;
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::repository::metrics_db::skill_usage::{SkillSummary, TurnSkill};
use crate::operations::git::repo_state::{common_dir_for_repo_path, worktree_root_for_path};
use chrono::{DateTime, SecondsFormat};
use serde::Serialize;
use std::borrow::Cow;
use std::fmt::Write;
use std::path::Path;

const HELP: &str = "\
git-ai usage skills [--period <1d|3d|7d|30d>] [--workspace <path> | --project <path>] [--json]
git-ai usage skills turn <conversation-id> <turn-id> [--json]

Frequency defaults to all recorded workspaces over the last 30 days.
A workspace selects one checkout. A project combines its linked worktrees.
Turn lookup searches all recorded history.\n";
const COVERAGE: &str = "Each use is one observed Codex turn per skill. Repeat activations within a turn are unknown. Only locally imported skill events contribute. Distinct prompts count linked user items.";

#[derive(Serialize)]
struct FrequencyReport<'a> {
    period: &'a str,
    workspace: Option<String>,
    project: Option<String>,
    #[serde(flatten)]
    summary: SkillSummary,
    coverage: &'static str,
}

#[derive(Serialize)]
struct TurnReport<'a> {
    conversation_id: &'a str,
    turn_id: &'a str,
    skills: Vec<TurnSkill>,
    coverage: &'static str,
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        print_stdout(HELP);
        return Ok(());
    }
    let json = args.iter().any(|arg| arg == "--json");
    let args: Vec<_> = args
        .iter()
        .map(String::as_str)
        .filter(|arg| *arg != "--json")
        .collect();
    let output = if args.first() == Some(&"turn") {
        let [_, conversation_id, turn_id] = args.as_slice() else {
            return Err("expected turn <conversation-id> <turn-id>".into());
        };
        let db = MetricsDatabase::new().map_err(|e| e.to_string())?;
        let skills = db
            .codex_turn_skills(conversation_id, turn_id)
            .map_err(|e| e.to_string())?;
        let report = TurnReport {
            conversation_id,
            turn_id,
            skills,
            coverage: COVERAGE,
        };
        if json {
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        } else {
            report.terminal()
        }
    } else {
        let mut period = DEFAULT_PERIOD;
        let mut workspace = None;
        let mut project = None;
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((arg, None), |(k, v)| (k, Some(v)));
            if !matches!(flag, "--period" | "--workspace" | "--project") {
                return Err(format!("unknown argument {arg}"));
            }
            let value = inline
                .or_else(|| iter.next())
                .filter(|v| !v.is_empty() && !v.starts_with("--"))
                .ok_or_else(|| format!("missing value for {flag}"))?;
            match flag {
                "--workspace" => workspace = Some(scope_path(value, false)?),
                "--project" => project = Some(scope_path(value, true)?),
                _ => period = value,
            }
        }
        if workspace.is_some() && project.is_some() {
            return Err("choose --workspace or --project".into());
        }
        let (days, _, _) = resolve_period(period)?;
        let until = chrono::Utc::now().timestamp_millis();
        let since = until - chrono::Duration::days(days as i64).num_milliseconds();
        let db = MetricsDatabase::new().map_err(|e| e.to_string())?;
        let summary = db
            .codex_skill_summary(since, until, workspace.as_deref(), project.as_deref())
            .map_err(|e| e.to_string())?;
        let report = FrequencyReport {
            period,
            workspace,
            project,
            summary,
            coverage: COVERAGE,
        };
        if json {
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        } else {
            report.terminal()
        }
    };
    print_stdout(&format!("{}\n", output.trim_end()));
    Ok(())
}

fn scope_path(value: &str, project: bool) -> Result<String, String> {
    let absolute = std::path::absolute(Path::new(value)).map_err(|e| e.to_string())?;
    // A removed checkout remains queryable by its recorded absolute key.
    let path = if absolute.exists() {
        if project {
            common_dir_for_repo_path(&absolute).unwrap_or(absolute)
        } else {
            absolute
                .canonicalize()
                .map(|p| worktree_root_for_path(&p).unwrap_or(p))
                .unwrap_or(absolute)
        }
    } else {
        absolute
    };
    Ok(path.to_string_lossy().into_owned())
}

// Skill labels and version strings can contain line breaks or terminal controls.
fn display_field(value: &str) -> Cow<'_, str> {
    if !value.chars().any(char::is_control) {
        return Cow::Borrowed(value);
    }
    let mut escaped = String::new();
    for ch in value.chars() {
        if ch.is_control() {
            escaped.extend(ch.escape_default());
        } else {
            escaped.push(ch);
        }
    }
    Cow::Owned(escaped)
}

fn timestamp(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms)
        .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_else(|| format!("{ms} ms"))
}

impl FrequencyReport<'_> {
    fn terminal(&self) -> String {
        let mut out = format!("Codex skill usage · {}\n", self.period);
        if let Some(path) = &self.workspace {
            writeln!(out, "Workspace  {}", display_field(path)).unwrap();
        }
        if let Some(path) = &self.project {
            writeln!(out, "Project  {}", display_field(path)).unwrap();
        }
        let s = &self.summary;
        writeln!(
            out,
            "{} observed uses · {} distinct skills · {} distinct linked prompts",
            s.total_observed_uses, s.distinct_skills, s.distinct_prompts
        )
        .unwrap();
        if let Some(last) = s.last_used_ms {
            writeln!(out, "Last use  {}\n", timestamp(last)).unwrap();
        }
        if !s.skills.is_empty() {
            writeln!(out, "Turns  Last use (UTC)            Scope / Skill").unwrap();
            for skill in &s.skills {
                writeln!(
                    out,
                    "{:>5}  {}  {} / {}",
                    skill.distinct_turns,
                    timestamp(skill.last_used_ms),
                    display_field(&skill.scope),
                    display_field(&skill.name)
                )
                .unwrap();
            }
        }
        writeln!(out, "\n{}", self.coverage).unwrap();
        out
    }
}

impl TurnReport<'_> {
    fn terminal(&self) -> String {
        let mut out = format!(
            "Codex conversation {} · turn {}\n",
            display_field(self.conversation_id),
            display_field(self.turn_id)
        );
        if self.skills.is_empty() {
            writeln!(out, "No observed skills for this turn.").unwrap();
        }
        for s in &self.skills {
            let mode = match (s.explicit, s.implicit) {
                (true, true) => "explicit and implicit",
                (true, false) => "explicit",
                (false, true) => "implicit",
                (false, false) => "unknown",
            };
            writeln!(
                out,
                "\n{} / {}  ({mode})",
                display_field(&s.scope),
                display_field(&s.name)
            )
            .unwrap();
            let observed = s
                .observed_at_ms
                .map(timestamp)
                .unwrap_or_else(|| "unknown".into());
            writeln!(out, "  Observed   {observed}").unwrap();
            for (label, value) in [
                ("Workspace", Some(s.workspace.as_str())),
                ("Project", Some(s.project.as_str())),
                ("Prompt", s.prompt_id.as_deref()),
                ("Location", s.location.as_deref()),
                ("SHA-256", s.content_sha256.as_deref()),
                ("Version", s.declared_version.as_deref()),
            ] {
                writeln!(
                    out,
                    "  {label:9} {}",
                    display_field(value.unwrap_or("unknown"))
                )
                .unwrap();
            }
        }
        writeln!(out, "\n{}", self.coverage).unwrap();
        out
    }
}
