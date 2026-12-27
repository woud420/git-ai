use super::tests_fixtures::*;
use super::*;

const FEATURE: &str = "refs/heads/feature";
const CREATED_AT_A: (&str, &str, &str) = (G, A, "branch: Created");

/// Tips found at `base` when the worktree has `checked_out` as its HEAD file.
fn tips(
    checked_out: &str,
    head_log: &[(&str, &str, &str)],
    branch_log: &[(&str, &str, &str)],
    base: &str,
    branch: Option<&str>,
) -> Option<Vec<String>> {
    let temp = tempfile::tempdir().unwrap();
    append_reflog(temp.path(), "HEAD", head_log);
    append_reflog(temp.path(), FEATURE, branch_log);
    fs::write(temp.path().join("HEAD"), format!("{checked_out}\n")).unwrap();
    branch_tips_unseen_by_head(temp.path(), temp.path(), base, branch, None)
}

#[test]
fn unseen_moves_lists_every_tip_back_to_the_logged_head() {
    let branch_log = [CREATED_AT_A, (A, B, ""), (B, C, "")];
    assert_eq!(
        tips(
            "ref: refs/heads/feature",
            &[CREATED_AT_A],
            &branch_log,
            C,
            None
        ),
        Some(vec![C.to_string(), B.to_string(), A.to_string()])
    );
}

#[test]
fn unseen_moves_finds_the_gap_behind_later_commands() {
    let head_log = [CREATED_AT_A, (B, C, "commit: x"), (C, D, "checkout: y")];
    let branch_log = [CREATED_AT_A, (A, B, ""), (B, C, "commit: x")];
    let other = "ref: refs/heads/other";
    assert_eq!(
        tips(other, &head_log, &branch_log, B, Some(FEATURE)),
        Some(vec![B.to_string(), A.to_string()])
    );
    // Without the command's own branch, the current one proves nothing.
    assert_eq!(tips(other, &head_log, &branch_log, B, None), None);
}

#[test]
fn unseen_moves_ignores_a_head_that_logged_the_tip() {
    let branch_log = [CREATED_AT_A, (A, B, "")];
    let head_log = [CREATED_AT_A, (B, B, "reset: moving to HEAD")];
    let feature = "ref: refs/heads/feature";
    assert_eq!(tips(feature, &head_log, &branch_log, B, None), None);

    // The same holds once a commit has followed the reset.
    let head_log = [head_log[0], head_log[1], (B, C, "commit: x")];
    let branch_log = [branch_log[0], branch_log[1], (B, C, "commit: x")];
    assert_eq!(tips(feature, &head_log, &branch_log, B, None), None);
}

#[test]
fn unseen_moves_rejects_a_branch_log_that_does_not_reach_the_logged_head() {
    let feature = "ref: refs/heads/feature";
    let broken_chain = [CREATED_AT_A, (A, B, ""), (D, C, "")];
    assert_eq!(tips(feature, &[CREATED_AT_A], &broken_chain, C, None), None);
    let other_history = [(G, D, ""), (D, C, "")];
    assert_eq!(
        tips(feature, &[CREATED_AT_A], &other_history, C, None),
        None
    );
}

#[test]
fn unseen_moves_ignores_a_detached_head() {
    let branch_log = [CREATED_AT_A, (A, B, "")];
    assert_eq!(tips(A, &[CREATED_AT_A], &branch_log, B, None), None);
}

#[test]
fn unseen_moves_requires_the_unique_owned_identity_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let git = dir.path();
    let family = FamilyKey::new(git.to_string_lossy().to_string());
    let reset = command(&family, &["reset", "--soft", "HEAD"]);
    let switch = command(&family, &["switch", "-c", "topic"]);
    let inspect = |cmd: &NormalizedCommand, extra: &[(&str, &str, &str)]| {
        let mut rows = vec![CREATED_AT_A];
        rows.extend_from_slice(extra);
        append_reflog(git, "HEAD", &rows);
        append_reflog(git, FEATURE, &[CREATED_AT_A, (A, B, "")]);
        fs::write(git.join("HEAD"), "ref: refs/heads/feature\n").unwrap();
        branch_tips_unseen_by_head(git, git, B, None, Some(cmd))
    };
    let identity = (B, B, "reset: moving to HEAD");
    let checkout = (B, B, "checkout: moving from feature to topic");
    let expected = Some(vec![B.to_string(), A.to_string()]);
    assert_eq!(inspect(&reset, &[identity]), expected);
    assert_eq!(inspect(&switch, &[checkout]), expected);
    assert_eq!(inspect(&reset, &[identity, identity]), None);
    assert_eq!(inspect(&reset, &[identity, checkout]), None);
    assert_eq!(inspect(&switch, &[identity, checkout]), None);
    assert_eq!(
        inspect(&switch, &[(B, B, "checkout: moving from feature to wrong")]),
        None
    );
    assert_eq!(
        inspect(
            &switch,
            &[(B, B, "checkout: moving from ../feature to topic")]
        ),
        None
    );
    let mut stale = reset.clone();
    stale.started_at_ns = 10_000_000_000;
    stale.finished_at_ns = stale.started_at_ns;
    assert_eq!(inspect(&stale, &[identity]), None);
    let mut unrelated = reset;
    unrelated.reflog_start_offsets.insert(head_key(git), 1);
    assert_eq!(inspect(&unrelated, &[identity]), None);
}

#[test]
fn late_identity_after_an_unseen_move_skips_the_worktree_creation_reset() {
    for (args, reason) in [
        (["reset", "--soft", "HEAD"], "reset: moving to HEAD"),
        (
            ["switch", "-c", "topic"],
            "checkout: moving from feature to topic",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let git = root.join(".git");
        append_reflog(
            &git,
            "HEAD",
            &[
                CREATED_AT_A,
                (A, A, "reset: moving to HEAD"),
                (B, B, reason),
            ],
        );
        append_reflog(&git, FEATURE, &[CREATED_AT_A, (A, B, "")]);
        fs::write(git.join("HEAD"), format!("ref: {FEATURE}\n")).unwrap();
        let family = FamilyKey::new(git.to_string_lossy().to_string());
        let mut state = family_state(&family);
        state.refs.insert("HEAD".into(), A.into());
        let mut cursor = RefCursor::new(family.clone());
        let mut cmd = command_with_worktree(&family, Some(root), &args);
        cmd.reflog_start_offsets.insert(
            head_key(&git),
            fs::metadata(git.join("logs/HEAD")).unwrap().len(),
        );
        cursor.enrich_command(&mut cmd, &state).unwrap();
        assert_eq!(cmd.ref_changes, vec![ref_change("HEAD", B, B)], "{args:?}");
        cursor.enrich_command(&mut cmd, &state).unwrap();
        assert!(cmd.ref_changes.is_empty());
    }
}

#[test]
fn late_identity_seed_requires_the_end_of_a_unique_non_destructive_gap() {
    let temp = tempfile::tempdir().unwrap();
    let git = temp.path().join(".git");
    let family = FamilyKey::new(git.to_string_lossy().to_string());
    let reset = (B, B, "reset: moving to HEAD");
    let seed = |args: &[&str], rows: &[(&str, &str, &str)], trim: u64| {
        append_reflog(&git, "HEAD", rows);
        let offset = fs::metadata(git.join("logs/HEAD")).unwrap().len() - trim;
        let key = head_key(&git);
        let mut cmd = command_with_worktree(&family, Some(temp.path().into()), args);
        cmd.reflog_start_offsets.insert(key.clone(), offset);
        unseen_moves::late_identity_seed(&cmd, &key, offset)
    };
    let mixed = &["reset", "HEAD"];
    let gap = &[CREATED_AT_A, reset];
    assert!(seed(mixed, gap, 0).is_some());
    assert!(seed(mixed, gap, 1).is_none());
    assert!(seed(&["reset", "--hard", "HEAD"], gap, 0).is_none());
    assert!(seed(mixed, &[CREATED_AT_A, reset, reset], 0).is_none());
    assert!(seed(mixed, &[(A, B, "commit: earlier"), reset], 0).is_none());
}
