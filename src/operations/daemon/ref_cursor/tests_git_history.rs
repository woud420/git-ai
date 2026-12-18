use super::tests_fixtures::*;
use super::*;
use crate::model::domain::FamilyKey;

/// A repo whose reflogs hold one `git history reword` transaction moving
/// HEAD, `main` and `side`, plus an unrelated later commit on `other`.
fn reword_fixture() -> (tempfile::TempDir, PathBuf, FamilyKey) {
    let temp = tempfile::tempdir().unwrap();
    let worktree = temp.path().join("repo");
    let git_dir = worktree.join(".git");
    let message = "reword: updating HEAD~1";
    append_reflog(&git_dir, "HEAD", &[(A, B, "commit: b"), (B, C, message)]);
    append_reflog(
        &git_dir,
        "refs/heads/main",
        &[(A, B, "commit: b"), (B, C, message)],
    );
    append_reflog(&git_dir, "refs/heads/side", &[(D, E, message)]);
    append_reflog(&git_dir, "refs/heads/other", &[(F, G, "commit: other")]);
    let family = FamilyKey::new(git_dir.to_string_lossy().to_string());
    (temp, worktree, family)
}

fn enrich(
    cursor: &mut RefCursor,
    worktree: &Path,
    family: &FamilyKey,
    args: &[&str],
) -> Vec<RefChange> {
    let mut cmd = command_with_worktree(family, Some(worktree.to_path_buf()), args);
    cursor
        .enrich_command(&mut cmd, &family_state(family))
        .unwrap();
    cmd.ref_changes
}

#[test]
fn history_reword_owns_every_row_of_its_ref_transaction() {
    let (_temp, worktree, family) = reword_fixture();
    let mut cursor = RefCursor::new(family.clone());

    let changes = enrich(
        &mut cursor,
        &worktree,
        &family,
        &["history", "reword", "HEAD~1"],
    );

    assert_eq!(
        changes,
        vec![
            ref_change("HEAD", B, C),
            ref_change("refs/heads/main", B, C),
            ref_change("refs/heads/side", D, E),
        ]
    );
    let again = enrich(
        &mut cursor,
        &worktree,
        &family,
        &["history", "reword", "HEAD~1"],
    );
    assert!(again.is_empty(), "rows are owned once: {again:?}");
}

#[test]
fn history_dry_run_and_unsupported_subcommands_own_no_rows() {
    let (_temp, worktree, family) = reword_fixture();

    for args in [
        &["history", "reword", "--dry-run", "HEAD~1"][..],
        &["history", "drop", "HEAD~1"],
        &["history", "split", "HEAD~1"],
    ] {
        let mut cursor = RefCursor::new(family.clone());
        assert!(enrich(&mut cursor, &worktree, &family, args).is_empty());
    }
}
