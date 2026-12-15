//! The earlier state of each file that a checkpoint is compared with.

use super::is_ai_author_id;
use super::known_human_checkpoint_filter::KNOWN_HUMAN_DUPLICATE_WINDOW_SECS;
use crate::model::attribution_tracker::{
    Attribution, INITIAL_ATTRIBUTION_TS, LineAttribution, line_attributions_to_attributions,
};
use crate::model::checkpoint_request::CheckpointRequest;
use crate::model::imara_diff_utils::content_eq_ignoring_line_endings;
use crate::model::working_log::{Checkpoint, CheckpointKind, WorkingLogEntry};
use crate::operations::git::repo_storage::PersistedWorkingLog;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Latest checkpoint state needed to process a file in the next checkpoint.
#[derive(Debug, Clone)]
pub(super) struct PreviousFileState {
    pub(super) blob_sha: String,
    pub(super) attributions: Vec<Attribution>,
}

fn working_log_entry_has_non_human_attribution(entry: &WorkingLogEntry) -> bool {
    entry
        .line_attributions
        .iter()
        .any(|attr| is_ai_author_id(&attr.author_id))
        || entry
            .attributions
            .iter()
            .any(|attr| is_ai_author_id(&attr.author_id))
}

pub(super) fn build_previous_file_state_maps(
    previous_checkpoints: &[Checkpoint],
    initial_attributions: &HashMap<String, Vec<LineAttribution>>,
) -> (HashMap<String, PreviousFileState>, HashSet<String>) {
    let mut previous_file_state_by_file: HashMap<String, PreviousFileState> = HashMap::new();
    let mut ai_touched_files: HashSet<String> = initial_attributions.keys().cloned().collect();

    // Keep only the latest entry for each file.
    for checkpoint in previous_checkpoints {
        for entry in &checkpoint.entries {
            previous_file_state_by_file.insert(
                entry.file.clone(),
                PreviousFileState {
                    blob_sha: entry.blob_sha.clone(),
                    attributions: entry.attributions.clone(),
                },
            );

            if checkpoint.kind.is_ai() || working_log_entry_has_non_human_attribution(entry) {
                ai_touched_files.insert(entry.file.clone());
            }
        }
    }

    (previous_file_state_by_file, ai_touched_files)
}

/// Lets an agent take over its own edit when the IDE recorded it first.
///
/// An agent that sends no pre-edit checkpoint can lose a race: the IDE sees the
/// changed file and records it as known human, and the agent's checkpoint then
/// finds nothing left to credit. For each such file this rewinds `previous` to
/// the state before the known-human checkpoint, so the agent is compared with
/// that instead and credit recorded earlier is kept.
///
/// A file is rewound only when the agent's request is an explicit edit report
/// and the file's latest checkpoint is known human, holds exactly the content
/// the agent reports, and was captured within the duplicate window.
pub(super) fn reclaim_known_human_edits(
    previous: &mut HashMap<String, PreviousFileState>,
    request: &CheckpointRequest,
    reported_hashes: &HashMap<String, String>,
    checkpoints: &[Checkpoint],
    working_log: &PersistedWorkingLog,
    initial_snapshots: &HashMap<String, Arc<str>>,
) {
    if request.checkpoint_kind != CheckpointKind::AiAgent {
        return;
    }
    let Some(reported_at) = request.explicit_edit_captured_secs() else {
        return;
    };

    // Each file's latest entry, with the one before it.
    let mut latest_by_file: HashMap<
        &str,
        (&Checkpoint, &WorkingLogEntry, Option<&WorkingLogEntry>),
    > = HashMap::new();
    for checkpoint in checkpoints {
        for entry in &checkpoint.entries {
            let before = latest_by_file
                .get(entry.file.as_str())
                .map(|latest| latest.1);
            latest_by_file.insert(&entry.file, (checkpoint, entry, before));
        }
    }

    for (file, reported_hash) in reported_hashes {
        let Some((checkpoint, recorded, before)) = latest_by_file.get(file.as_str()) else {
            continue;
        };
        if checkpoint.kind != CheckpointKind::KnownHuman
            || recorded.blob_sha != *reported_hash
            || reported_at.abs_diff(checkpoint.timestamp) > KNOWN_HUMAN_DUPLICATE_WINDOW_SECS
        {
            continue;
        }
        if let Some(before) = before {
            // Without the earlier content every line would look new, so keep
            // the human credit if it cannot be read.
            let Ok(content) = working_log.get_file_version(&before.blob_sha) else {
                continue;
            };
            // The journal keeps character precision for the latest entry only.
            let attributions = line_attributions_to_attributions(
                &before.line_attributions,
                &content,
                INITIAL_ATTRIBUTION_TS,
            );
            previous.insert(
                file.clone(),
                PreviousFileState {
                    blob_sha: before.blob_sha.clone(),
                    attributions,
                },
            );
        } else {
            // A known-human checkpoint on carried-over work records an entry
            // even when nothing changed. There is no edit to take over then.
            let recorded_no_edit = initial_snapshots.get(file).is_some_and(|snapshot| {
                working_log
                    .read_current_file_content(file)
                    .is_ok_and(|content| content_eq_ignoring_line_endings(&content, snapshot))
            });
            if !recorded_no_edit {
                previous.remove(file);
            }
        }
    }
}
