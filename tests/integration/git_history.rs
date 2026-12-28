//! `git history` (experimental in Git) rewrites commits and moves
//! branches in one ref transaction. These tests pin which forms keep their
//! authorship notes. Each test skips when the installed Git has no `history`.
mod filter_branch;

use std::fs;

use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::{TestRepo, real_git_executable};

fn git_history_available() -> bool {
    let output = std::process::Command::new(real_git_executable())
        .args(["history", "-h"])
        .output()
        .expect("git should run");
    let usage = [output.stdout, output.stderr].concat();
    if String::from_utf8_lossy(&usage).contains("git history reword") {
        return true;
    }
    eprintln!("skipping: this git has no `git history` command");
    false
}

fn rev_parse(repo: &TestRepo, rev: &str) -> String {
    repo.git(&["rev-parse", rev]).unwrap().trim().to_string()
}

fn subject(repo: &TestRepo, rev: &str) -> String {
    repo.git(&["log", "-1", "--format=%s", rev])
        .unwrap()
        .trim()
        .to_string()
}

fn commit_ai_file(repo: &TestRepo, name: &str, contents: &str, message: &str) -> String {
    fs::write(repo.path().join(name), contents).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", name]).unwrap();
    repo.stage_all_and_commit(message).unwrap().commit_sha
}

/// Three commits, each adding one AI-authored file: root, a, b.
fn ai_history(repo: &TestRepo) -> [String; 3] {
    [
        commit_ai_file(repo, "root.txt", "root\n", "add root"),
        commit_ai_file(repo, "a.txt", "a1\na2\n", "add a"),
        commit_ai_file(repo, "b.txt", "b1\n", "add b"),
    ]
}

const REWORD_EDITOR: (&str, &str) = ("GIT_EDITOR", "perl -i -pe 's/^add /reworded /'");

/// `git history reword` with a scripted editor that rewrites the subject.
fn reword(repo: &TestRepo, args: &[&str]) -> String {
    let mut argv = vec!["history", "reword"];
    argv.extend_from_slice(args);
    repo.git_with_env(&argv, &[REWORD_EDITOR], None).unwrap()
}

/// The rewritten commit must carry the original commit's record unchanged.
fn assert_note_moved(repo: &TestRepo, old: &str, new: &str) {
    assert_ne!(old, new, "the command should have rewritten the commit");
    let mut expected = repo.require_authorship_log(old);
    expected.metadata.base_commit_sha = new.to_string();
    assert_eq!(
        repo.require_authorship_log(new),
        expected,
        "the record of {old} should move unchanged to {new}"
    );
}

/// Branches `fork` off `base` with one AI commit and returns to the original branch.
fn fork_from(repo: &TestRepo, base: &str) -> String {
    let branch = repo.current_branch();
    repo.git(&["checkout", "-b", "fork", base]).unwrap();
    let fork = commit_ai_file(repo, "f.txt", "f1\n", "add f");
    repo.git(&["checkout", &branch]).unwrap();
    fork
}

fn write_pending_ai_edit(repo: &TestRepo, name: &str, contents: &str) {
    fs::write(repo.path().join(name), contents).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", name]).unwrap();
}

#[test]
fn test_history_reword_keeps_notes_of_reworded_commit_and_every_descendant_branch() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [root, a, b] = ai_history(&repo);
    repo.git(&["branch", "side", &a]).unwrap();
    let f = fork_from(&repo, &a);

    reword(&repo, &["HEAD~1"]);

    let new_a = rev_parse(&repo, "HEAD~1");
    assert_eq!(subject(&repo, "HEAD~1"), "reworded a");
    assert_eq!(rev_parse(&repo, "HEAD~2"), root);
    assert_eq!(rev_parse(&repo, "side"), new_a);
    assert_eq!(rev_parse(&repo, "fork~1"), new_a);
    assert_note_moved(&repo, &a, &new_a);
    assert_note_moved(&repo, &b, &rev_parse(&repo, "HEAD"));
    assert_note_moved(&repo, &f, &rev_parse(&repo, "fork"));
    repo.filename("a.txt")
        .assert_committed_lines(crate::lines!["a1".ai(), "a2".ai()]);
    repo.filename("b.txt")
        .assert_committed_lines(crate::lines!["b1".ai()]);
}

#[test]
fn test_history_reword_root_commit_keeps_every_note() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [root, a, b] = ai_history(&repo);

    reword(&repo, &["HEAD~2"]);

    assert_eq!(subject(&repo, "HEAD~2"), "reworded root");
    assert_note_moved(&repo, &root, &rev_parse(&repo, "HEAD~2"));
    assert_note_moved(&repo, &a, &rev_parse(&repo, "HEAD~1"));
    assert_note_moved(&repo, &b, &rev_parse(&repo, "HEAD"));
    repo.filename("root.txt")
        .assert_committed_lines(crate::lines!["root".ai()]);
}

#[test]
fn test_history_reword_update_refs_head_leaves_other_branches() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [_, a, b] = ai_history(&repo);
    repo.git(&["branch", "side", &a]).unwrap();
    let f = fork_from(&repo, &a);
    let (a_note, f_note) = (repo.read_authorship_note(&a), repo.read_authorship_note(&f));

    reword(&repo, &["--update-refs=head", "HEAD~1"]);

    assert_eq!(rev_parse(&repo, "side"), a);
    assert_eq!(rev_parse(&repo, "fork"), f);
    assert_eq!(repo.read_authorship_note(&a), a_note);
    assert_eq!(repo.read_authorship_note(&f), f_note);
    assert_note_moved(&repo, &a, &rev_parse(&repo, "HEAD~1"));
    assert_note_moved(&repo, &b, &rev_parse(&repo, "HEAD"));
}

#[test]
fn test_history_reword_of_another_branch_leaves_head_and_its_pending_edits() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [_, a, b] = ai_history(&repo);
    let f = fork_from(&repo, &a);
    write_pending_ai_edit(&repo, "pending.txt", "pending ai\n");

    reword(&repo, &["fork"]);

    assert_eq!(rev_parse(&repo, "HEAD"), b);
    assert_eq!(subject(&repo, "fork"), "reworded f");
    assert_note_moved(&repo, &f, &rev_parse(&repo, "fork"));
    repo.stage_all_and_commit("add pending").unwrap();
    repo.filename("pending.txt")
        .assert_committed_lines(crate::lines!["pending ai".ai()]);
}

#[test]
fn test_history_reword_dry_run_changes_no_refs_or_notes() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [_, _, b] = ai_history(&repo);

    let output = reword(&repo, &["--dry-run", "HEAD~1"]);

    assert_eq!(rev_parse(&repo, "HEAD"), b);
    let printed_tip = output
        .lines()
        .find_map(|line| line.strip_prefix("update refs/heads/"))
        .and_then(|rest| rest.split_whitespace().nth(1))
        .expect("dry run should print the ref update")
        .to_string();
    assert_ne!(printed_tip, b);
    assert_eq!(repo.read_authorship_note(&printed_tip), None);

    // The next command is still attributed exactly.
    commit_ai_file(&repo, "c.txt", "c1\n", "add c");
    repo.filename("c.txt")
        .assert_committed_lines(crate::lines!["c1".ai()]);
}

#[test]
fn test_history_reword_keeps_pending_ai_edits() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    ai_history(&repo);
    write_pending_ai_edit(&repo, "b.txt", "b1\nb2\n");

    reword(&repo, &["HEAD~1"]);
    repo.stage_all_and_commit("extend b").unwrap();

    repo.filename("b.txt")
        .assert_committed_lines(crate::lines!["b1".ai(), "b2".ai()]);
}

/// The daemon may process the reword only after a later commit has run.
#[test]
fn test_history_reword_processed_after_a_later_commit_keeps_both_attributed() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [_, a, b] = ai_history(&repo);
    write_pending_ai_edit(&repo, "pending.txt", "pending ai\n");

    repo.git_without_test_sync_for_test(&["history", "reword", "HEAD~1"], &[REWORD_EDITOR])
        .unwrap();
    repo.stage_all_and_commit("add pending").unwrap();

    assert_eq!(subject(&repo, "HEAD~2"), "reworded a");
    assert_note_moved(&repo, &a, &rev_parse(&repo, "HEAD~2"));
    assert_note_moved(&repo, &b, &rev_parse(&repo, "HEAD~1"));
    repo.filename("pending.txt")
        .assert_committed_lines(crate::lines!["pending ai".ai()]);
}

/// One reword moving more divergent branches must not run more Git processes.
#[test]
fn test_history_reword_git_process_count_does_not_grow_with_branches() {
    if !git_history_available() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let mut counts = Vec::new();
    for branches in [1, 4] {
        let log = temp.path().join(format!("spawns-{branches}.log"));
        // Metrics run in the background after the sync; keep them out of the count.
        let repo = TestRepo::new_with_daemon_env(&[
            ("GIT_AI_SPAWN_LOG", log.to_str().unwrap()),
            ("GIT_AI_REWRITE_METRICS_EVENTS", "false"),
        ]);
        let [_, a, _] = ai_history(&repo);
        let main = repo.current_branch();
        let mut forks = Vec::new();
        for i in 0..branches {
            let name = format!("fork-{i}");
            repo.git(&["checkout", "-b", &name, &a]).unwrap();
            let file = format!("{name}.txt");
            forks.push((name, commit_ai_file(&repo, &file, "f1\n", "add fork")));
            repo.git(&["checkout", &main]).unwrap();
        }
        // Let background work from the commands above finish before counting.
        repo.sync_daemon();
        fs::write(&log, "").unwrap();

        reword(&repo, &["HEAD~1"]);
        repo.sync_daemon_force();

        counts.push(fs::read_to_string(&log).unwrap().lines().count());
        for (name, old) in &forks {
            assert_note_moved(&repo, old, &rev_parse(&repo, name));
        }
    }
    assert_eq!(
        counts[0], counts[1],
        "process count must not depend on the number of moved branches"
    );
    println!("reword daemon Git process counts for 2 and 5 moved branches: {counts:?}");
}

/// Fixup changes trees, so notes stay on the replaced commits; the unstaged
/// AI edit must still follow HEAD.
#[test]
fn test_history_fixup_keeps_unstaged_ai_edits() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    ai_history(&repo);
    fs::write(repo.path().join("a.txt"), "a1\na2\nfixed\n").unwrap();
    repo.git(&["add", "a.txt"]).unwrap();
    write_pending_ai_edit(&repo, "pending.txt", "pending ai\n");

    repo.git(&["history", "fixup", "HEAD~1"]).unwrap();

    assert_eq!(
        repo.git(&["show", "HEAD~1:a.txt"]).unwrap(),
        "a1\na2\nfixed\n"
    );
    repo.stage_all_and_commit("add pending").unwrap();
    repo.filename("pending.txt")
        .assert_committed_lines(crate::lines!["pending ai".ai()]);
}

/// Drop changes trees, so notes stay on the replaced commits; the pending AI
/// edit must still follow HEAD.
#[test]
fn test_history_drop_keeps_pending_ai_edits() {
    if !git_history_available() {
        return;
    }
    let repo = TestRepo::new();
    let [root, _, _] = ai_history(&repo);
    write_pending_ai_edit(&repo, "pending.txt", "pending ai\n");

    repo.git(&["history", "drop", "HEAD~1"]).unwrap();

    assert_eq!(rev_parse(&repo, "HEAD~1"), root);
    assert!(!repo.path().join("a.txt").exists());
    repo.stage_all_and_commit("add pending").unwrap();
    repo.filename("pending.txt")
        .assert_committed_lines(crate::lines!["pending ai".ai()]);
}
