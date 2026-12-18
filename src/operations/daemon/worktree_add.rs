//! Git names a linked worktree's administrative directory after its path and
//! gives the name to a new worktree once the old one is gone. Pending
//! attribution that git-ai still holds under the name then belongs to a removed
//! worktree. The family sequence orders the new worktree's checkpoints after the
//! checkout of its `worktree add`, so archiving the old logs at that point
//! cannot touch them.

use super::git_backend::family_key_for_common_dir;
use crate::error::GitAiError;
use crate::model::domain::NormalizedCommand;
use crate::operations::git::repo_storage::RepoStorage;
use crate::operations::git::repository::worktree_storage_ai_dir;
use std::path::Path;

pub(super) fn retire_stale_working_logs(
    cmd: &NormalizedCommand,
    git_dir: &Path,
) -> Result<(), GitAiError> {
    let Some(common_dir) = git_dir.parent().and_then(Path::parent) else {
        return Ok(());
    };
    // `GIT_INDEX_FILE` can point the receipt into another repository.
    if cmd.family_key.as_ref() != Some(&family_key_for_common_dir(common_dir)) {
        return Ok(());
    }
    let ai_dir = worktree_storage_ai_dir(git_dir, common_dir);
    let Ok(entries) = std::fs::read_dir(ai_dir.join("working_logs")) else {
        return Ok(());
    };
    let bases: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with("old-"))
        .collect();
    if bases.is_empty() {
        return Ok(());
    }
    // Archiving reads no worktree files, so the admin directory stands in for it.
    let storage = RepoStorage::for_isolated_worktree_storage(&ai_dir, git_dir)?;
    for base in bases {
        storage.delete_working_log_for_base_commit(&base)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::domain::FamilyKey;
    use crate::operations::daemon::tests_fixtures::normalized_command;
    use std::fs;

    #[test]
    fn archives_pending_logs_only_for_this_repository() {
        let temp = tempfile::tempdir().unwrap();
        let common_dir = temp.path().join(".git");
        let git_dir = common_dir.join("worktrees").join("feature");
        let working_logs = common_dir.join("ai/worktrees/feature/working_logs");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(working_logs.join("abc")).unwrap();

        let elsewhere = NormalizedCommand {
            family_key: Some(FamilyKey::new("elsewhere")),
            ..normalized_command("worktree", &["git", "worktree", "add", "../feature"])
        };
        retire_stale_working_logs(&elsewhere, &git_dir).unwrap();
        assert!(working_logs.join("abc").exists());

        let here = NormalizedCommand {
            family_key: Some(family_key_for_common_dir(&common_dir)),
            ..elsewhere
        };
        retire_stale_working_logs(&here, &git_dir).unwrap();
        assert!(!working_logs.join("abc").exists());
        assert!(working_logs.join("old-abc").exists());
    }
}
