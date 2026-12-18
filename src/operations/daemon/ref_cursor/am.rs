use super::*;

impl RefCursor {
    /// Records the HEAD rows `git am` wrote, oldest first: one `am: <subject>`
    /// row per commit it created, or the `am --abort` row that took HEAD back.
    ///
    /// A no-op writes no row, so a row counts only when it was written in the
    /// command's time window; an older `git am` row is never claimed. The rows
    /// must also chain, each starting where the previous one ended.
    pub(super) fn enrich_am(
        &mut self,
        cmd: &mut NormalizedCommand,
        state: &FamilyState,
    ) -> Result<(), GitAiError> {
        let Some((key, path)) = head_reflog(cmd.worktree.as_deref()) else {
            return Ok(());
        };
        let prefix = if command_args(cmd).iter().any(|arg| arg == "--abort") {
            "am --abort"
        } else {
            "am: "
        };
        let window = reflog_timestamp_window(cmd);
        let expected = self.head_expected_transition(cmd, state);
        let start = self.reflog_start_offset(&key, &path)?;
        let mut span: Vec<CursorEntry> = Vec::new();
        for row in read_reflog_entries(key, &path, "HEAD", start)? {
            let own = !self.entry_consumed(&row)
                && row.message.starts_with(prefix)
                && row.timestamp_secs.is_some_and(|secs| window.contains(secs));
            let chains = match span.last() {
                Some(last) => last.new == row.old,
                None => expected.matches(&row),
            };
            if own && chains {
                span.push(row);
            }
        }
        self.consume_head_span(cmd, span)
    }
}

#[cfg(test)]
mod tests {
    use super::tests_fixtures::*;
    use super::*;

    /// Enriches `git am <args>` against `rows`, stamped at second 0. The
    /// command runs in second `at`.
    fn enrich(args: &[&str], rows: &[(&str, &str, &str)], at: u128) -> Vec<RefChange> {
        let temp = tempfile::tempdir().unwrap();
        let git_dir = temp.path().join(".git");
        append_reflog(&git_dir, "HEAD", rows);
        let family = FamilyKey::new(git_dir.to_string_lossy().to_string());
        let argv: Vec<&str> = std::iter::once("am").chain(args.iter().copied()).collect();
        let mut cmd = command_with_worktree(&family, Some(temp.path().into()), &argv);
        cmd.started_at_ns = at * 1_000_000_000;
        cmd.finished_at_ns = at * 1_000_000_000;
        RefCursor::new(family.clone())
            .enrich_command(&mut cmd, &family_state(&family))
            .unwrap();
        cmd.ref_changes
    }

    #[test]
    fn am_records_each_commit_it_made() {
        let rows = [
            (A, B, "checkout: moving from main to topic"),
            (B, C, "am: first"),
            (C, D, "am: second"),
        ];
        assert_eq!(
            enrich(&["a.patch"], &rows, 0),
            vec![ref_change("HEAD", B, C), ref_change("HEAD", C, D)]
        );
    }

    #[test]
    fn am_abort_records_only_the_return() {
        let rows = [(A, B, "am: first"), (B, A, "am --abort")];
        assert_eq!(
            enrich(&["--abort"], &rows, 0),
            vec![ref_change("HEAD", B, A)]
        );
        assert_eq!(
            enrich(&["a.patch"], &rows, 0),
            vec![ref_change("HEAD", A, B)]
        );
    }

    #[test]
    fn am_stops_where_the_rows_stop_chaining() {
        let rows = [
            (A, B, "am: first"),
            (B, A, "reset: moving to HEAD~1"),
            (A, C, "am: again"),
        ];
        assert_eq!(
            enrich(&["a.patch"], &rows, 0),
            vec![ref_change("HEAD", A, B)]
        );
    }

    #[test]
    fn am_does_not_claim_rows_from_before_it_ran() {
        let rows = [(A, B, "am: first")];
        assert!(enrich(&["--3way", "a.patch"], &rows, 60).is_empty());
    }
}
