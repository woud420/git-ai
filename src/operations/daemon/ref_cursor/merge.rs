use super::*;

impl RefCursor {
    pub(super) fn enrich_merge(
        &mut self,
        cmd: &mut NormalizedCommand,
        state: &FamilyState,
        command_start_refs: &HashMap<String, String>,
    ) -> Result<(), GitAiError> {
        let expected = self.head_expected_transition(cmd, state);
        let Some(entry) = self.find_head_entry(cmd.worktree.as_deref(), &["merge"], expected)?
        else {
            return Ok(());
        };
        cmd.merge_fast_forward = is_fast_forward_message(&entry.message)
            && entry_belongs_to_merge(cmd, &entry, command_start_refs);
        self.consume_head_entry_for_command(cmd, entry)
    }
}

/// Git ends the HEAD reflog message of a fast-forward merge with one of these.
/// Ancestry cannot tell: a new merge commit also descends from the old HEAD.
fn is_fast_forward_message(message: &str) -> bool {
    message.ends_with(": Fast-forward")
        || message.ends_with(": Fast-forward (no commit created; -m option ignored)")
}

/// An "Already up to date" merge writes no reflog row, so the row found for it
/// may be an older fast-forward. A row written after the captured start offset
/// is the command's own. The capture can also run late, after the command wrote
/// its row; then require the command's time window, and reject the row if HEAD
/// was back at the row's old commit, where pending attribution must stay.
fn entry_belongs_to_merge(
    cmd: &NormalizedCommand,
    entry: &CursorEntry,
    command_start_refs: &HashMap<String, String>,
) -> bool {
    let written_after_capture = cmd
        .reflog_start_offsets
        .get(&entry.key)
        .is_some_and(|captured| entry.start_offset >= *captured);
    written_after_capture
        || (command_start_refs.get("HEAD") != Some(&entry.old)
            && entry
                .timestamp_secs
                .is_some_and(|secs| reflog_timestamp_window(cmd).contains(secs)))
}

#[cfg(test)]
mod tests {
    use super::tests_fixtures::*;
    use super::*;

    const FAST_FORWARD: &str = "merge feature: Fast-forward";

    /// Enriches `git merge feature` against `rows`, with the HEAD reflog offset
    /// captured after the first `rows_before_capture` rows.
    fn enrich(rows: &[(&str, &str, &str)], rows_before_capture: usize) -> NormalizedCommand {
        let temp = tempfile::tempdir().unwrap();
        let git_dir = temp.path().join(".git");
        append_reflog(&git_dir, "HEAD", rows);
        let log = fs::read_to_string(git_dir.join("logs/HEAD")).unwrap();
        let captured = log
            .split_inclusive('\n')
            .take(rows_before_capture)
            .map(|line| line.len() as u64)
            .sum();

        let family = FamilyKey::new(git_dir.to_string_lossy().to_string());
        let mut cmd =
            command_with_worktree(&family, Some(temp.path().into()), &["merge", "feature"]);
        cmd.reflog_start_offsets
            .insert(head_key(&git_dir), captured);
        RefCursor::new(family.clone())
            .enrich_command(&mut cmd, &family_state(&family))
            .unwrap();
        cmd
    }

    #[test]
    fn only_the_fast_forward_marker_marks_the_merge() {
        for (message, expected) in [
            (FAST_FORWARD, true),
            (
                "merge feature: Fast-forward (no commit created; -m option ignored)",
                true,
            ),
            ("merge feature: Merge made by the 'ort' strategy.", false),
            (
                "merge feature -m x: Fast-forward: Merge made by the 'ort' strategy.",
                false,
            ),
            ("merge feature", false),
        ] {
            let cmd = enrich(&[(C, A, "checkout: moving"), (A, B, message)], 1);
            assert_eq!(cmd.ref_changes, vec![ref_change("HEAD", A, B)], "{message}");
            assert_eq!(cmd.merge_fast_forward, expected, "{message}");
        }
    }

    #[test]
    fn late_capture_still_finds_the_fast_forward() {
        let rows = [(A, B, FAST_FORWARD), (B, C, "commit: later")];
        assert!(enrich(&rows[..1], 1).merge_fast_forward);
        assert!(enrich(&rows, 2).merge_fast_forward);
    }

    #[test]
    fn noop_merge_does_not_claim_an_older_fast_forward() {
        let rows = [(A, B, FAST_FORWARD), (B, A, "reset: moving to HEAD~1")];
        assert!(!enrich(&rows, 2).merge_fast_forward);
    }

    #[test]
    fn late_capture_rejects_a_fast_forward_outside_the_command_window() {
        let temp = tempfile::tempdir().unwrap();
        let git_dir = temp.path().join(".git");
        append_reflog(&git_dir, "HEAD", &[(A, B, FAST_FORWARD)]);
        let family = FamilyKey::new(git_dir.to_string_lossy().to_string());
        let mut cmd =
            command_with_worktree(&family, Some(temp.path().into()), &["merge", "feature"]);
        // The fixture row is stamped at second 0.
        cmd.started_at_ns = 60_000_000_000;
        cmd.finished_at_ns = 61_000_000_000;
        RefCursor::new(family.clone())
            .enrich_command(&mut cmd, &family_state(&family))
            .unwrap();
        assert!(!cmd.merge_fast_forward);
    }
}
