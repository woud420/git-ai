//! Resets between two bases that already have pending edits to the same path.
use super::{TestRepo, reset_to, write_ai};
use git_ai::model::authorship_log::{LineRange, is_ai_author_id, metadata_key};
use git_ai::model::authorship_log_serialization::AuthorshipLog;
use std::fs;

const FEATURE: &str = "feature.txt";
const TARGET: &str = "reset-target";

/// Move HEAD without migrating the log, so both bases see the same worktree.
fn switch_head(repo: &TestRepo, branch: &str) {
    repo.git(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])
        .unwrap();
}

/// Record exactly one agent's claim per path on this base.
fn write_agent_edit(repo: &TestRepo, path: &str, contents: &str) -> String {
    write_ai(repo, path, contents);
    let checkpoints = repo.current_working_logs().read_all_checkpoints().unwrap();
    let claims: Vec<_> = checkpoints
        .iter()
        .flat_map(|checkpoint| &checkpoint.entries)
        .filter(|entry| entry.file == path)
        .flat_map(|entry| &entry.line_attributions)
        .filter(|claim| is_ai_author_id(&claim.author_id))
        .collect();
    assert_eq!(claims.len(), 1, "{claims:?}");
    claims[0].author_id.clone()
}

fn claims(note: &AuthorshipLog) -> Vec<(&str, u32, &str)> {
    let mut claims = Vec::new();
    for file in &note.attestations {
        for entry in &file.entries {
            assert!(
                note.metadata
                    .sessions
                    .contains_key(metadata_key(&entry.hash))
            );
            for line in entry.line_ranges.iter().flat_map(LineRange::expand) {
                claims.push((file.file_path.as_str(), line, entry.hash.as_str()));
            }
        }
    }
    claims.sort_unstable();
    claims
}

#[derive(Clone, Copy)]
enum ResetHistory {
    Sibling,
    Forward,
}

/// Both bases have identical feature content. Start on the target branch.
fn prepare_bases(repo: &TestRepo, history: ResetHistory) -> (String, String, String) {
    let original = (1..=12).map(|n| format!("base {n}\n")).collect::<String>();
    fs::write(repo.path().join(FEATURE), &original).unwrap();
    let base = repo.stage_all_and_commit("Base").unwrap();
    let source = repo.current_branch();
    if matches!(history, ResetHistory::Sibling) {
        fs::write(repo.path().join("other.txt"), "source\n").unwrap();
        repo.stage_all_and_commit("Source").unwrap();
    }
    repo.git(&["checkout", "-b", TARGET, &base.commit_sha])
        .unwrap();
    fs::write(repo.path().join("other.txt"), "target\n").unwrap();
    let target = repo.stage_all_and_commit("Target").unwrap();
    (source, target.commit_sha, original)
}

fn assert_reset_merges_same_file(history: ResetHistory) {
    for target_first in [false, true] {
        let repo = TestRepo::new();
        let (source, target, original) = prepare_bases(&repo, history);
        if !target_first {
            switch_head(&repo, &source);
        }
        let first = format!("{original}first agent\n");
        let bottom = write_agent_edit(&repo, FEATURE, &first);

        switch_head(&repo, if target_first { &source } else { TARGET });
        // Both insertions shift the first claim. Leave the middle edit untracked.
        let middle = first.replace("base 7\n", "untracked\nbase 7\n");
        fs::write(repo.path().join(FEATURE), &middle).unwrap();
        let top = write_agent_edit(&repo, FEATURE, &format!("second agent\n{middle}"));
        assert_ne!(top, bottom);
        if !target_first {
            switch_head(&repo, &source);
        }

        reset_to(&repo, "--mixed", &target);
        repo.git(&["add", FEATURE]).unwrap();
        let commit = repo.commit("Commit both pending edits").unwrap();
        assert_eq!(
            claims(&commit.authorship_log),
            [(FEATURE, 1, top.as_str()), (FEATURE, 15, bottom.as_str())],
            "target_first={target_first}"
        );
    }
}

#[test]
fn test_sibling_mixed_reset_merges_same_file() {
    assert_reset_merges_same_file(ResetHistory::Sibling);
}

#[test]
fn test_forward_mixed_reset_merges_same_file() {
    assert_reset_merges_same_file(ResetHistory::Forward);
}

#[test]
fn test_forward_mixed_reset_does_not_credit_retyped_text() {
    let repo = TestRepo::new();
    let (source, target, original) = prepare_bases(&repo, ResetHistory::Forward);
    let untracked = |text: &str| {
        fs::write(repo.path().join(FEATURE), text).unwrap();
        repo.git_ai(&["checkpoint", "human", FEATURE]).unwrap();
        repo.sync_daemon_force();
    };
    let bottom = format!("{original}first agent\n");
    let both = format!("second agent\n{bottom}");

    // The target's first observation predates the source edit, so the first
    // checkpoint alone cannot establish the order of the two histories.
    untracked(&format!("{original}scratch\n"));
    switch_head(&repo, &source);
    fs::write(repo.path().join(FEATURE), &original).unwrap();
    let first = write_agent_edit(&repo, FEATURE, &bottom);
    untracked(&both);

    // The target sees both lines removed. A person restores the last line,
    // then a second agent restores only the first. Both logs end in equal text.
    switch_head(&repo, TARGET);
    untracked(&both);
    untracked(&original);
    fs::write(repo.path().join(FEATURE), &bottom).unwrap();
    let second = write_agent_edit(&repo, FEATURE, &both);
    assert_ne!(first, second);

    switch_head(&repo, &source);
    reset_to(&repo, "--mixed", &target);
    let commit = repo.stage_all_and_commit("Commit retyped lines").unwrap();
    assert_eq!(
        claims(&commit.authorship_log),
        [(FEATURE, 1, second.as_str())]
    );
}

#[test]
fn test_backward_mixed_reset_restores_unrelated_credit_despite_pending_conflict() {
    let repo = TestRepo::new();
    let disputed = "disputed.txt";
    fs::write(repo.path().join(FEATURE), "baseline\n").unwrap();
    fs::write(repo.path().join(disputed), "original\n").unwrap();
    let target = repo.stage_all_and_commit("Base").unwrap();
    let source = repo.current_branch();
    repo.git(&["branch", TARGET]).unwrap();

    let prior = write_agent_edit(&repo, FEATURE, "baseline\ncommitted AI line\n");
    let original = repo.stage_all_and_commit("Original edit").unwrap();
    let expected = (FEATURE, 2, prior.as_str());
    assert_eq!(claims(&original.authorship_log), [expected]);

    // Neither agent observed the other's edit to this separate path.
    switch_head(&repo, TARGET);
    let stale = write_agent_edit(&repo, disputed, "original\nprior target edit\n");
    switch_head(&repo, &source);
    fs::write(repo.path().join(disputed), "original\n").unwrap();
    let current = write_agent_edit(&repo, disputed, "original\nsource edit\n");
    assert_ne!(stale, current);

    reset_to(&repo, "--mixed", &target.commit_sha);
    let commit = repo.stage_all_and_commit("Recommit after reset").unwrap();
    // The disputed path has no reliable ordering. Only the original claim survives.
    assert_eq!(claims(&commit.authorship_log), [expected]);
}

crate::reuse_tests_in_worktree!(
    test_sibling_mixed_reset_merges_same_file,
    test_forward_mixed_reset_merges_same_file,
    test_forward_mixed_reset_does_not_credit_retyped_text,
    test_backward_mixed_reset_restores_unrelated_credit_despite_pending_conflict,
);
