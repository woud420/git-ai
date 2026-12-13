//! Global Git config that points Git's trace2 events at the git-ai daemon.

use super::{TRACE2_EVENT_NESTING_KEY, TRACE2_EVENT_TARGET_KEY, install_config_error};
use crate::config;
use crate::error::GitAiError;
use crate::operations::daemon::DaemonConfig;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const TRACE2_EVENT_NESTING_VALUE: &str = "0";

/// Set `trace2.eventTarget` and `trace2.eventNesting` for the daemon.
///
/// Git reads trace2 settings from the global config and the files it
/// includes, so a key that already has git-ai's value (even from an included
/// file) is not rewritten. Other `trace2.*` settings are kept.
pub(super) fn configure_daemon_trace2(dry_run: bool) -> Result<(), GitAiError> {
    let runtime_config = config::Config::fresh();
    let git_cmd = runtime_config.git_cmd();

    ensure_global_git_config_dirs()?;

    let event_target = DaemonConfig::from_env_or_default_paths()?.trace2_event_target();

    if dry_run {
        return Ok(());
    }

    for (key, value) in [
        (TRACE2_EVENT_TARGET_KEY, event_target.as_str()),
        (TRACE2_EVENT_NESTING_KEY, TRACE2_EVENT_NESTING_VALUE),
    ] {
        let current = effective_global_git_config_value(git_cmd, key)?;
        if current.as_deref() == Some(value) {
            continue;
        }
        if let Some(current) = current {
            eprintln!("[git-ai] replacing global git config {key}={current} with {value}");
        }
        set_global_git_config_value(git_cmd, key, value)?;
        // A file included after the global config's own value still wins.
        if effective_global_git_config_value(git_cmd, key)?.as_deref() != Some(value) {
            return Err(install_config_error(format!(
                "{key} is overridden by a file included from the global git config; set it to {value} there"
            )));
        }
    }
    Ok(())
}

/// The value Git's trace2 setup uses for `key`: the last one in the global
/// config and the files it includes, or `None` when the key is unset.
fn effective_global_git_config_value(
    git_cmd: &str,
    key: &str,
) -> Result<Option<String>, GitAiError> {
    let mut command = Command::new(git_cmd);
    command
        .args(["config", "--global", "--includes", "--get", key])
        .stderr(Stdio::null());
    crate::clients::git_cli::apply_internal_git_env(&mut command);

    let output = command.output()?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => Err(install_config_error(format!(
            "failed to read global git config key '{key}'"
        ))),
    }
}

fn set_global_git_config_value(git_cmd: &str, key: &str, value: &str) -> Result<(), GitAiError> {
    let mut command = Command::new(git_cmd);
    command
        .args(["config", "--global", "--replace-all", key, value])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::clients::git_cli::apply_internal_git_env(&mut command);

    let status = command.status()?;
    if status.success() {
        Ok(())
    } else {
        Err(install_config_error(format!(
            "failed to set global git config key '{}'",
            key
        )))
    }
}

fn ensure_global_git_config_dirs() -> Result<(), GitAiError> {
    if let Ok(path) = std::env::var("GIT_CONFIG_GLOBAL") {
        let config_path = PathBuf::from(path);
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }
    }

    if let Ok(home) = std::env::var("HOME") {
        fs::create_dir_all(home)?;
    }

    Ok(())
}

pub(crate) fn remove_global_git_config_section(
    git_cmd: &str,
    section: &str,
) -> Result<(), GitAiError> {
    let mut command = Command::new(git_cmd);
    command
        .args(["config", "--global", "--remove-section", section])
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::clients::git_cli::apply_internal_git_env(&mut command);

    let status = command.status()?;
    // Exit code 128 means the section doesn't exist, which is fine.
    if status.success() || status.code() == Some(128) {
        Ok(())
    } else {
        Err(install_config_error(format!(
            "failed to remove global git config section '{}'",
            section
        )))
    }
}
