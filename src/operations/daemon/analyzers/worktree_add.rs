use super::generic::GenericAnalyzer;
use super::{AnalysisView, CommandAnalyzer, normalized_args};
use crate::error::GitAiError;
use crate::model::domain::{AnalysisResult, IndexWriteEvidence, NormalizedCommand, SemanticEvent};
use crate::operations::git::cli_parser::parse_git_cli_args;
use std::path::{Component, PathBuf};

/// Keeps the generic analysis of every `worktree` form and adds the
/// administrative directory that a successful `worktree add` created.
pub struct WorktreeAnalyzer;

impl CommandAnalyzer for WorktreeAnalyzer {
    fn analyze(
        &self,
        cmd: &NormalizedCommand,
        state: AnalysisView<'_>,
    ) -> Result<AnalysisResult, GitAiError> {
        let mut result = GenericAnalyzer.analyze(cmd, state)?;
        if let Some(git_dir) = added_git_dir(cmd) {
            result
                .events
                .retain(|event| *event != SemanticEvent::OpaqueCommand);
            result.events.push(SemanticEvent::WorktreeAdded { git_dir });
        }
        Ok(result)
    }
}

/// Git creates `<common-dir>/worktrees/<name>` with an exclusive `mkdir`, and
/// the child that checks the new worktree out writes that directory's index.
/// Forms without that receipt, such as `--no-checkout`, fail closed.
fn added_git_dir(cmd: &NormalizedCommand) -> Option<PathBuf> {
    let parsed = parse_git_cli_args(&normalized_args(&cmd.raw_argv));
    if cmd.exit_code != 0
        || parsed.command.as_deref() != Some("worktree")
        || parsed.command_args.first().map(String::as_str) != Some("add")
    {
        return None;
    }
    let IndexWriteEvidence::Exact(lock) = &cmd.index_write else {
        return None;
    };
    let git_dir = lock.parent()?;
    let plain = lock
        .components()
        .all(|part| !matches!(part, Component::CurDir | Component::ParentDir));
    (plain && lock.file_name()? == "index.lock" && git_dir.parent()?.file_name()? == "worktrees")
        .then(|| git_dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::daemon::analyzers::tests::command;
    use std::collections::HashMap;

    const ADD: &[&str] = &["git", "worktree", "add", "../feature"];
    const LOCK: &str = "/repo/.git/worktrees/feature/index.lock";

    fn events(
        argv: &[&str],
        exit_code: i32,
        index_write: IndexWriteEvidence,
    ) -> Vec<SemanticEvent> {
        let cmd = NormalizedCommand {
            exit_code,
            index_write,
            ..command("worktree", argv)
        };
        WorktreeAnalyzer
            .analyze(&cmd, AnalysisView::from_refs(&HashMap::new()))
            .unwrap()
            .events
    }

    fn receipt(path: &str) -> IndexWriteEvidence {
        IndexWriteEvidence::Exact(PathBuf::from(path))
    }

    #[test]
    fn successful_add_names_its_administrative_directory() {
        assert_eq!(
            events(ADD, 0, receipt(LOCK)),
            [SemanticEvent::WorktreeAdded {
                git_dir: PathBuf::from("/repo/.git/worktrees/feature"),
            }]
        );
    }

    #[test]
    fn other_forms_and_receipts_keep_the_generic_analysis() {
        let remove = &["git", "worktree", "remove", "../feature"][..];
        for (argv, exit_code, index_write) in [
            (ADD, 128, receipt(LOCK)),
            (remove, 0, receipt(LOCK)),
            (ADD, 0, IndexWriteEvidence::Missing),
            (ADD, 0, IndexWriteEvidence::Conflicting),
            (ADD, 0, receipt("/repo/.git/index.lock")),
            (ADD, 0, receipt("/repo/.git/worktrees/feature/index")),
            (ADD, 0, receipt("/repo/.git/worktrees/../index.lock")),
        ] {
            assert_eq!(
                events(argv, exit_code, index_write.clone()),
                [SemanticEvent::OpaqueCommand],
                "{argv:?} {exit_code} {index_write:?}"
            );
        }
    }
}
