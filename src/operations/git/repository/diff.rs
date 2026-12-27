//! `impl Repository` diff methods plus the unified-diff parsing helpers they
//! rely on. Also hosts Git version and numstat parsing shared by Git-facing
//! callers, and the public `parse_diff_added_lines_with_insertions` entry point.

use super::MAX_PATHSPEC_ARGS;
use super::core::Repository;
use crate::clients::git_cli::{InternalGitProfile, exec_git, exec_git_with_profile};
use crate::error::GitAiError;
use crate::model::hunk_shift::{HunkCursor, HunkWarnings, is_hunk_header, parse_hunk_header};
use crate::operations::git::path_format::parse_diff_path_from_header_line;
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

impl Repository {
    /// `git diff -U0` arguments for added-line parsing, with permissive
    /// rename detection so renamed files keep their added lines.
    fn zero_context_diff_args(&self, from_ref: &str, to_ref: &str) -> Vec<String> {
        let mut args = self.global_args_for_exec();
        args.extend([
            "diff".to_string(),
            "-U0".to_string(),
            "--no-color".to_string(),
            "--find-renames=1%".to_string(),
            from_ref.to_string(),
            to_ref.to_string(),
        ]);
        args
    }

    /// Get added line ranges from git diff between two commits
    /// Returns a HashMap of file paths to vectors of added line numbers
    ///
    /// Uses `git diff -U0` to get unified diff with zero context lines,
    /// then parses the hunk headers to extract line numbers directly.
    /// This is much faster than fetching blobs and running TextDiff manually.
    pub fn diff_added_lines(
        &self,
        from_ref: &str,
        to_ref: &str,
        pathspecs: Option<&HashSet<String>>,
    ) -> Result<HashMap<String, Vec<u32>>, GitAiError> {
        let mut args = self.zero_context_diff_args(from_ref, to_ref);
        let Some(post_filter) = append_pathspecs(&mut args, pathspecs) else {
            return Ok(HashMap::new());
        };

        let output = exec_git_with_profile(&args, InternalGitProfile::PatchParse)?;
        let diff_output = String::from_utf8_lossy(&output.stdout);

        let mut result = added_lines_with_warnings(&diff_output).all_lines;
        post_filter.retain(&mut result);
        Ok(result)
    }

    /// Like `diff_added_lines` but also returns the total number of deleted
    /// lines across all hunks in the diff.  Used by the post-commit stats-cost
    /// estimator to detect deletion-heavy commits without a second git invocation.
    pub fn diff_added_lines_with_deleted_count(
        &self,
        from_ref: &str,
        to_ref: &str,
    ) -> Result<(HashMap<String, Vec<u32>>, usize), GitAiError> {
        let args = self.zero_context_diff_args(from_ref, to_ref);
        let output = exec_git_with_profile(&args, InternalGitProfile::PatchParse)?;
        let diff_output = String::from_utf8_lossy(&output.stdout);

        let parsed = added_lines_with_warnings(&diff_output);
        Ok((parsed.all_lines, parsed.total_deleted))
    }

    /// Get list of changed files between two refs using `git diff --name-only`
    /// Returns a Vec of file paths that differ between the two refs
    pub fn diff_changed_files(
        &self,
        from_ref: &str,
        to_ref: &str,
    ) -> Result<Vec<String>, GitAiError> {
        let mut args = self.global_args_for_exec();
        args.push("diff".to_string());
        args.push("--name-only".to_string());
        args.push("-z".to_string()); // NUL-separated output for proper UTF-8 handling
        // Use permissive rename detection to properly handle renames
        args.push("--find-renames=1%".to_string());
        args.push(from_ref.to_string());
        args.push(to_ref.to_string());

        let output = exec_git_with_profile(&args, InternalGitProfile::RawDiffParse)?;

        // With -z, output is NUL-separated. The output may contain a trailing NUL.
        let files: Vec<String> = output
            .stdout
            .split(|&b| b == 0)
            .filter(|bytes| !bytes.is_empty())
            .filter_map(|bytes| String::from_utf8(bytes.to_vec()).ok())
            .collect();

        Ok(files)
    }

    /// Get added line ranges from git diff between a commit and the working directory
    /// Returns a HashMap of file paths to vectors of added line numbers
    ///
    /// Get added line ranges from git diff between a commit and the working directory,
    /// along with information about which lines are pure insertions (old_count=0).
    ///
    /// Returns (all_added_lines, pure_insertion_lines)
    /// Pure insertions are lines that were added without modifying existing lines at that position.
    #[allow(clippy::type_complexity)]
    pub fn diff_workdir_added_lines_with_insertions(
        &self,
        from_ref: &str,
        pathspecs: Option<&HashSet<String>>,
    ) -> Result<(HashMap<String, Vec<u32>>, HashMap<String, Vec<u32>>), GitAiError> {
        let mut args = self.global_args_for_exec();
        args.push("diff".to_string());
        args.push("-U0".to_string()); // Zero context lines
        args.push("--no-color".to_string());
        args.push("--no-renames".to_string());
        args.push(from_ref.to_string());

        let Some(post_filter) = append_pathspecs(&mut args, pathspecs) else {
            return Ok((HashMap::new(), HashMap::new()));
        };

        let output = exec_git_with_profile(&args, InternalGitProfile::PatchParse)?;
        let diff_output = String::from_utf8_lossy(&output.stdout);

        let (mut all_added, mut pure_insertions) =
            parse_diff_added_lines_with_insertions(&diff_output)?;

        post_filter.retain(&mut all_added);
        post_filter.retain(&mut pure_insertions);

        Ok((all_added, pure_insertions))
    }

    pub fn fetch_branch(&self, branch_name: &str, remote_name: &str) -> Result<(), GitAiError> {
        let mut args = self.global_args_for_exec();
        args.push("fetch".to_string());
        args.push(remote_name.to_string());
        args.push(branch_name.to_string());
        exec_git(&args)?;
        Ok(())
    }
}

/// Parse git version string (e.g., "git version 2.39.3 (Apple Git-146)") to extract major, minor, patch.
/// Returns None if the version cannot be parsed.
#[doc(hidden)]
pub fn parse_git_version(version_str: &str) -> Option<(u32, u32, u32)> {
    // Expected format: "git version X.Y.Z" or "git version X.Y.Z.windows.N" etc.
    let version_str = version_str.trim();
    let parts: Vec<&str> = version_str.split_whitespace().collect();

    // Find the version number part (usually the 3rd element)
    let version_part = parts.get(2)?;

    // Parse version like "2.39.3" or "2.39.3.windows.1"
    let version_nums: Vec<&str> = version_part.split('.').collect();
    if version_nums.len() < 2 {
        return None;
    }

    let major = version_nums.first()?.parse::<u32>().ok()?;
    let minor = version_nums.get(1)?.parse::<u32>().ok()?;
    let patch = version_nums
        .get(2)
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    Some((major, minor, patch))
}

/// Probe the configured Git executable for its version.
pub(crate) fn probe_configured_git_version() -> Option<(u32, u32, u32)> {
    let output = exec_git(&["--version".to_string()]).ok()?;
    let version_str = String::from_utf8(output.stdout).ok()?;
    parse_git_version(&version_str)
}

/// One parsed row from `git diff --numstat` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NumstatLine<'a> {
    pub(crate) added: Option<u32>,
    pub(crate) deleted: Option<u32>,
    pub(crate) path: &'a str,
}

/// Parse one `git diff --numstat` row while preserving callers' binary and
/// malformed-count behavior.
pub(crate) fn parse_numstat_line(line: &str) -> Option<NumstatLine<'_>> {
    if line.trim().is_empty() {
        return None;
    }

    let mut parts = line.split('\t');
    let added = parts.next()?;
    let deleted = parts.next()?;
    let path = parts.next()?;

    Some(NumstatLine {
        added: added.parse().ok(),
        deleted: deleted.parse().ok(),
        path,
    })
}

/// Parse git diff output to extract added line numbers per file
///
/// Parses unified diff format hunk headers like:
/// @@ -10,2 +15,5 @@
///
/// This means: old file line 10 (2 lines), new file line 15 (5 lines)
/// We extract the "new file" line numbers to know which lines were added.
///
/// Also returns the total number of deleted lines across all hunks so that
/// callers can estimate the cost of a deletion-heavy commit without a second
/// git invocation.
pub(crate) fn parse_diff_added_lines(
    diff_output: &str,
) -> Result<(HashMap<String, Vec<u32>>, usize), GitAiError> {
    let parsed = added_lines_with_warnings(diff_output);
    Ok((parsed.all_lines, parsed.total_deleted))
}

fn added_lines_with_warnings(diff: &str) -> ParsedDiffAddedLines {
    let parsed = parse_diff_added_lines_internal(diff);
    parsed.warnings.warn("added-lines");
    parsed
}

struct ParsedDiffAddedLines {
    warnings: HunkWarnings,
    all_lines: HashMap<String, Vec<u32>>,
    insertion_lines: HashMap<String, Vec<u32>>,
    total_deleted: usize,
}

struct ActiveDiffHunk {
    cursor: HunkCursor,
    is_pure_insertion: bool,
}

/// Parse git diff output to extract added line numbers per file
///
/// Parses unified diff format hunk headers like:
/// @@ -10,2 +15,5 @@
///
/// This means: old file line 10 (2 lines), new file line 15 (5 lines)
/// We extract the "new file" line numbers to know which lines were added.
///
/// Also counts the deleted lines across all hunks so that callers can
/// estimate the cost of a deletion-heavy commit without a second git
/// invocation.
fn parse_diff_added_lines_internal(diff_output: &str) -> ParsedDiffAddedLines {
    let mut result: HashMap<String, Vec<u32>> = HashMap::new();
    let mut insertion_lines: HashMap<String, Vec<u32>> = HashMap::new();
    let mut current_file: Option<String> = None;
    let mut current_hunk: Option<ActiveDiffHunk> = None;
    let mut total_deleted: usize = 0;
    let mut skip_file = false;
    let mut warnings = HunkWarnings::default();
    let mut old_header = None;

    for line in diff_output.lines() {
        if line.starts_with("diff --git ") {
            skip_file = false;
            old_header = None;
            current_file = None;
            current_hunk = None;
        } else if skip_file {
            continue;
        } else if current_hunk.is_none() && line.starts_with("--- ") {
            old_header = Some(line);
        } else if current_hunk.is_none()
            && let Some(path_opt) = parse_diff_path_from_header_line(line, "+++ ")
        {
            current_file = path_opt;
            current_hunk = None;
        } else if is_hunk_header(line) {
            let Some(header) = parse_hunk_header(line) else {
                let old_path = old_header
                    .and_then(|s| parse_diff_path_from_header_line(s, "--- "))
                    .flatten();
                warnings.reject(
                    current_file
                        .as_deref()
                        .or(old_path.as_deref())
                        .unwrap_or("<unknown>"),
                    line,
                );
                skip_file = true;
                continue;
            };
            // Deleted files still contribute to the count with +++ /dev/null.
            total_deleted += header.old_count as usize;
            current_hunk = Some(ActiveDiffHunk {
                cursor: header.cursor(),
                is_pure_insertion: header.old_count == 0,
            });
        } else if let Some(hunk) = current_hunk.as_mut() {
            let Some((_, new_line)) = hunk.cursor.take_line(line) else {
                skip_file = true;
                continue;
            };
            if line.starts_with('+')
                && let Some(file) = &current_file
            {
                result.entry(file.clone()).or_default().push(new_line);
                if hunk.is_pure_insertion {
                    insertion_lines
                        .entry(file.clone())
                        .or_default()
                        .push(new_line);
                }
            }
        }
    }

    // Sort and deduplicate line numbers for each file
    for lines in result.values_mut() {
        lines.sort_unstable();
        lines.dedup();
    }
    for lines in insertion_lines.values_mut() {
        lines.sort_unstable();
        lines.dedup();
    }

    ParsedDiffAddedLines {
        warnings,
        all_lines: result,
        insertion_lines,
        total_deleted,
    }
}

/// Parses the unified diff output to extract line numbers of added lines,
/// along with information about which are pure insertions (old_count=0).
///
/// Returns (all_added_lines, pure_insertion_lines)
#[allow(clippy::type_complexity)]
#[doc(hidden)]
pub fn parse_diff_added_lines_with_insertions(
    diff_output: &str,
) -> Result<(HashMap<String, Vec<u32>>, HashMap<String, Vec<u32>>), GitAiError> {
    let parsed = added_lines_with_warnings(diff_output);
    Ok((parsed.all_lines, parsed.insertion_lines))
}

/// The per-file added lines `Repository::diff_added_lines` would return for
/// `pathspecs`, read from the same diff taken without a pathspec, when the two
/// are byte-for-byte the same: git would get every pathspec as a literal path,
/// and each file the diff shows is unrenamed and named exactly by one of them.
/// Restricting to a set that holds every changed path then leaves rename
/// detection the same candidates, so it changes nothing. `None` otherwise.
pub(crate) fn added_lines_if_pathspecs_cover(
    full_diff: &str,
    pathspecs: &HashSet<String>,
) -> Option<HashMap<String, Vec<u32>>> {
    if pathspecs.is_empty()
        || pathspecs.len() > MAX_PATHSPEC_ARGS
        || has_non_ascii_pathspec(pathspecs)
        || pathspecs.iter().any(|path| path.starts_with(':'))
    {
        return None;
    }
    for line in full_diff.lines() {
        if line.starts_with("rename from ") || line.starts_with("copy from ") {
            return None;
        }
        let Some(pair) = line.strip_prefix("diff --git a/") else {
            continue;
        };
        let half = pair.len().checked_sub(3).filter(|n| n % 2 == 0)? / 2;
        let path = pair.get(..half)?;
        if pair.get(half..)? != format!(" b/{path}") || !pathspecs.contains(path) {
            return None;
        }
    }
    Some(added_lines_with_warnings(full_diff).all_lines)
}

/// Paths a diff result must be narrowed to after parsing, when the
/// pathspecs could not be passed to git directly.
struct PathspecPostFilter(Option<HashSet<String>>);

impl PathspecPostFilter {
    fn retain<V>(&self, result: &mut HashMap<String, V>) {
        if let Some(nfc_paths) = &self.0 {
            result.retain(|path, _| nfc_paths.contains(path));
        }
    }
}

/// Appends `pathspecs` to `args` when git can apply them directly. Returns
/// `None` for an empty set, which matches nothing.
///
/// Sets over the CLI threshold, or with any non-ASCII path, are filtered after
/// parsing instead, because NFC-normalised pathspecs may not match NFD entries
/// in git's index on macOS when core.precomposeunicode is false.
fn append_pathspecs(
    args: &mut Vec<String>,
    pathspecs: Option<&HashSet<String>>,
) -> Option<PathspecPostFilter> {
    let Some(paths) = pathspecs else {
        return Some(PathspecPostFilter(None));
    };
    if paths.is_empty() {
        return None;
    }
    if paths.len() > MAX_PATHSPEC_ARGS || has_non_ascii_pathspec(paths) {
        return Some(PathspecPostFilter(Some(
            paths.iter().map(|s| s.nfc().collect()).collect(),
        )));
    }
    args.push("--".to_string());
    args.extend(paths.iter().cloned());
    Some(PathspecPostFilter(None))
}

/// Returns true if any path in the set contains non-ASCII characters.
/// Used to decide whether git pathspecs need post-filtering instead of CLI args,
/// since NFC-normalised pathspecs may not match NFD entries in git's index.
fn has_non_ascii_pathspec(paths: &HashSet<String>) -> bool {
    paths.iter().any(|s| !s.is_ascii())
}

#[cfg(test)]
#[path = "diff_reuse_tests.rs"]
mod reuse_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_hunk_reports_deleted_and_present_paths() {
        let parsed = parse_diff_added_lines_internal(
            "--- a/gone\n+++ /dev/null\n@@ bad\n@@ ignored\ndiff --git a/f b/f\n+++ b/f\n@@ broken",
        );
        assert_eq!(parsed.warnings.paths, ["gone", "f"]);
        assert_eq!(parsed.warnings.first_header, "@@ bad");
    }

    #[test]
    fn hunk_overflow_stops_added_lines_until_the_next_file() {
        for body in ["+bad", " context"] {
            let patch = format!(
                "+++ b/f\n@@ -1,0 +4294967294 @@\n+last\n{body}\n@@ -2 +2 @@\n+tail\ndiff --git a/g b/g\n+++ b/g\n@@ -1 +1 @@\n+ok"
            );
            let parsed = parse_diff_added_lines_internal(&patch);
            assert_eq!(parsed.all_lines["f"], [u32::MAX - 1]);
            assert_eq!(parsed.insertion_lines["f"], [u32::MAX - 1]);
            assert_eq!(parsed.all_lines["g"], [1]);
        }
    }

    #[test]
    fn test_parse_git_version_standard() {
        // Standard git version format
        assert_eq!(parse_git_version("git version 2.39.3"), Some((2, 39, 3)));
        assert_eq!(parse_git_version("git version 2.23.0"), Some((2, 23, 0)));
        assert_eq!(parse_git_version("git version 1.8.5"), Some((1, 8, 5)));
    }

    #[test]
    fn test_parse_git_version_apple_git() {
        // macOS Apple Git format
        assert_eq!(
            parse_git_version("git version 2.39.3 (Apple Git-146)"),
            Some((2, 39, 3))
        );
    }

    #[test]
    fn test_parse_git_version_windows() {
        // Windows git format
        assert_eq!(
            parse_git_version("git version 2.42.0.windows.2"),
            Some((2, 42, 0))
        );
    }

    #[test]
    fn test_parse_git_version_no_patch() {
        // Version without patch number
        assert_eq!(parse_git_version("git version 2.39"), Some((2, 39, 0)));
    }

    #[test]
    fn test_parse_git_version_with_newline() {
        // Version string with trailing newline
        assert_eq!(parse_git_version("git version 2.39.3\n"), Some((2, 39, 3)));
    }

    #[test]
    fn test_parse_git_version_invalid() {
        // Invalid formats should return None
        assert_eq!(parse_git_version(""), None);
        assert_eq!(parse_git_version("not a version"), None);
        assert_eq!(parse_git_version("git version"), None);
        assert_eq!(parse_git_version("git version x.y.z"), None);
    }

    #[test]
    fn test_parse_numstat_line_preserves_binary_and_malformed_count_semantics() {
        assert_eq!(
            parse_numstat_line("12\t7\tsrc/lib.rs"),
            Some(NumstatLine {
                added: Some(12),
                deleted: Some(7),
                path: "src/lib.rs",
            })
        );
        assert_eq!(
            parse_numstat_line("-\t-\tassets/logo.png"),
            Some(NumstatLine {
                added: None,
                deleted: None,
                path: "assets/logo.png",
            })
        );
        assert_eq!(
            parse_numstat_line("not-a-number\t3\tbroken-added.rs"),
            Some(NumstatLine {
                added: None,
                deleted: Some(3),
                path: "broken-added.rs",
            })
        );
        assert_eq!(parse_numstat_line("\t\t"), None);
        assert_eq!(parse_numstat_line("1\t2"), None);
    }
}
