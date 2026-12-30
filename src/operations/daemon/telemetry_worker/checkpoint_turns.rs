//! A bounded, local queue. No checkpoint payload enters the telemetry buffer.
use super::{DaemonTelemetryWorkerHandle, MetricsDbHandle};
use crate::config::Config;
use crate::model::checkpoint_request::CheckpointRequest;
use crate::operations::codex_turns::{PendingEdit, authorized_edits};
use tokio::sync::{mpsc, oneshot};

pub(super) enum Message {
    Edit(Box<PendingEdit>),
    Drain(oneshot::Sender<()>),
}

impl DaemonTelemetryWorkerHandle {
    pub(crate) fn queue_codex_checkpoint(&self, family: &str, request: CheckpointRequest, ts: u64) {
        if let Some(tx) = &self.checkpoint_tx
            && let Some(edit) = PendingEdit::from_applied(family, request, ts)
            && tx.try_send(Message::Edit(Box::new(edit))).is_err()
        {
            tracing::warn!("skipping Codex turn link: local queue unavailable");
        }
    }

    pub(super) async fn drain_checkpoint_turns(&self) {
        if let Some(tx) = &self.checkpoint_tx {
            let (done, rx) = oneshot::channel();
            if tx.send(Message::Drain(done)).await.is_ok() {
                let _ = rx.await;
            }
        }
    }
}

pub(super) fn spawn(db: MetricsDbHandle) -> mpsc::Sender<Message> {
    let (tx, mut rx) = mpsc::channel(256);
    tokio::spawn(async move {
        let mut messages = Vec::new();
        while rx.recv_many(&mut messages, 64).await != 0 {
            let mut edits = Vec::new();
            let mut drains = Vec::new();
            for message in messages.drain(..) {
                match message {
                    Message::Edit(edit) => edits.push(*edit),
                    Message::Drain(done) => drains.push(done),
                }
            }
            if !edits.is_empty() {
                let result = tokio::task::spawn_blocking(move || {
                    let edits = authorized_edits(&edits, &Config::fresh());
                    edits.is_empty()
                        || db
                            .lock()
                            .is_ok_and(|mut db| db.store_codex_checkpoints(&edits).is_ok())
                })
                .await;
                if !matches!(result, Ok(true)) {
                    tracing::warn!("failed to persist local Codex checkpoint batch");
                }
            }
            for done in drains {
                let _ = done.send(());
            }
        }
    });
    tx
}
