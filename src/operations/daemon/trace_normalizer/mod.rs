use crate::error::GitAiError;
use crate::model::domain::{FamilyKey, NormalizedCommand};
use crate::operations::daemon::git_backend::GitBackend;
use crate::operations::daemon::trace_helpers::{trace_argv_primary_command, trace_root_sid};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod bisect;
mod event_handlers;
mod filter_branch;
mod frame_helpers;
mod index_write;
mod merge_helpers;
mod transport_targets;

use frame_helpers::{payload_timestamp_ns, select_primary_command};

#[cfg(test)]
mod tests_bisect;
#[cfg(test)]
mod tests_clone;
#[cfg(test)]
mod tests_frame_primitives;
#[cfg(test)]
pub(super) mod tests_lifecycle;
#[cfg(test)]
mod tests_nested_repo;

#[derive(Debug, Clone, Default)]
pub struct PendingTraceCommand {
    pub root_sid: String,
    pub raw_argv: Vec<String>,
    pub root_cmd_name: Option<String>,
    pub observed_child_commands: Vec<String>,
    directory_tool_started: bool,
    stash_cleanup: Option<&'static str>,
    pub transport_targets: Option<Vec<String>>,
    fetch_one: Option<bool>,
    pub push_alias: Option<bool>,
    pull_alias_args: Option<Vec<String>>,
    pub push_alias_sid: Option<String>,
    pub push_alias_targets: Option<Vec<String>>,
    pub index_write: crate::model::domain::IndexWriteEvidence,
    pub index_versions: index_write::IndexVersions,
    merge_helper: Option<Box<merge_helpers::Capture>>,
    bisect_checkout: bisect::BisectCheckoutCapture,
    filter_branch: Option<Box<filter_branch::Capture>>,
    pub invocation_worktree: Option<PathBuf>,
    pub worktree: Option<PathBuf>,
    pub family_key: Option<FamilyKey>,
    pub started_at_ns: u128,
    pub exit_code: Option<i32>,
    pub finished_at_ns: Option<u128>,
    pub reflog_start_offsets: HashMap<String, u64>,
    pub saw_def_repo: bool,
    pub root_owns_repo: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TraceNormalizerState {
    pub pending: HashMap<String, PendingTraceCommand>,
    pub deferred_exits: HashMap<String, DeferredRootExit>,
    pub completed_roots: HashSet<String>,
    late_writers: merge_helpers::late::LateWriters,
    pub completed_root_order: VecDeque<String>,
    pub sid_to_worktree: HashMap<String, PathBuf>,
    pub sid_to_family: HashMap<String, FamilyKey>,
    pub prestart_root_cmd_names: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct DeferredRootExit {
    pub exit_code: i32,
    pub finished_at_ns: u128,
    pub is_atexit: bool,
}

pub struct TraceNormalizer<B: GitBackend> {
    pub(super) backend: Arc<B>,
    pub(super) state: TraceNormalizerState,
}

pub(super) const COMPLETED_ROOT_RETENTION_LIMIT: usize = 16_384;

impl<B: GitBackend> TraceNormalizer<B> {
    pub fn new(backend: Arc<B>) -> Self {
        Self {
            backend,
            state: TraceNormalizerState::default(),
        }
    }

    pub fn state(&self) -> &TraceNormalizerState {
        &self.state
    }

    pub(super) fn is_completed_root(&self, root_sid: &str) -> bool {
        self.state.completed_roots.contains(root_sid)
    }

    pub(super) fn mark_completed_root_with_limit(&mut self, root_sid: &str, limit: usize) {
        if self.state.completed_roots.insert(root_sid.to_string()) {
            self.state
                .completed_root_order
                .push_back(root_sid.to_string());
        }
        while self.state.completed_roots.len() > limit {
            let Some(oldest) = self.state.completed_root_order.pop_front() else {
                break;
            };
            self.state.completed_roots.remove(&oldest);
        }
    }

    pub(super) fn mark_completed_root(&mut self, root_sid: &str) {
        self.mark_completed_root_with_limit(root_sid, COMPLETED_ROOT_RETENTION_LIMIT);
    }

    /// Drops the state of roots whose connection closed before `atexit`.
    pub fn sweep_orphans_for_roots(&mut self, roots: &[String]) {
        for root_sid in roots {
            let pending = self.state.pending.remove(root_sid).is_some();
            // A non-atexit `exit` seen after `start` is deferred while the
            // command stays pending, so one root can own both entries.
            let deferred_exit = self.state.deferred_exits.remove(root_sid).is_some();
            if pending || deferred_exit {
                self.state.sid_to_worktree.remove(root_sid);
                self.state.sid_to_family.remove(root_sid);
                self.state.prestart_root_cmd_names.remove(root_sid);
            }
        }
    }

    pub(super) fn resolve_primary_hint(
        &self,
        root_cmd_name: Option<&str>,
        observed_child_commands: &[String],
        raw_argv: &[String],
        worktree: Option<&Path>,
        family_key: Option<&FamilyKey>,
    ) -> Result<Option<String>, GitAiError> {
        let argv_primary = trace_argv_primary_command(raw_argv);
        let selected = select_primary_command(root_cmd_name, observed_child_commands, raw_argv)
            .or_else(|| argv_primary.clone());
        let should_resolve_alias = match (&selected, &argv_primary) {
            // Keep child/root-derived command if it differs from the argv command.
            // Alias resolution should only rewrite the invoked command token.
            (Some(selected_cmd), Some(argv_cmd)) => selected_cmd == argv_cmd,
            (None, Some(_)) => true,
            _ => false,
        };
        if should_resolve_alias
            && let (Some(worktree), Some(_family)) = (worktree, family_key)
            && let Some(resolved) = self.backend.resolve_primary_command(worktree, raw_argv)?
        {
            return Ok(Some(resolved));
        }
        Ok(selected)
    }

    /// Resolves the root's alias hint once its repository is known and drops
    /// the result; finalization resolves it again. The early lookup stays
    /// because it is observable: an alias-config failure is reported on this
    /// frame, and the backend's stale-while-revalidate alias cache is warmed
    /// before finalization reads it.
    pub(super) fn warm_pending_alias_resolution(&self, root_sid: &str) -> Result<(), GitAiError> {
        let Some(pending) = self.state.pending.get(root_sid) else {
            return Ok(());
        };
        let (Some(worktree), Some(family)) =
            (pending.worktree.as_deref(), pending.family_key.as_ref())
        else {
            return Ok(());
        };
        self.resolve_primary_hint(
            pending.root_cmd_name.as_deref(),
            &pending.observed_child_commands,
            &pending.raw_argv,
            Some(worktree),
            Some(family),
        )?;
        Ok(())
    }

    pub fn ingest_payload(
        &mut self,
        payload: &serde_json::Value,
    ) -> Result<Option<NormalizedCommand>, GitAiError> {
        // Malformed-frame diagnostics are logged verbatim by the trace worker.
        let event = payload
            .get("event")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                super::state_error::state_error(
                    std::io::ErrorKind::InvalidData,
                    "trace payload missing event".to_string(),
                )
            })?;
        let sid = payload
            .get("sid")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                super::state_error::state_error(
                    std::io::ErrorKind::InvalidData,
                    "trace payload missing sid".to_string(),
                )
            })?;
        let root_sid = trace_root_sid(sid).to_string();
        if self.is_completed_root(&root_sid) {
            let Some((writer, finished)) = self
                .state
                .late_writers
                .observe(event, payload, sid, &root_sid)
            else {
                return Ok(None);
            };
            let writer_sid = writer.root_sid.clone();
            if self.is_completed_root(&writer_sid) || self.state.pending.contains_key(&writer_sid) {
                return Ok(None);
            }
            self.state.pending.insert(writer_sid.clone(), writer);
            return self.finalize_root_exit(&writer_sid, 0, finished);
        }
        let ts = payload_timestamp_ns(payload);

        if let Some(pending) = self.state.pending.get_mut(&root_sid) {
            if let Some(capture) = &mut pending.merge_helper {
                capture.observe(event, payload, sid, &root_sid);
            }
            pending.bisect_checkout.observe(payload, sid, &root_sid, ts);
            if let Some(capture) = &mut pending.filter_branch {
                capture.observe(event, payload, sid, &root_sid);
            }
        }

        match event {
            "region_enter" | "data" => {
                if let Some(pending) = self.state.pending.get_mut(&root_sid) {
                    if sid == root_sid && event == "region_enter" {
                        transport_targets::observe_fetch(pending, payload);
                    }
                    index_write::record(pending, payload, sid, &root_sid);
                }
                Ok(None)
            }
            "start" => self.handle_start(payload, sid, &root_sid, ts),
            "def_repo" => self.handle_def_repo(payload, sid, &root_sid),
            "cmd_name" => {
                self.observe_push_alias_name(payload, sid, &root_sid);
                self.handle_cmd_name(payload, sid, &root_sid)
            }
            "child_start" => {
                if sid == root_sid
                    && let Some(pending) = self.state.pending.get_mut(&root_sid)
                {
                    if pending.root_cmd_name.as_deref() == Some("stash") {
                        pending.stash_cleanup = pending
                            .stash_cleanup
                            .or_else(|| frame_helpers::stash_cleanup(payload));
                        return Ok(None);
                    }
                    if pending.root_cmd_name.as_deref() == Some("difftool")
                        && frame_helpers::directory_tool_started(payload, &pending.raw_argv)
                    {
                        pending.directory_tool_started = true;
                    }
                }
                self.capture_transport_target(payload, sid, &root_sid);
                Ok(None)
            }
            "exec" => Ok(None),
            "exit" => self.handle_exit(payload, sid, &root_sid, ts, false),
            "atexit" => self.handle_exit(payload, sid, &root_sid, ts, true),
            _ => Ok(None),
        }
    }
}
