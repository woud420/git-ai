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
/// `cmd` is the commit that started at `base`, if that is what needs the log.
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
    let Some(tips) = branch_tips_unseen_by_head(repo.path(), repo.common_dir(), base, branch)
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
