use super::tests_fixtures::*;
use super::{RefCursor, head_key};
use crate::model::domain::{FamilyKey, RefChange};
use std::fs;

/// Enriches `args` on a cursor without any position, with the ingress offset
/// captured after the last of `rows`.
fn enrich_cold_with_offset_at_eof(args: &[&str], rows: &[(&str, &str, &str)]) -> Vec<RefChange> {
    let temp = tempfile::tempdir().unwrap();
    let worktree = temp.path().join("repo");
    let git_dir = worktree.join(".git");
    append_reflog(&git_dir, "HEAD", rows);
    let family = FamilyKey::new(git_dir.to_string_lossy().to_string());
    let mut cmd = command_with_worktree(&family, Some(worktree), args);
    cmd.reflog_start_offsets.insert(
        head_key(&git_dir),
        fs::metadata(git_dir.join("logs/HEAD")).unwrap().len(),
    );

    RefCursor::new(family.clone())
        .enrich_command(&mut cmd, &family_state(&family))
        .unwrap();
    cmd.ref_changes
}

#[test]
fn cold_commit_with_offset_at_eof_selects_the_latest_matching_entry() {
    for args in [
        &["commit", "-m", "reused"] as &[&str],
        &["commit", "-am", "reused"],
        &["commit"],
    ] {
        assert_eq!(
            enrich_cold_with_offset_at_eof(
                args,
                &[
                    (A, B, "commit: reused"),
                    (B, C, "commit: other"),
                    (C, D, "commit: reused"),
                ],
            ),
            vec![ref_change("HEAD", C, D)],
            "{args:?}"
        );
    }
}

#[test]
fn cold_commit_uses_the_hooked_row_at_the_boundary_instead_of_a_reused_subject() {
    let rows = [
        (A, B, "commit: reused"),
        (B, C, "commit: other"),
        (C, D, "commit: hooked: reused"),
    ];
    assert_eq!(
        enrich_cold_with_offset_at_eof(&["commit", "-m", "reused"], &rows),
        vec![ref_change("HEAD", C, D)]
    );
}

#[test]
fn cold_commit_does_not_reach_back_past_an_unrelated_transition_for_a_subject() {
    let rows = [
        (A, B, "commit: reused"),
        (B, C, "commit: unknown"),
        (C, D, "checkout: moving from main to other"),
    ];
    assert!(enrich_cold_with_offset_at_eof(&["commit", "-m", "reused"], &rows).is_empty());
}

#[test]
fn commit_whose_message_looks_like_a_dry_run_option_claims_its_entry() {
    assert_eq!(
        enrich_cold_with_offset_at_eof(
            &["commit", "-m", "--short"],
            &[(A, B, "commit: other"), (B, C, "commit: --short")],
        ),
        vec![ref_change("HEAD", B, C)]
    );
}

#[test]
fn cold_dry_run_commit_claims_no_older_entry() {
    for flag in ["--dry-run", "--short", "--porcelain", "--long", "-z"] {
        for args in [
            &["commit", flag, "-m", "reused"] as &[&str],
            &["commit", flag],
        ] {
            assert_eq!(
                enrich_cold_with_offset_at_eof(args, &[(A, B, "commit: reused")]),
                vec![],
                "{args:?}"
            );
        }
    }
}
