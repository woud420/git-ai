use super::carryover_merge::diff_hunks_between_contents;
use super::log_split_stages::{
    append_committed_attestations, collect_commit_and_workdir_hunks, extend_pathspecs_for_renames,
    fill_committed_gaps, filter_committed_overlap_from_unstaged, resolve_rename_map,
};
use super::reflow_projection::reflowed_line_authors;
use super::types::{AuthorshipLogDiffContext, VirtualAttributions};
use crate::error::GitAiError;
use crate::model::attribution_tracker::LineAttribution;
use crate::model::authorship_log::{LineRange, is_ai_author_id};
use crate::model::hunk_shift::apply_hunk_shifts_to_line_attributions;
use crate::model::repository::error::PersistenceError;
use crate::model::working_log::InitialAttributions;
use std::collections::{BTreeMap, HashMap, HashSet};
use unicode_normalization::UnicodeNormalization;

impl VirtualAttributions {
    /// As [`Self::to_authorship_log_and_initial_working_log`], but accepts a
    /// pre-computed parent→commit `DiffTreeResult` so a batched caller (e.g. the
    /// rebase conflict-resolution driver) can supply renames + committed hunks
    /// from a single batched `diff-tree` instead of this method spawning its own
    /// per-commit `git diff` / `git diff-tree`.
    ///
    /// When the context has no precomputed diff, it may override the diff base
    /// used only for committed-hunk and rename classification. Other
    /// reconciliation still uses `parent_sha`.
    pub(crate) fn to_authorship_log_and_initial_working_log_with_precomputed_diff(
        &self,
        repo: &crate::operations::git::repository::Repository,
        parent_sha: &str,
        commit_sha: &str,
        pathspecs: Option<&HashSet<String>>,
        final_state_snapshot: Option<&HashMap<String, String>>,
        diff_context: AuthorshipLogDiffContext<'_>,
    ) -> Result<
        (
            crate::model::authorship_log_serialization::AuthorshipLog,
            InitialAttributions,
            HashMap<String, String>,
        ),
        GitAiError,
    > {
        use crate::model::authorship_log::{HumanRecord, SessionRecord};
        let mut authorship_log = self.authorship_log_with_metadata();

        let mut initial_files: HashMap<String, Vec<LineAttribution>> = HashMap::new();
        let mut referenced_prompts: HashSet<String> = HashSet::new();
        let mut initial_humans: BTreeMap<String, HumanRecord> = BTreeMap::new();
        let mut initial_sessions: BTreeMap<String, SessionRecord> = BTreeMap::new();
        let mut initial_file_contents: HashMap<String, String> = HashMap::new();

        // Detect renames so we can look up committed hunks by new path when
        // the working log references the old path. A batched caller may supply
        // the parent→commit diff (renames included); otherwise spawn per-commit.
        //
        // The persisted working-log base can be an older ref tip on daemon
        // fast-forward paths. Diff classification must still be bounded to the
        // finalized commit, while carryover reconciliation below continues to
        // use the original working-log base.
        let precomputed_parent_diff = diff_context.precomputed_parent_diff;
        let fallback_diff_base = diff_context
            .fallback_committed_diff_base
            .unwrap_or(parent_sha);
        let rename_map = resolve_rename_map(
            repo,
            parent_sha,
            fallback_diff_base,
            precomputed_parent_diff,
            commit_sha,
        );

        // Extend pathspecs with renamed-to paths so diff_added_lines doesn't filter them out.
        let extended_pathspecs = extend_pathspecs_for_renames(pathspecs, &rename_map);
        let effective_pathspecs = extended_pathspecs.as_deref();

        // Collect committed hunks (commit coordinates) and unstaged hunks (workdir coordinates).
        // All git spawns happen here, before the per-file loop.
        let mut hunks = collect_commit_and_workdir_hunks(
            repo,
            parent_sha,
            fallback_diff_base,
            commit_sha,
            effective_pathspecs,
            final_state_snapshot,
            diff_context,
        )?;

        // A pending replacement can share a line number with different committed
        // content. Keep its captured evidence independently of note projection.
        let pending_hunks = hunks.unstaged.clone();
        // Drop unstaged line numbers that are also committed; keep pure insertions.
        filter_committed_overlap_from_unstaged(
            &mut hunks.unstaged,
            &hunks.committed,
            &hunks.pure_insertions,
        );

        // Process each file
        for (file_path, (_, line_attrs)) in &self.attributions {
            if line_attrs.is_empty() {
                continue;
            }

            // Diff output keys are NFC-normalised, but working-log paths may be
            // NFD.  Compute the NFC form once for all lookups in this iteration.
            let nfc_file_path: String = file_path.nfc().collect();

            // Rebase line attributions against the carryover snapshot when present.
            // The shadow keeps the zero-copy path (no snapshot) allocation-free.
            let rebased_line_attrs;
            let mut reflowed_authors = None;
            let line_attrs: &[LineAttribution] = if let Some(snapshot) = &hunks.carryover_snapshot {
                // Snapshot lookup: NFC-then-raw (diff keys are NFC).
                let carryover_file = snapshot
                    .get(&nfc_file_path)
                    .or_else(|| snapshot.get(file_path))
                    .ok_or_else(|| {
                        PersistenceError::Io {
                            // Persisted diagnostics rely on the existing Display prefix.
                            operation: "Generic error",
                            path: String::new(),
                            kind: std::io::ErrorKind::InvalidData,
                            message: format!(
                                "carryover snapshot missing content for {}",
                                file_path
                            ),
                        }
                    })?;
                // self.file_contents lookup: raw-then-NFC (working-log paths are raw).
                let observed_content = self
                    .file_contents
                    .get(file_path)
                    .or_else(|| self.file_contents.get(&nfc_file_path))
                    .ok_or_else(|| {
                        PersistenceError::Io {
                            // Persisted diagnostics rely on the existing Display prefix.
                            operation: "Generic error",
                            path: String::new(),
                            kind: std::io::ErrorKind::InvalidData,
                            message: format!(
                                "virtual attribution missing content for {}",
                                file_path
                            ),
                        }
                    })?;
                if carryover_file.committed != carryover_file.reconciled {
                    reflowed_authors = reflowed_line_authors(
                        line_attrs,
                        observed_content,
                        &carryover_file.committed,
                    );
                }
                let shift_hunks =
                    diff_hunks_between_contents(observed_content, &carryover_file.reconciled);
                rebased_line_attrs =
                    apply_hunk_shifts_to_line_attributions(line_attrs, &shift_hunks);
                &rebased_line_attrs
            } else {
                line_attrs
            };

            // Expand this file's ranges to sorted Vecs for binary_search, so the
            // per-line loop below does not rescan every range for every line.
            let unstaged_lookup = hunks.unstaged.get(&nfc_file_path).or_else(|| {
                rename_map
                    .get(&nfc_file_path)
                    .and_then(|np| hunks.unstaged.get(np))
            });
            let unstaged_lines = sorted_lines(unstaged_lookup);

            let pending_ranges = pending_hunks.get(&nfc_file_path).or_else(|| {
                rename_map
                    .get(&nfc_file_path)
                    .and_then(|path| pending_hunks.get(path))
            });
            let pending_lines = sorted_lines(pending_ranges);

            // Committed hunks for this file are keyed by new path after renames.
            let file_committed_hunks = hunks.committed.get(&nfc_file_path).or_else(|| {
                rename_map
                    .get(&nfc_file_path)
                    .and_then(|np| hunks.committed.get(np))
            });
            let committed_lines = sorted_lines(file_committed_hunks);

            // Classify each workdir line as committed or uncommitted.
            let mut committed_lines_map: HashMap<String, Vec<u32>> = HashMap::new();
            let mut uncommitted_lines_map: HashMap<String, Vec<u32>> = HashMap::new();
            let is_renamed_file = rename_map.contains_key(&nfc_file_path);

            for line_attr in line_attrs {
                for workdir_line_num in line_attr.start_line..=line_attr.end_line {
                    let is_unstaged = unstaged_lines.binary_search(&workdir_line_num).is_ok();

                    if pending_lines.binary_search(&workdir_line_num).is_ok() {
                        uncommitted_lines_map
                            .entry(line_attr.author_id.clone())
                            .or_default()
                            .push(workdir_line_num);
                        referenced_prompts.insert(line_attr.author_id.clone());
                    }
                    if !is_unstaged && reflowed_authors.is_none() {
                        // Convert workdir → commit line number by subtracting
                        // the count of unstaged lines that precede this one.
                        let adjustment =
                            unstaged_lines.partition_point(|&l| l < workdir_line_num) as u32;
                        let commit_line_num = workdir_line_num - adjustment;

                        if committed_lines.binary_search(&commit_line_num).is_ok() {
                            committed_lines_map
                                .entry(line_attr.author_id.clone())
                                .or_default()
                                .push(commit_line_num);
                        } else if is_renamed_file && is_ai_author_id(&line_attr.author_id) {
                            // For renamed files, git blame attributes ALL lines to
                            // this commit.  Include AI lines even outside committed
                            // hunks so they have an attestation entry.
                            committed_lines_map
                                .entry(line_attr.author_id.clone())
                                .or_default()
                                .push(commit_line_num);
                        }
                    }
                }
            }

            if let Some(authors) = reflowed_authors {
                // Already in commit coordinates, with nothing to infer from neighbours.
                for (line, author) in (1..).zip(authors) {
                    if let Some(author) = author
                        && (committed_lines.binary_search(&line).is_ok()
                            || is_renamed_file && is_ai_author_id(author))
                    {
                        committed_lines_map
                            .entry(author.to_owned())
                            .or_default()
                            .push(line);
                    }
                }
            } else if let Some(hunks_for_file) = file_committed_hunks {
                // Fill imara_diff Equal-match gaps in committed hunks.
                let file_content = self
                    .file_contents
                    .get(file_path)
                    .or_else(|| self.file_contents.get(&nfc_file_path))
                    .map(String::as_str);
                fill_committed_gaps(&mut committed_lines_map, hunks_for_file, file_content);
            }

            // Emit attestation entries.  Attestation path uses NFC (diff-key space).
            if !committed_lines_map.is_empty() {
                let attestation_path = rename_map.get(&nfc_file_path).unwrap_or(&nfc_file_path);
                append_committed_attestations(
                    &mut authorship_log,
                    committed_lines_map,
                    attestation_path,
                );
            }

            // Emit INITIAL uncommitted attrs.  Initial path uses raw working-log path.
            if !uncommitted_lines_map.is_empty() {
                let uncommitted_attrs = self.build_uncommitted_initial_attrs(
                    uncommitted_lines_map,
                    &mut initial_humans,
                    &mut initial_sessions,
                );
                let initial_path = rename_map.get(file_path).unwrap_or(file_path);
                initial_files.insert(initial_path.clone(), uncommitted_attrs);
                self.record_initial_file(
                    initial_path,
                    file_path,
                    &nfc_file_path,
                    hunks.carryover_snapshot.as_ref(),
                    &mut initial_file_contents,
                );
            }
        }

        self.prune_unreferenced_metadata(&mut authorship_log);

        let initial_prompts = self.build_initial_prompts(referenced_prompts);

        let initial_attributions = InitialAttributions {
            files: initial_files,
            prompts: initial_prompts,
            file_blobs: HashMap::new(),
            humans: initial_humans,
            sessions: initial_sessions,
        };

        Ok((authorship_log, initial_attributions, initial_file_contents))
    }
}

/// Every line the ranges cover, sorted for `binary_search`.
fn sorted_lines(ranges: Option<&Vec<LineRange>>) -> Vec<u32> {
    let mut lines: Vec<u32> = ranges
        .into_iter()
        .flatten()
        .flat_map(LineRange::expand)
        .collect();
    lines.sort_unstable();
    lines
}
