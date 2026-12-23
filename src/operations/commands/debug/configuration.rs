use super::append_indented_block;
use super::command_capture::run_git_command_capture;
use super::redact::{redact_env_value, redact_git_config_line};
use crate::config;
use std::env;
use std::fmt::Write as _;

pub(super) struct GitConfigDump {
    pub(super) command: String,
    pub(super) output: Result<String, String>,
}

pub(super) fn collect_git_config_dump(git_cmd: &str) -> GitConfigDump {
    let attempts: &[&[&str]] = &[
        &["config", "--list", "--show-origin", "--show-scope"],
        &["config", "--list", "--show-origin"],
        &["config", "--list"],
    ];

    let mut last_error = String::new();
    for args in attempts {
        match run_git_command_capture(git_cmd, args) {
            Ok(output) => {
                let redacted = output
                    .lines()
                    .map(redact_git_config_line)
                    .collect::<Vec<_>>()
                    .join("\n");
                return GitConfigDump {
                    command: format!("{} {}", git_cmd, args.join(" ")),
                    output: Ok(redacted),
                };
            }
            Err(err) => {
                last_error = err;
            }
        }
    }

    GitConfigDump {
        command: format!("{} config --list --show-origin --show-scope", git_cmd),
        output: Err(last_error),
    }
}

pub(super) fn collect_git_ai_config_dump() -> Result<String, String> {
    let runtime = config::Config::get();
    let mut out = String::new();
    let config_path = config::config_file_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unavailable>".to_string());
    let git_ai_dir = config::git_ai_dir_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<unavailable>".to_string());

    let _ = writeln!(out, "config_file_path: {}", config_path);
    let _ = writeln!(out, "git_ai_dir: {}", git_ai_dir);
    let _ = writeln!(out, "runtime_config:");
    let serialized = runtime.to_printable_json_pretty()?;
    append_indented_block(&mut out, &serialized);
    Ok(out)
}

pub(super) fn collect_git_environment() -> Vec<String> {
    collect_git_environment_entries(env::vars())
}

pub(super) fn collect_git_environment_entries<I>(entries: I) -> Vec<String>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut entries: Vec<(String, String)> = entries
        .into_iter()
        .filter(|(key, _)| is_debug_git_env_key(key))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    entries
        .into_iter()
        .map(|(key, value)| format!("{}={}", key, redact_env_value(&key, &value)))
        .collect()
}

pub(super) fn is_debug_git_env_key(key: &str) -> bool {
    key.starts_with("GIT_AI_") || key.starts_with("GITAI_") || key.starts_with("GIT_")
}
