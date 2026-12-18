use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use std::fs;

const SHARED: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";
const SHARED_ON_MAIN: &str = "one\nTWO main\nthree\nfour\nfive\nsix\nseven\neight\n";
const SHARED_PATCHED: &str = "one\nTWO main\nthree\nfour\nFIVE upstream\nsix\nseven\neight\n";

/// Patches made by `git format-patch` from a side branch, in order: the first
/// adds `imported-one.txt`, the second adds `imported-two.txt`, the third edits
/// line five of `shared.txt`. Main has since changed line two, so the third
/// applies only with `--3way` (or by hand) and every patch makes a new commit.
struct Mailbox {
    _dir: tempfile::TempDir,
    patches: Vec<String>,
}

impl Mailbox {
    fn patch(&self, number: usize) -> &str {
        &self.patches[number - 1]
    }
}

fn write_checkpoint(repo: &TestRepo, path: &str, contents: &str, preset: &str) {
    fs::write(repo.path().join(path), contents).unwrap();
    repo.git_ai(&["checkpoint", preset, path]).unwrap();
}

fn head(repo: &TestRepo) -> String {
    repo.git_og(&["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

fn subjects(repo: &TestRepo, range: &str) -> Vec<String> {
    repo.git_og(&["log", "--reverse", "--format=%s", range])
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

fn setup() -> (TestRepo, Mailbox) {
    let repo = TestRepo::new();
    write_checkpoint(&repo, "base.txt", "base ai\n", "mock_ai");
    fs::write(repo.path().join("shared.txt"), SHARED).unwrap();
    repo.stage_all_and_commit("base").unwrap();
    let main = repo.current_branch();

    repo.git(&["switch", "-c", "upstream"]).unwrap();
    fs::write(repo.path().join("imported-one.txt"), "imported one\n").unwrap();
    repo.stage_all_and_commit("import one").unwrap();
    fs::write(repo.path().join("imported-two.txt"), "imported two\n").unwrap();
    repo.stage_all_and_commit("import two").unwrap();
    let shared = SHARED.replace("five", "FIVE upstream");
    fs::write(repo.path().join("shared.txt"), shared).unwrap();
    repo.stage_all_and_commit("edit shared").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().to_str().unwrap();
    let listed = repo
        .git_og(&["format-patch", "-o", out, &format!("{main}..upstream")])
        .unwrap();
    let patches: Vec<String> = listed.lines().map(|line| line.trim().to_string()).collect();
    assert_eq!(patches.len(), 3, "{listed}");

    repo.git(&["switch", &main]).unwrap();
    fs::write(repo.path().join("shared.txt"), SHARED_ON_MAIN).unwrap();
    repo.stage_all_and_commit("main edit").unwrap();
    (repo, Mailbox { _dir: dir, patches })
}

fn am(repo: &TestRepo, args: &[&str]) -> Result<String, String> {
    let mut command = vec!["am"];
    command.extend_from_slice(args);
    let result = repo.git_without_test_sync_for_test(&command, &[]);
    repo.sync_daemon_force();
    result
}

/// Commits the pending edits and checks that they keep their credit while the
/// imported lines get none.
fn assert_pending_survives(repo: &TestRepo) {
    let commit = repo.stage_all_and_commit("pending after am").unwrap();
    repo.filename("local.txt")
        .assert_committed_lines(lines!["local ai".ai()]);
    repo.filename("base.txt")
        .assert_committed_lines(lines!["base ai".ai(), "pending ai".ai()]);
    assert!(
        commit
            .authorship_log
            .attestations
            .iter()
            .any(|file| file.file_path == "local.txt" && !file.entries.is_empty()),
        "the pending edit must have a persisted attestation"
    );
}

fn make_pending_edits(repo: &TestRepo) {
    write_checkpoint(repo, "local.txt", "local ai\n", "mock_ai");
    write_checkpoint(repo, "base.txt", "base ai\npending ai\n", "mock_ai");
}

fn assert_imported_unattributed(repo: &TestRepo, files: &[&str]) {
    for file in files {
        let contents = fs::read_to_string(repo.path().join(file)).unwrap();
        let line = contents.trim_end();
        repo.filename(file)
            .assert_committed_lines(lines![line.unattributed_human()]);
    }
}

#[test]
fn am_carryover_single_patch() {
    let (repo, mailbox) = setup();
    let before = head(&repo);
    make_pending_edits(&repo);
    am(&repo, &[mailbox.patch(1)]).unwrap();
    assert_eq!(subjects(&repo, &format!("{before}..HEAD")), ["import one"]);
    assert_pending_survives(&repo);
    assert_imported_unattributed(&repo, &["imported-one.txt"]);
}

#[test]
fn am_carryover_several_patches() {
    let (repo, mailbox) = setup();
    let before = head(&repo);
    make_pending_edits(&repo);
    am(&repo, &[mailbox.patch(1), mailbox.patch(2)]).unwrap();
    assert_eq!(
        subjects(&repo, &format!("{before}..HEAD")),
        ["import one", "import two"]
    );
    assert_pending_survives(&repo);
    assert_imported_unattributed(&repo, &["imported-one.txt", "imported-two.txt"]);
}

#[test]
fn am_carryover_three_way() {
    let (repo, mailbox) = setup();
    let before = head(&repo);
    make_pending_edits(&repo);
    am(&repo, &["--3way", mailbox.patch(1), mailbox.patch(3)]).unwrap();
    assert_eq!(
        subjects(&repo, &format!("{before}..HEAD")),
        ["import one", "edit shared"]
    );
    assert_eq!(repo.read_file("shared.txt").unwrap(), SHARED_PATCHED);
    assert_pending_survives(&repo);
    assert_imported_unattributed(&repo, &["imported-one.txt"]);
}

#[test]
fn am_carryover_failure_then_abort() {
    // The first mailbox stops at once; the second commits one patch first.
    for first in [None, Some(1)] {
        let (repo, mailbox) = setup();
        let before = head(&repo);
        make_pending_edits(&repo);
        let mut patches: Vec<&str> = first.map(|n| mailbox.patch(n)).into_iter().collect();
        patches.push(mailbox.patch(3));
        assert!(am(&repo, &patches).is_err());
        assert_eq!(
            subjects(&repo, &format!("{before}..HEAD")).len(),
            patches.len() - 1
        );
        am(&repo, &["--abort"]).unwrap();
        assert_eq!(head(&repo), before);
        assert!(!repo.path().join("imported-one.txt").exists());
        assert_pending_survives(&repo);
    }
}

#[test]
fn am_carryover_failure_then_continue_with_checkpoint_while_stopped() {
    let (repo, mailbox) = setup();
    let before = head(&repo);
    make_pending_edits(&repo);
    let stopped = am(
        &repo,
        &[mailbox.patch(1), mailbox.patch(3), mailbox.patch(2)],
    );
    assert!(stopped.is_err());
    write_checkpoint(&repo, "stopped.txt", "stopped ai\n", "mock_ai");
    fs::write(repo.path().join("shared.txt"), SHARED_PATCHED).unwrap();
    repo.git(&["add", "shared.txt"]).unwrap();
    am(&repo, &["--continue"]).unwrap();
    assert_eq!(
        subjects(&repo, &format!("{before}..HEAD")),
        ["import one", "edit shared", "import two"]
    );
    assert_pending_survives(&repo);
    repo.filename("stopped.txt")
        .assert_committed_lines(lines!["stopped ai".ai()]);
    assert_imported_unattributed(&repo, &["imported-one.txt", "imported-two.txt"]);
}

#[test]
fn am_carryover_failure_then_skip() {
    let (repo, mailbox) = setup();
    let before = head(&repo);
    make_pending_edits(&repo);
    assert!(
        am(
            &repo,
            &[mailbox.patch(1), mailbox.patch(3), mailbox.patch(2)]
        )
        .is_err()
    );
    am(&repo, &["--skip"]).unwrap();
    assert_eq!(
        subjects(&repo, &format!("{before}..HEAD")),
        ["import one", "import two"]
    );
    assert_pending_survives(&repo);
}

#[test]
fn am_carryover_patch_already_applied() {
    let (repo, mailbox) = setup();
    am(&repo, &[mailbox.patch(1)]).unwrap();
    let applied = head(&repo);
    make_pending_edits(&repo);
    // `--3way` notices the patch is already applied and succeeds without a commit.
    am(&repo, &["--3way", mailbox.patch(1)]).unwrap();
    assert_eq!(head(&repo), applied);
    // Without it the patch fails; skipping it also leaves HEAD alone.
    assert!(am(&repo, &[mailbox.patch(1)]).is_err());
    am(&repo, &["--skip"]).unwrap();
    assert_eq!(head(&repo), applied);
    assert_pending_survives(&repo);
}

#[test]
fn am_carryover_later_checkpoints() {
    let (repo, mailbox) = setup();
    make_pending_edits(&repo);
    am(&repo, &[mailbox.patch(1)]).unwrap();
    write_checkpoint(&repo, "after.txt", "after ai\n", "mock_ai");
    repo.git_ai(&["checkpoint", "human", "imported-one.txt"])
        .unwrap();
    write_checkpoint(
        &repo,
        "imported-one.txt",
        "imported one\nai on import\n",
        "mock_ai",
    );
    assert_pending_survives(&repo);
    repo.filename("after.txt")
        .assert_committed_lines(lines!["after ai".ai()]);
    repo.filename("imported-one.txt")
        .assert_committed_lines(lines![
            "imported one".unattributed_human(),
            "ai on import".ai()
        ]);
}

#[test]
fn am_carryover_collection_opt_out() {
    let mut repo = TestRepo::new_dedicated_daemon();
    repo.patch_git_ai_config(|patch| {
        patch.allowed_repositories = Some(vec![]);
    });
    fs::write(repo.path().join("base.txt"), "base\n").unwrap();
    // Without collection no commit gets a note, so commit with plain Git.
    let commit_all = |message: &str| {
        repo.git(&["add", "-A"]).unwrap();
        repo.git(&["commit", "-m", message]).unwrap();
    };
    commit_all("base");
    let patch_dir = tempfile::tempdir().unwrap();
    let patch = patch_dir.path().join("0001-import.patch");
    fs::write(
        &patch,
        "From 0000000000000000000000000000000000000000 Mon Sep 17 00:00:00 2001\n\
         From: Upstream <upstream@example.com>\n\
         Date: Mon, 1 Jan 2024 00:00:00 +0000\n\
         Subject: [PATCH] import\n\
         \n\
         ---\n\
         diff --git a/imported.txt b/imported.txt\n\
         new file mode 100644\n\
         --- /dev/null\n\
         +++ b/imported.txt\n\
         @@ -0,0 +1 @@\n\
         +imported\n",
    )
    .unwrap();
    write_checkpoint(&repo, "local.txt", "local ai\n", "mock_ai");
    am(&repo, &[patch.to_str().unwrap()]).unwrap();
    let imported = head(&repo);
    commit_all("pending after am");
    repo.sync_daemon_force();

    let working_logs = repo.path().join(".git/ai/working_logs");
    let entries: Vec<_> = fs::read_dir(&working_logs)
        .map(|dir| {
            dir.filter_map(Result::ok)
                .map(|entry| entry.path())
                .collect()
        })
        .unwrap_or_default();
    assert!(entries.is_empty(), "{entries:?}");
    assert!(repo.read_authorship_note(&imported).is_none());
    assert!(repo.read_authorship_note(&head(&repo)).is_none());
}
