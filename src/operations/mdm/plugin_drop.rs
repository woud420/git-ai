//! Shared "single-file plugin drop" installer archetype.
//!
//! Several agent integrations (Amp, Pi, OpenCode) install by dropping one
//! generated TypeScript file into a fixed per-tool location, substituting the
//! git-ai binary path into an `include_str!`-embedded template. Detection,
//! up-to-date checking, and install/uninstall all follow the same shape;
//! this module holds that shared logic, including the `HookInstaller` impl,
//! so each agent module only declares a [`FileDropSpec`] and implements
//! [`FileDropInstaller`].

use crate::error::GitAiError;
use crate::operations::mdm::editor_cli::binary_exists;
use crate::operations::mdm::file_ops::{generate_diff, read_optional, write_atomic};
use crate::operations::mdm::hook_installer::HookInstaller;
use crate::operations::mdm::hook_types::{HookCheckResult, HookInstallerParams};
use std::fs;
use std::path::{Path, PathBuf};

/// Declarative description of a single-file plugin/extension drop installer.
pub struct FileDropSpec {
    /// `HookInstaller::name`.
    pub name: &'static str,
    /// `HookInstaller::id`.
    pub id: &'static str,
    /// Raw template content with a `__GIT_AI_BINARY_PATH__` placeholder.
    pub template: &'static str,
    /// Absolute path the generated file is written to / read from.
    pub dest_path: fn() -> PathBuf,
    /// Absolute path to the tool's global config directory; its existence
    /// counts as evidence the tool is installed.
    pub global_config_dir: fn() -> PathBuf,
    /// Repo-local config directory (relative to cwd), e.g. `.amp`.
    pub local_config_dir: &'static str,
    /// Binary names probed for tool detection.
    pub detect_binary_names: &'static [&'static str],
    /// `HookInstaller::process_names`.
    pub process_names: &'static [&'static str],
    /// A path used by older installs; removed on install and uninstall so it
    /// cannot shadow `dest_path`.
    pub legacy_dest_path: Option<fn() -> PathBuf>,
}

/// A hook installer whose behavior is fully described by a [`FileDropSpec`].
pub trait FileDropInstaller: Send + Sync {
    const SPEC: &'static FileDropSpec;
}

impl<T: FileDropInstaller> HookInstaller for T {
    fn name(&self) -> &str {
        T::SPEC.name
    }

    fn id(&self) -> &str {
        T::SPEC.id
    }

    fn process_names(&self) -> Vec<&str> {
        T::SPEC.process_names.to_vec()
    }

    fn check_hooks(&self, params: &HookInstallerParams) -> Result<HookCheckResult, GitAiError> {
        file_drop_check_hooks(T::SPEC, params, binary_exists)
    }

    fn install_hooks(
        &self,
        params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError> {
        file_drop_install(T::SPEC, params, dry_run)
    }

    fn uninstall_hooks(
        &self,
        _params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError> {
        file_drop_uninstall(T::SPEC, dry_run)
    }
}

fn remove_legacy_dest(spec: &FileDropSpec, dry_run: bool) {
    if !dry_run && let Some(legacy_dest_path) = spec.legacy_dest_path {
        let _ = fs::remove_file(legacy_dest_path());
    }
}

/// Generate the file content with the absolute binary path substituted in.
/// Backslashes are escaped so Windows paths remain valid inside a TS string
/// literal.
pub fn generate_content(spec: &FileDropSpec, binary_path: &Path) -> String {
    let path_str = binary_path.display().to_string().replace('\\', "\\\\");
    spec.template.replace("__GIT_AI_BINARY_PATH__", &path_str)
}

/// Shared `HookInstaller::check_hooks` body for the file-drop archetype.
pub fn file_drop_check_hooks(
    spec: &FileDropSpec,
    params: &HookInstallerParams,
    mut binary_is_available: impl FnMut(&str) -> bool,
) -> Result<HookCheckResult, GitAiError> {
    let has_binary = spec
        .detect_binary_names
        .iter()
        .any(|name| binary_is_available(name));
    let has_global_config = (spec.global_config_dir)().exists();
    let has_local_config = Path::new(spec.local_config_dir).exists();

    if !has_binary && !has_global_config && !has_local_config {
        return Ok(HookCheckResult::tool_not_installed());
    }

    let dest_path = (spec.dest_path)();
    if !dest_path.exists() {
        return Ok(HookCheckResult::installed_without_hooks());
    }

    let current_content = fs::read_to_string(&dest_path).unwrap_or_default();
    let expected_content = generate_content(spec, &params.binary_path);

    Ok(HookCheckResult::installed(
        true,
        current_content.trim() == expected_content.trim(),
    ))
}

/// Shared `HookInstaller::install_hooks` body for the file-drop archetype.
pub fn file_drop_install(
    spec: &FileDropSpec,
    params: &HookInstallerParams,
    dry_run: bool,
) -> Result<Option<String>, GitAiError> {
    remove_legacy_dest(spec, dry_run);
    let dest_path = (spec.dest_path)();

    let existing_content = read_optional(&dest_path)?.unwrap_or_default();

    let new_content = generate_content(spec, &params.binary_path);
    if existing_content.trim() == new_content.trim() {
        return Ok(None);
    }

    let diff_output = generate_diff(&dest_path, &existing_content, &new_content);

    if !dry_run {
        write_atomic(&dest_path, new_content.as_bytes())?;
    }

    Ok(Some(diff_output))
}

/// Shared `HookInstaller::uninstall_hooks` body for the file-drop archetype.
pub fn file_drop_uninstall(
    spec: &FileDropSpec,
    dry_run: bool,
) -> Result<Option<String>, GitAiError> {
    remove_legacy_dest(spec, dry_run);
    let dest_path = (spec.dest_path)();

    if !dest_path.exists() {
        return Ok(None);
    }

    let existing_content = fs::read_to_string(&dest_path)?;
    let diff_output = generate_diff(&dest_path, &existing_content, "");

    if !dry_run {
        fs::remove_file(&dest_path)?;
    }

    Ok(Some(diff_output))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn missing_path() -> PathBuf {
        std::env::temp_dir().join(format!("git-ai-plugin-drop-missing-{}", std::process::id()))
    }

    #[test]
    fn supplied_binary_probe_controls_detection_without_path_fixture() {
        let spec = FileDropSpec {
            name: "test",
            id: "test",
            template: "",
            dest_path: missing_path,
            global_config_dir: missing_path,
            local_config_dir: ".git-ai-plugin-drop-missing",
            detect_binary_names: &["first", "second"],
            process_names: &[],
            legacy_dest_path: None,
        };
        let params = HookInstallerParams {
            binary_path: PathBuf::from("git-ai"),
        };
        for available in [None, Some("second")] {
            let mut probes = Vec::new();
            let result = file_drop_check_hooks(&spec, &params, |name| {
                probes.push(name.to_owned());
                Some(name) == available
            })
            .unwrap();
            assert_eq!(result.tool_installed, available.is_some());
            assert!(!result.hooks_installed);
            assert_eq!(probes, ["first", "second"]);
        }
    }
}
