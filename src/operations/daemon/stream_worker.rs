//! Daemon-side transcript worker for sweep-based transcript discovery.
//!
//! Runs inside the daemon process with two event sources:
//! 1. **Checkpoint notifications** (Immediate priority, <100ms) - fired when `git-ai checkpoint` is called
//! 2. **Periodic sweeps** (Low priority, every 30min) - agent-specific discovery of all sessions

use crate::config;
use crate::model::authorship_log_serialization::generate_session_id;
use crate::model::repository::streams_db::StreamsDatabase;
use crate::model::stream_types::StreamError;
use crate::operations::daemon::telemetry_worker::DaemonTelemetryWorkerHandle;
use crate::operations::streams::agent::SHARED_STREAM_SESSION_ID;
pub use crate::operations::streams::timestamp::parse_event_timestamp as extract_event_timestamp;
use std::collections::{BinaryHeap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;
use tokio::sync::Notify;
use tokio::time::{Duration, interval};

mod checkpoint_notification;
#[cfg(test)]
mod checkpoint_notification_tests;
#[cfg(test)]
mod drain_tests;
mod enqueue;
mod handle;
mod process_session;
#[cfg(test)]
mod scheduling_tests;
#[cfg(test)]
mod subagent_sweep_tests;

use handle::{CheckpointNotification, DrainRequest, SweepRequest, SweepTriggerGate};
pub use handle::{StreamWorkerHandle, SweepTrigger};

/// Collection is opt-in per repository: a session's transcript may only be
/// processed when its working directory resolves to a repository allowed by
/// `allowed_repositories`. Sessions with no resolvable git repository are
/// skipped as well (fail closed).
pub(crate) fn transcript_collection_allowed(work_dir: Option<&Path>) -> bool {
    let Some(work_dir) = work_dir else {
        return false;
    };
    match crate::operations::git::repository::discover_repository_in_path_no_git_exec(work_dir) {
        Ok(repo) => repo.is_collection_allowed(&crate::config::Config::fresh()),
        Err(_) => false,
    }
}

/// Priority levels for processing tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
pub(super) enum Priority {
    Low = 2, // Sweep-discovered sessions
    Immediate = 0, // Checkpoint-triggered, process first
             // REMOVED: High = 1 (was polling)
}

/// Task to process a session's transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
pub(super) struct ProcessingTask {
    pub(super) priority: Priority,
    pub(super) session_id: String,
    pub(super) stream_kind: String,
    pub(super) tool: String,
    pub(super) trace_id: Option<String>,
    pub(super) tool_use_id: Option<String>,
    pub(super) canonical_path: PathBuf,
    pub(super) repo_work_dir: Option<PathBuf>,
    pub(super) retry_count: u32,
    #[cfg_attr(test, serde(skip))]
    pub(super) next_retry_at: Option<std::time::Instant>,
}

impl PartialOrd for ProcessingTask {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ProcessingTask {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Higher priority first (Immediate=0 < High=1 < Low=2)
        // Reverse comparison so smaller numeric value = higher priority = popped first from max-heap
        other
            .priority
            .cmp(&self.priority)
            .then_with(|| self.session_id.cmp(&other.session_id))
    }
}

/// Worker that processes transcript changes.
struct StreamWorker {
    streams_db: Arc<StreamsDatabase>,
    sweep_coordinator: crate::operations::daemon::sweep_coordinator::SweepCoordinator, // NEW
    priority_queue: BinaryHeap<ProcessingTask>,
    delayed_tasks: Vec<ProcessingTask>,
    in_flight: HashSet<(PathBuf, String)>,
    telemetry_handle: DaemonTelemetryWorkerHandle,
    shutdown_notify: Arc<Notify>,
    shutdown_flag: Arc<AtomicBool>,
    checkpoint_rx: tokio::sync::mpsc::UnboundedReceiver<CheckpointNotification>,
    sweep_rx: tokio::sync::mpsc::UnboundedReceiver<SweepRequest>,
    drain_rx: tokio::sync::mpsc::UnboundedReceiver<DrainRequest>,
    sweep_trigger_gate: SweepTriggerGate,
}

impl StreamWorker {
    /// Create a new transcript worker.
    #[allow(clippy::too_many_arguments)]
    fn new(
        streams_db: Arc<StreamsDatabase>,
        telemetry_handle: DaemonTelemetryWorkerHandle,
        shutdown_notify: Arc<Notify>,
        shutdown_flag: Arc<AtomicBool>,
        checkpoint_rx: tokio::sync::mpsc::UnboundedReceiver<CheckpointNotification>,
        sweep_rx: tokio::sync::mpsc::UnboundedReceiver<SweepRequest>,
        drain_rx: tokio::sync::mpsc::UnboundedReceiver<DrainRequest>,
        sweep_trigger_gate: SweepTriggerGate,
    ) -> Self {
        let sweep_coordinator =
            crate::operations::daemon::sweep_coordinator::SweepCoordinator::new(streams_db.clone());

        Self {
            streams_db,
            sweep_coordinator, // NEW
            priority_queue: BinaryHeap::new(),
            delayed_tasks: Vec::new(),
            in_flight: HashSet::new(),
            telemetry_handle,
            shutdown_notify,
            shutdown_flag,
            checkpoint_rx,
            sweep_rx,
            drain_rx,
            sweep_trigger_gate,
        }
    }

    /// Main processing loop.
    async fn run(mut self) {
        tracing::info!("transcript worker started");

        let sweep_enabled = config::Config::get().get_feature_flags().transcript_sweep;

        let mut sweep_ticker = interval(Duration::from_secs(30 * 60)); // NEW: 30 minutes

        // Skip the first immediate tick
        sweep_ticker.tick().await;

        // Run initial sweep on startup
        if sweep_enabled
            && self
                .sweep_trigger_gate
                .try_mark_sweep_at(Instant::now(), "initial")
            && let Err(e) = self.run_sweep(Priority::Low)
        {
            tracing::error!(error = %e, "initial sweep failed");
        }

        loop {
            self.promote_ready_delayed_tasks(Instant::now());
            let has_ready_task = !self.priority_queue.is_empty();
            let next_retry_at = if has_ready_task {
                None
            } else {
                self.next_delayed_task_at()
            };
            let retry_sleep = async {
                if let Some(at) = next_retry_at {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = self.shutdown_notify.notified() => {
                    tracing::info!("transcript worker received shutdown signal");
                    self.drain_immediate_tasks().await;
                    break;
                }
                _ = async {}, if has_ready_task => {
                    self.process_next_task().await;
                }
                _ = retry_sleep => {}
                _ = sweep_ticker.tick() => {  // NEW: sweep ticker
                    if sweep_enabled
                        && self
                            .sweep_trigger_gate
                            .try_mark_sweep_at(Instant::now(), "periodic")
                        && let Err(e) = self.run_sweep(Priority::Low)
                    {
                        tracing::error!(error = %e, "sweep failed");
                    }
                }
                Some(notification) = self.checkpoint_rx.recv() => {
                    self.handle_checkpoint_notification(notification);
                }
                Some(request) = self.sweep_rx.recv() => {
                    self.handle_sweep_request(request, sweep_enabled).await;
                }
                Some(request) = self.drain_rx.recv() => {
                    self.handle_drain_request(request, sweep_enabled).await;
                }
            }
        }

        tracing::info!("transcript worker shutdown complete");
    }

    fn promote_ready_delayed_tasks(&mut self, now: std::time::Instant) {
        let mut i = 0;
        while i < self.delayed_tasks.len() {
            if self.delayed_tasks[i].next_retry_at.is_none_or(|t| now >= t) {
                let task = self.delayed_tasks.swap_remove(i);
                self.priority_queue.push(task);
            } else {
                i += 1;
            }
        }
    }

    async fn handle_sweep_request(&mut self, request: SweepRequest, sweep_enabled: bool) {
        if sweep_enabled {
            tracing::info!(trigger = %request.trigger, "triggered transcript sweep requested");
            let result = self.run_sweep(request.priority);
            if let Err(e) = &result {
                tracing::error!(trigger = %request.trigger, error = %e, "triggered sweep failed");
            }
            if let Some(completion) = request.completion {
                let _ = completion.send(result.map(|_| ()));
            }
        } else {
            tracing::debug!(
                trigger = %request.trigger,
                "triggered transcript sweep skipped because transcript_sweep is disabled"
            );
            if let Some(completion) = request.completion {
                let _ = completion.send(Err("transcript_sweep feature is disabled".to_string()));
            }
        }
    }

    async fn handle_drain_request(&mut self, request: DrainRequest, sweep_enabled: bool) {
        // Checkpoint and sweep requests use separate channels from the drain
        // barrier, so consume ingress that was already queued before the barrier.
        while let Ok(notification) = self.checkpoint_rx.try_recv() {
            self.handle_checkpoint_notification(notification);
        }
        while let Ok(sweep_request) = self.sweep_rx.try_recv() {
            self.handle_sweep_request(sweep_request, sweep_enabled)
                .await;
        }

        // Process ready tasks, immediate priority first, until there is no
        // ready work and no in-flight processing. Failures keep their normal
        // retry handling: a drain outside shutdown must not consume a retry.
        while !self.priority_queue.is_empty() || !self.in_flight.is_empty() {
            self.process_next_task().await;
        }

        let _ = request.completion.send(());
    }

    fn next_delayed_task_at(&self) -> Option<std::time::Instant> {
        self.delayed_tasks
            .iter()
            .filter_map(|task| task.next_retry_at)
            .min()
    }

    /// Process the next task from the queue.
    async fn process_next_task(&mut self) {
        // Move any now-ready delayed tasks back to the priority queue
        let now = std::time::Instant::now();
        self.promote_ready_delayed_tasks(now);

        let Some(task) = self.priority_queue.pop() else {
            return;
        };

        // Check if task is ready to be processed (retry delay)
        if let Some(next_retry_at) = task.next_retry_at
            && now < next_retry_at
        {
            self.delayed_tasks.push(task);
            return;
        }

        if let Err(e) = self.run_task(&task, self.shutdown_flag.clone()).await {
            self.handle_processing_error(task, e);
        }
    }

    /// Run one task on the blocking pool (so the worker loop stays responsive),
    /// tracking it as in-flight meanwhile. A panic is reported as a fatal error.
    async fn run_task(
        &mut self,
        task: &ProcessingTask,
        shutdown_flag: Arc<AtomicBool>,
    ) -> Result<(), StreamError> {
        let in_flight_key = (task.canonical_path.clone(), task.stream_kind.clone());
        self.in_flight.insert(in_flight_key.clone());

        let db = self.streams_db.clone();
        let telemetry = self.telemetry_handle.clone();
        let task_clone = task.clone();
        let result = tokio::task::spawn_blocking(move || {
            Self::process_session_blocking(&db, &telemetry, &task_clone, &shutdown_flag)
        })
        .await;

        self.in_flight.remove(&in_flight_key);
        result.unwrap_or_else(|e| {
            tracing::error!(error = %e, session_id = %task.session_id, "task panicked");
            Err(StreamError::Fatal {
                message: format!("task panicked: {}", e),
            })
        })
    }

    /// Handle a processing error with exponential backoff.
    fn handle_processing_error(&mut self, task: ProcessingTask, error: StreamError) {
        match error {
            StreamError::Transient { message, .. } => {
                // Retry with exponential backoff: 5s, 30s, 5m, 30m
                let retry_count = task.retry_count + 1;
                let max_retries = 4;

                if retry_count >= max_retries {
                    tracing::error!(
                        session_id = %task.session_id,
                        error = %message,
                        "max retries exceeded, dropping task"
                    );
                    if let Err(e) = self.streams_db.record_error(
                        &task.session_id,
                        &task.stream_kind,
                        &task.canonical_path.display().to_string(),
                        &format!("max retries: {}", message),
                    ) {
                        tracing::warn!(session_id = %task.session_id, error = %e, "failed to record error in database");
                    }
                    return;
                }

                let delay = match retry_count {
                    1 => Duration::from_secs(5),
                    2 => Duration::from_secs(30),
                    3 => Duration::from_secs(5 * 60),
                    _ => Duration::from_secs(30 * 60),
                };

                tracing::warn!(
                    session_id = %task.session_id,
                    error = %message,
                    retry = retry_count,
                    delay_secs = delay.as_secs(),
                    "transient error, will retry"
                );

                // Re-queue with updated retry count and next_retry_at
                let mut retried_task = task;
                retried_task.retry_count = retry_count;
                retried_task.next_retry_at = Some(std::time::Instant::now() + delay);
                self.delayed_tasks.push(retried_task);
            }
            StreamError::Parse { line, message } => {
                // Parse errors are not retried
                tracing::error!(
                    session_id = %task.session_id,
                    line = line,
                    error = %message,
                    "parse error, skipping session"
                );
                if let Err(e) = self.streams_db.record_error(
                    &task.session_id,
                    &task.stream_kind,
                    &task.canonical_path.display().to_string(),
                    &format!("parse line {}: {}", line, message),
                ) {
                    tracing::warn!(session_id = %task.session_id, error = %e, "failed to record error in database");
                }
            }
            StreamError::Fatal { message } => {
                // Fatal errors are not retried
                tracing::error!(
                    session_id = %task.session_id,
                    error = %message,
                    "fatal error, skipping session"
                );
                if let Err(e) = self.streams_db.record_error(
                    &task.session_id,
                    &task.stream_kind,
                    &task.canonical_path.display().to_string(),
                    &format!("fatal: {}", message),
                ) {
                    tracing::warn!(session_id = %task.session_id, error = %e, "failed to record error in database");
                }
            }
        }
    }

    /// Drain immediate priority tasks before shutdown.
    async fn drain_immediate_tasks(&mut self) {
        let immediate_tasks = self.take_immediate_tasks();

        tracing::info!(tasks = immediate_tasks.len(), "draining immediate tasks");

        // Nothing runs after shutdown, so failures are logged rather than retried.
        // The worker's shutdown flag is already set; the drain runs to completion.
        for task in immediate_tasks {
            let not_stopping = Arc::new(AtomicBool::new(false));
            if let Err(e) = self.run_task(&task, not_stopping).await {
                tracing::error!(error = %e, session_id = %task.session_id, "drain task processing error");
            }
        }
    }

    /// Removes immediate tasks while preserving lower-priority work.
    fn take_immediate_tasks(&mut self) -> Vec<ProcessingTask> {
        let mut immediate_tasks = Vec::new();
        let mut retained_tasks = Vec::new();

        while let Some(task) = self.priority_queue.pop() {
            if task.priority == Priority::Immediate {
                immediate_tasks.push(task);
            } else {
                retained_tasks.push(task);
            }
        }
        self.priority_queue.extend(retained_tasks);

        let mut i = 0;
        while i < self.delayed_tasks.len() {
            if self.delayed_tasks[i].priority == Priority::Immediate {
                immediate_tasks.push(self.delayed_tasks.swap_remove(i));
            } else {
                i += 1;
            }
        }

        immediate_tasks
    }
}

/// Spawn the transcript worker.
pub fn spawn_stream_worker(
    streams_db: Arc<StreamsDatabase>,
    telemetry_handle: DaemonTelemetryWorkerHandle,
) -> StreamWorkerHandle {
    let shutdown_notify = Arc::new(Notify::new());
    let (checkpoint_tx, checkpoint_rx) = tokio::sync::mpsc::unbounded_channel();
    let (sweep_tx, sweep_rx) = tokio::sync::mpsc::unbounded_channel();
    let (drain_tx, drain_rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let sweep_trigger_gate = SweepTriggerGate::new();

    let worker = StreamWorker::new(
        streams_db,
        telemetry_handle,
        shutdown_notify.clone(),
        shutdown_flag.clone(),
        checkpoint_rx,
        sweep_rx,
        drain_rx,
        sweep_trigger_gate.clone(),
    );

    tokio::spawn(async move {
        worker.run().await;
    });

    StreamWorkerHandle {
        checkpoint_tx,
        sweep_tx,
        drain_tx,
        sweep_trigger_gate,
        shutdown_notify,
        shutdown_flag,
    }
}

#[cfg(test)]
fn make_worker(db: Arc<StreamsDatabase>) -> StreamWorker {
    let (_checkpoint_tx, checkpoint_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_sweep_tx, sweep_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_drain_tx, drain_rx) = tokio::sync::mpsc::unbounded_channel();
    StreamWorker::new(
        db,
        DaemonTelemetryWorkerHandle::new_noop(),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
        checkpoint_rx,
        sweep_rx,
        drain_rx,
        SweepTriggerGate::new(),
    )
}
