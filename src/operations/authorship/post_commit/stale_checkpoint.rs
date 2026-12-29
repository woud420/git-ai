use crate::error::GitAiError;
use crate::model::authorship_log::{LineRange, metadata_key};
use crate::model::authorship_log_serialization::{AttestationEntry, AuthorshipLog};
use crate::model::imara_diff_utils::content_eq_ignoring_line_endings;
use crate::model::working_log::{Checkpoint, CheckpointKind, InitialAttributions, WorkingLogEntry};
use crate::operations::authorship::checkpoint_history::historical_attributions;
use crate::operations::authorship::virtual_attribution::{
    CommitRenames, VirtualAttributions, diff_hunks_between_contents, restrict_recovery_to_changes,
};
use crate::operations::git::repo_storage::PersistedWorkingLog;
use crate::operations::git::repository::{Repository, batch_read_paths_at_treeishes};
use std::collections::{BTreeMap, HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

pub(crate) enum IndexScope {
    UnknownPaths,
    Named(HashSet<String>),
}

pub(super) struct CheckpointEvidence<'a> {
    pub explicit_index: Option<&'a IndexScope>,
    pub working_log: &'a PersistedWorkingLog,
    pub checkpoints: &'a [Checkpoint],
    pub initial: &'a InitialAttributions,
    pub attribution_metadata: &'a VirtualAttributions,
    pub observed: &'a HashMap<String, String>,
    pub renames: &'a CommitRenames,
    pub is_merge_commit: bool,
}

impl CheckpointEvidence<'_> {
    pub(super) fn reconcile(
        &self,
        repo: &Repository,
        parent: &str,
        commit: &str,
        log: &mut AuthorshipLog,
        recovery_hunks: &mut HashMap<String, Vec<LineRange>>,
    ) -> Result<(), GitAiError> {
        let observed: HashMap<String, _> = self
            .observed
            .iter()
            .map(|(path, content)| (path.nfc().collect(), (path, content)))
            .collect();
        let paths: Vec<_> = log
            .attestations
            .iter()
            .filter(|file| recovery_hunks.contains_key(&file.file_path))
            .filter_map(|file| observed.get(&file.file_path).map(|(path, _)| *path))
            .collect();
        if paths.is_empty() {
            return Ok(());
        }

        // Both immutable trees are read in one batch, never once per path.
        let requests: Vec<_> = paths
            .iter()
            .flat_map(|path| {
                [
                    (parent.to_owned(), self.renames.parent_path(path).to_owned()),
                    (commit.to_owned(), (*path).clone()),
                ]
            })
            .collect();
        let contents = batch_read_paths_at_treeishes(repo, &requests)?;
        let mut history: HashMap<String, Vec<&WorkingLogEntry>> = HashMap::new();
        let mut before_edit = HashMap::new();
        for checkpoint in self.checkpoints {
            for entry in &checkpoint.entries {
                let path: String = entry.file.nfc().collect();
                if self.is_merge_commit && checkpoint.kind == CheckpointKind::Human {
                    before_edit.insert(path.clone(), entry);
                }
                history.entry(path).or_default().push(entry);
            }
        }

        let mut restored_authors = HashSet::new();
        for file in &mut log.attestations {
            let Some(ranges) = recovery_hunks.get_mut(&file.file_path) else {
                continue;
            };
            let Some((path, observed_content)) = observed.get(&file.file_path) else {
                continue;
            };
            let Some(committed) = contents.get(&(commit.to_owned(), (*path).clone())) else {
                continue;
            };
            if content_eq_ignoring_line_endings(observed_content, committed) {
                // A soft reset can restore a mixed note as INITIAL. Recommitting
                // that snapshot supplies no new evidence for its untracked lines.
                if self.initial.files.contains_key(*path) && !history.contains_key(&file.file_path)
                {
                    ranges.clear();
                }
                continue;
            }
            let parent_content = contents
                .get(&(parent.to_owned(), self.renames.parent_path(path).to_owned()))
                .map(String::as_str)
                .unwrap_or_default();
            let committed_lines: HashSet<_> = ranges.iter().flat_map(LineRange::expand).collect();
            let modified: HashSet<_> = diff_hunks_between_contents(parent_content, committed)
                .into_iter()
                .filter(|hunk| hunk.old_count > 0)
                .flat_map(|hunk| hunk.new_start..hunk.new_start.saturating_add(hunk.new_count))
                .collect();
            let observed_diff = diff_hunks_between_contents(observed_content, committed);
            let shifts_replacement = observed_diff.iter().any(|hunk| {
                hunk.old_count > 0 && hunk.new_count > 0 && hunk.old_count != hunk.new_count
            });
            // A size-changing replacement shifts later projected attestations too.
            // Reconcile those committed lines against exact historical content.
            let mut changed: Vec<_> = if self.explicit_index.is_some_and(|scope| match scope {
                IndexScope::UnknownPaths => true,
                IndexScope::Named(paths) => paths.contains(&file.file_path),
            }) {
                // Index plumbing can publish bytes never seen in the worktree.
                // Only exact surviving checkpoint lines support attribution.
                // Suppress adjacent recovery for the unmatched additions too.
                committed_lines.iter().copied().collect()
            } else if shifts_replacement {
                modified.intersection(&committed_lines).copied().collect()
            } else {
                observed_diff
                    .into_iter()
                    .filter(|hunk| hunk.old_count > 0 && hunk.new_count > 0)
                    .flat_map(|hunk| hunk.new_start..hunk.new_start.saturating_add(hunk.new_count))
                    .filter(|line| committed_lines.contains(line) && modified.contains(line))
                    .collect()
            };
            if changed.is_empty() {
                continue;
            }

            changed.sort_unstable();
            let checkpoint_attrs = historical_attributions(
                self.working_log,
                self.initial,
                path,
                committed,
                &changed,
                history
                    .get(&file.file_path)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]),
            )?;
            let changed_ranges = LineRange::compress_lines(&changed);
            for entry in &mut file.entries {
                entry.remove_line_ranges(&changed_ranges);
            }
            file.entries.retain(|entry| !entry.line_ranges.is_empty());
            {
                let mut authors: BTreeMap<String, Vec<u32>> = BTreeMap::new();
                for attr in checkpoint_attrs {
                    if attr.author_id == "human" {
                        continue;
                    }
                    authors
                        .entry(attr.author_id)
                        .or_default()
                        .extend(attr.start_line..=attr.end_line);
                }
                for (author, mut lines) in authors {
                    lines.sort_unstable();
                    lines.dedup();
                    if !lines.is_empty() {
                        restored_authors.insert(author.clone());
                        file.add_entry(AttestationEntry::new(
                            author,
                            LineRange::compress_lines(&lines),
                        ));
                    }
                }
            }
            // Invalidated evidence must not be inferred back from adjacent AI lines
            // or timestamp recovery. Absence of evidence remains untracked.
            for removed in &changed_ranges {
                *ranges = ranges
                    .iter()
                    .flat_map(|range| range.remove(removed))
                    .collect();
            }
        }
        // Apply this only to recovery, after stale claims have been reconciled.
        // A merge can reuse a resolution before an agent starts editing.
        // Adjacency and timestamps cannot identify the earlier writer.
        for (file, entry) in before_edit {
            let Some(ranges) = recovery_hunks
                .get_mut(&file)
                .filter(|ranges| !ranges.is_empty())
            else {
                continue;
            };
            let Some((path, _)) = observed.get(&file) else {
                continue;
            };
            let Some(committed) = contents.get(&(commit.to_owned(), (*path).clone())) else {
                continue;
            };
            let before = self.working_log.get_file_version(&entry.blob_sha)?;
            restrict_recovery_to_changes(ranges, diff_hunks_between_contents(&before, committed));
        }
        // Projection prunes metadata for unstaged sessions. Restoring an earlier
        // checkpoint must restore its identity as well as its line ranges.
        for author in restored_authors {
            let session_id = metadata_key(&author);
            if let Some(session) = self.attribution_metadata.sessions.get(session_id) {
                log.metadata
                    .sessions
                    .entry(session_id.to_owned())
                    .or_insert_with(|| session.clone());
            }
            if let Some(human) = self.attribution_metadata.humans.get(&author) {
                log.metadata
                    .humans
                    .entry(author.clone())
                    .or_insert_with(|| human.clone());
            }
            if let Some(prompt) = self
                .attribution_metadata
                .prompts
                .get(&author)
                .and_then(|commits| commits.values().next())
            {
                log.metadata
                    .prompts
                    .entry(author)
                    .or_insert_with(|| prompt.clone());
            }
        }
        log.attestations.retain(|file| !file.entries.is_empty());
        recovery_hunks.retain(|_, ranges| !ranges.is_empty());
        Ok(())
    }
}
