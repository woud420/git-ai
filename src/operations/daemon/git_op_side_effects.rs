pub use super::working_log_discard::remove_working_log_attributions_for_pathspecs;
use crate::error::GitAiError;
use crate::operations::daemon::trace_helpers::parsed_invocation_for_normalized_command;
use crate::operations::git::cli_parser::{ParsedGitInvocation, summarize_rebase_args};
use crate::operations::git::find_repository_in_path;
use crate::operations::git::oid::is_non_zero_oid;
pub use crate::operations::git::oid::{is_full_oid as is_valid_oid, is_zero_oid};
use crate::operations::git::repository::Repository;
use crate::operations::git::sync_authorship::fetch_authorship_notes;

pub(crate) struct PreparedNotesPush {
    pub(crate) repository: Repository,
    pub(crate) destinations: Vec<String>,
}

pub(crate) fn prepare_push_side_effect(
    worktree: &str,
    cmd: &crate::model::domain::NormalizedCommand,
) -> Result<Option<PreparedNotesPush>, GitAiError> {
    use crate::config::NotesBackendKind;
    use crate::operations::git::cli_parser::is_dry_run;
    use crate::operations::git::sync_authorship::push_remote_from_args;

    if crate::config::Config::get().notes_backend_kind() == NotesBackendKind::Http {
        tracing::debug!("apply_push_side_effect: skipping authorship push (Http backend)");
        return Ok(None);
    }

    let repo = find_repository_in_path(worktree)?;
    let parsed = parsed_invocation_for_normalized_command(cmd);

    if is_dry_run(&parsed.command_args)
        || parsed
            .command_args
            .iter()
            .any(|a| a == "-d" || a == "--delete")
        || parsed.command_args.iter().any(|a| a == "--mirror")
    {
        return Ok(None);
    }

    let fallback;
    let destinations = if cmd.trace_derived {
        cmd.transport_targets
            .as_deref()
            .filter(|targets| !targets.is_empty())
            .ok_or_else(|| crate::model::repository::error::PersistenceError::Io {
                operation: "push notes",
                path: String::new(),
                kind: std::io::ErrorKind::InvalidData,
                message: "push destination was not captured unambiguously from Trace2".to_string(),
            })?
    } else {
        fallback = vec![push_remote_from_args(&repo, &parsed)?];
        &fallback
    };
    crate::operations::commands::upgrade::maybe_schedule_background_update_check();
    let destinations = destinations.to_vec();
    Ok(Some(PreparedNotesPush {
        repository: repo,
        destinations,
    }))
}

pub fn transcript_sweep_triggers_for_events(
    events: &[crate::model::domain::SemanticEvent],
) -> Vec<crate::operations::daemon::stream_worker::SweepTrigger> {
    let mut triggers = Vec::new();

    if events.iter().any(|event| {
        matches!(
            event,
            crate::model::domain::SemanticEvent::CommitCreated { .. }
                | crate::model::domain::SemanticEvent::CommitAmended { .. }
        )
    }) {
        triggers.push(crate::operations::daemon::stream_worker::SweepTrigger::PostCommit);
    }

    if events.iter().any(|event| {
        matches!(
            event,
            crate::model::domain::SemanticEvent::PushCompleted { .. }
        )
    }) {
        triggers.push(crate::operations::daemon::stream_worker::SweepTrigger::PostPush);
    }

    triggers
}

fn explicit_clone_remote(cmd: &crate::model::domain::NormalizedCommand) -> Option<String> {
    let parsed = parsed_invocation_for_normalized_command(cmd);
    if parsed.command.as_deref() != Some("clone") {
        return None;
    }
    if !crate::operations::daemon::analyzers::has_only_worktree_globals(&parsed) {
        return None;
    }
    // Require both operands and a single explicit option so another option's
    // value cannot be mistaken for the remote. Other forms keep the old path.
    let (remote, source, target) = match parsed.command_args.as_slice() {
        [flag, remote, source, target] if flag == "-o" || flag == "--origin" => {
            (remote.as_str(), source, target)
        }
        [option, source, target] => (
            option
                .strip_prefix("--origin=")
                .or_else(|| option.strip_prefix("-o"))?,
            source,
            target,
        ),
        _ => return None,
    };
    if remote.is_empty()
        || remote.starts_with('-')
        || source.starts_with('-')
        || target.starts_with('-')
    {
        return None;
    }
    Some(remote.to_string())
}

pub fn apply_clone_notes_sync_side_effect(
    worktree: &str,
    cmd: &crate::model::domain::NormalizedCommand,
) -> Result<(), GitAiError> {
    use crate::config::NotesBackendKind;

    let config = crate::config::Config::fresh();
    let repo = if let Some(source) = super::analyzers::scalar::source(cmd) {
        // The enlistment may be gone or point elsewhere when we process it.
        let root = std::path::Path::new(worktree);
        use crate::operations::git::repository::{
            discover_repository_in_path_no_git_exec,
            discover_repository_policy_location_no_git_exec,
        };
        // Opening RepoStorage creates local directories, so validate the
        // checkout and its unique origin through the read-only policy API first.
        let Ok(location) = discover_repository_policy_location_no_git_exec(root) else {
            return Ok(());
        };
        let expected = location.repository_root();
        #[cfg(windows)]
        let same_checkout = expected == root
            || crate::operations::mdm::paths::clean_path(expected.to_owned()) == root;
        #[cfg(not(windows))]
        let same_checkout = expected == root;
        if !same_checkout || !location.allows_clone_from(&config, source) {
            return Ok(());
        }
        let Ok(repo) = discover_repository_in_path_no_git_exec(root) else {
            return Ok(());
        };
        if repo.canonical_workdir() != expected
            || cmd.family_key.as_ref()
                != Some(&super::git_backend::family_key_for_common_dir(
                    repo.common_dir(),
                ))
        {
            return Ok(());
        }
        repo
    } else {
        find_repository_in_path(worktree)?
    };
    let explicit_remote = explicit_clone_remote(cmd);
    if explicit_remote.is_some() && !repo.is_collection_allowed(&config) {
        return Ok(());
    }
    let remote = explicit_remote.as_deref().unwrap_or("origin");
    let notes_backend = config.notes_backend_kind();

    tracing::info!(
        command = "clone",
        remote = %remote,
        backend = %notes_backend,
        worktree = %worktree,
        "handling clone notes sync"
    );

    if notes_backend == NotesBackendKind::Http {
        return crate::operations::git::notes_api::warm_cache_for_remote(&repo, remote);
    }

    fetch_authorship_notes(&repo, remote)?;
    Ok(())
}

pub fn apply_checkout_switch_working_log_side_effect(
    cmd: &crate::model::domain::NormalizedCommand,
) -> Result<(), GitAiError> {
    let Some(worktree) = cmd.worktree.as_ref() else {
        return Ok(());
    };
    let repo = find_repository_in_path(&worktree.to_string_lossy())?;
    let parsed = parsed_invocation_for_normalized_command(cmd);
    let (mut old_head, new_head) = resolve_heads_for_command(cmd);
    if is_zero_oid(&old_head) {
        old_head = "initial".to_string();
    }

    if cmd.primary_command.as_deref() == Some("checkout") {
        let pathspecs = parsed.pathspecs();
        if !pathspecs.is_empty() {
            if !old_head.is_empty() {
                remove_working_log_attributions_for_pathspecs(&repo, &old_head, &pathspecs)?;
            }
            return Ok(());
        }
    }

    if cmd.primary_command.as_deref() == Some("switch")
        && super::ref_cursor::created_branch(cmd).is_some()
        && old_head == new_head
        && is_non_zero_oid(&old_head)
        && cmd
            .ref_changes
            .iter()
            .any(|change| change.reference == "HEAD")
        && repo.is_collection_allowed(&crate::config::Config::fresh())
    {
        return super::stranded_working_log::recover(&repo, &old_head, Some(cmd));
    }

    if old_head == new_head
        && is_non_zero_oid(&old_head)
        && super::analyzers::switch_discard::target(cmd).is_some()
    {
        return super::switch_discard::apply(&repo, &old_head, cmd);
    }
    if old_head.is_empty() || new_head.is_empty() || old_head == new_head {
        return Ok(());
    }

    let (is_force, is_merge) = checkout_switch_force_and_merge(cmd, &parsed);

    if is_force {
        repo.storage.delete_working_log_for_base_commit(&old_head)?;
        return Ok(());
    }

    if is_merge {
        let final_state =
            crate::operations::authorship::virtual_attribution::checkout_merge_final_state_snapshot(
                &repo, &old_head, &new_head,
            )?;
        if final_state.is_empty() {
            repo.storage.delete_working_log_for_base_commit(&old_head)?;
            return Ok(());
        }
        let author = repo.effective_author_identity().formatted_or_unknown();
        crate::operations::authorship::virtual_attribution::restore_working_log_carryover(
            &repo,
            &old_head,
            &new_head,
            final_state,
            Some(author),
        )?;
        repo.storage.delete_working_log_for_base_commit(&old_head)?;
        return Ok(());
    }

    repo.storage.rename_working_log(&old_head, &new_head)?;
    Ok(())
}

/// Whether a checkout/switch invocation discards local changes (`force`) or
/// carries them across with a three-way merge (`merge`).
fn checkout_switch_force_and_merge(
    cmd: &crate::model::domain::NormalizedCommand,
    parsed: &ParsedGitInvocation,
) -> (bool, bool) {
    let is_force = match cmd.primary_command.as_deref() {
        Some("checkout") => parsed.has_command_flag("--force") || parsed.has_command_flag("-f"),
        Some("switch") => {
            parsed.has_command_flag("--discard-changes")
                || parsed.has_command_flag("--force")
                || parsed.has_command_flag("-f")
        }
        _ => false,
    };
    let is_merge = parsed.has_command_flag("--merge") || parsed.has_command_flag("-m");
    (is_force, is_merge)
}

pub fn is_non_auxiliary_ref(reference: &str) -> bool {
    !(reference.starts_with("refs/notes/")
        || reference.starts_with("refs/tags/")
        || reference.starts_with("refs/replace/"))
}

/// Check whether `ancestor` is an ancestor of `descendant` using
/// `git merge-base --is-ancestor`.
pub fn is_ancestor_commit(repository: &Repository, ancestor: &str, descendant: &str) -> bool {
    repository
        .is_ancestor(ancestor, descendant)
        .unwrap_or(false)
}

pub(crate) fn resolve_heads_for_command(
    cmd: &crate::model::domain::NormalizedCommand,
) -> (String, String) {
    let old = cmd
        .ref_changes
        .iter()
        .find(|change| change.reference == "HEAD")
        .map(|change| change.old.clone())
        .or_else(|| {
            cmd.ref_changes
                .iter()
                .find(|change| change.reference.starts_with("refs/heads/"))
                .map(|change| change.old.clone())
        })
        .or_else(|| {
            cmd.ref_changes
                .iter()
                .find(|change| is_non_auxiliary_ref(&change.reference))
                .map(|change| change.old.clone())
        })
        .unwrap_or_default();
    let new = cmd
        .ref_changes
        .iter()
        .rfind(|change| change.reference == "HEAD")
        .map(|change| change.new.clone())
        .or_else(|| {
            cmd.ref_changes
                .iter()
                .rfind(|change| change.reference.starts_with("refs/heads/"))
                .map(|change| change.new.clone())
        })
        .or_else(|| {
            cmd.ref_changes
                .iter()
                .rfind(|change| is_non_auxiliary_ref(&change.reference))
                .map(|change| change.new.clone())
        })
        .unwrap_or_default();
    (old, new)
}

pub fn rebase_is_control_mode(cmd: &crate::model::domain::NormalizedCommand) -> bool {
    summarize_rebase_args(&cmd.invoked_args).is_control_mode
}

/// True for the rebase actions that act on a stopped rebase and leave it stopped.
pub fn rebase_stays_stopped(cmd: &crate::model::domain::NormalizedCommand) -> bool {
    cmd.invoked_args
        .iter()
        .any(|arg| matches!(arg.as_str(), "--edit-todo" | "--show-current-patch"))
}

pub fn rebase_onto_from_command(
    cmd: &crate::model::domain::NormalizedCommand,
    repository: &Repository,
    original_head: &str,
    new_tip: &str,
) -> Option<String> {
    let head_changes = cmd
        .ref_changes
        .iter()
        .filter(|change| change.reference == "HEAD" && valid_non_zero_ref_change(change))
        .collect::<Vec<_>>();

    head_changes
        .iter()
        .find(|change| {
            change.old == original_head
                && change.new != original_head
                && change.new != new_tip
                && is_ancestor_commit(repository, &change.new, new_tip)
        })
        .map(|change| change.new.clone())
        .or_else(|| {
            head_changes
                .iter()
                .find(|change| {
                    change.old != original_head
                        && change.old != new_tip
                        && is_ancestor_commit(repository, &change.old, new_tip)
                })
                .map(|change| change.old.clone())
        })
}

pub fn valid_non_zero_ref_change(change: &crate::model::domain::RefChange) -> bool {
    is_non_zero_oid(&change.old) && is_non_zero_oid(&change.new) && change.old != change.new
}

pub fn rewrite_metric_branch_for_ref(reference: &str) -> Option<String> {
    crate::operations::authorship::rewrite::branch_name_from_ref(reference)
}

pub fn rewrite_metric_branch_for_transition(
    cmd: &crate::model::domain::NormalizedCommand,
    old_tip: &str,
    new_tip: &str,
    reference_hint: Option<&str>,
) -> Option<String> {
    reference_hint
        .and_then(rewrite_metric_branch_for_ref)
        .or_else(|| {
            cmd.ref_changes
                .iter()
                .rev()
                .find(|change| {
                    change.reference.starts_with("refs/heads/")
                        && change.old == old_tip
                        && change.new == new_tip
                })
                .and_then(|change| rewrite_metric_branch_for_ref(&change.reference))
        })
}

pub(crate) fn rewrite_metric_commits_with_branch(
    metric_commits: Vec<crate::operations::authorship::rewrite::RewriteMetricCommit>,
    branch: Option<String>,
) -> Vec<crate::operations::authorship::rewrite::RewriteMetricCommit> {
    match branch {
        Some(branch) => metric_commits
            .into_iter()
            .map(|commit| commit.with_branch(branch.clone()))
            .collect(),
        None => metric_commits,
    }
}
