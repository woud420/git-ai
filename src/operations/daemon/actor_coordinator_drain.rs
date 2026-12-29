use super::*;
use crate::error::GitAiError;
use crate::model::checkpoint_request::{
    CheckpointRequest, EXPLICIT_EDIT_CAPTURED_AT_MS, PreparedPathRole,
};
use crate::model::repository::error::PersistenceError;
use crate::model::working_log::CheckpointKind;
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{Mutex as AsyncMutex, oneshot};

struct FamilyEffectGuard<'a> {
    coordinator: &'a ActorDaemonCoordinator,
    family: String,
}

impl<'a> FamilyEffectGuard<'a> {
    fn new(coordinator: &'a ActorDaemonCoordinator, family: &str) -> Result<Self, GitAiError> {
        coordinator.begin_family_effect(family)?;
        Ok(Self {
            coordinator,
            family: family.to_string(),
        })
    }
}

impl Drop for FamilyEffectGuard<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.coordinator.end_family_effect(&self.family) {
            tracing::error!(%error, family = %self.family, "failed releasing family effect fence");
        }
    }
}

impl ActorDaemonCoordinator {
    pub(crate) async fn append_checkpoint_to_family_sequencer(
        &self,
        family: &str,
        request: CheckpointRequest,
        respond_to: Option<oneshot::Sender<Result<u64, GitAiError>>>,
    ) -> Result<(), GitAiError> {
        // Causal drain fence: ensure already-visible trace2 work has reached
        // the family sequencer before inserting this checkpoint.
        let unadmitted = AtomicCounterGuard::new(&self.checkpoint_requests_unadmitted);
        self.wait_for_trace_ingest_processed_through().await;
        drop(unadmitted);

        {
            let mut sequencers = self.family_sequencers_by_family.lock().map_err(|_| {
                PersistenceError::LockPoisoned {
                    what: "family sequencer map",
                }
            })?;
            let state = sequencers
                .entry(family.to_string())
                .or_insert_with(FamilySequencerState::new);
            state.insert_entry(
                now_unix_nanos(),
                FamilySequencerEntry::Checkpoint {
                    request: Box::new(request),
                    respond_to,
                },
            );
        }
        self.schedule_family_drain(family).await
    }

    /// Runs a family's drain on its own task so independent families make
    /// progress concurrently (the per-family exec lock still serializes work
    /// within a family). Concurrent schedules for the same family coalesce
    /// into one running task with a re-drain flag. Falls back to draining
    /// inline when no `Arc` self-reference was registered (bare unit-test
    /// coordinators), preserving their historical synchronous behavior.
    pub(crate) async fn schedule_family_drain(&self, family: &str) -> Result<(), GitAiError> {
        let Some(coordinator) = self.upgraded_self() else {
            return self.drain_ready_family_sequencer_entries(family).await;
        };

        Self::spawn_scheduled_family_drain(coordinator, family)
    }

    /// Schedule from an Arc-backed trace-ingest path. Unlike the bare unit-test
    /// fallback above, this can never execute a side effect inline on the
    /// latency-sensitive ingest worker.
    pub(crate) fn schedule_family_drain_detached(
        self: &std::sync::Arc<Self>,
        family: &str,
    ) -> Result<(), GitAiError> {
        Self::spawn_scheduled_family_drain(std::sync::Arc::clone(self), family)
    }

    fn spawn_scheduled_family_drain(
        coordinator: std::sync::Arc<Self>,
        family: &str,
    ) -> Result<(), GitAiError> {
        {
            let mut scheduled = coordinator.scheduled_family_drains.lock().map_err(|_| {
                PersistenceError::LockPoisoned {
                    what: "scheduled family drains",
                }
            })?;
            if let Some(redrain_requested) = scheduled.get_mut(family) {
                *redrain_requested = true;
                return Ok(());
            }
            scheduled.insert(family.to_string(), false);
        }

        let family = family.to_string();
        tokio::spawn(async move {
            loop {
                if let Err(error) = coordinator
                    .drain_ready_family_sequencer_entries(&family)
                    .await
                {
                    tracing::error!(%error, %family, "scheduled family drain failed");
                }
                let mut scheduled = match coordinator.scheduled_family_drains.lock() {
                    Ok(guard) => guard,
                    Err(poisoned) => poisoned.into_inner(),
                };
                match scheduled.get_mut(&family) {
                    Some(redrain_requested) if *redrain_requested => {
                        *redrain_requested = false;
                    }
                    _ => {
                        scheduled.remove(&family);
                        break;
                    }
                }
            }
        });
        Ok(())
    }

    pub(crate) fn side_effect_exec_lock(
        &self,
        family: &str,
    ) -> Result<Arc<AsyncMutex<()>>, GitAiError> {
        let mut map =
            self.side_effect_exec_locks
                .lock()
                .map_err(|_| PersistenceError::LockPoisoned {
                    what: "side effect lock map",
                })?;
        Ok(map
            .entry(family.to_string())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone())
    }

    pub(crate) async fn drain_ready_family_sequencer_entries(
        &self,
        family: &str,
    ) -> Result<(), GitAiError> {
        let exec_lock = self.side_effect_exec_lock(family)?;
        let _guard = exec_lock.lock().await;
        self.drain_ready_family_sequencer_entries_locked(family)
            .await
    }

    pub(crate) async fn drain_ready_family_sequencer_entries_locked(
        &self,
        family: &str,
    ) -> Result<(), GitAiError> {
        // Register before popping entries so completion fences can observe
        // either queued work or this in-flight pass, with no visibility gap.
        let _family_effect = FamilyEffectGuard::new(self, family)?;
        let mut ready: Vec<(u64, FamilySequencerEntry)> = Vec::new();
        {
            let mut map = self.family_sequencers_by_family.lock().map_err(|_| {
                PersistenceError::LockPoisoned {
                    what: "family sequencer map",
                }
            })?;
            let state = map
                .entry(family.to_string())
                .or_insert_with(FamilySequencerState::new);
            for order in self.ready_family_orders(family, state)? {
                let entry = state.take_ready_entry(&order);
                ready.push((order.ordinal, entry));
            }
        }

        if ready.is_empty() {
            return Ok(());
        }

        for (order, ready_entry) in ready {
            match ready_entry {
                FamilySequencerEntry::ReadyCommand(command) => {
                    let _side_effect_permit = self
                        .command_side_effect_semaphore
                        .acquire()
                        .await
                        .expect("command side-effect semaphore is never closed");
                    // Route the command under the family lock, then retain the
                    // applied value outside the side-effect panic boundary so
                    // every post-application outcome gets a completion record.
                    let application_result = {
                        let future = async {
                            let root_sid = command.root_sid.clone();
                            let commit_file_timestamp_snapshots =
                                self.take_cached_commit_file_timestamp_snapshots(&root_sid)?;
                            let applied = self.coordinator.route_command(*command).await?;
                            Ok::<_, GitAiError>((applied, commit_file_timestamp_snapshots))
                        };
                        let caught = std::panic::AssertUnwindSafe(future);
                        futures::FutureExt::catch_unwind(caught).await
                    };
                    match application_result {
                        Ok(Ok((applied, mut commit_file_timestamp_snapshots))) => {
                            let side_effect_result = {
                                let future = self.maybe_apply_side_effects_for_applied_command(
                                    Some(family),
                                    &applied,
                                    &mut commit_file_timestamp_snapshots,
                                );
                                let future = crate::operations::commit_links::OPERATION_TIME
                                    .scope(applied.command.finished_at_ns, future);
                                let caught = std::panic::AssertUnwindSafe(future);
                                match futures::FutureExt::catch_unwind(caught).await {
                                    Ok(result) => result,
                                    Err(panic_payload) => {
                                        let panic_msg = Self::panic_message(panic_payload);
                                        // This exact panic text is persisted through FamilyStatus.last_error.
                                        let error = GitAiError::Generic(format!(
                                            "daemon command side effect panic: {}",
                                            panic_msg
                                        ));
                                        tracing::error!(
                                            component = "daemon",
                                            phase = "command_side_effect",
                                            reason = "panic_in_side_effect",
                                            panic_msg = %panic_msg,
                                            %family,
                                            order,
                                            "command side effect panic"
                                        );
                                        Err(error)
                                    }
                                }
                            };
                            let side_effect_result = side_effect_result.and_then(|push| {
                                if let Some(push) = push {
                                    self.enqueue_notes_push(family, &applied, order, push)
                                } else {
                                    Ok(false)
                                }
                            });
                            if matches!(side_effect_result, Ok(true)) {
                                continue;
                            }
                            let side_effect_result = side_effect_result.map(|_| ());
                            self.record_and_log_side_effect_result(
                                family,
                                order,
                                "command_side_effect",
                                "command side effect failed",
                                &side_effect_result,
                            );
                            if let Err(error) = self.append_command_completion_log(
                                family,
                                &applied,
                                &side_effect_result,
                                order,
                            ) {
                                let _ = self.record_side_effect_error(family, order, &error);
                                tracing::error!(
                                    %error,
                                    %family,
                                    order,
                                    "command completion log write failed"
                                );
                            }
                        }
                        Ok(Err(error)) => {
                            self.record_and_log_side_effect_result::<()>(
                                family,
                                order,
                                "command_apply",
                                "command apply failed",
                                &Err(error),
                            );
                        }
                        Err(panic_payload) => {
                            let panic_msg = Self::panic_message(panic_payload);
                            // This exact panic text is persisted through FamilyStatus.last_error.
                            let error = GitAiError::Generic(format!(
                                "daemon command side effect panic: {}",
                                panic_msg
                            ));
                            let _ = self.record_side_effect_error(family, order, &error);
                            tracing::error!(
                                component = "daemon",
                                phase = "command_side_effect",
                                reason = "panic_in_side_effect",
                                panic_msg = %panic_msg,
                                %family,
                                order,
                                "command side effect panic"
                            );
                        }
                    }
                }
                FamilySequencerEntry::Checkpoint {
                    mut request,
                    respond_to,
                } => {
                    let repo_wd = request
                        .files
                        .first()
                        .map(|f| f.repo_work_dir.to_string_lossy().to_string())
                        .unwrap_or_default();
                    let checkpoint_file_paths: Vec<String> = request
                        .files
                        .iter()
                        .map(|f| f.path.to_string_lossy().to_string())
                        .collect();
                    let checkpoint_kind = request.checkpoint_kind;
                    let checkpoint_path_role = request.path_role;
                    let checkpoint_has_agent = request.agent_id.is_some();
                    let checkpoint_kind_str = format!("{:?}", checkpoint_kind);
                    // An agent's pre-edit covers only the named paths. A worktree
                    // watermark here would hide unrelated edits from later shell calls.
                    let can_advance_worktree =
                        checkpoint_kind == CheckpointKind::Human && !checkpoint_has_agent;

                    // Register pending AI edit state when an AI agent fires its
                    // pre-edit snapshot. This signals that an AI edit is in-flight.
                    // Identified by: WillEdit path_role + agent_id present (only AI
                    // agent presets have an agent_id on their pre-edit checkpoints).
                    if checkpoint_path_role == PreparedPathRole::WillEdit && checkpoint_has_agent {
                        self.register_pending_ai_edits(family, &checkpoint_file_paths);
                    }

                    // Filter out files with pending AI edits from KnownHuman checkpoints
                    // (spurious IDE save events that fire between pre/post-edit) and from
                    // pre-shell checkpoints (another agent's shell call starting between
                    // them). The edit's own post-edit checkpoint records those files.
                    let mut skipped_pending_files = false;
                    if checkpoint_kind == CheckpointKind::KnownHuman || request.is_pre_shell() {
                        let pending_files: Vec<String> = checkpoint_file_paths
                            .iter()
                            .filter(|f| self.file_has_pending_ai_edit(family, f))
                            .cloned()
                            .collect();
                        if !pending_files.is_empty() {
                            skipped_pending_files = true;
                            request.files.retain(|f| {
                                let path_str = f.path.to_string_lossy().to_string();
                                !pending_files.contains(&path_str)
                            });
                            tracing::debug!(
                                "[{}] Filtered {} file(s) with pending AI edits",
                                checkpoint_kind_str,
                                pending_files.len()
                            );
                            if request.files.is_empty() {
                                let log_entry = TestCompletionLogEntry {
                                    seq: 0,
                                    family_key: family.to_string(),
                                    kind: "checkpoint".to_string(),
                                    primary_command: Some("checkpoint".to_string()),
                                    test_sync_session: None,
                                    worktree_add_sid: None,
                                    exit_code: None,
                                    sync_tracked: true,
                                    status: "suppressed".to_string(),
                                    error: None,
                                    semantic_events: Vec::new(),
                                    commit_shas: Vec::new(),
                                    commit_skip_reason: None,
                                };
                                let _ = self.maybe_append_test_completion_log(family, &log_entry);
                                if let Some(respond_to) = respond_to {
                                    let _ = respond_to.send(Ok(0));
                                }
                                continue;
                            }
                        }
                    }

                    // While a pre-edit is pending, KnownHuman checkpoints for its files
                    // are dropped above. One already recorded came before the agent's
                    // edit, so the agent must not take it over.
                    if checkpoint_kind.is_ai()
                        && request.metadata.contains_key(EXPLICIT_EDIT_CAPTURED_AT_MS)
                        && checkpoint_file_paths
                            .iter()
                            .any(|f| self.file_has_pending_ai_edit(family, f))
                    {
                        request.metadata.remove(EXPLICIT_EDIT_CAPTURED_AT_MS);
                    }

                    // Recompute file paths after potential pending-edit filtering so
                    // watermark computation and clear_pending_ai_edits use the actual
                    // files that will be checkpointed.
                    let checkpoint_file_paths: Vec<String> = request
                        .files
                        .iter()
                        .map(|f| f.path.to_string_lossy().to_string())
                        .collect();

                    let should_log_completion = true; // Always log for test sync
                    tracing::info!(kind = %checkpoint_kind_str, repo = %repo_wd, "checkpoint start");
                    let checkpoint_start = std::time::Instant::now();
                    let mut applied_at = None;
                    let checkpoint_request = {
                        let future = async {
                            let seq = if repo_wd.is_empty() {
                                0
                            } else {
                                self.coordinator
                                    .apply_checkpoint(Path::new(&repo_wd))
                                    .await?
                                    .seq
                            };
                            applied_at =
                                side_effect_helpers::apply_checkpoint_request(&mut request)?;
                            Ok(seq)
                        };
                        let caught = std::panic::AssertUnwindSafe(future);
                        futures::FutureExt::catch_unwind(caught).await
                    };
                    let result = match checkpoint_request {
                        Ok(inner) => inner,
                        Err(panic_payload) => {
                            let panic_msg = Self::panic_message(panic_payload);
                            tracing::error!(
                                component = "daemon",
                                phase = "checkpoint_side_effect",
                                reason = "panic_in_side_effect",
                                panic_msg = %panic_msg,
                                %family,
                                order,
                                "checkpoint side effect panic"
                            );
                            // This exact panic text is surfaced in the checkpoint response.
                            Err(GitAiError::Generic(format!(
                                "daemon checkpoint panic: {}",
                                panic_msg
                            )))
                        }
                    };
                    let checkpoint_duration_ms = checkpoint_start.elapsed().as_millis();
                    if result.is_ok() {
                        tracing::info!(
                            kind = %checkpoint_kind_str,
                            repo = %repo_wd,
                            duration_ms = checkpoint_duration_ms as u64,
                            "checkpoint done"
                        );
                    }
                    if result.is_ok() {
                        // Clear pending AI edit state once the PostFileEdit completes.
                        if checkpoint_kind.is_ai()
                            && checkpoint_path_role == PreparedPathRole::Edited
                        {
                            self.clear_pending_ai_edits(family, &checkpoint_file_paths);
                        }
                        let per_file = if !checkpoint_file_paths.is_empty() {
                            compute_watermarks_from_stat(&repo_wd, &checkpoint_file_paths)
                        } else {
                            std::collections::HashMap::new()
                        };
                        // The worktree watermark covers every file, so it must not move
                        // past one that was skipped: later shell calls would miss it.
                        let per_worktree = if can_advance_worktree && !skipped_pending_files {
                            let now_ns = crate::model::clock::now_nanos();
                            std::collections::HashMap::from([(
                                worktree_state_key(Path::new(&repo_wd)),
                                now_ns,
                            )])
                        } else {
                            std::collections::HashMap::new()
                        };
                        if !per_file.is_empty() || !per_worktree.is_empty() {
                            let _ = self
                                .coordinator
                                .update_watermarks_family(
                                    Path::new(&repo_wd),
                                    crate::model::domain::WatermarkState {
                                        per_file,
                                        per_worktree,
                                    },
                                )
                                .await;
                        }
                    }
                    // Removed captured_checkpoint_id cleanup - no more captured checkpoints
                    self.record_and_log_side_effect_result(
                        family,
                        order,
                        "checkpoint_side_effect",
                        "checkpoint side effect failed",
                        &result,
                    );
                    if should_log_completion {
                        let log_entry = TestCompletionLogEntry {
                            seq: result.as_ref().copied().unwrap_or(0),
                            family_key: family.to_string(),
                            kind: "checkpoint".to_string(),
                            primary_command: Some("checkpoint".to_string()),
                            test_sync_session: None,
                            worktree_add_sid: None,
                            exit_code: None,
                            sync_tracked: true,
                            status: if result.is_ok() {
                                "ok".to_string()
                            } else {
                                "error".to_string()
                            },
                            error: result.as_ref().err().map(|error| error.to_string()),
                            semantic_events: Vec::new(),
                            commit_shas: Vec::new(),
                            commit_skip_reason: None,
                        };
                        if let Err(error) =
                            self.maybe_append_test_completion_log(family, &log_entry)
                        {
                            let _ = self.record_side_effect_error(family, order, &error);
                            tracing::error!(
                                %error,
                                %family,
                                order,
                                "checkpoint completion log write failed"
                            );
                        }
                    }
                    if let Some(respond_to) = respond_to {
                        let _ = respond_to.send(result);
                    }
                    // Only an applied edit can supply a link. The optional worker
                    // gets no file contents and cannot delay the response.
                    if let (Some(ts), Some(worker)) = (applied_at, &self.telemetry_worker) {
                        worker.queue_codex_checkpoint(family, *request, ts);
                    }
                }
                FamilySequencerEntry::Canceled => {}
                FamilySequencerEntry::PendingRoot { .. } => {}
            }
        }
        Ok(())
    }
}
