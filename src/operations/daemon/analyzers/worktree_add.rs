use super::generic::GenericAnalyzer;
use super::{AnalysisView, CommandAnalyzer};
use crate::error::GitAiError;
use crate::model::domain::{
    AnalysisResult, IndexWriteEvidence, NormalizedCommand, ROUTED_SID_SEPARATOR, SemanticEvent,
};
use std::path::{Component, PathBuf};

/// Analyzes the `git reset --hard` that `git worktree add` runs to check the
/// new worktree out. Ingestion routes it to a root of its own, so it is never
/// read as part of the add, and it is processed as itself, not as a reset.
pub struct WorktreeAnalyzer;

/// Ingestion routes `reset` out of a `worktree` root only, so a routed `reset`
/// is always this checkout.
pub(crate) fn is_worktree_add_checkout(cmd: &NormalizedCommand) -> bool {
    cmd.root_sid.contains(ROUTED_SID_SEPARATOR) && cmd.primary_command.as_deref() == Some("reset")
}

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
/// the checkout writes that directory's index. `--no-checkout` runs no
/// checkout, and a failed checkout makes Git delete the directory again.
fn added_git_dir(cmd: &NormalizedCommand) -> Option<PathBuf> {
    if !is_worktree_add_checkout(cmd) || cmd.exit_code != 0 {
        return None;
    }
    let (path, name) = match &cmd.index_write {
        IndexWriteEvidence::Exact(lock) => (lock, "index.lock"),
        IndexWriteEvidence::CheckoutRead(index) => (index, "index"),
        _ => return None,
    };
    let git_dir = path.parent()?;
    let plain = path
        .components()
        .all(|part| !matches!(part, Component::CurDir | Component::ParentDir));
    (plain && path.file_name()? == name && git_dir.parent()?.file_name()? == "worktrees")
        .then(|| git_dir.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::daemon::analyzers::AnalyzerRegistry;
    use crate::operations::daemon::analyzers::tests::command;
    use std::collections::HashMap;

    const CHECKOUT: &[&str] = &["git", "reset", "--hard", "--no-recurse-submodules"];
    const LOCK: &str = "/repo/.git/worktrees/feature/index.lock";

    fn events(cmd: NormalizedCommand) -> Vec<SemanticEvent> {
        AnalyzerRegistry::new()
            .analyze(&cmd, AnalysisView::from_refs(&HashMap::new()))
            .unwrap()
            .events
    }

    fn checkout(
        root_sid: &str,
        exit_code: i32,
        index_write: IndexWriteEvidence,
    ) -> NormalizedCommand {
        NormalizedCommand {
            root_sid: root_sid.to_string(),
            exit_code,
            index_write,
            ..command("reset", CHECKOUT)
        }
    }

    fn receipt(path: &str) -> IndexWriteEvidence {
        IndexWriteEvidence::Exact(PathBuf::from(path))
    }

    #[test]
    fn successful_checkout_names_its_administrative_directory() {
        assert_eq!(
            events(checkout("W|R", 0, receipt(LOCK))),
            [SemanticEvent::WorktreeAdded {
                git_dir: PathBuf::from("/repo/.git/worktrees/feature"),
            }]
        );
    }

    #[test]
    fn other_commands_and_receipts_add_no_worktree() {
        let add = NormalizedCommand {
            index_write: receipt(LOCK),
            ..command("worktree", &["git", "worktree", "add", "../feature"])
        };
        for cmd in [
            add,
            checkout("R", 0, receipt(LOCK)),
            checkout("W|R", 128, receipt(LOCK)),
            checkout("W|R", 0, IndexWriteEvidence::Missing),
            checkout("W|R", 0, IndexWriteEvidence::CheckoutRead(LOCK.into())),
            checkout(
                "R",
                0,
                IndexWriteEvidence::CheckoutRead("/repo/.git/worktrees/feature/index".into()),
            ),
            checkout(
                "W|R",
                1,
                IndexWriteEvidence::CheckoutRead("/repo/.git/worktrees/feature/index".into()),
            ),
            checkout("W|R", 0, IndexWriteEvidence::Conflicting),
            checkout("W|R", 0, receipt("/repo/.git/index.lock")),
            checkout("W|R", 0, receipt("/repo/.git/worktrees/feature/index")),
            checkout("W|R", 0, receipt("/repo/.git/worktrees/../index.lock")),
        ] {
            let summary = format!("{} {} {:?}", cmd.root_sid, cmd.exit_code, cmd.index_write);
            assert!(
                !events(cmd)
                    .iter()
                    .any(|event| matches!(event, SemanticEvent::WorktreeAdded { .. })),
                "{summary}"
            );
        }
    }
}
