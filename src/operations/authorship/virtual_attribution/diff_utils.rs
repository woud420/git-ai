use super::carryover_merge::diff_hunks_between_contents;
use super::carryover_snapshot::CarryoverFile;
use crate::error::GitAiError;
use crate::model::authorship_log::LineRange;
use crate::operations::authorship::diff_base::empty_tree_for;
use crate::operations::git::path_format::unescape_git_path;
use crate::operations::git::repository::{Repository, batch_read_paths_at_treeishes};
use std::collections::{HashMap, HashSet};

/// Helper function to collect committed line ranges from git diff
pub(super) fn collect_committed_hunks(
    repo: &Repository,
    parent_sha: &str,
    commit_sha: &str,
    pathspecs: Option<&HashSet<String>>,
) -> Result<HashMap<String, Vec<LineRange>>, GitAiError> {
    // Initial commit: diff against the empty tree.
    let from = match parent_sha {
        "initial" => empty_tree_for(commit_sha),
        parent => parent,
    };
    let added_lines = repo.diff_added_lines(from, commit_sha, pathspecs)?;
    Ok(committed_hunks_from_added_lines(added_lines))
}

/// Line ranges per file from added line numbers, leaving out files with none.
pub(crate) fn committed_hunks_from_added_lines(
    added_lines: HashMap<String, Vec<u32>>,
) -> HashMap<String, Vec<LineRange>> {
    added_lines
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(file_path, lines)| (file_path, LineRange::compress_lines(&lines)))
        .collect()
}

/// Detect file renames between parent and commit. Returns a map of old_path → new_path.
pub(super) fn detect_renames_in_commit(
    repo: &Repository,
    parent_sha: &str,
    commit_sha: &str,
) -> Result<HashMap<String, String>, GitAiError> {
    use crate::clients::git_cli::exec_git_allow_nonzero;

    let mut args = repo.global_args_for_exec();
    args.extend([
        "diff-tree".to_string(),
        "-r".to_string(),
        "-M".to_string(),
        "--diff-filter=R".to_string(),
        parent_sha.to_string(),
        commit_sha.to_string(),
    ]);
    let output = exec_git_allow_nonzero(&args)?;
    let mut renames = HashMap::new();
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            // Format: :old_mode new_mode old_hash new_hash Rxx\told_path\tnew_path
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() == 3 {
                renames.insert(unescape_git_path(parts[1]), unescape_git_path(parts[2]));
            }
        }
    }
    Ok(renames)
}

/// Helper function to collect unstaged line ranges (lines in working directory but not in commit)
/// Returns (unstaged_hunks, pure_insertion_hunks)
/// pure_insertion_hunks contains lines that were purely inserted (old_count=0), not modifications
#[allow(clippy::type_complexity)]
pub(super) fn collect_unstaged_hunks(
    repo: &Repository,
    commit_sha: &str,
    pathspecs: Option<&HashSet<String>>,
) -> Result<
    (
        HashMap<String, Vec<LineRange>>,
        HashMap<String, Vec<LineRange>>,
    ),
    GitAiError,
> {
    let mut unstaged_hunks: HashMap<String, Vec<LineRange>> = HashMap::new();
    let mut pure_insertion_hunks: HashMap<String, Vec<LineRange>> = HashMap::new();

    // Use git diff to get added lines in working directory vs commit, with insertion tracking
    let (added_lines, insertion_lines) =
        repo.diff_workdir_added_lines_with_insertions(commit_sha, pathspecs)?;

    for (file_path, lines) in added_lines {
        if !lines.is_empty() {
            unstaged_hunks.insert(file_path, LineRange::compress_lines(&lines));
        }
    }

    for (file_path, lines) in insertion_lines {
        if !lines.is_empty() {
            pure_insertion_hunks.insert(file_path, LineRange::compress_lines(&lines));
        }
    }

    // Check for untracked files in pathspecs that git diff didn't find
    // These are files that exist in the working directory but aren't tracked by git
    if let Some(paths) = pathspecs
        && let Ok(workdir) = repo.workdir()
    {
        // Skip files we already found in git diff
        let candidates: Vec<&String> = paths
            .iter()
            .filter(|pathspec| !unstaged_hunks.contains_key(*pathspec))
            .collect();
        let committed = files_in_commit(repo, commit_sha, &candidates)?;

        for pathspec in candidates {
            // Check if file exists in the commit - if it does, it's tracked and git diff should handle it
            // Only process truly untracked files (files that don't exist in the commit tree)
            if committed.contains(pathspec) {
                continue;
            }

            // Check if file exists in working directory
            let file_path = workdir.join(pathspec);
            if file_path.exists() && file_path.is_file() {
                // Try to read the file
                if let Ok(content) = std::fs::read_to_string(&file_path) {
                    // Count the lines - all lines are "unstaged" since the file is untracked
                    let line_count = content.lines().count() as u32;
                    if line_count > 0 {
                        // Create a range covering all lines (1-indexed)
                        let range = vec![LineRange::Range(1, line_count)];
                        unstaged_hunks.insert(pathspec.clone(), range.clone());
                        // Untracked files are pure insertions (the entire file is new)
                        pure_insertion_hunks.insert(pathspec.clone(), range);
                    }
                }
            }
        }
    }

    Ok((unstaged_hunks, pure_insertion_hunks))
}

/// The subset of `paths` that are files in `commit_sha`'s tree, from one
/// batched read instead of a tree lookup per path. The caller's path may be
/// NFC or NFD while the tree stores the opposite form, so both normalisations
/// are tried.
fn files_in_commit<'a>(
    repo: &Repository,
    commit_sha: &str,
    paths: &[&'a String],
) -> Result<HashSet<&'a String>, GitAiError> {
    use unicode_normalization::UnicodeNormalization;

    let spellings = |path: &str| -> Vec<(String, String)> {
        let mut spellings = vec![path.to_string()];
        if !path.is_ascii() {
            spellings.extend([path.nfc().collect::<String>(), path.nfd().collect()]);
        }
        spellings
            .into_iter()
            .map(|spelling| (commit_sha.to_string(), spelling))
            .collect()
    };

    let requests: Vec<(String, String)> = paths.iter().flat_map(|path| spellings(path)).collect();
    let found = batch_read_paths_at_treeishes(repo, &requests)?;
    Ok(paths
        .iter()
        .copied()
        .filter(|path| {
            spellings(path)
                .iter()
                .any(|request| found.contains_key(request))
        })
        .collect())
}

#[allow(clippy::type_complexity)]
pub(super) fn collect_unstaged_hunks_from_snapshot(
    snapshot: &HashMap<String, CarryoverFile>,
) -> (
    HashMap<String, Vec<LineRange>>,
    HashMap<String, Vec<LineRange>>,
) {
    let mut unstaged_hunks: HashMap<String, Vec<LineRange>> = HashMap::new();
    let mut pure_insertion_hunks: HashMap<String, Vec<LineRange>> = HashMap::new();

    for (file_path, file) in snapshot {
        let mut all_added_lines = Vec::new();
        let mut pure_insertion_lines = Vec::new();
        for hunk in diff_hunks_between_contents(&file.committed, &file.reconciled) {
            let added_lines = hunk.new_start..hunk.new_start + hunk.new_count;
            if hunk.old_count == 0 {
                pure_insertion_lines.extend(added_lines.clone());
            }
            all_added_lines.extend(added_lines);
        }

        if !all_added_lines.is_empty() {
            unstaged_hunks.insert(
                file_path.clone(),
                LineRange::compress_lines(&all_added_lines),
            );
        }
        if !pure_insertion_lines.is_empty() {
            pure_insertion_hunks.insert(
                file_path.clone(),
                LineRange::compress_lines(&pure_insertion_lines),
            );
        }
    }

    (unstaged_hunks, pure_insertion_hunks)
}

/// Batch-read the content of many `(treeish, path)` pairs in a CONSTANT number
/// of git spawns (one `cat-file --batch-check` + one `cat-file --batch`),
/// regardless of how many files. Missing paths map to an empty string (the same
/// degradation `get_file_content_at_commit` produces for an absent path).
pub(super) fn batch_file_contents(
    repo: &Repository,
    requests: &[(String, String)],
) -> Result<HashMap<(String, String), String>, GitAiError> {
    if requests.is_empty() {
        return Ok(HashMap::new());
    }
    let mut map = batch_read_paths_at_treeishes(repo, requests)?;
    // Ensure every requested pair has an entry (absent paths → "").
    for req in requests {
        map.entry(req.clone()).or_default();
    }
    Ok(map)
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::operations::git::test_utils::TmpRepo;

    /// A checkpointed path that `git diff` does not report is untracked only
    /// if HEAD lacks it. A file named with a newline must not make the lookup
    /// fail and turn its unchanged, committed neighbours into untracked files.
    #[test]
    fn committed_file_named_with_a_newline_does_not_make_its_batch_untracked() {
        let tmp = TmpRepo::new().unwrap();
        tmp.write_file("new\nline.txt", "one\ntwo\n", false)
            .unwrap();
        tmp.write_file("plain.txt", "plain\n", false).unwrap();
        let commit = tmp.commit_all("base").unwrap();
        tmp.write_file("untracked.txt", "new\n", false).unwrap();
        let paths = ["new\nline.txt", "plain.txt", "untracked.txt"].map(String::from);

        let (unstaged, insertions) =
            collect_unstaged_hunks(tmp.gitai_repo(), &commit, Some(&HashSet::from(paths))).unwrap();

        let untracked =
            HashMap::from([("untracked.txt".to_string(), vec![LineRange::Range(1, 1)])]);
        assert_eq!(unstaged, untracked);
        assert_eq!(insertions, untracked);
    }

    #[test]
    fn renamed_paths_keep_their_exact_names() {
        let tmp = TmpRepo::new().unwrap();
        tmp.write_file("old ", "one\ntwo\n", false).unwrap();
        tmp.write_file("plain", "three\nfour\n", false).unwrap();
        let parent = tmp.commit_all("base").unwrap();
        tmp.git_command(&["mv", "old ", "quoted\t"]).unwrap();
        tmp.git_command(&["mv", "plain", "new "]).unwrap();
        let commit = tmp.commit_all("rename").unwrap();

        let renames = detect_renames_in_commit(tmp.gitai_repo(), &parent, &commit).unwrap();

        let expected = [("old ", "quoted\t"), ("plain", "new ")]
            .map(|(old, new)| (old.to_string(), new.to_string()));
        assert_eq!(renames, HashMap::from(expected));
    }
}
