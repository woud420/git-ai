use crate::error::GitAiError;

pub use super::hook_types::{HookCheckResult, HookInstallerParams, InstallResult, UninstallResult};

/// Trait for installing hooks into various IDEs and agent configurations
pub trait HookInstaller: Send + Sync {
    /// Human-readable name of the tool (e.g., "Claude Code", "Cursor")
    fn name(&self) -> &str;

    /// Short identifier for status maps (e.g., "claude-code", "cursor")
    fn id(&self) -> &str;

    /// Whether this tool uses config file hooks (vs only extras like plugins)
    /// Default is true. Tools that only use install_extras should return false.
    fn uses_config_hooks(&self) -> bool {
        true
    }

    /// Check if the tool is installed and hook status
    fn check_hooks(&self, params: &HookInstallerParams) -> Result<HookCheckResult, GitAiError>;

    /// Install or update hooks
    /// Returns Ok(Some(diff)) if changes were made, Ok(None) if already up to date
    fn install_hooks(
        &self,
        params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError>;

    /// Uninstall hooks
    /// Returns Ok(Some(diff)) if changes were made, Ok(None) if nothing to uninstall
    fn uninstall_hooks(
        &self,
        params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Option<String>, GitAiError>;

    /// Install extras (e.g., native chat settings, socket permissions)
    /// Codex and Claude use the shared opt-in socket permission installer.
    fn install_extras(
        &self,
        _params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Vec<InstallResult>, GitAiError> {
        super::sandbox_socket::install(self.id(), dry_run)
    }

    /// Process names to search for in the system process list.
    /// Used after hook updates to detect running instances that need restarting.
    /// Default implementation returns an empty list (no process detection).
    fn process_names(&self) -> Vec<&str> {
        vec![]
    }

    /// Uninstall extras (e.g., managed socket permissions)
    /// Codex and Claude use the shared opt-in socket permission installer.
    fn uninstall_extras(
        &self,
        _params: &HookInstallerParams,
        dry_run: bool,
    ) -> Result<Vec<UninstallResult>, GitAiError> {
        super::sandbox_socket::uninstall(self.id(), dry_run)
    }
}
