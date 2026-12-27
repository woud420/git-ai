use super::*;
use crate::operations::git::fast_reader::{FastRefReader, HeadKind};

/// How much of the end of a reflog is read. Older moves are not considered.
const REFLOG_TAIL_BYTES: u64 = 64 * 1024;

/// Lists the tips a worktree's branch had since the worktree last logged a HEAD
/// move, newest first: `base`, the tips before it, then the last logged HEAD.
///
/// Git logs a branch move made from another worktree only in the branch's log,
/// so the HEAD log of the worktree that has the branch checked out shows a gap.
/// Returns `None` when there is no gap at `base`, or when the branch log does not
/// connect both ends of it, or when a log cannot be read.
///
/// `branch` is the branch a command is known to have moved. Without it, the
/// branch is the one checked out now.
pub(crate) fn branch_tips_unseen_by_head(
    git_dir: &Path,
    common_dir: &Path,
    base: &str,
    branch: Option<&str>,
    same_head: Option<&NormalizedCommand>,
) -> Option<Vec<String>> {
    let head_log = read_reflog_tail(&git_dir.join("logs").join("HEAD"))?;
    let (gap, original_branch) = if let Some(cmd) = same_head {
        before_command(git_dir, &head_log, base, cmd)?
    } else {
        if head_log.last()?.new == base {
            return None;
        }
        // Later commands may already be logged at processing time.
        let gap = head_log
            .iter()
            .rposition(|row| row.old == base && row.new != base)
            .unwrap_or(head_log.len());
        (gap, None)
    };
    let branch = match original_branch.as_deref().or(branch) {
        Some(branch) => branch.to_string(),
        None => match FastRefReader::new(git_dir, common_dir).try_read_head()? {
            HeadKind::Symbolic(branch) => branch,
            HeadKind::Detached(_) => return None,
        },
    };

    let logged_head = &head_log[..gap].last()?.new;
    if logged_head == base {
        return None;
    }

    let mut tips = vec![base.to_string()];
    let branch_log = read_reflog_tail(&common_dir.join("logs").join(branch))?;
    let moves = branch_log
        .iter()
        .rev()
        .filter(|record| record.old != record.new)
        .skip_while(|record| record.new != base);
    for record in moves {
        if tips.last() != Some(&record.new) {
            return None;
        }
        tips.push(record.old.clone());
        if record.old == *logged_head {
            return Some(tips);
        }
    }
    None
}

/// A successful switch that creates a branch at the current tip. Explicit
/// start points and discard flags do not have that contract.
pub(crate) fn created_branch(cmd: &NormalizedCommand) -> Option<&str> {
    match cmd.invoked_args.as_slice() {
        [flag, branch] if cmd.exit_code == 0 && matches!(flag.as_str(), "-c" | "--create") => {
            Some(branch)
        }
        _ => None,
    }
}

pub(crate) fn preserves_pending_reset(cmd: &NormalizedCommand) -> bool {
    let args = cmd.invoked_args.as_slice();
    cmd.exit_code == 0
        && (args == ["HEAD"] || args == ["--soft", "HEAD"] || args == ["--mixed", "HEAD"])
}

/// With a cold cursor and a late capture, an earlier reset from worktree
/// creation can match the same message. Only seed on a unique identity row
/// ending at the observed offset, immediately after a gap in this HEAD log.
/// The worker still has to prove the complete branch chain and its ancestry.
pub(super) fn late_identity_seed(cmd: &NormalizedCommand, key: &str, offset: u64) -> Option<u64> {
    match cmd.primary_command.as_deref()? {
        "reset" if preserves_pending_reset(cmd) => {}
        "switch" if created_branch(cmd).is_some() => {}
        _ => return None,
    }
    let git_dir = git_dir_for_worktree(cmd.worktree.as_deref()?)?;
    if key != head_key(&git_dir) {
        return None;
    }
    let head = read_reflog_tail(&git_dir.join("logs/HEAD"))?;
    let row = head.last()?;
    if row.end_offset != offset || row.old != row.new || !valid_non_zero_oid(&row.new) {
        return None;
    }
    let (index, _) = before_command(&git_dir, &head, &row.new, cmd)?;
    let previous = head[..index].last()?;
    (previous.end_offset == row.start_offset && previous.new != row.old).then_some(row.start_offset)
}

/// Only the command that produced an identity row may look behind it. In
/// particular a later checkpoint or commit may never skip a hard reset.
fn before_command(
    git_dir: &Path,
    head: &[ReflogRecord],
    base: &str,
    cmd: &NormalizedCommand,
) -> Option<(usize, Option<String>)> {
    let switch = cmd.primary_command.as_deref() == Some("switch");
    let window = reflog_timestamp_window(cmd);
    let mut candidates = head.iter().enumerate().filter(|(_, row)| {
        row.old == base
            && row.new == base
            && row
                .timestamp_secs
                .is_some_and(|stamp| window.contains(stamp))
            && if switch {
                row.message.starts_with("checkout: moving from ")
            } else {
                row.message == "reset: moving to HEAD"
            }
    });
    let (index, row) = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    if let Some(offset) = cmd.reflog_start_offsets.get(&head_key(git_dir))
        && *offset != row.start_offset
        && *offset != row.end_offset
    {
        return None;
    }
    if switch {
        let (from, to) = row
            .message
            .strip_prefix("checkout: moving from ")?
            .split_once(" to ")?;
        if to != created_branch(cmd)?
            || from.is_empty()
            || from == "HEAD"
            || is_valid_git_oid(from)
            || from.contains("..")
            || !from
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/_-.".contains(&c))
        {
            return None;
        }
        return Some((index, Some(format!("refs/heads/{from}"))));
    }
    // The current branch can stand in for the original branch only while
    // no later checkout has changed which branch HEAD names.
    if head[index + 1..]
        .iter()
        .any(|row| row.message.starts_with("checkout:"))
    {
        return None;
    }
    Some((index, None))
}

fn read_reflog_tail(path: &Path) -> Option<Vec<ReflogRecord>> {
    let length = fs::metadata(path).ok()?.len();
    read_reflog_records(path, Some(length.saturating_sub(REFLOG_TAIL_BYTES))).ok()
}
