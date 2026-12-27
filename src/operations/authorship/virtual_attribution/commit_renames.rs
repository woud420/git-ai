//! Follows files that Git reports as renamed in the commit being finalized, so
//! evidence checkpointed under an old path describes the file at its new path.

use super::carryover_merge::diff_hunks_between_contents;
use super::diff_utils::{batch_file_contents, detect_renames_in_commit};
use super::types::VirtualAttributions;
use crate::error::GitAiError;
use crate::model::attribution_tracker::{
    LineAttribution, attributions_to_line_attributions, line_attributions_to_attributions,
};
use crate::model::authorship_log::LineRange;
use crate::model::hunk_shift::{DiffHunk, apply_hunk_shifts_to_line_attributions};
use crate::model::working_log::{Checkpoint, WorkingLogEntry};
use crate::operations::authorship::diff_base::is_empty_tree;
use crate::operations::authorship::diff_tree::DiffTreeResult;
use crate::operations::git::repo_storage::LoadedWorkingLog;
use crate::operations::git::repository::Repository;
use std::collections::{HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

struct Rename {
    source: String,
    destination: String,
}

/// The renames Git detected in one commit, keyed by NFC destination. Git never
/// reports a path as both the source and the destination of a rename.
#[derive(Default)]
pub(crate) struct CommitRenames(HashMap<String, Rename>);

/// Everything the working log recorded for a commit, re-keyed as one unit.
pub(crate) struct PendingEvidence<'a, 'log> {
    pub loaded: &'a mut LoadedWorkingLog<'log>,
    pub attributions: &'a mut VirtualAttributions,
    pub observed: &'a mut HashMap<String, String>,
    pub pathspecs: &'a mut HashSet<String>,
}

impl CommitRenames {
    /// Uses the caller's parent→commit diff when there is one, otherwise a
    /// single `git diff-tree`. A failed detection only loses the renames; it
    /// must not lose the whole note.
    pub(crate) fn detect(
        repo: &Repository,
        diff_base: &str,
        commit_sha: &str,
        precomputed: Option<&DiffTreeResult>,
    ) -> Self {
        let pairs: Vec<(String, String)> = match precomputed {
            Some(diff) => diff.renames.clone(),
            None if diff_base == "initial" || is_empty_tree(diff_base) => Vec::new(),
            None => detect_renames_in_commit(repo, diff_base, commit_sha)
                .unwrap_or_default()
                .into_iter()
                .collect(),
        };
        Self(
            pairs
                .into_iter()
                .map(|(source, destination)| {
                    let rename = Rename {
                        source,
                        destination,
                    };
                    (nfc(&rename.destination), rename)
                })
                .collect(),
        )
    }

    /// Where the file now at `path` lives in the commit the renames start from.
    pub(crate) fn parent_path<'a>(&'a self, path: &'a str) -> &'a str {
        self.0
            .get(&nfc(path))
            .map_or(path, |rename| rename.source.as_str())
    }

    /// Gives each old path that `snapshot` has no content for the content it
    /// had in `base`, which is what `base`'s own claims describe.
    pub(crate) fn restore_moved_sources(
        &self,
        repo: &Repository,
        base: &str,
        snapshot: &mut HashMap<String, String>,
    ) -> Result<(), GitAiError> {
        let missing: Vec<(String, String)> = self
            .0
            .values()
            .filter(|rename| snapshot.get(&rename.source).is_none_or(String::is_empty))
            .map(|rename| (base.to_string(), rename.source.clone()))
            .collect();
        let contents = batch_file_contents(repo, &missing)?;
        snapshot.extend(
            contents
                .into_iter()
                .map(|((_, source), content)| (source, content)),
        );
        Ok(())
    }

    /// A post-edit checkpoint can cover the entire destination and record a
    /// deletion at the source. The last source snapshot *before* that claim
    /// tells us which lines were already there, even when none had an author.
    fn prior_sources<'a>(
        &self,
        checkpoints: &'a [Checkpoint],
        recency: &CheckpointRecency,
        observed: &HashMap<String, String>,
    ) -> HashMap<String, &'a WorkingLogEntry> {
        let cutoff: HashMap<_, _> = self
            .0
            .iter()
            .filter_map(|(destination, rename)| {
                let source = nfc(&rename.source);
                let claim = *recency.claimed.get(destination)?;
                // A later reuse of the source name is not part of this move.
                (recency.seen.get(&source)? <= &claim).then_some((source, claim))
            })
            .collect();
        let mut prior = HashMap::new();
        if cutoff.is_empty() {
            return prior;
        }
        for (index, checkpoint) in checkpoints.iter().enumerate() {
            for entry in &checkpoint.entries {
                let path = nfc(&entry.file);
                if cutoff.get(&path).is_some_and(|claim| index < *claim) {
                    // A later edit at the destination can put the source deletion
                    // before the last claim. Keep the snapshot before that deletion.
                    if recency.seen.get(&path) == Some(&index)
                        && observed.get(&entry.file).is_some_and(String::is_empty)
                    {
                        continue;
                    }
                    prior.insert(path, entry);
                }
            }
        }
        prior
    }

    /// Re-keys evidence recorded under a renamed file's old path to its new
    /// path, as if its checkpoints had been taken there.
    ///
    /// Evidence that does not describe the committed file stays where it is:
    /// the old name may have been reused for something else.
    pub(crate) fn follow(
        &self,
        repo: &Repository,
        commit_sha: &str,
        evidence: PendingEvidence<'_, '_>,
    ) -> Result<MovedLines, GitAiError> {
        let PendingEvidence {
            loaded,
            attributions: pending,
            observed,
            pathspecs,
        } = evidence;
        let mut moved = MovedLines::default();
        if self.0.is_empty() {
            return Ok(moved);
        }
        let LoadedWorkingLog {
            log,
            initial,
            checkpoints,
        } = loaded;
        let recency = CheckpointRecency::new(checkpoints);
        let prior = self.prior_sources(checkpoints, &recency, observed);
        // Working-log and Git spellings of one path can differ in normalisation.
        let recorded: HashMap<String, String> = observed
            .keys()
            .chain(pending.attributions.keys())
            .map(|path| (nfc(path), path.clone()))
            .collect();
        let candidates: Vec<(&Rename, &String)> = self
            .0
            .values()
            .filter_map(|rename| Some((rename, recorded.get(&nfc(&rename.source))?)))
            .filter(|(_, source)| {
                pending.attributions.contains_key(*source) || prior.contains_key(&nfc(source))
            })
            .collect();
        let requests: Vec<(String, String)> = candidates
            .iter()
            .map(|(rename, _)| (commit_sha.to_string(), rename.destination.clone()))
            .collect();
        let committed = batch_file_contents(repo, &requests)?;

        let mut new_paths: HashMap<String, String> = HashMap::new();
        let mut overwritten: HashSet<String> = HashSet::new();
        for ((rename, source), request) in candidates.into_iter().zip(&requests) {
            let committed_content = &committed[request];
            let source_key = nfc(source);
            let (source_content, source_lines) = if let Some(entry) = prior.get(&source_key) {
                // Read only the persisted checkpoint blob, never the live path.
                let content = match observed.get(source) {
                    Some(content) if !content.is_empty() => content.clone(),
                    _ => log.get_file_version(&entry.blob_sha)?,
                };
                let lines = if entry.line_attributions.is_empty() {
                    attributions_to_line_attributions(&entry.attributions, &content)
                } else {
                    entry.line_attributions.clone()
                };
                (content, lines)
            } else if let (Some(content), Some((_, lines))) = (
                pending.file_contents.get(source),
                pending.attributions.get(source),
            ) {
                (content.clone(), lines.clone())
            } else {
                continue;
            };
            if !share_most_lines(&source_content, committed_content) {
                continue;
            }
            pending.attributions.remove(source);
            pending.file_contents.remove(source);
            // A deletion checkpoint leaves the old path empty; its claims still
            // describe the content that moved.
            let source_observed = observed
                .remove(source)
                .filter(|content| !content.is_empty())
                .unwrap_or_else(|| source_content.clone());

            let destination_key = nfc(&rename.destination);
            let destination = recorded
                .get(&destination_key)
                .unwrap_or(&rename.destination)
                .clone();
            // Claims match the content of the checkpoint that made them, which
            // a later claimless checkpoint can leave behind.
            let edited_after_move = pending
                .file_contents
                .get(&destination)
                .or_else(|| observed.get(&destination))
                .filter(|_| recency.destination_is_newer(&source_key, &destination_key))
                .filter(|content| share_most_lines(content, committed_content))
                .cloned();
            let source_is_committed =
                !recency.claimed.contains_key(&source_key) && !initial.files.contains_key(source);
            let (content, lines) = if let Some(content) = edited_after_move {
                let claims = pending
                    .attributions
                    .get(&destination)
                    .map_or(&[][..], |(_, lines)| lines);
                if prior.contains_key(&source_key) {
                    moved.0.insert(
                        destination_key,
                        diff_hunks_between_contents(&source_content, committed_content),
                    );
                }
                let lines = continue_claims(&source_content, &source_lines, &content, claims);
                (content, lines)
            } else if source_is_committed {
                // Nothing is pending on either path: the claims come from the
                // commit being amended, and cover only lines that survived.
                overwritten.insert(destination_key);
                observed.insert(destination.clone(), committed_content.clone());
                let lines = continue_claims(&source_content, &source_lines, committed_content, &[]);
                (committed_content.clone(), lines)
            } else {
                overwritten.insert(destination_key);
                observed.insert(destination.clone(), source_observed);
                (source_content, source_lines)
            };
            let chars = line_attributions_to_attributions(&lines, &content, 0);
            pending
                .attributions
                .insert(destination.clone(), (chars, lines));
            pending.file_contents.insert(destination.clone(), content);

            move_key(&mut initial.files, source, &destination);
            move_key(&mut initial.file_blobs, source, &destination);
            pathspecs.insert(destination.clone());
            new_paths.insert(source_key, destination);
        }

        for checkpoint in checkpoints {
            checkpoint.entries.retain_mut(|entry| {
                let path = nfc(&entry.file);
                if let Some(destination) = new_paths.get(&path) {
                    entry.file = destination.clone();
                }
                !overwritten.contains(&path)
            });
        }
        Ok(moved)
    }
}

/// Later shell and adjacency recovery must not claim lines that were
/// already in the checkpoint before the move. Keep normal recovery for
/// committed lines that actually changed after that boundary.
#[derive(Default)]
pub(crate) struct MovedLines(HashMap<String, Vec<DiffHunk>>);

impl MovedLines {
    pub(crate) fn restrict_recovery(self, hunks: &mut HashMap<String, Vec<LineRange>>) {
        if self.0.is_empty() {
            return;
        }
        for (path, changes) in self.0 {
            let Some(ranges) = hunks.get_mut(&path) else {
                continue;
            };
            restrict_recovery_to_changes(ranges, changes);
        }
        hunks.retain(|_, ranges| !ranges.is_empty());
    }
}

pub(crate) fn restrict_recovery_to_changes(ranges: &mut Vec<LineRange>, changes: Vec<DiffHunk>) {
    let new_lines: HashSet<_> = changes
        .into_iter()
        .flat_map(|h| h.new_start..h.new_start.saturating_add(h.new_count))
        .collect();
    let changed: Vec<_> = ranges
        .iter()
        .flat_map(LineRange::expand)
        .filter(|line| new_lines.contains(line))
        .collect();
    *ranges = LineRange::compress_lines(&changed);
}

/// The last checkpoint that saw each path, and the last that made claims on it.
struct CheckpointRecency {
    seen: HashMap<String, usize>,
    claimed: HashMap<String, usize>,
}

impl CheckpointRecency {
    fn new(checkpoints: &[Checkpoint]) -> Self {
        let mut seen = HashMap::new();
        let mut claimed = HashMap::new();
        for (index, checkpoint) in checkpoints.iter().enumerate() {
            for entry in &checkpoint.entries {
                let path = nfc(&entry.file);
                if has_claims(entry) {
                    claimed.insert(path.clone(), index);
                }
                seen.insert(path, index);
            }
        }
        Self { seen, claimed }
    }

    /// Evidence at the destination counts only if it was recorded after the
    /// last claim at the source. Anything older was overwritten by the move.
    fn destination_is_newer(&self, source: &str, destination: &str) -> bool {
        self.seen.get(destination) > self.claimed.get(source)
    }
}

/// A deletion leaves one zero-length attribution, which claims nothing.
fn has_claims(entry: &WorkingLogEntry) -> bool {
    !entry.line_attributions.is_empty() || entry.attributions.iter().any(|a| a.start < a.end)
}

/// Claims for a file that was edited again after its move. Lines kept from the
/// source keep the source's claims, or its silence; the later checkpoint, which
/// saw a file with no history, speaks only for the lines it changed.
fn continue_claims(
    source_content: &str,
    source_claims: &[LineAttribution],
    content: &str,
    claims: &[LineAttribution],
) -> Vec<LineAttribution> {
    let hunks = diff_hunks_between_contents(source_content, content);
    let mut continued = apply_hunk_shifts_to_line_attributions(source_claims, &hunks);
    for claim in claims {
        for hunk in &hunks {
            let start_line = claim.start_line.max(hunk.new_start);
            let end_line = claim.end_line.min(hunk.new_start + hunk.new_count - 1);
            if hunk.new_count > 0 && start_line <= end_line {
                continued.push(LineAttribution {
                    start_line,
                    end_line,
                    ..claim.clone()
                });
            }
        }
    }
    continued
}

/// Whether at least half the lines of the shorter content survive in the other,
/// the share Git itself asks for before it calls two files a rename.
fn share_most_lines(old: &str, new: &str) -> bool {
    let changed: u32 = diff_hunks_between_contents(old, new)
        .iter()
        .map(|hunk: &DiffHunk| hunk.old_count)
        .sum();
    let (old_lines, new_lines) = (old.lines().count(), new.lines().count());
    let kept = old_lines.saturating_sub(changed as usize);
    kept > 0 && kept * 2 >= old_lines.min(new_lines)
}

/// Moves `from` to `to`. What `to` held was replaced together with the file.
fn move_key<V>(map: &mut HashMap<String, V>, from: &str, to: &str) {
    if let Some(value) = map.remove(from) {
        map.insert(to.to_string(), value);
    } else {
        map.remove(to);
    }
}

fn nfc(path: &str) -> String {
    path.nfc().collect()
}
