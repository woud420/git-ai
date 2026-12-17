use crate::config::Config;
use crate::error::GitAiError;
use crate::model::authorship_log_serialization::AuthorshipLog;
use crate::model::working_log::InitialAttributions;
use crate::operations::git::repository::Repository;
use std::collections::HashMap;

/// Stamp the configured custom attributes on every prompt and session record.
/// Config::fresh() so long-lived daemon processes observe runtime changes.
pub(super) fn inject_custom_attributes(authorship_log: &mut AuthorshipLog) {
    let custom_attrs = Config::fresh().custom_attributes().clone();
    if custom_attrs.is_empty() {
        return;
    }
    for pr in authorship_log.metadata.prompts.values_mut() {
        pr.custom_attributes = Some(custom_attrs.clone());
    }
    for sr in authorship_log.metadata.sessions.values_mut() {
        sr.custom_attributes = Some(custom_attrs.clone());
    }
}

/// Carry attributions that stayed uncommitted into `commit_sha`'s INITIAL file.
pub(super) fn write_uncommitted_initial(
    repo: &Repository,
    commit_sha: &str,
    initial: InitialAttributions,
    file_contents: HashMap<String, String>,
) -> Result<(), GitAiError> {
    if initial.files.is_empty() {
        return Ok(());
    }
    repo.storage
        .working_log_for_base_commit(commit_sha)?
        .write_initial_attributions_with_contents(
            initial.files,
            initial.prompts,
            initial.humans,
            file_contents,
            initial.sessions,
        )
}
