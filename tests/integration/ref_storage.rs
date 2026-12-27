use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use serde_json::Value;
use std::path::Path;

fn status(repo: &TestRepo, dir: &Path) -> Value {
    let output = repo
        .git_ai_from_working_dir(dir, &["status", "--json"])
        .unwrap();
    serde_json::from_str(&output).unwrap()
}

fn assert_limited(report: &Value) {
    assert_eq!(report["ref_storage"]["format"], "reftable", "{report}");
    assert_eq!(report["ref_storage"]["file_reflog_attribution"], false);
}

#[test]
fn init_uses_the_child_ref_storage_and_leaves_the_parent_checkpoint_alone() {
    let repo = TestRepo::new();
    repo.filename("pending")
        .set_contents(crate::lines!["parent".ai()]);
    let original = status(&repo, repo.path());
    assert!(original.get("ref_storage").is_none());
    repo.git(&["init", "-q"]).unwrap();
    assert_eq!(status(&repo, repo.path())["stats"], original["stats"]);
    let nested = repo.path().join("child");
    // The child owns the init event. No parent-family session will be completed.
    if let Err(error) =
        repo.git_without_test_sync_for_test(&["init", "-q", "--ref-format=reftable", "child"], &[])
    {
        assert!(
            error.contains("unknown option") || error.contains("unknown ref storage"),
            "{error}"
        );
        return;
    }
    assert_limited(&status(&repo, &nested));
    assert!(status(&repo, repo.path()).get("ref_storage").is_none());
    repo.git(&["add", "--", "pending"]).unwrap();
    repo.git(&["commit", "-m", "parent only"]).unwrap();
    repo.filename("pending")
        .assert_committed_lines(crate::lines!["parent".ai()]);
}

#[test]
fn report_storage_changes_only_after_successful_migration() {
    let repo = TestRepo::new();
    repo.filename("tracked")
        .set_contents(crate::lines!["canonical".ai()]);
    repo.stage_all_and_commit("tracked").unwrap();
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    let note = repo.read_authorship_note(head.trim()).unwrap();
    let migrate = ["refs", "migrate", "--ref-format=reftable"];
    if let Err(error) = repo.git(&["refs", "migrate", "--ref-format=reftable", "--dry-run"]) {
        assert!(
            error.contains("not a git command")
                || error.contains("unknown option")
                || error.contains("reflog")
                || error.contains("unknown subcommand"),
            "{error}"
        );
        return;
    }
    assert!(status(&repo, repo.path()).get("ref_storage").is_none());
    repo.git(&migrate).unwrap();
    assert_eq!(
        repo.git(&["rev-parse", "--show-ref-format"])
            .unwrap()
            .trim(),
        "reftable"
    );
    assert_limited(&status(&repo, repo.path()));
    assert_eq!(repo.read_authorship_note(head.trim()).unwrap(), note);
    repo.git(&["refs", "migrate", "--ref-format=files"])
        .unwrap();
    assert!(status(&repo, repo.path()).get("ref_storage").is_none());
    repo.filename("tracked")
        .assert_committed_lines(crate::lines!["canonical".ai()]);
}

#[test]
fn separate_git_dir_keeps_its_own_ref_format() {
    let repo = TestRepo::new();
    let child = repo.path().join("child");
    if let Err(error) = repo.git_without_test_sync_for_test(
        &[
            "init",
            "--ref-format=reftable",
            "--separate-git-dir=storage",
            "child",
        ],
        &[],
    ) {
        assert!(
            error.contains("unknown option") || error.contains("unknown ref storage"),
            "{error}"
        );
        return;
    }
    assert_limited(&status(&repo, &child));
    assert!(status(&repo, repo.path()).get("ref_storage").is_none());
}

#[test]
fn linked_worktree_observes_the_shared_storage_even_without_a_reflog() {
    let repo = TestRepo::new();
    repo.filename("base")
        .set_contents(crate::lines!["tracked".ai()]);
    repo.stage_all_and_commit("base").unwrap();
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    let note = repo.read_authorship_note(head.trim()).unwrap();
    if let Err(error) = repo.git(&["refs", "migrate", "--no-reflog", "--ref-format=reftable"]) {
        assert!(
            error.contains("not a git command")
                || error.contains("unknown option")
                || error.contains("unknown subcommand")
                || error.contains("migrating reflogs"),
            "{error}"
        );
        return;
    }
    let sibling = tempfile::tempdir().unwrap();
    let linked = sibling.path().join("linked");
    repo.git(&["worktree", "add", "--detach", linked.to_str().unwrap()])
        .unwrap();
    assert_limited(&status(&repo, &linked));
    // Git versions that prohibit migration with a linked worktree must leave
    // both views degraded. If migration is supported, both must refresh.
    let migrated = repo.git(&["refs", "migrate", "--ref-format=files"]).is_ok();
    for dir in [repo.path(), linked.as_path()] {
        let report = status(&repo, dir);
        if migrated {
            assert!(report.get("ref_storage").is_none());
        } else {
            assert_limited(&report);
        }
    }
    assert_eq!(repo.read_authorship_note(head.trim()).unwrap(), note);
}
