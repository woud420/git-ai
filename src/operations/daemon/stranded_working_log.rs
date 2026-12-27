use super::git_op_side_effects::is_ancestor_commit;
use super::ref_cursor::branch_tips_unseen_by_head;
use crate::error::GitAiError;
use crate::model::domain::NormalizedCommand;
use crate::operations::git::repository::Repository;

/// Each move costs one ancestry check, so this also caps the Git processes.
const MAX_RECOVERED_MOVES: usize = 4;

/// Moves this worktree's pending attribution to `base` when another worktree
/// fast-forwarded the branch there and so left it under an earlier tip.
///
/// `cmd` identifies the operation that started at `base`, if any.
pub(super) fn recover(
    repo: &Repository,
    base: &str,
    cmd: Option<&NormalizedCommand>,
) -> Result<(), GitAiError> {
    if has_pending_attribution(repo, base) {
        return Ok(());
    }
    // HEAD may have moved to another branch since the commit ran.
    let branch = cmd.and_then(|cmd| {
        cmd.ref_changes
            .iter()
            .find(|change| change.reference.starts_with("refs/heads/") && change.old == base)
            .map(|change| change.reference.as_str())
    });
    let same_head = cmd.filter(|cmd| {
        matches!(
            cmd.primary_command.as_deref(),
            Some("switch" | "reset" | "stash")
        )
    });
    let Some(tips) =
        branch_tips_unseen_by_head(repo.path(), repo.common_dir(), base, branch, same_head)
    else {
        return Ok(());
    };
    let Some(moves) = (1..tips.len().min(MAX_RECOVERED_MOVES + 1))
        .find(|&moves| has_pending_attribution(repo, &tips[moves]))
    else {
        return Ok(());
    };
    // Comparing only the two ends would accept a rewrite that was merged later.
    let fast_forwards_only = tips[..=moves]
        .windows(2)
        .all(|pair| is_ancestor_commit(repo, &pair[1], &pair[0]));
    if fast_forwards_only {
        repo.storage.rename_working_log(&tips[moves], base)?;
    }
    Ok(())
}

/// An identity HEAD row alone does not distinguish a soft reset from a
/// destructive one. Require the actual command as well as its owned transition.
pub(super) fn recover_before_reset(cmd: &NormalizedCommand) -> Result<(), GitAiError> {
    let args = cmd.invoked_args.as_slice();
    if cmd.exit_code != 0
        || !(args == ["HEAD"] || args == ["--soft", "HEAD"] || args == ["--mixed", "HEAD"])
    {
        return Ok(());
    }
    let Some(change) = cmd
        .ref_changes
        .iter()
        .find(|change| change.reference == "HEAD")
    else {
        return Ok(());
    };
    let Some(worktree) = cmd.worktree.as_ref() else {
        return Ok(());
    };
    if change.old != change.new || !crate::model::git_oid::is_non_zero_oid(&change.old) {
        return Ok(());
    }
    use crate::operations::git::repository::{
        discover_repository_in_path_no_git_exec, discover_repository_policy_location_no_git_exec,
        load_repository_policy_context_no_git_exec,
    };
    // This reset would otherwise need no storage. Reject a denied or vanished
    // checkout before constructing a repository handle.
    let config = crate::config::Config::fresh();
    let Ok(location) = discover_repository_policy_location_no_git_exec(worktree) else {
        return Ok(());
    };
    if worktree.canonicalize().as_deref().ok() != Some(location.repository_root())
        || !load_repository_policy_context_no_git_exec(&location)
            .is_ok_and(|policy| policy.is_collection_allowed(&config))
    {
        return Ok(());
    }
    let repo = discover_repository_in_path_no_git_exec(worktree)?;
    if repo.canonical_workdir() == location.repository_root()
        && cmd.family_key.as_ref()
            == Some(&super::git_backend::family_key_for_common_dir(
                repo.common_dir(),
            ))
        && repo.is_collection_allowed(&config)
    {
        recover(&repo, &change.old, Some(cmd))?;
    }
    Ok(())
}

/// An empty working log, which `git-ai status` can create, does not count.
fn has_pending_attribution(repo: &Repository, base: &str) -> bool {
    // Opening a working log creates its directory.
    repo.storage.has_working_log(base)
        && repo
            .storage
            .working_log_for_base_commit(base)
            .is_ok_and(|log| {
                let journal = log.checkpoints_file().metadata();
                log.initial_file.exists() || journal.is_ok_and(|journal| journal.len() > 0)
            })
}
