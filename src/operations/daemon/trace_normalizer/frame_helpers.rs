use crate::operations::daemon::trace_helpers::{
    rfc3339_to_unix_nanos, trace_args_after_command, trace_argv_primary_command,
    trace_token_is_git_executable, trace_token_is_git_executable_ascii_case_insensitive,
};
use crate::operations::git::cli_parser::parse_git_cli_args;
use crate::operations::git::repo_state::worktree_root_for_path;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

use super::PendingTraceCommand;

pub(super) fn trace_debug_lifecycle(message: &str) {
    if std::env::var("GIT_AI_DEBUG_DAEMON_TRACE").is_ok() {
        eprintln!("\u{1b}[1;33m[git-ai]\u{1b}[0m {}", message);
    }
}

pub(super) fn payload_timestamp_ns(payload: &Value) -> u128 {
    for key in ["ts", "time_ns", "time"] {
        if let Some(time) = payload.get(key).and_then(Value::as_u64) {
            return time as u128;
        }
    }
    if let Some(time) = payload
        .get("time")
        .and_then(Value::as_str)
        .and_then(rfc3339_to_unix_nanos)
    {
        return time;
    }
    if let Some(seconds) = payload.get("t_abs").and_then(Value::as_f64) {
        return (seconds * 1_000_000_000_f64) as u128;
    }
    crate::model::clock::now_nanos()
}

pub(super) fn payload_worktree(payload: &Value) -> Option<PathBuf> {
    payload
        .get("worktree")
        .or_else(|| payload.get("repo_working_dir"))
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .map(|path| worktree_root_for_path(&path).unwrap_or(path))
}

pub(super) fn payload_cwd(payload: &Value) -> Option<PathBuf> {
    payload
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .map(|path| worktree_root_for_path(&path).unwrap_or(path))
}

fn reflog_start_offset_entries(payload: &Value) -> impl Iterator<Item = (&String, u64)> {
    payload
        .get(crate::operations::daemon::TRACE_ROOT_REFLOG_START_OFFSETS_FIELD)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_u64().map(|offset| (key, offset)))
}

pub(super) fn payload_reflog_start_offsets(payload: &Value) -> HashMap<String, u64> {
    reflog_start_offset_entries(payload)
        .map(|(key, offset)| (key.clone(), offset))
        .collect()
}

pub(super) fn merge_reflog_start_offsets_from_payload(
    pending: &mut PendingTraceCommand,
    payload: &Value,
) {
    for (key, offset) in reflog_start_offset_entries(payload) {
        if !pending.reflog_start_offsets.contains_key(key) {
            pending.reflog_start_offsets.insert(key.clone(), offset);
        }
    }
}

pub(super) fn trace_argv_has_executable_prefix(argv: &[String]) -> bool {
    argv.first()
        .is_some_and(|token| trace_token_is_git_executable_ascii_case_insensitive(token))
}

pub(super) fn trace_argv_invocation_tokens(argv: &[String]) -> &[String] {
    if trace_argv_has_executable_prefix(argv) {
        &argv[1..]
    } else {
        argv
    }
}

pub(super) fn canonical_invocation(
    raw_argv: &[String],
    primary_command: Option<&str>,
) -> (Option<String>, Vec<String>) {
    let tokens = trace_argv_invocation_tokens(raw_argv);
    let parsed = parse_git_cli_args(tokens);
    if let Some(command) = parsed.command {
        return (Some(command), parsed.command_args);
    }
    if let Some(command) = primary_command.filter(|value| !value.trim().is_empty()) {
        return (
            Some(command.to_string()),
            trace_args_after_command(tokens, command),
        );
    }
    (None, Vec::new())
}

pub(super) fn is_internal_cmd_name(name: &str) -> bool {
    name.starts_with("_run_")
}

pub(super) fn worktree_from_argv(argv: &[String]) -> Option<PathBuf> {
    let mut idx = 0;
    while idx < argv.len() {
        if argv[idx] == "-C" && idx + 1 < argv.len() {
            let path = PathBuf::from(argv[idx + 1].clone());
            return Some(worktree_root_for_path(&path).unwrap_or(path));
        }
        idx += 1;
    }
    None
}

pub(super) fn select_primary_command(
    root_cmd_name: Option<&str>,
    observed_child_commands: &[String],
    argv: &[String],
) -> Option<String> {
    if let Some(name) = root_cmd_name
        && !is_internal_cmd_name(name)
        && !trace_token_is_git_executable(name)
    {
        return Some(name.to_string());
    }

    for child in observed_child_commands {
        if !is_internal_cmd_name(child) && !trace_token_is_git_executable(child) {
            return Some(child.clone());
        }
    }

    trace_argv_primary_command(argv)
}

/// Git launches cleanup only after it has stored a stash. The parent can
/// finish before the daemon reads the cleanup child's own connection.
pub(super) fn stash_cleanup(payload: &Value) -> Option<&'static str> {
    if payload["child_class"] != "?" || payload["use_shell"] != false || payload.get("cd").is_some()
    {
        return None;
    }
    let [git, command, args @ ..] = payload["argv"].as_array()?.as_slice() else {
        return None;
    };
    if !trace_token_is_git_executable(git.as_str()?) {
        return None;
    }
    match command.as_str()? {
        "reset" if args == ["--hard", "-q", "--no-recurse-submodules"] => Some("reset"),
        "apply" if args == ["--index", "-R"] || args == ["-R"] => Some("apply"),
        _ => None,
    }
}

pub(super) fn directory_tool_started(payload: &serde_json::Value, raw: &[String]) -> bool {
    use std::path::Path;
    if payload["use_shell"] != false || payload.get("cd").is_some() {
        return false;
    }
    let Some([tool, left, right]) = payload["argv"].as_array().map(Vec::as_slice) else {
        return false;
    };
    let (Some(tool), Some(left), Some(right)) = (tool.as_str(), left.as_str(), right.as_str())
    else {
        return false;
    };
    let left = Path::new(left);
    let right = Path::new(right);
    !tool.is_empty()
        && left.is_absolute()
        && right.is_absolute()
        && left.ends_with("left")
        && right.ends_with("right")
        && left.parent() == right.parent()
        && left
            .parent()
            .and_then(Path::file_name)
            .and_then(|s| s.to_str())
            .is_some_and(|name| name.starts_with("git-difftool."))
        && raw
            .iter()
            .any(|arg| arg.strip_prefix("--extcmd=") == Some(tool))
}

#[cfg(test)]
mod directory_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_the_selected_program_with_paired_temporary_directories_qualifies() {
        let dir = std::env::temp_dir().join("git-difftool.test");
        let args = ["git", "difftool", "--dir-diff", "--extcmd=compare"].map(String::from);
        let mut frame =
            json!({"use_shell":false,"argv":["compare",dir.join("left"),dir.join("right")]});
        assert!(directory_tool_started(&frame, &args));
        assert!(!directory_tool_started(&frame, &args[..3]));
        frame["use_shell"] = json!(true);
        assert!(!directory_tool_started(&frame, &args));
        frame["use_shell"] = json!(false);
        frame["argv"][2] = json!(dir.join("other/right"));
        assert!(!directory_tool_started(&frame, &args));
    }
}
