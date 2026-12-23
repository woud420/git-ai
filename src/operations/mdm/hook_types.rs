//! Plain data types shared by the hook installers and their helpers.

use std::path::PathBuf;

/// Parameters passed to hook installers
#[derive(Clone)]
pub struct HookInstallerParams {
    /// Path to the git-ai binary
    pub binary_path: PathBuf,
}

/// Result of checking hook status
pub struct HookCheckResult {
    /// Whether the tool (IDE/agent) is installed
    pub tool_installed: bool,
    /// Whether hooks are installed
    pub hooks_installed: bool,
    /// Whether hooks are up to date
    pub hooks_up_to_date: bool,
}

impl HookCheckResult {
    pub(crate) fn tool_not_installed() -> Self {
        Self {
            tool_installed: false,
            hooks_installed: false,
            hooks_up_to_date: false,
        }
    }

    pub(crate) fn installed_without_hooks() -> Self {
        Self::installed(false, false)
    }

    pub(crate) fn installed(hooks_installed: bool, hooks_up_to_date: bool) -> Self {
        Self {
            tool_installed: true,
            hooks_installed,
            hooks_up_to_date,
        }
    }
}

/// Result of an install operation
pub struct InstallResult {
    /// Whether changes were made
    pub changed: bool,
    /// Diff output if changes were made
    pub diff: Option<String>,
    /// Human-readable message
    pub message: String,
}

/// Result of an uninstall operation
pub struct UninstallResult {
    /// Whether changes were made
    pub changed: bool,
    /// Diff output if changes were made
    pub diff: Option<String>,
    /// Human-readable message
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::HookCheckResult;

    #[test]
    fn hook_check_result_constructors_encode_status_flags() {
        let cases = [
            (HookCheckResult::tool_not_installed(), false, false, false),
            (
                HookCheckResult::installed_without_hooks(),
                true,
                false,
                false,
            ),
            (HookCheckResult::installed(false, false), true, false, false),
            (HookCheckResult::installed(true, false), true, true, false),
            (HookCheckResult::installed(true, true), true, true, true),
        ];

        for (result, tool_installed, hooks_installed, hooks_up_to_date) in cases {
            assert_eq!(result.tool_installed, tool_installed);
            assert_eq!(result.hooks_installed, hooks_installed);
            assert_eq!(result.hooks_up_to_date, hooks_up_to_date);
        }
    }
}
