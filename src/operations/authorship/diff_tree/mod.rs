use std::collections::{HashMap, HashSet};

use crate::clients::git_cli::{exec_git_stdin, exec_git_stdin_streaming};
use crate::error::GitAiError;
use crate::model::hunk_shift::{HunkCursor, HunkWarnings, is_hunk_header, parse_hunk_header};
use crate::operations::authorship::diff_base::empty_tree_for;
use crate::operations::git::oid::is_full_oid;
use crate::operations::git::path_format::{parse_diff_path_from_header_line, unquote_path};
use crate::operations::git::repository::Repository;

#[cfg(test)]
mod tests;

const DIFF_TREE_STREAM_CHUNK_SIZE: usize = 50;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct DiffTreeResult {
    pub hunks_by_file: HashMap<String, Vec<crate::model::hunk_shift::DiffHunk>>,
    pub truncated_files: HashSet<String>,
    pub(crate) warnings: Option<Box<HunkWarnings>>,
    pub added_lines_by_file: HashMap<String, Vec<u32>>,
    pub renames: Vec<(String, String)>,
}

pub(super) fn unique_pair_shas(pairs: &[(String, String)]) -> Vec<String> {
    let mut unique_shas = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (src, dst) in pairs {
        if seen.insert(src.clone()) {
            unique_shas.push(src.clone());
        }
        if seen.insert(dst.clone()) {
            unique_shas.push(dst.clone());
        }
    }
    unique_shas
}

pub(super) fn resolve_tree_shas(
    repo: &Repository,
    unique_shas: &[String],
) -> Result<HashMap<String, String>, GitAiError> {
    let mut sha_to_tree = HashMap::new();
    let mut shas_to_resolve = Vec::new();
    // "initial" (no parent) maps to the empty tree of the repository's object
    // format, which the real commit ids in the batch reveal.
    let format_sample = unique_shas.iter().find(|sha| *sha != "initial");
    let empty_tree = empty_tree_for(format_sample.map_or("", String::as_str));

    for sha in unique_shas {
        if sha == "initial" {
            sha_to_tree.insert(sha.clone(), empty_tree.to_string());
        } else {
            shas_to_resolve.push(sha.clone());
        }
    }

    if shas_to_resolve.is_empty() {
        return Ok(sha_to_tree);
    }

    let mut args = repo.global_args_for_exec();
    args.extend([
        "cat-file".to_string(),
        "--batch-check=%(objectname) %(objecttype)".to_string(),
    ]);
    let input = shas_to_resolve
        .iter()
        .map(|sha| format!("{sha}^{{tree}}\n"))
        .collect::<String>();
    let output = exec_git_stdin(&args, input.as_bytes())?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let trees = stdout.lines().collect::<Vec<_>>();
    if trees.len() != shas_to_resolve.len() {
        return Err(invalid_tree_response(format!(
            "expected {} trees, received {}",
            shas_to_resolve.len(),
            trees.len()
        )));
    }
    for (commit, line) in shas_to_resolve.into_iter().zip(trees) {
        let mut fields = line.split_whitespace();
        let tree = fields.next().filter(|oid| is_full_oid(oid));
        if fields.next() != Some("tree") || fields.next().is_some() || tree.is_none() {
            return Err(invalid_tree_response(format!(
                "missing tree for commit {commit}"
            )));
        }
        sha_to_tree.insert(commit, tree.unwrap().to_string());
    }

    Ok(sha_to_tree)
}

fn invalid_tree_response(message: String) -> GitAiError {
    crate::model::repository::error::PersistenceError::Io {
        operation: "resolve rewrite trees",
        path: String::new(),
        kind: std::io::ErrorKind::InvalidData,
        message,
    }
    .into()
}

fn tree_for_commit<'a>(
    sha_to_tree: &'a HashMap<String, String>,
    sha: &str,
) -> Result<&'a str, GitAiError> {
    sha_to_tree
        .get(sha)
        .map(String::as_str)
        .ok_or_else(|| invalid_tree_response(format!("missing tree for commit {sha}")))
}

fn build_diff_tree_stdin(
    pairs: &[(String, String)],
    sha_to_tree: &HashMap<String, String>,
) -> Result<String, GitAiError> {
    let mut stdin_data = String::new();
    for (src, dst) in pairs {
        let src_tree = tree_for_commit(sha_to_tree, src)?;
        let dst_tree = tree_for_commit(sha_to_tree, dst)?;
        stdin_data.push_str(src_tree);
        stdin_data.push(' ');
        stdin_data.push_str(dst_tree);
        stdin_data.push('\n');
    }
    Ok(stdin_data)
}

fn build_diff_tree_stdin_args(repo: &Repository) -> Vec<String> {
    // Single git diff-tree --stdin call.
    //
    // We intentionally use the General profile (no PatchParse prefix forcing)
    // here: `diff-tree` is plumbing and -- unlike the `git diff` porcelain --
    // ignores the user's diff.{noprefix,mnemonicPrefix,srcPrefix,dstPrefix},
    // diff.external, and per-path textconv attributes. It always emits raw
    // content with default `a/`..`b/` prefixes, which is exactly what
    // parse_diff_tree_output expects. (Contrast diff_added_lines
    // in repository.rs, which DOES run `git diff` and therefore must force
    // InternalGitProfile::PatchParse.)
    let mut args = repo.global_args_for_exec();
    args.extend([
        "diff-tree".to_string(),
        "--stdin".to_string(),
        "-p".to_string(),
        "-U0".to_string(),
        "-M".to_string(),
        "--no-color".to_string(),
        "-r".to_string(),
    ]);
    args
}

fn compute_diff_tree_stdin(
    repo: &Repository,
    stdin_data: String,
    pair_count: usize,
) -> Result<Vec<DiffTreeResult>, GitAiError> {
    // Stream the output line-by-line into the parser instead of buffering it:
    // after a rebase across a large trunk delta, every pair's root-tree diff
    // contains that whole delta, so the batched output is
    // (trunk delta bytes) x (pair count) and buffering it has driven the
    // daemon to multi-GB RSS. The parsed hunk/line structures are a small
    // fraction of the raw patch text.
    let args = build_diff_tree_stdin_args(repo);
    let mut parser = BatchedDiffTreeParser::new(pair_count);
    exec_git_stdin_streaming(&args, stdin_data.as_bytes(), |line| parser.feed_line(line))?;
    let results = parser.finish();
    warn_on_rejected_headers(&results);
    Ok(results)
}

/// Batch-compute diff-trees for multiple commit pairs in a single git process.
/// Resolves commits to tree SHAs, then pipes all pairs into `git diff-tree --stdin`.
pub(crate) fn compute_diff_trees_batch(
    repo: &Repository,
    pairs: &[(String, String)],
) -> Result<Vec<DiffTreeResult>, GitAiError> {
    if pairs.is_empty() {
        return Ok(Vec::new());
    }

    let unique_shas = unique_pair_shas(pairs);
    let sha_to_tree = resolve_tree_shas(repo, &unique_shas)?;
    let stdin_data = build_diff_tree_stdin(pairs, &sha_to_tree)?;
    compute_diff_tree_stdin(repo, stdin_data, pairs.len())
}

/// Compute all diff-tree pairs in one Git process while releasing parsed
/// results in bounded chunks. The callback runs inline with stdout reads, so
/// pausing to apply a chunk naturally back-pressures the child process.
pub(super) fn compute_diff_trees_streaming(
    repo: &Repository,
    pairs: &[(String, String)],
    mut apply_chunk: impl FnMut(Vec<DiffTreeResult>),
) -> Result<(), GitAiError> {
    if pairs.is_empty() {
        return Ok(());
    }

    let unique_shas = unique_pair_shas(pairs);
    let sha_to_tree = resolve_tree_shas(repo, &unique_shas)?;
    let stdin_data = build_diff_tree_stdin(pairs, &sha_to_tree)?;
    let args = build_diff_tree_stdin_args(repo);
    let mut parser = BatchedDiffTreeParser::new(pairs.len());

    exec_git_stdin_streaming(&args, stdin_data.as_bytes(), |line| {
        parser.feed_line(line);
        if parser.completed_count() >= DIFF_TREE_STREAM_CHUNK_SIZE {
            let chunk = parser.take_completed();
            warn_on_rejected_headers(&chunk);
            apply_chunk(chunk);
        }
    })?;

    let tail = parser.take_all();
    if !tail.is_empty() {
        warn_on_rejected_headers(&tail);
        apply_chunk(tail);
    }
    Ok(())
}

fn warn_on_rejected_headers(results: &[DiffTreeResult]) {
    for diff in results {
        if let Some(warnings) = &diff.warnings {
            warnings.warn("diff-tree");
        }
    }
}

/// Incremental parser for the output of `git diff-tree --stdin`, which
/// produces one patch per tree pair, each preceded by a "tree1 tree2"
/// separator line. Results are positional: the Nth separator starts the Nth
/// pair's patch. Fed one line at a time so callers can stream arbitrarily
/// large diff output without holding the raw patch text in memory.
struct BatchedDiffTreeParser {
    expected_pairs: usize,
    results: Vec<DiffTreeResult>,
    current: DiffTreeChunkParser,
    seen_first_header: bool,
}

impl BatchedDiffTreeParser {
    fn new(expected_pairs: usize) -> Self {
        Self {
            expected_pairs,
            results: Vec::with_capacity(expected_pairs.min(DIFF_TREE_STREAM_CHUNK_SIZE)),
            current: DiffTreeChunkParser::default(),
            seen_first_header: false,
        }
    }

    fn feed_line(&mut self, line: &str) {
        // Separator lines are exactly "tree_sha1 tree_sha2" (two OIDs separated by a space)
        if is_tree_pair_separator(line) {
            if self.seen_first_header {
                let chunk = std::mem::take(&mut self.current);
                self.results.push(chunk.finish());
            }
            self.seen_first_header = true;
        } else if self.seen_first_header {
            self.current.feed_line(line);
        }
    }

    fn completed_count(&self) -> usize {
        self.results.len()
    }

    fn take_completed(&mut self) -> Vec<DiffTreeResult> {
        let completed = std::mem::take(&mut self.results);
        self.expected_pairs = self.expected_pairs.saturating_sub(completed.len());
        self.results = Vec::with_capacity(self.expected_pairs.min(DIFF_TREE_STREAM_CHUNK_SIZE));
        completed
    }

    fn take_all(&mut self) -> Vec<DiffTreeResult> {
        if self.seen_first_header {
            let current = std::mem::take(&mut self.current);
            self.results.push(current.finish());
            self.seen_first_header = false;
        }

        let mut remaining = std::mem::take(&mut self.results);
        while remaining.len() < self.expected_pairs {
            remaining.push(DiffTreeResult::default());
        }
        self.expected_pairs = 0;
        remaining
    }

    fn finish(mut self) -> Vec<DiffTreeResult> {
        self.take_all()
    }
}

/// Parse the output of `git diff-tree --stdin` provided as a single string.
/// Thin wrapper over `BatchedDiffTreeParser` (which the streaming path feeds
/// directly).
#[cfg(test)]
fn parse_batched_diff_tree_output(output: &str, expected_pairs: usize) -> Vec<DiffTreeResult> {
    let mut parser = BatchedDiffTreeParser::new(expected_pairs);
    for line in output.lines() {
        parser.feed_line(line);
    }
    parser.finish()
}

fn is_tree_pair_separator(line: &str) -> bool {
    // "tree1 tree2" — two git OIDs separated by a single space. Validate both
    // halves structurally via is_full_oid so this accepts both the 81-byte
    // SHA-1 separator and the 129-byte SHA-256 separator (rather than a
    // hard-coded length).
    let Some((old, new)) = line.split_once(' ') else {
        return false;
    };
    is_full_oid(old) && is_full_oid(new)
}

/// Incremental parser for a single tree pair's diff-tree patch.
#[derive(Default)]
struct DiffTreeChunkParser {
    result: DiffTreeResult,
    current_file: Option<String>,
    skip_file: bool,
    current_rename_from: Option<String>,
    cursor: Option<HunkCursor>,
}

impl DiffTreeChunkParser {
    fn feed_line(&mut self, line: &str) {
        if line.starts_with("diff --git ") {
            self.skip_file = false;
            self.current_file = None;
            self.current_rename_from = None;
            self.cursor = None;
            return;
        }
        if self.skip_file {
            return;
        }
        if let Some(from_path) = line.strip_prefix("rename from ") {
            self.current_rename_from = Some(unquote_path(from_path));
            self.cursor = None;
        } else if let Some(to_path) = line.strip_prefix("rename to ") {
            if let Some(from_path) = self.current_rename_from.take() {
                self.result.renames.push((from_path, unquote_path(to_path)));
            }
        } else if self.cursor.is_none()
            && let Some(Some(path)) = parse_diff_path_from_header_line(line, "--- ")
                .or_else(|| parse_diff_path_from_header_line(line, "+++ "))
        {
            // `+++ b/new` follows `--- a/old`, so the new path wins; a deleted
            // file (`+++ /dev/null`) keeps its old path.
            self.current_file = Some(path);
        } else if is_hunk_header(line)
            && let Some(ref file) = self.current_file
        {
            let Some(hunk) = parse_hunk_header(line) else {
                self.result
                    .warnings
                    .get_or_insert_with(Default::default)
                    .reject(file, line);
                self.result.truncated_files.insert(file.clone());
                self.skip_file = true;
                return;
            };
            self.cursor = Some(hunk.cursor());
            self.result
                .hunks_by_file
                .entry(file.clone())
                .or_default()
                .push(hunk);
        } else if let Some(cursor) = self.cursor.as_mut()
            && let Some(file) = &self.current_file
        {
            let Some((_, new_line)) = cursor.take_line(line) else {
                self.result.truncated_files.insert(file.clone());
                self.skip_file = true;
                return;
            };
            if line.starts_with('+') {
                self.result
                    .added_lines_by_file
                    .entry(file.clone())
                    .or_default()
                    .push(new_line);
            }
        }
    }

    fn finish(mut self) -> DiffTreeResult {
        for lines in self.result.added_lines_by_file.values_mut() {
            lines.sort_unstable();
            lines.dedup();
        }

        self.result
    }
}

#[cfg(test)]
fn parse_diff_tree_output(output: &str) -> DiffTreeResult {
    let mut parser = DiffTreeChunkParser::default();
    for line in output.lines() {
        parser.feed_line(line);
    }
    parser.finish()
}
