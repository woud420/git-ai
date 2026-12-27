use crate::error::GitAiError;
use crate::model::domain::{AnalysisResult, NormalizedCommand};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

pub(crate) mod checkout_discard;
pub(crate) mod difftool;
pub mod generic;
pub mod history;
mod literal_path;
pub(crate) mod merge_file;
pub(crate) mod mv_carryover;
mod orphan_checkout;
mod removal;
mod reset;
pub(crate) mod restore_discard;
pub(crate) mod scalar;
pub(crate) mod switch_discard;
pub mod transport;
pub mod workspace;
mod workspace_evidence;
mod worktree_add;

pub(crate) use workspace_evidence::has_only_worktree_globals;

#[derive(Debug, Clone)]
pub struct AnalysisView<'a> {
    pub refs: &'a HashMap<String, String>,
    pub worktree: Option<&'a crate::model::domain::WorktreeState>,
}

impl<'a> AnalysisView<'a> {
    pub fn from_refs(refs: &'a HashMap<String, String>) -> Self {
        Self {
            refs,
            worktree: None,
        }
    }
}

pub trait CommandAnalyzer: Send + Sync {
    fn analyze(
        &self,
        cmd: &NormalizedCommand,
        state: AnalysisView<'_>,
    ) -> Result<AnalysisResult, GitAiError>;
}

#[derive(Clone)]
pub struct AnalyzerRegistry {
    generic: Arc<dyn CommandAnalyzer>,
    by_command: HashMap<String, Arc<dyn CommandAnalyzer>>,
}

impl Default for AnalyzerRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AnalyzerRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            generic: Arc::new(generic::GenericAnalyzer),
            by_command: HashMap::new(),
        };

        let history: Arc<dyn CommandAnalyzer> = Arc::new(history::HistoryAnalyzer);
        for command in [
            "commit",
            "reset",
            "rebase",
            "cherry-pick",
            "merge",
            "revert",
            "update-ref",
        ] {
            registry.register_command(command, history.clone());
        }

        let workspace: Arc<dyn CommandAnalyzer> = Arc::new(workspace::WorkspaceAnalyzer);
        for command in [
            "stash", "checkout", "switch", "rm", "restore", "mv", "bisect",
        ] {
            registry.register_command(command, workspace.clone());
        }

        let transport: Arc<dyn CommandAnalyzer> = Arc::new(transport::TransportAnalyzer);
        for command in ["fetch", "fetch-pack", "pull", "push", "send-pack", "clone"] {
            registry.register_command(command, transport.clone());
        }

        registry
    }

    pub fn register_command(
        &mut self,
        command: impl Into<String>,
        analyzer: Arc<dyn CommandAnalyzer>,
    ) {
        self.by_command
            .insert(command.into().to_ascii_lowercase(), analyzer);
    }

    pub fn analyze(
        &self,
        cmd: &NormalizedCommand,
        state: AnalysisView<'_>,
    ) -> Result<AnalysisResult, GitAiError> {
        if worktree_add::is_worktree_add_checkout(cmd) {
            return worktree_add::WorktreeAnalyzer.analyze(cmd, state);
        }
        if let Some(command) = cmd.primary_command.as_ref() {
            let key = command.to_ascii_lowercase();
            if let Some(analyzer) = self.by_command.get(&key) {
                return analyzer.analyze(cmd, state);
            }
        }
        self.generic.analyze(cmd, state)
    }
}

pub(crate) fn command_args(cmd: &NormalizedCommand) -> Vec<String> {
    if !cmd.invoked_args.is_empty() {
        return cmd.invoked_args.clone();
    }
    normalized_args(&cmd.raw_argv)
}

/// Arguments after the `stash` subcommand token, never including global options.
pub(crate) fn stash_args(cmd: &NormalizedCommand) -> Vec<String> {
    if cmd.invoked_command.as_deref() == Some("stash") {
        return cmd.invoked_args.clone();
    }
    crate::operations::git::cli_parser::parse_git_cli_args(&normalized_args(&cmd.raw_argv))
        .command_args
}

/// Git runs `stash push` when no subcommand is given or the first argument is an option.
pub(crate) fn stash_subcommand(stash_args: &[String]) -> &str {
    match stash_args.first() {
        Some(arg) if !arg.starts_with('-') => arg,
        _ => "push",
    }
}

pub(crate) fn normalized_args(argv: &[String]) -> Vec<String> {
    let start = argv
        .first()
        .and_then(|arg| Path::new(arg).file_name().and_then(|name| name.to_str()))
        .is_some_and(|name| name == "git" || name == "git.exe");
    if start {
        argv[1..].to_vec()
    } else {
        argv.to_vec()
    }
}

/// These successful forms create a commit instead of merely moving a ref.
pub(crate) fn is_commit_continuation(cmd: &NormalizedCommand) -> bool {
    let parsed =
        crate::operations::git::cli_parser::parse_git_cli_args(&normalized_args(&cmd.raw_argv));
    matches!(parsed.command.as_deref(), Some("merge" | "revert"))
        && parsed.command_args.as_slice() == ["--continue"]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::domain::{CommandScope, Confidence};

    /// Shared fixture builder for analyzer unit tests: a global-scope command
    /// with no ref changes. The analyzer tests build on it with struct update
    /// syntax; the analyzers are a pure layer, so it cannot be shared with
    /// the rest of the daemon's tests.
    pub(super) fn command(primary: &str, argv: &[&str]) -> NormalizedCommand {
        NormalizedCommand {
            scope: CommandScope::Global,
            family_key: None,
            worktree: None,
            root_sid: "r".to_string(),
            trace_derived: false,
            fetch_one: false,
            raw_argv: argv.iter().map(|s| s.to_string()).collect(),
            primary_command: Some(primary.to_string()),
            invoked_command: Some(primary.to_string()),
            invoked_args: argv.iter().skip(2).map(|s| s.to_string()).collect(),
            observed_child_commands: Vec::new(),
            directory_tool_started: false,
            index_write: Default::default(),
            index_v2: false,
            bisect_checkout: None,
            filter_branch: None,
            exit_code: 0,
            started_at_ns: 1,
            finished_at_ns: 2,
            reflog_start_offsets: std::collections::HashMap::new(),
            stash_target_oid: None,
            cherry_pick_source_oids: Vec::new(),
            revert_source_oids: Vec::new(),
            transport_targets: None,
            ref_changes: Vec::new(),
            merge_fast_forward: false,
            confidence: Confidence::Low,
        }
    }
}
