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
) -> Option<Vec<String>> {
    let branch = match branch {
        Some(branch) => branch.to_string(),
        None => match FastRefReader::new(git_dir, common_dir).try_read_head()? {
            HeadKind::Symbolic(branch) => branch,
            HeadKind::Detached(_) => return None,
        },
    };

    let head_log = read_reflog_tail(&git_dir.join("logs").join("HEAD"))?;
    if head_log.last()?.new == base {
        return None;
    }
    // Work runs after the fact, so commands that started at `base` may already
    // be logged. The gap, if any, is just before the first of them.
    let gap = head_log
        .iter()
        .rposition(|record| record.old == base && record.new != base)
        .unwrap_or(head_log.len());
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

fn read_reflog_tail(path: &Path) -> Option<Vec<ReflogRecord>> {
    let length = fs::metadata(path).ok()?.len();
    read_reflog_records(path, Some(length.saturating_sub(REFLOG_TAIL_BYTES))).ok()
}
