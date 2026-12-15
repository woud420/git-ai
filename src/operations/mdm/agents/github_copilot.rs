use crate::error::GitAiError;
use crate::operations::mdm::editor_cli::resolve_editor_cli;
use crate::operations::mdm::hook_installer::{
    HookCheckResult, HookInstaller, HookInstallerParams, InstallResult,
};
use crate::operations::mdm::hooks_merge::{
    MissingBehavior, edit_settings_json, parse_json, upsert_singleton_hook,
};
use crate::operations::mdm::hooks_merge_flat::has_flat_hook;
use crate::operations::mdm::paths::{home_dir, normalize_windows_path_for_shell};
use crate::operations::mdm::version::{
    MIN_CODE_VERSION, get_editor_version, parse_version, version_meets_requirement,
};
use crate::operations::mdm::vscode_settings::{
    settings_paths_for_products, should_process_settings_target, update_vscode_chat_hook_settings,
};
use crate::process_spawn::quote_posix_shell_word;
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const GITHUB_COPILOT_CHECKPOINT_CMD: &str = "checkpoint github-copilot --hook-input stdin";

/// Each hook event with the older PascalCase spelling that Copilot still accepts.
const TOOL_EVENTS: [(&str, &str); 2] =
    [("preToolUse", "PreToolUse"), ("postToolUse", "PostToolUse")];

pub struct GitHubCopilotInstaller;

impl GitHubCopilotInstaller {
    fn hooks_path() -> PathBuf {
        home_dir()
            .join(".copilot")
            .join("hooks")
            .join("git-ai.json")
    }

    fn legacy_hooks_path() -> PathBuf {
        home_dir().join(".github").join("hooks").join("git-ai.json")
    }

    fn settings_targets() -> Vec<PathBuf> {
        settings_paths_for_products(&["Code", "Code - Insiders"])
    }

    fn is_github_copilot_checkpoint_command(cmd: &str) -> bool {
        cmd.contains("git-ai checkpoint github-copilot")
            || (cmd.contains("git-ai")
                && cmd.contains("checkpoint")
                && cmd.contains("github-copilot"))
    }

    fn is_github_copilot_checkpoint_hook(hook: &Value) -> bool {
        ["command", "powershell"]
            .iter()
            .filter_map(|field| hook.get(*field).and_then(|value| value.as_str()))
            .any(Self::is_github_copilot_checkpoint_command)
    }

    fn checkpoint_hook(binary_path: &Path, checkpoint_command: &str) -> Value {
        let binary_path = normalize_windows_path_for_shell(binary_path);
        let shell_path = quote_posix_shell_word(&binary_path);
        let powershell_path = format!("'{}'", binary_path.replace('\'', "''"));

        json!({
            "type": "command",
            "command": format!("{} {}", shell_path, checkpoint_command),
            "powershell": format!("& {} {}", powershell_path, checkpoint_command),
        })
    }

    fn merge_checkpoint_hook(existing_hook: &Value, desired_hook: &Value) -> Value {
        let mut updated_hook = existing_hook.clone();
        let Some(updated_hook) = updated_hook.as_object_mut() else {
            return desired_hook.clone();
        };

        for field in ["type", "command", "powershell"] {
            if let Some(value) = desired_hook.get(field) {
                updated_hook.insert(field.to_string(), value.clone());
            }
        }

        Value::Object(updated_hook.clone())
    }

    fn event_hooks<'a>(hooks: &'a Value, event: &str) -> &'a [Value] {
        hooks
            .get(event)
            .and_then(Value::as_array)
            .map_or(&[], Vec::as_slice)
    }

    /// Orders the two spellings of one event as (the one git-ai goes under, the
    /// other). VS Code keeps only one spelling per file, so git-ai joins the
    /// user's own hooks instead of adding a key that could replace them.
    fn order_spellings<'a>(hooks: &Value, current: &'a str, legacy: &'a str) -> (&'a str, &'a str) {
        let has = |event, ours: bool| {
            Self::event_hooks(hooks, event)
                .iter()
                .any(|hook| Self::is_github_copilot_checkpoint_hook(hook) == ours)
        };
        let already_on_legacy = has(legacy, true) && !has(current, true);
        if has(legacy, false) && (!has(current, false) || already_on_legacy) {
            (legacy, current)
        } else {
            (current, legacy)
        }
    }

    /// Leaves exactly one up-to-date git-ai hook per event in `config`, whichever
    /// spelling older installs used, and every other hook as it was.
    fn merge_checkpoint_hooks(config: &mut Value, desired_hook: &Value) {
        if !config.is_object() {
            *config = json!({});
        }
        // Copilot CLI rejected files without a version before 1.0.5.
        if config.get("version").is_none() {
            config["version"] = json!(1);
        }
        let hooks = &mut config["hooks"];
        if !hooks.is_object() {
            *hooks = json!({});
        }

        for (current, legacy) in TOOL_EVENTS {
            let (target, other) = Self::order_spellings(hooks, current, legacy);
            let mut target_hooks = Self::event_hooks(hooks, target).to_vec();

            if let Some(other_hooks) = hooks.get_mut(other).and_then(Value::as_array_mut) {
                let (ours, theirs): (Vec<_>, Vec<_>) = std::mem::take(other_hooks)
                    .into_iter()
                    .partition(Self::is_github_copilot_checkpoint_hook);
                *other_hooks = theirs;
                if other_hooks.is_empty()
                    && let Some(hooks) = hooks.as_object_mut()
                {
                    hooks.remove(other);
                }
                // Move rather than recreate, to keep fields such as `timeoutSec`.
                target_hooks.extend(ours.into_iter().map(|mut hook| {
                    // The spellings match different tool names (`Edit` or `edit`),
                    // so a moved matcher could stop the hook from ever running.
                    if let Some(hook) = hook.as_object_mut() {
                        hook.remove("matcher");
                    }
                    hook
                }));
            }

            upsert_singleton_hook(
                &mut target_hooks,
                desired_hook.clone(),
                Self::is_github_copilot_checkpoint_hook,
                |existing, desired| *existing = Self::merge_checkpoint_hook(existing, &desired),
            );
            hooks[target] = Value::Array(target_hooks);
        }
    }
}

impl HookInstaller for GitHubCopilotInstaller {
    fn name(&self) -> &str {
        "GitHub Copilot"
    }

    fn id(&self) -> &str {
        "github-copilot"
    }

    fn process_names(&self) -> Vec<&str> {
        vec!["Code", "code"]
    }

    fn check_hooks(&self, params: &HookInstallerParams) -> Result<HookCheckResult, GitAiError> {
        let resolved_cli = resolve_editor_cli("code");
        let has_cli = resolved_cli.is_some();
        let has_vscode_dotfiles = home_dir().join(".vscode").exists();
        let has_copilot_dotfiles = home_dir().join(".copilot").exists();
        let has_github_dotfiles = home_dir().join(".github").exists();
        let has_settings_targets = Self::settings_targets()
            .iter()
            .any(|path| should_process_settings_target(path));

        if !has_cli
            && !has_vscode_dotfiles
            && !has_copilot_dotfiles
            && !has_github_dotfiles
            && !has_settings_targets
        {
            return Ok(HookCheckResult::tool_not_installed());
        }

        // If we have a CLI, check version.
        if let Some(cli) = &resolved_cli
            && let Ok(version_str) = get_editor_version(cli)
            && let Some(version) = parse_version(&version_str)
            && !version_meets_requirement(version, MIN_CODE_VERSION)
        {
            return Err(GitAiError::Generic(format!(
                "VS Code version {}.{} detected, but minimum version {}.{} is required",
                version.0, version.1, MIN_CODE_VERSION.0, MIN_CODE_VERSION.1
            )));
        }

        let hooks_path = Self::hooks_path();
        let legacy_path = Self::legacy_hooks_path();
        if !hooks_path.exists() && !legacy_path.exists() {
            return Ok(HookCheckResult::installed_without_hooks());
        }

        if !hooks_path.exists() && legacy_path.exists() {
            return Ok(HookCheckResult::installed(true, false));
        }

        let content = fs::read_to_string(&hooks_path)?;
        let existing: Value = serde_json::from_str(&content).unwrap_or_else(|_| json!({}));

        let installed = TOOL_EVENTS.iter().any(|(current, legacy)| {
            [current, legacy].into_iter().any(|event| {
                has_flat_hook(&existing, event, Self::is_github_copilot_checkpoint_hook)
            })
        });
        let mut merged = existing.clone();
        Self::merge_checkpoint_hooks(
            &mut merged,
            &Self::checkpoint_hook(&params.binary_path, GITHUB_COPILOT_CHECKPOINT_CMD),
        );

        Ok(HookCheckResult::installed(installed, merged == existing))
    }

    fn install_hooks(
        &self,
        params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError> {
        let desired_hook =
            Self::checkpoint_hook(&params.binary_path, GITHUB_COPILOT_CHECKPOINT_CMD);

        let diff = edit_settings_json(
            &Self::hooks_path(),
            dry_run,
            MissingBehavior::TreatAsEmpty,
            parse_json,
            |merged| Self::merge_checkpoint_hooks(merged, &desired_hook),
        )?;

        if !dry_run {
            let _ = fs::remove_file(Self::legacy_hooks_path());
        }

        Ok(diff)
    }

    fn uninstall_hooks(
        &self,
        _params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError> {
        if !dry_run {
            let _ = fs::remove_file(Self::legacy_hooks_path());
        }

        edit_settings_json(
            &Self::hooks_path(),
            dry_run,
            MissingBehavior::NoOp,
            parse_json,
            |merged| {
                for hook_name in TOOL_EVENTS.into_iter().flat_map(<[&str; 2]>::from) {
                    if let Some(hooks) = merged
                        .get_mut("hooks")
                        .and_then(|hooks| hooks.get_mut(hook_name))
                        .and_then(|hooks| hooks.as_array_mut())
                    {
                        hooks.retain(|hook| !Self::is_github_copilot_checkpoint_hook(hook));
                    }
                }
            },
        )
    }

    fn install_extras(
        &self,
        _params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Vec<InstallResult>, GitAiError> {
        Ok(Self::settings_targets()
            .into_iter()
            .filter(|path| should_process_settings_target(path))
            .map(
                |path| match update_vscode_chat_hook_settings(&path, dry_run) {
                    Ok(diff) => InstallResult {
                        changed: diff.is_some(),
                        diff,
                        message: format!(
                            "GitHub Copilot: chat hook settings configured in {}",
                            path.display()
                        ),
                    },
                    Err(error) => InstallResult {
                        changed: false,
                        diff: None,
                        message: format!(
                            "GitHub Copilot: Failed to configure chat hook settings in {}: {error}",
                            path.display()
                        ),
                    },
                },
            )
            .collect())
    }
}

#[cfg(test)]
#[path = "github_copilot_tests.rs"]
mod tests;
