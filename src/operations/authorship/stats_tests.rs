use super::*;
use insta::assert_debug_snapshot;

#[test]
fn stats_cutoff_matches_post_commit_and_zero_context_cost() {
    use crate::operations::git::repository::parse_diff_added_lines;

    let patch = "\
diff --git a/f.txt b/f.txt
--- a/f.txt
+++ b/f.txt
@@ -3 +3 @@
-old
+first
@@ -20 +20,2 @@
-old
+middle
+extra
@@ -36 +37 @@
-old
+last
";
    let damaged = patch.replace("@@ -20 +20,2 @@", "@@ -17,7 +17");
    for (diff, expected) in [(damaged.as_str(), (1, 1)), (patch, (4, 3))] {
        let hunks = parse_stats_hunks(diff);
        let stats = stats_for_commit_stats_from_hunks_with_merge_flag(&[], &hunks, None, false);
        let (post, _) = post_commit_stats_from_diff(diff, &[], &AuthorshipLog::new());
        let (added, deleted) = parse_diff_added_lines(diff).unwrap();
        assert_eq!((added["f.txt"].len(), deleted), expected);
        for counts in [stats, post] {
            assert_eq!(
                (
                    counts.git_diff_added_lines as usize,
                    counts.git_diff_deleted_lines as usize
                ),
                expected
            );
        }
    }
}

#[test]
fn stats_warns_once_per_malformed_diff_and_never_for_display() {
    use crate::operations::commands::diff_parsing::parse_diff_hunks;
    use std::io::{Read, Seek};

    let mut log = tempfile::tempfile().unwrap();
    let writer = log.try_clone().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.try_clone().unwrap())
        .finish();
    let patch =
        "diff --git a/a b/a\n+++ b/a\n@@ broken\n+body text\ndiff --git a/b b/b\n+++ b/b\n@@ bad";
    // Register both interests so tracing checks the current thread's subscriber.
    // With just one, a silent thread can cache "never" for this shared callsite.
    let _silent = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::new());
    tracing::subscriber::with_default(subscriber, || {
        // Exercise the registration order that lost this warning in parallel runs.
        std::thread::spawn(move || parse_stats_hunks(patch))
            .join()
            .unwrap();
        parse_stats_hunks("+++ b/ok\n@@ -1 +1 @@\n+ok");
        parse_diff_hunks(patch).unwrap();
        parse_stats_hunks(patch);
    });
    log.rewind().unwrap();
    let mut output = String::new();
    log.read_to_string(&mut output).unwrap();
    assert_eq!(output.lines().count(), 1, "{output}");
    for field in [
        "WARN",
        "stats",
        "file_count=2",
        "paths=[\"a\", \"b\"]",
        "@@ broken",
    ] {
        assert!(output.contains(field), "{output}");
    }
    assert!(!output.contains("body text"));
}

#[test]
fn test_terminal_stats_display() {
    // Test with mixed human/AI stats
    let stats = CommitStats {
        human_additions: 50,
        unknown_additions: 0,
        ai_additions: 100,
        ai_accepted: 25,
        git_diff_deleted_lines: 15,
        git_diff_added_lines: 80,
        tool_model_breakdown: BTreeMap::new(),
    };

    let mixed_output = write_stats_to_terminal(&stats, false);
    assert_debug_snapshot!(mixed_output);

    // Test with AI-only stats
    let ai_stats = CommitStats {
        human_additions: 0,
        unknown_additions: 0,
        ai_additions: 100,
        ai_accepted: 95,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 100,
        tool_model_breakdown: BTreeMap::new(),
    };

    let ai_only_output = write_stats_to_terminal(&ai_stats, false);
    assert_debug_snapshot!(ai_only_output);

    // Test with human-only stats
    let human_stats = CommitStats {
        human_additions: 75,
        unknown_additions: 0,
        ai_additions: 0,
        ai_accepted: 0,
        git_diff_deleted_lines: 10,
        git_diff_added_lines: 75,
        tool_model_breakdown: BTreeMap::new(),
    };

    let human_only_output = write_stats_to_terminal(&human_stats, false);
    assert_debug_snapshot!(human_only_output);

    // Test with minimal human contribution (should get at least 2 blocks)
    let minimal_human_stats = CommitStats {
        human_additions: 2,
        unknown_additions: 0,
        ai_additions: 100,
        ai_accepted: 95,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 102,
        tool_model_breakdown: BTreeMap::new(),
    };

    let minimal_human_output = write_stats_to_terminal(&minimal_human_stats, false);
    assert_debug_snapshot!(minimal_human_output);

    // Test with deletion-only commit (no additions)
    let deletion_only_stats = CommitStats {
        human_additions: 0,
        unknown_additions: 0,
        ai_additions: 0,
        ai_accepted: 0,
        git_diff_deleted_lines: 25,
        git_diff_added_lines: 0,
        tool_model_breakdown: BTreeMap::new(),
    };

    let deletion_only_output = write_stats_to_terminal(&deletion_only_stats, false);
    assert_debug_snapshot!(deletion_only_output);

    // --- New test cases for untracked segment ---

    // 18% human / 22% untracked / 60% AI — matches the design example
    let untracked_stats = CommitStats {
        human_additions: 180,
        unknown_additions: 220,
        ai_additions: 600,
        ai_accepted: 462,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 1000,
        tool_model_breakdown: BTreeMap::new(),
    };
    let with_untracked_output = write_stats_to_terminal(&untracked_stats, false);
    assert_debug_snapshot!(with_untracked_output);

    // untracked exactly at the 1% threshold — should NOT show untracked segment
    let threshold_stats = CommitStats {
        human_additions: 49,
        unknown_additions: 1,
        ai_additions: 50,
        ai_accepted: 50,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 100,
        tool_model_breakdown: BTreeMap::new(),
    };
    let untracked_at_threshold_output = write_stats_to_terminal(&threshold_stats, false);
    assert_debug_snapshot!(untracked_at_threshold_output);

    // untracked just above 1% threshold (~2%) — should show untracked segment
    let above_threshold_stats = CommitStats {
        human_additions: 97,
        unknown_additions: 2,
        ai_additions: 0,
        ai_accepted: 0,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 99,
        tool_model_breakdown: BTreeMap::new(),
    };
    let untracked_just_above_output = write_stats_to_terminal(&above_threshold_stats, false);
    assert_debug_snapshot!(untracked_just_above_output);

    // 100% untracked — entire bar is · chars
    let all_untracked_stats = CommitStats {
        human_additions: 0,
        unknown_additions: 100,
        ai_additions: 0,
        ai_accepted: 0,
        git_diff_deleted_lines: 0,
        git_diff_added_lines: 100,
        tool_model_breakdown: BTreeMap::new(),
    };
    let all_untracked_output = write_stats_to_terminal(&all_untracked_stats, false);
    assert_debug_snapshot!(all_untracked_output);

    // OSC 8 hyperlink emitted when is_interactive = true
    // Not a snapshot test — asserts presence of the escape sequence directly.
    let hyperlink_output = write_stats_to_terminal(&untracked_stats, true);
    assert!(
        hyperlink_output.contains("\x1b]8;;https://usegitai.com/docs/cli/untracked\x1b\\"),
        "Expected OSC 8 hyperlink in interactive output, got: {:?}",
        hyperlink_output
    );
    assert!(
        hyperlink_output.contains("untracked"),
        "Expected 'untracked' label in interactive output"
    );
}
