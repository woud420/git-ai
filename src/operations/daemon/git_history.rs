//! Side effects of `git history`. The ref cursor matched the command's own
//! reflog rows, so `ref_changes` lists exactly the refs it moved.
use crate::error::GitAiError;
use crate::model::domain::{NormalizedCommand, RefChange};
use crate::operations::daemon::analyzers::command_args;
use crate::operations::daemon::ref_cursor::history_subcommand;
use crate::operations::git::find_repository_in_path;
use crate::operations::git::oid::is_non_zero_oid;

/// Moves notes across a reword, whose replacements keep every tree. Fixup and
/// drop change trees, so their notes stay on the replaced commits. Every form
/// keeps pending edits in the worktree, so their working log follows HEAD.
pub(super) fn apply(cmd: &NormalizedCommand) -> Result<(), GitAiError> {
    let Some(worktree) = cmd.worktree.as_ref() else {
        return Ok(());
    };
    let mut ref_moves: Vec<(String, String)> = cmd
        .ref_changes
        .iter()
        .filter(|change| moved(change))
        .map(|change| (change.old.clone(), change.new.clone()))
        .collect();
    ref_moves.sort();
    ref_moves.dedup();
    if ref_moves.is_empty() {
        return Ok(());
    }

    let repo = find_repository_in_path(&worktree.to_string_lossy())?;
    // The log follows HEAD even if migrating the notes fails.
    if let Some(head) = cmd
        .ref_changes
        .iter()
        .find(|change| change.reference == "HEAD" && moved(change))
    {
        repo.storage.rename_working_log(&head.old, &head.new)?;
    }
    if history_subcommand(&command_args(cmd)) == Some("reword") {
        let outcome =
            crate::operations::authorship::rewrite::handle_reword_rewrite(&repo, &ref_moves)?;
        crate::operations::daemon::rewrite_metrics::spawn_rewrite_commit_metrics(
            &repo,
            outcome.metric_commits,
        );
    }
    Ok(())
}

fn moved(change: &RefChange) -> bool {
    is_non_zero_oid(&change.old) && is_non_zero_oid(&change.new) && change.old != change.new
}

/// Only the immutable tips of a verified filter transaction enter the mapper.
/// A delayed invocation may be several commits behind the current branch.
pub(super) fn apply_filter_branch(
    cmd: &NormalizedCommand,
    rewrite: &crate::model::domain::FilterBranchRewrite,
) -> Result<(), GitAiError> {
    use crate::operations::git::repository::{
        discover_repository_in_path_no_git_exec, discover_repository_policy_location_no_git_exec,
        load_repository_policy_context_no_git_exec,
    };
    let Some(root) = cmd.worktree.as_deref() else {
        return Ok(());
    };
    if !cmd.trace_derived
        || cmd.exit_code != 0
        || cmd.invoked_command.as_deref() != Some("filter-branch")
    {
        return Ok(());
    }
    let config = crate::config::Config::fresh();
    let Ok(location) = discover_repository_policy_location_no_git_exec(root) else {
        return Ok(());
    };
    if root.canonicalize().as_deref().ok() != Some(location.repository_root())
        || !load_repository_policy_context_no_git_exec(&location)
            .is_ok_and(|p| p.is_collection_allowed(&config))
    {
        return Ok(());
    }
    let repo = discover_repository_in_path_no_git_exec(root)?;
    if cmd.family_key.as_ref()
        != Some(&super::git_backend::family_key_for_common_dir(
            repo.common_dir(),
        ))
        || !repo.is_collection_allowed(&config)
    {
        return Ok(());
    }
    let outcome = crate::operations::authorship::rewrite::handle_filter_rewrite(&repo, rewrite)?;
    super::rewrite_metrics::spawn_rewrite_commit_metrics(&repo, outcome.metric_commits);
    Ok(())
}
