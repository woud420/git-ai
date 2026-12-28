use super::routed_children::is_routed_child;
use super::*;
use crate::error::GitAiError;
use crate::model::repository::error::PersistenceError;
use crate::operations::git::repo_state::common_dir_for_worktree;
use serde_json::{Value, json};
use std::sync::atomic::Ordering;

impl ActorDaemonCoordinator {
    pub(crate) fn enqueue_trace_payload(&self, payload: Value) -> Result<(), GitAiError> {
        let tx = self
            .trace_ingest_tx
            .get()
            .cloned()
            .ok_or_else(|| PersistenceError::Io {
                operation: "enqueue trace payload",
                path: String::new(),
                kind: std::io::ErrorKind::NotConnected,
                message: "trace ingest worker not started".to_string(),
            })?;
        let permit = match tx.try_reserve() {
            Ok(permit) => permit,
            Err(tokio::sync::mpsc::error::TrySendError::Closed(())) => {
                self.trace_ingest_worker_disconnects
                    .fetch_add(1, Ordering::Relaxed);
                tracing::error!(
                    component = "daemon",
                    phase = "enqueue_trace_payload",
                    reason = "ingest_worker_channel_closed",
                    "trace ingest queue send failed: worker may have crashed"
                );
                self.request_shutdown();
                return Err(PersistenceError::Io {
                    operation: "enqueue trace payload",
                    path: String::new(),
                    kind: std::io::ErrorKind::BrokenPipe,
                    message: "trace ingest queue send failed: worker may have crashed".to_string(),
                }
                .into());
            }
            Err(tokio::sync::mpsc::error::TrySendError::Full(())) => {
                self.trace_payloads_dropped_queue_full
                    .fetch_add(1, Ordering::Relaxed);
                tracing::error!(
                    component = "daemon",
                    phase = "enqueue_trace_payload",
                    reason = "ingest_worker_queue_full",
                    "trace ingest queue is full"
                );
                self.request_shutdown();
                return Err(PersistenceError::Io {
                    operation: "enqueue trace payload",
                    path: String::new(),
                    kind: std::io::ErrorKind::WouldBlock,
                    message: "trace ingest queue is full; daemon shutting down".to_string(),
                }
                .into());
            }
        };
        self.record_trace_payload_enqueued(&payload)?;
        let mut payload = payload;
        if let Some(object) = payload.as_object_mut()
            && object.get(TRACE_INGEST_SEQ_FIELD).is_none()
        {
            object.insert(
                TRACE_INGEST_SEQ_FIELD.to_string(),
                json!(self.next_trace_ingest_seq()),
            );
        }
        // Relaxed: this counter tracks in-flight count for monitoring; no
        // ordering dependency with any other atomic.
        self.queued_trace_payloads.fetch_add(1, Ordering::Relaxed);
        permit.send(payload);
        Ok(())
    }

    /// Waits until all trace payloads enqueued up to now have been processed
    /// by the ingest worker, and any identified trace root that may mutate refs
    /// has closed. This is a causal drain fence: it guarantees that trace2 data
    /// already visible to the daemon for prior mutating git operations has
    /// reached the family sequencer before returning.
    ///
    /// Accepted sockets with no complete trace2 root are not causal evidence for
    /// any repository family. They are tracked for connection cleanup, but must
    /// not globally block checkpoint/sync control requests.
    ///
    /// Used by checkpoint entry to ensure ordering: a checkpoint must not be
    /// processed until all causally-prior git operations have been ingested
    /// through their root `atexit`/connection-close boundary.
    pub(crate) async fn wait_for_trace_ingest_processed_through(&self) {
        self.wait_for_trace_ingest_drained(|coordinator| {
            coordinator.has_open_trace_roots_that_may_mutate_refs()
        })
        .await
    }

    /// Family-scoped drain fence for sync requests: waits for the ingest
    /// worker to catch up, but only blocks on open mutating roots that could
    /// affect `family` (unattributed roots fail closed). A long-running
    /// mutating command in one repository must not stall syncs of unrelated
    /// repositories served by the same daemon.
    pub(crate) async fn wait_for_trace_ingest_processed_through_family(&self, family: &str) {
        self.wait_for_trace_ingest_drained(|coordinator| {
            coordinator.has_open_trace_roots_that_may_mutate_family(family)
        })
        .await
    }

    async fn wait_for_trace_ingest_drained(&self, has_blocking_open_roots: impl Fn(&Self) -> bool) {
        loop {
            // Read the current high-water mark. Any payload enqueued before this
            // point has a seq <= this value. We need to wait until the ingest
            // worker has processed through at least this seq.
            let target = self.next_trace_ingest_seq.load(Ordering::Acquire) as u64;
            loop {
                let processed = self.processed_trace_ingest_seq.load(Ordering::Acquire) as u64;
                if processed >= target {
                    break;
                }
                let progress = self.trace_ingest_progress_notify.notified();
                tokio::select! {
                    _ = progress => {}
                    _ = self.wait_for_shutdown() => return,
                }
            }

            if !has_blocking_open_roots(self) {
                return;
            }

            let progress = self.trace_ingest_progress_notify.notified();
            if !has_blocking_open_roots(self) {
                return;
            }
            tokio::select! {
                _ = progress => {}
                _ = self.wait_for_shutdown() => return,
            }
        }
    }

    /// Prepares `payload` for ingestion and returns whether it should be
    /// enqueued.
    ///
    /// - `true`  — payload is for a mutating command; the caller MUST call
    ///   `enqueue_trace_payload`.
    /// - `false` — payload is for a definitely-read-only invocation; it was
    ///   handled inline and the caller MUST NOT enqueue it.
    ///
    /// Sequence numbers are allocated only after `enqueue_trace_payload` has
    /// reserved queue capacity, so the `processed_trace_ingest_seq` watermark
    /// used by checkpoint drain waits advances without unqueued gaps, and
    /// read-only invocations never perturb the ingest sequence counter.
    ///
    /// Along the way this tracks the trace2 root metadata needed for ordering
    /// and the read-only fast path. It deliberately does not read mutable
    /// repository state or inject daemon-derived repository/ref snapshots
    /// into the trace payload.
    pub(crate) fn prepare_trace_payload_for_ingest(&self, payload: &mut Value) -> bool {
        let event = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let sid = payload
            .get("sid")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if sid.is_empty() {
            return true;
        }

        let root = trace_root_sid(sid).to_string();
        let argv = trace_payload_argv(payload);
        let has_own_argv = !argv.is_empty();
        let early_primary =
            trace_payload_cmd_name(payload).or_else(|| trace_argv_primary_command(&argv));
        let event_is_read_only =
            trace_invocation_is_definitely_read_only(early_primary.as_deref(), &argv);
        let root_start = event == "start" && sid == root;
        // Only a root's own start frame records when the root began.
        let started_at_ns = if root_start {
            trace_payload_time_ns(payload)
        } else {
            None
        };
        // Nothing reads the repository of a read-only root: its frames are
        // never queued and the family fences skip it. The root's own start
        // frame settles that here; later frames learn it under the lock.
        let worktree_hint = if root_start && has_own_argv && event_is_read_only {
            None
        } else {
            trace_payload_worktree_hint(payload)
        };

        let mut ingress = match self.trace_ingress_state.lock() {
            Ok(guard) => guard,
            Err(_) => return true,
        };
        if sid != root
            && let Some(kind) = ingress.completed_roots.get(&root)
        {
            // An already closed helper can still have a writer on another
            // socket. Pass only its raw evidence to the worker. No repository
            // discovery, connection registration or root reactivation.
            return *kind == TraceRootKind::MergeHelper
                && matches!(
                    event,
                    "start" | "cmd_name" | "def_repo" | "region_enter" | "exit" | "atexit"
                );
        }
        let known_read_only_root = ingress.root_definitely_read_only.contains(&root);
        ingress
            .root_last_activity_ns
            .insert(root.clone(), now_unix_nanos() as u64);

        if root_start {
            let kind = match early_primary.as_deref() {
                Some("merge-index" | "merge-one-file" | "mergetool") => TraceRootKind::MergeHelper,
                _ => TraceRootKind::Ordinary,
            };
            ingress.roots_seen_own_start.insert(root.clone(), kind);
            let started_at_ns = started_at_ns.unwrap_or_else(now_unix_nanos);
            ingress
                .root_started_at_ns
                .entry(root.clone())
                .or_insert(started_at_ns);
        }

        if !known_read_only_root && let Some(worktree) = worktree_hint.clone() {
            if let Some(common_dir) = common_dir_for_worktree(&worktree) {
                let family = git_backend::family_key_for_common_dir(&common_dir).0;
                ingress.root_families.insert(root.clone(), family);
            }
            ingress.root_worktrees.insert(root.clone(), worktree);
        }

        // A root keeps its first classification, so later frames need one only
        // to decide the reflog capture on the root's own def_repo.
        let root_def_repo = sid == root && event == "def_repo";
        let (effective_primary, command_mutates_refs) =
            if root_def_repo || !ingress.root_mutating.contains_key(&root) {
                let effective_argv = if has_own_argv {
                    argv.as_slice()
                } else {
                    ingress
                        .root_argv
                        .get(&root)
                        .map(Vec::as_slice)
                        .unwrap_or_default()
                };
                let primary = early_primary.or_else(|| trace_argv_primary_command(effective_argv));
                let mutates = trace_invocation_may_mutate_refs(primary.as_deref(), effective_argv);
                (primary, mutates)
            } else {
                (None, false)
            };
        if root_start && has_own_argv {
            if event_is_read_only {
                ingress.root_definitely_read_only.insert(root.clone());
            }
            ingress.root_argv.insert(root.clone(), argv);
        }
        if let Some(primary) = effective_primary.as_deref() {
            ingress
                .root_mutating
                .entry(root.clone())
                .or_insert(command_mutates_refs);
            let target_repo_only = trace_command_uses_target_repo_context_only(Some(primary));
            ingress
                .root_target_repo_only
                .entry(root.clone())
                .or_insert(target_repo_only);
        }

        let terminal = is_terminal_root_trace_event(event, sid, &root);
        // Only the root's primary def_repo identifies its repository with
        // authority: -C can conflict with GIT_DIR, and children can use other repos.
        if root_def_repo
            && command_mutates_refs
            // Order optional notes export without reading unrelated local reflogs.
            && effective_primary.as_deref() != Some("send-pack")
            // Its notes sync needs ordering, but fetch-pack has no native ref
            // publication to capture on this latency-sensitive path.
            && effective_primary.as_deref() != Some("fetch-pack")
            // Restore joins mutation fences, but cannot move refs. Do not add
            // reflog reads to ingestion merely to order its workspace effect.
            && effective_primary.as_deref() != Some("restore")
            // Moving paths joins mutation fences, but cannot move refs either.
            && effective_primary.as_deref() != Some("mv")
            // Bisect uses its child receipt in the worker; ordering it must not
            // add reflog reads to the critical ingestion path.
            && effective_primary.as_deref() != Some("bisect")
            // A routed child adds no reflog reads to ingestion.
            && !is_routed_child(&root)
            && !ingress.root_reflog_start_offsets.contains_key(&root)
            && let Some(worktree) = worktree_hint
        {
            let offsets =
                crate::operations::daemon::ref_cursor::capture_reflog_start_offsets_for_worktree(
                    &worktree,
                );
            ingress
                .root_reflog_start_offsets
                .insert(root.clone(), offsets);
        }

        let read_only_root = event_is_read_only || known_read_only_root;
        // The caller drops read-only frames, so only a frame that will be
        // queued inherits its root's context, and one that carries its own
        // argv never takes the root's.
        let inherited = (!read_only_root).then(|| {
            (
                ingress
                    .root_argv
                    .get(&root)
                    .filter(|_| !has_own_argv)
                    .cloned(),
                ingress.root_started_at_ns.get(&root).copied(),
                ingress.root_reflog_start_offsets.get(&root).cloned(),
                ingress.root_worktrees.get(&root).cloned(),
            )
        });
        if terminal {
            ingress.root_worktrees.remove(&root);
            ingress.root_families.remove(&root);
            ingress.root_argv.remove(&root);
            ingress.root_started_at_ns.remove(&root);
            ingress.root_reflog_start_offsets.remove(&root);
            ingress.root_mutating.remove(&root);
            ingress.root_target_repo_only.remove(&root);
            ingress.root_last_activity_ns.remove(&root);
            ingress.root_definitely_read_only.remove(&root);
        }

        drop(ingress);

        if let Some(inherited) = inherited
            && let Some(object) = payload.as_object_mut()
        {
            if object.get("argv").is_none()
                && let Some(root_argv) = inherited.0
            {
                object.insert(TRACE_ROOT_ARGV_FIELD.to_string(), Value::from(root_argv));
            }
            if object.get(TRACE_ROOT_STARTED_AT_NS_FIELD).is_none()
                && let Some(started_at_ns) = inherited.1
            {
                let started_at_ns = u64::try_from(started_at_ns).unwrap_or(u64::MAX);
                object.insert(
                    TRACE_ROOT_STARTED_AT_NS_FIELD.to_string(),
                    json!(started_at_ns),
                );
            }
            if object.get(TRACE_ROOT_REFLOG_START_OFFSETS_FIELD).is_none()
                && let Some(offsets) = inherited.2
            {
                object.insert(
                    TRACE_ROOT_REFLOG_START_OFFSETS_FIELD.to_string(),
                    offsets.into_iter().collect(),
                );
            }
            if object.get(TRACE_ROOT_WORKTREE_FIELD).is_none()
                && object.get("worktree").is_none()
                && object.get("repo_working_dir").is_none()
                && let Some(worktree) = inherited.3
            {
                object.insert(
                    TRACE_ROOT_WORKTREE_FIELD.to_string(),
                    Value::from(worktree.to_string_lossy()),
                );
            }
        }

        !read_only_root
    }
}

#[cfg(test)]
mod tests;
