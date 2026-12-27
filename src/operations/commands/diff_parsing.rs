//! Raw diff text retrieval and hunk parsing.
//!
//! This module handles invoking `git diff` and parsing the unified-diff output
//! into [`DiffHunk`] values.  It does not perform any attribution work.

use crate::clients::git_cli::{InternalGitProfile, exec_git_with_profile};
use crate::error::GitAiError;
use crate::model::diff_json::{DiffLineKey, LineSide};
use crate::model::hunk_shift::{HunkCursor, HunkWarnings, is_hunk_header, parse_hunk_header};
use crate::operations::commands::diff_header_paths::{
    parse_diff_git_header_paths, parse_new_file_path_from_plus_header_line,
    parse_old_file_path_from_minus_header_line,
};
use crate::operations::git::config_access_retry::with_config_access_retry;
use crate::operations::git::path_format::unquote_path;
use crate::operations::git::repository::Repository;

#[derive(Debug)]
pub struct DiffHunk {
    pub file_path: String,
    pub old_file_path: Option<String>,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub deleted_lines: Vec<u32>, // Absolute line numbers in OLD file
    pub added_lines: Vec<u32>,   // Absolute line numbers in NEW file
    pub deleted_contents: Vec<String>,
    pub added_contents: Vec<String>,
}

// ============================================================================
// Public entry points
// ============================================================================

/// Get display hunks with absolute line numbers, resuming at the next valid header.
/// For attribution statistics, use `get_stats_hunks` to stop at a damaged file.
pub fn get_diff_with_line_numbers(
    repo: &Repository,
    from: &str,
    to: &str,
) -> Result<Vec<DiffHunk>, GitAiError> {
    let diff_text = get_diff_text(repo, from, to, true)?;
    parse_diff_hunks(&diff_text)
}

/// Get the unified diff split by file path, including header lines.
///
/// Returns a list of `(file_path, diff_text)` pairs where `diff_text` is the
/// full diff section (header + hunks) for that file.  Binary-file sections are
/// excluded.
pub(crate) fn get_diff_sections_by_file(
    repo: &Repository,
    from_commit: &str,
    to_commit: &str,
) -> Result<Vec<(String, String)>, GitAiError> {
    let diff_text = get_diff_text(repo, from_commit, to_commit, false)?;
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current_file = String::new();
    let mut current_diff = String::new();
    let mut current_old_file: Option<String> = None;
    let mut in_hunk = false;

    let flush_section = |sections: &mut Vec<(String, String)>,
                         current_file: &mut String,
                         current_diff: &mut String| {
        if !current_file.is_empty() && !current_diff.is_empty() {
            sections.push((current_file.clone(), current_diff.clone()));
        }
        current_file.clear();
        current_diff.clear();
    };

    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            flush_section(&mut sections, &mut current_file, &mut current_diff);
            if let Some((old_file, new_file)) = parse_diff_git_header_paths(line) {
                current_old_file = Some(old_file);
                current_file = new_file;
            } else {
                current_old_file = None;
                current_file.clear();
            }
            in_hunk = false;
            current_diff.push_str(line);
            current_diff.push('\n');
            continue;
        }

        if current_diff.is_empty() {
            continue;
        }

        current_diff.push_str(line);
        current_diff.push('\n');

        if is_hunk_header(line) {
            in_hunk = true;
            continue;
        }

        if !in_hunk {
            if let Some(path_opt) = parse_old_file_path_from_minus_header_line(line) {
                current_old_file = path_opt.clone();
                if current_file.is_empty() {
                    current_file = path_opt.unwrap_or_default();
                }
                continue;
            }

            if let Some(path_opt) = parse_new_file_path_from_plus_header_line(line) {
                current_file = path_opt
                    .or_else(|| current_old_file.clone())
                    .unwrap_or_default();
                continue;
            }

            // An exact rename has no `+++` line, and its `diff --git` line is
            // ambiguous when a name contains a space.
            if let Some(path) = line.strip_prefix("rename to ") {
                current_file = unquote_path(path);
            }
        }
    }

    flush_section(&mut sections, &mut current_file, &mut current_diff);

    // Exclude binary files — git emits "Binary files ... differ" lines for
    // these and they carry no useful text hunks.
    sections.retain(|(_, section_text)| !is_binary_diff_section(section_text));

    Ok(sections)
}

/// Returns `true` when a diff section produced by git describes a binary file.
pub(crate) fn is_binary_diff_section(section_text: &str) -> bool {
    section_text
        .lines()
        .any(|line| line.starts_with("Binary files"))
}

// ============================================================================
// Internal helpers
// ============================================================================

pub(crate) fn get_diff_text(
    repo: &Repository,
    from: &str,
    to: &str,
    zero_context: bool,
) -> Result<String, GitAiError> {
    let mut args = repo.global_args_for_exec();
    args.push("diff".to_string());
    if zero_context {
        args.push("-U0".to_string()); // No context lines, just changes
    }
    // Use permissive rename detection so rename+edit commits are represented
    // as renames with edit hunks instead of delete/add file pairs.
    args.push("--find-renames=1%".to_string());
    args.push("--no-color".to_string());
    args.push(from.to_string());
    args.push(to.to_string());

    // The diff only reads, so retrying Git for Windows' transient config denial is safe.
    let output = with_config_access_retry(
        || exec_git_with_profile(&args, InternalGitProfile::PatchParse),
        std::thread::sleep,
    )?;
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn parse_diff_hunks(diff_text: &str) -> Result<Vec<DiffHunk>, GitAiError> {
    Ok(parse_hunks(diff_text, MalformedHunkRecovery::NextHunk).0)
}

pub(crate) enum MalformedHunkRecovery {
    NextHunk,
    NextFile,
}

pub(crate) fn parse_hunks(
    diff_text: &str,
    recovery: MalformedHunkRecovery,
) -> (Vec<DiffHunk>, HunkWarnings) {
    let mut warnings = HunkWarnings::default();
    let mut hunks = Vec::new();
    let mut current_old_file: Option<String> = None;
    let mut current_file = String::new();
    let mut current_hunk: Option<DiffHunk> = None;
    let mut skipping_hunk = false;
    let mut cursor = HunkCursor::default();

    let flush_current_hunk = |hunks: &mut Vec<DiffHunk>, current_hunk: &mut Option<DiffHunk>| {
        if let Some(hunk) = current_hunk.take() {
            hunks.push(hunk);
        }
    };

    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            skipping_hunk = false;
            flush_current_hunk(&mut hunks, &mut current_hunk);
            if let Some((old_file, new_file)) = parse_diff_git_header_paths(line) {
                current_old_file = Some(old_file);
                current_file = new_file;
            } else {
                current_old_file = None;
                current_file.clear();
            }
            continue;
        }

        if skipping_hunk && matches!(recovery, MalformedHunkRecovery::NextFile) {
            continue;
        }

        if current_hunk.is_none() && !skipping_hunk {
            if let Some(path_opt) = parse_old_file_path_from_minus_header_line(line) {
                current_old_file = path_opt;
                if current_file.is_empty() {
                    current_file = current_old_file.clone().unwrap_or_default();
                }
                continue;
            }

            if let Some(path_opt) = parse_new_file_path_from_plus_header_line(line) {
                current_file = path_opt
                    .or_else(|| current_old_file.clone())
                    .unwrap_or_default();
                continue;
            }
        }

        if is_hunk_header(line) {
            flush_current_hunk(&mut hunks, &mut current_hunk);
            let Some(header) = parse_hunk_header(line) else {
                if matches!(recovery, MalformedHunkRecovery::NextFile) {
                    warnings.reject(&current_file, line);
                }
                skipping_hunk = true;
                continue;
            };
            skipping_hunk = false;
            cursor = header.cursor();
            current_hunk = Some(DiffHunk {
                file_path: current_file.clone(),
                old_file_path: current_old_file
                    .as_ref()
                    .filter(|p| *p != &current_file)
                    .cloned(),
                old_start: header.old_start,
                old_count: header.old_count,
                new_start: header.new_start,
                new_count: header.new_count,
                deleted_lines: Vec::new(),
                added_lines: Vec::new(),
                deleted_contents: Vec::new(),
                added_contents: Vec::new(),
            });
            continue;
        }

        if let Some(hunk) = current_hunk.as_mut() {
            let Some((old, new)) = cursor.take_line(line) else {
                flush_current_hunk(&mut hunks, &mut current_hunk);
                skipping_hunk = true;
                continue;
            };
            if let Some(stripped) = line.strip_prefix('-') {
                hunk.deleted_lines.push(old);
                hunk.deleted_contents.push(stripped.to_string());
            } else if let Some(stripped) = line.strip_prefix('+') {
                hunk.added_lines.push(new);
                hunk.added_contents.push(stripped.to_string());
            }
        }
    }

    flush_current_hunk(&mut hunks, &mut current_hunk);
    (hunks, warnings)
}

/// Build a map from [`DiffLineKey`] to the line's text content.
pub(super) fn build_line_content_map(
    hunks: &[DiffHunk],
) -> std::collections::HashMap<DiffLineKey, String> {
    let mut content_map = std::collections::HashMap::new();

    for hunk in hunks {
        let mut insert_side = |lines: &[u32], contents: &[String], side: LineSide| {
            for (line, content) in lines.iter().zip(contents) {
                content_map.insert(
                    DiffLineKey {
                        file: hunk.file_path.clone(),
                        line: *line,
                        side: side.clone(),
                    },
                    content.clone(),
                );
            }
        };
        insert_side(&hunk.deleted_lines, &hunk.deleted_contents, LineSide::Old);
        insert_side(&hunk.added_lines, &hunk.added_contents, LineSide::New);
    }

    content_map
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn well_formed_hunks_keep_their_coordinates_and_body_lines() {
        for (header, old_start, old_count, new_start, new_count) in [
            ("@@ -10,3 +15,5 @@ fn main()", 10, 3, 15, 5),
            ("@@ -10 +10,2 @@", 10, 1, 10, 2),
            ("@@ -10,2 +10 @@", 10, 2, 10, 1),
            ("@@ -0,0 +1,3 @@", 0, 0, 1, 3),
            ("@@ -5,3 +0,0 @@", 5, 3, 0, 0),
        ] {
            let patch = format!(
                "diff --git a/f b/f\n{header}\n{}{}",
                "-old\n".repeat(old_count as usize),
                "+new\n".repeat(new_count as usize)
            );
            let hunks = parse_diff_hunks(&patch).unwrap();
            let [hunk] = &hunks[..] else {
                panic!("{patch}")
            };
            assert_eq!((&*hunk.file_path, &hunk.old_file_path), ("f", &None));
            assert_eq!(
                (
                    hunk.old_start,
                    hunk.old_count,
                    hunk.new_start,
                    hunk.new_count
                ),
                (old_start, old_count, new_start, new_count)
            );
            assert_eq!(
                hunk.deleted_lines,
                (old_start..old_start + old_count).collect::<Vec<_>>()
            );
            assert_eq!(
                hunk.added_lines,
                (new_start..new_start + new_count).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn hunk_overflow_respects_the_consumers_recovery_policy() {
        for body in ["+first\n+bad", "-first\n-bad", " first\n bad"] {
            let patch = format!(
                "+++ b/f\n@@ -4294967294 +4294967294 @@\n{body}\n+tail\n@@ -5 +5 @@\n+display\ndiff --git a/g b/g\n+++ b/g\n@@ -1 +1 @@\n+ok"
            );
            let (trusted, _) = parse_hunks(&patch, MalformedHunkRecovery::NextFile);
            assert_eq!(trusted.len(), 2);
            assert_eq!(trusted[1].added_contents, ["ok"]);
            assert!(
                trusted[0]
                    .added_lines
                    .iter()
                    .chain(&trusted[0].deleted_lines)
                    .all(|&n| n == u32::MAX - 1)
            );
            let (display, _) = parse_hunks(&patch, MalformedHunkRecovery::NextHunk);
            assert_eq!(display[1].added_contents, ["display"]);
        }
    }

    #[test]
    fn malformed_hunk_only_reports_files_for_attribution() {
        let patch = "+++ b/f\n@@ damaged\n@@ bad";
        let (_, warnings) = parse_hunks(patch, MalformedHunkRecovery::NextFile);
        assert_eq!(warnings.paths, ["f"]);
        assert_eq!(warnings.first_header, "@@ damaged");
        assert_eq!(
            parse_hunks(patch, MalformedHunkRecovery::NextHunk)
                .1
                .file_count,
            0
        );
    }

    #[test]
    fn malformed_hunk_skips_body_until_valid_header() {
        let patch = "diff --git a/f b/f\n@@ -1 +1 @@\n+first\n@@ -2,x +2 @@\n+++ b/bogus\n+bad\n@@ -4 +5 @@\n+last";
        let hunks = parse_diff_hunks(patch).unwrap();
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].added_contents, ["first"]);
        assert_eq!(hunks[1].file_path, "f");
        assert_eq!(hunks[1].added_lines, [5]);
        assert_eq!(hunks[1].added_contents, ["last"]);
    }

    #[test]
    fn test_parse_diff_hunks_multiple_files() {
        let diff_text = r#"diff --git a/file1.rs b/file1.rs
index abc123..def456 100644
--- a/file1.rs
+++ b/file1.rs
@@ -10,2 +10,3 @@ fn main() {
diff --git a/file2.rs b/file2.rs
index 111222..333444 100644
--- a/file2.rs
+++ b/file2.rs
@@ -5,1 +5,2 @@ fn test() {
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].file_path, "file1.rs");
        assert_eq!(result[1].file_path, "file2.rs");
    }

    #[test]
    fn test_parse_diff_hunks_empty() {
        let diff_text = "";
        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 0);
    }

    #[test]
    fn test_parse_diff_hunks_no_prefix_paths() {
        let diff_text = r#"diff --git file1.rs file1.rs
index abc123..def456 100644
--- file1.rs
+++ file1.rs
@@ -1,0 +1,1 @@
+fn added() {}
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_path, "file1.rs");
    }

    #[test]
    fn test_parse_diff_hunks_custom_prefix_paths() {
        let diff_text = r#"diff --git SRC/file1.rs DST/file1.rs
index abc123..def456 100644
--- SRC/file1.rs
+++ DST/file1.rs
@@ -1,0 +1,1 @@
+fn added() {}
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_path, "DST/file1.rs");
        assert_eq!(result[0].old_file_path, Some("SRC/file1.rs".to_string()));
    }

    #[test]
    fn test_parse_diff_hunks_rename_tracks_old_file_path() {
        let diff_text = r#"diff --git a/old_name.txt b/new_name.txt
similarity index 62%
rename from old_name.txt
rename to new_name.txt
index 7f4f5e8..1c84817 100644
--- a/old_name.txt
+++ b/new_name.txt
@@ -1,3 +1,2 @@
 keep
-drop-me
 tail
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_path, "new_name.txt");
        assert_eq!(result[0].old_file_path, Some("old_name.txt".to_string()));
    }

    #[test]
    fn test_parse_diff_hunks_preserves_header_like_content_inside_hunk() {
        let diff_text = r#"diff --git a/query.sql b/query.sql
index abc123..def456 100644
--- a/query.sql
+++ b/query.sql
@@ -10,3 +10,3 @@
--- old sql comment
-WHERE id = 1;
+++ new marker
+WHERE id = 2;
 SELECT * FROM users;
@@ -30,1 +30,1 @@
-regular old
+regular new
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 2);

        assert_eq!(result[0].file_path, "query.sql");
        assert_eq!(result[0].deleted_lines, vec![10, 11]);
        assert_eq!(
            result[0].deleted_contents,
            vec!["-- old sql comment", "WHERE id = 1;"]
        );
        assert_eq!(result[0].added_lines, vec![10, 11]);
        assert_eq!(
            result[0].added_contents,
            vec!["++ new marker", "WHERE id = 2;"]
        );

        assert_eq!(result[1].file_path, "query.sql");
        assert_eq!(result[1].deleted_lines, vec![30]);
        assert_eq!(result[1].added_lines, vec![30]);
    }

    #[test]
    fn test_parse_diff_hunks_preserves_plus_plus_plus_content_inside_hunk() {
        let diff_text = r#"diff --git a/script.lua b/script.lua
index abc123..def456 100644
--- a/script.lua
+++ b/script.lua
@@ -41,0 +42,2 @@
+++ section marker
+print("hello")
"#;

        let result = parse_diff_hunks(diff_text).unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].file_path, "script.lua");
        assert_eq!(result[0].added_lines, vec![42, 43]);
        assert_eq!(
            result[0].added_contents,
            vec!["++ section marker", "print(\"hello\")"]
        );
    }

    #[test]
    fn test_parse_diff_git_header_paths_standard_and_quoted() {
        use crate::operations::commands::diff_header_paths::parse_diff_git_header_paths;
        let parsed = parse_diff_git_header_paths("diff --git a/src/lib.rs b/src/lib.rs")
            .expect("standard diff header should parse");
        assert_eq!(parsed, ("src/lib.rs".to_string(), "src/lib.rs".to_string()));

        let parsed = parse_diff_git_header_paths(r#"diff --git "a/my file.rs" "b/my file.rs""#)
            .expect("quoted diff header should parse");
        assert_eq!(parsed, ("my file.rs".to_string(), "my file.rs".to_string()));

        for (header, expected) in [
            ("diff --git a/a b.txt b/a b.txt", "a b.txt"),
            ("diff --git a/trailing  b/trailing ", "trailing "),
            ("diff --git a/  b/ ", " "),
            (r#"diff --git "a/tab\t" "b/tab\t""#, "tab\t"),
        ] {
            let parsed = parse_diff_git_header_paths(header).expect(header);
            assert_eq!(parsed, (expected.to_string(), expected.to_string()));
        }
    }

    #[test]
    fn test_is_binary_diff_section_detects_binary() {
        let section = "diff --git a/image.png b/image.png\nnew file mode 100644\nindex 0000000..abc1234\nBinary files /dev/null and b/image.png differ\n";
        assert!(is_binary_diff_section(section));
    }

    #[test]
    fn test_is_binary_diff_section_allows_text() {
        let section = "diff --git a/src/main.rs b/src/main.rs\nindex abc1234..def5678 100644\n--- a/src/main.rs\n+++ b/src/main.rs\n@@ -1,1 +1,2 @@\n fn main() {}\n+fn added() {}\n";
        assert!(!is_binary_diff_section(section));
    }
}
