//! The handle other daemon code uses to reach the worker, and the messages it sends.

use super::Priority;
use crate::model::checkpoint_request::StreamFormat as CheckpointStreamFormat;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::Notify;
use tokio::time::Duration;

const TRIGGERED_SWEEP_COOLDOWN: Duration = Duration::from_secs(30);

/// Source of an explicit transcript sweep request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SweepTrigger {
    PostCommit,
    PostPush,
}

impl std::fmt::Display for SweepTrigger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PostCommit => f.write_str("post_commit"),
            Self::PostPush => f.write_str("post_push"),
        }
    }
}

pub(super) struct SweepRequest {
    pub(super) trigger: SweepTrigger,
    pub(super) priority: Priority,
    pub(super) completion: Option<std::sync::mpsc::Sender<Result<(), String>>>,
}

pub(super) struct DrainRequest {
    pub(super) completion: tokio::sync::oneshot::Sender<()>,
}

impl SweepRequest {
    fn normal(trigger: SweepTrigger) -> Self {
        Self {
            trigger,
            priority: Priority::Low,
            completion: None,
        }
    }
}

#[derive(Clone)]
pub(super) struct SweepTriggerGate {
    last_triggered_at: Arc<Mutex<Option<Instant>>>,
}

impl SweepTriggerGate {
    pub(super) fn new() -> Self {
        Self {
            last_triggered_at: Arc::new(Mutex::new(None)),
        }
    }

    fn try_trigger_at(
        &self,
        now: Instant,
        source: &str,
        trigger_action: impl FnOnce() -> bool,
    ) -> bool {
        let Ok(mut last_triggered_at) = self.last_triggered_at.lock() else {
            tracing::warn!("failed to lock transcript sweep trigger cooldown");
            return false;
        };

        if let Some(last) = *last_triggered_at {
            let elapsed = now.checked_duration_since(last).unwrap_or_default();
            if elapsed < TRIGGERED_SWEEP_COOLDOWN {
                tracing::debug!(
                    source,
                    elapsed_ms = elapsed.as_millis() as u64,
                    "transcript sweep trigger suppressed by cooldown"
                );
                return false;
            }
        }

        if !trigger_action() {
            return false;
        }

        *last_triggered_at = Some(now);
        true
    }

    pub(super) fn try_mark_sweep_at(&self, now: Instant, source: &str) -> bool {
        self.try_trigger_at(now, source, || true)
    }

    fn force_trigger_at(&self, now: Instant, trigger_action: impl FnOnce() -> bool) -> bool {
        let Ok(mut last_triggered_at) = self.last_triggered_at.lock() else {
            tracing::warn!("failed to lock transcript sweep trigger cooldown");
            return false;
        };

        if !trigger_action() {
            return false;
        }

        *last_triggered_at = Some(now);
        true
    }
}

/// Handle for sending checkpoint notifications and sweep requests to the worker.
#[derive(Clone)]
pub struct StreamWorkerHandle {
    pub(super) tokens: Option<super::super::token_worker::Handle>,
    pub(super) checkpoint_tx: tokio::sync::mpsc::UnboundedSender<CheckpointNotification>,
    pub(super) sweep_tx: tokio::sync::mpsc::UnboundedSender<SweepRequest>,
    pub(super) drain_tx: tokio::sync::mpsc::UnboundedSender<DrainRequest>,
    pub(super) sweep_trigger_gate: SweepTriggerGate,
    pub(super) shutdown_notify: Arc<Notify>,
    pub(super) shutdown_flag: Arc<AtomicBool>,
}

impl StreamWorkerHandle {
    /// Stop sessions in progress at their next batch, then drain and exit the worker.
    pub(crate) fn request_shutdown(&self) {
        self.shutdown_flag.store(true, Ordering::Relaxed);
        self.shutdown_notify.notify_one();
        if let Some(tokens) = &self.tokens {
            tokens.stop();
        }
    }

    /// Notify the worker that a checkpoint was recorded.
    #[allow(clippy::too_many_arguments)]
    pub fn notify_checkpoint(
        &self,
        session_id: String,
        tool: String,
        trace_id: String,
        tool_use_id: Option<String>,
        stream_path: PathBuf,
        stream_format: CheckpointStreamFormat,
        repo_work_dir: Option<PathBuf>,
        external_session_id: String,
        external_parent_session_id: Option<String>,
    ) {
        let notification = CheckpointNotification {
            session_id,
            tool,
            trace_id,
            tool_use_id,
            stream_path,
            stream_format,
            repo_work_dir,
            external_session_id,
            external_parent_session_id,
        };
        let _ = self.checkpoint_tx.send(notification);
    }

    /// Request a full sweep unless another sweep was triggered recently.
    ///
    /// Returns true when a request was sent to the worker, false when it was
    /// suppressed by the cooldown or the worker has already stopped.
    pub fn trigger_sweep(&self, trigger: SweepTrigger) -> bool {
        self.trigger_sweep_at(trigger, Instant::now())
    }

    /// Request a sweep for commit-time attribution recovery.
    ///
    /// This bypasses the user-facing cooldown because the caller performs its own
    /// short bounded wait for a repo-linked metric row, but still marks the gate
    /// so the regular post-commit sweep for the same command is suppressed.
    pub fn trigger_sweep_for_recovery(
        &self,
        trigger: SweepTrigger,
    ) -> Option<std::sync::mpsc::Receiver<Result<(), String>>> {
        let (completion_tx, completion_rx) = std::sync::mpsc::channel();
        let mut completion_tx = Some(completion_tx);
        let sent = self
            .sweep_trigger_gate
            .force_trigger_at(Instant::now(), || {
                self.sweep_tx
                    .send(SweepRequest {
                        trigger,
                        priority: Priority::Immediate,
                        completion: completion_tx.take(),
                    })
                    .is_ok()
            });
        sent.then_some(completion_rx)
    }

    pub(super) fn trigger_sweep_at(&self, trigger: SweepTrigger, now: Instant) -> bool {
        let source = trigger.to_string();
        self.sweep_trigger_gate.try_trigger_at(now, &source, || {
            self.sweep_tx.send(SweepRequest::normal(trigger)).is_ok()
        })
    }

    /// Request that the worker drain all ready processing tasks.
    ///
    /// Returns after the worker has finished processing all currently-enqueued
    /// ready tasks and any that are already in flight. Tasks backing off after
    /// a transient failure keep their retry schedule.
    pub async fn drain(&self) -> Result<(), String> {
        let (completion_tx, completion_rx) = tokio::sync::oneshot::channel();
        self.drain_tx
            .send(DrainRequest {
                completion: completion_tx,
            })
            .map_err(|_| "stream worker has stopped".to_string())?;
        completion_rx
            .await
            .map_err(|_| "stream worker drain was cancelled".to_string())?;
        if let Some(tokens) = &self.tokens {
            tokens.drain().await;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn for_test_sweep_triggers(
        sweep_tx: tokio::sync::mpsc::UnboundedSender<SweepRequest>,
    ) -> Self {
        let (checkpoint_tx, _checkpoint_rx) = tokio::sync::mpsc::unbounded_channel();
        let (drain_tx, _drain_rx) = tokio::sync::mpsc::unbounded_channel();
        Self {
            tokens: None,
            checkpoint_tx,
            sweep_tx,
            drain_tx,
            sweep_trigger_gate: SweepTriggerGate::new(),
            shutdown_notify: Arc::new(Notify::new()),
            shutdown_flag: Arc::new(AtomicBool::new(false)),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct CheckpointNotification {
    pub(super) session_id: String,
    pub(super) tool: String,
    pub(super) trace_id: String,
    pub(super) tool_use_id: Option<String>,
    pub(super) stream_path: PathBuf,
    pub(super) stream_format: CheckpointStreamFormat,
    pub(super) repo_work_dir: Option<PathBuf>,
    pub(super) external_session_id: String,
    pub(super) external_parent_session_id: Option<String>,
}
