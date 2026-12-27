use crate::error::GitAiError;
use crate::model::domain::{Confidence, FamilyKey, FamilyState, NormalizedCommand, RefChange};
use crate::operations::daemon::analyzers::{
    command_args, normalized_args, stash_args, stash_subcommand,
};
use crate::operations::daemon::parsed_invocation_for_normalized_command;
use crate::operations::git::cli_parser::{
    explicit_rebase_branch_arg, is_commit_dry_run, parse_git_cli_args, summarize_rebase_args,
};
use crate::operations::git::oid::{
    is_full_oid as is_valid_git_oid, is_non_zero_oid as valid_non_zero_oid,
};
use crate::operations::git::repo_state::{common_dir_for_git_dir, git_dir_for_worktree};
use crate::operations::git::repository::discover_repository_policy_location_no_git_exec;
use crate::operations::git::sequencer_args::{
    cherry_pick_source_args_from_command_args, revert_source_args_from_command_args,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

mod bisect;
mod branch_lifecycle;
mod cherry_pick_revert;
mod command_matchers;
mod continuation;
mod cursor_core;
mod enrichment;
mod fetch;
mod git_history;
mod merge;
mod rebase_pull;
mod reflog_io;
mod span_clamping;
mod stash_target;
mod stash_update_ref;
mod stdin_transaction;
mod types;
mod unseen_moves;

pub use types::RefCursor;

pub(crate) use git_history::history_subcommand;
pub(crate) use reflog_io::capture_reflog_start_offsets_for_worktree;
pub(crate) use unseen_moves::{
    branch_tips_unseen_by_head, created_branch, preserves_pending_reset,
};

// Re-export the module-private items so every submodule's `use super::*;` can
// see the shared types and free functions defined in sibling modules.
use command_matchers::*;
use reflog_io::*;
use span_clamping::*;
use stash_target::*;
use types::*;

#[cfg(test)]
mod tests_bisect;
#[cfg(test)]
mod tests_commit;
#[cfg(test)]
mod tests_commit_restart;
#[cfg(test)]
mod tests_fetch;
#[cfg(test)]
mod tests_fixtures;
#[cfg(test)]
mod tests_git_history;
#[cfg(test)]
mod tests_pull_stash;
#[cfg(test)]
mod tests_rebase_cherry_pick;
#[cfg(test)]
mod tests_reflog_rebase;
#[cfg(test)]
mod tests_reset_update_ref;
#[cfg(test)]
mod tests_span_walk;
#[cfg(test)]
mod tests_unseen_moves;

#[cfg(test)]
mod tests_continuation;
