use super::DaemonTelemetryWorkerHandle;
use crate::config::metrics_retention;
use crate::model::daemon_control::MetricsCompaction;

// Hold admission inside the blocking task, including after a client disconnect.
static COMPACT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

impl DaemonTelemetryWorkerHandle {
    pub(crate) async fn compact_metrics(&self) -> Result<MetricsCompaction, String> {
        let writer = self.stores.ok_or("metrics store unavailable")?.metrics;
        let permit = COMPACT
            .try_acquire()
            .map_err(|_| "metrics compaction is already running")?;
        if self.admission.as_ref().is_some_and(|a| a.is_closing()) {
            return Err("metrics writer is shutting down".into());
        }
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut db = writer.lock().map_err(|_| "metrics writer unavailable")?;
            db.compact(metrics_retention::from_disk()?)
        })
        .await
        .map_err(|_| "metrics compaction was interrupted".to_owned())?
    }

    pub(crate) async fn shutdown_metrics(&self) {
        let Some(admission) = &self.admission else {
            return;
        };
        // Keep the daemon ownership lock until the old maintenance task and
        // accepted writers have finished. A failed replay stays durable.
        let _interrupt = crate::model::repository::metrics_db::EvidenceWrite::begin();
        admission.stop().await;
        let _idle = COMPACT.acquire().await;
    }
}
