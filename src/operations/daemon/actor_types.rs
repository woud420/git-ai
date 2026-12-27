use crate::error::GitAiError;
use crate::model::checkpoint_request::CheckpointRequest;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, mpsc, oneshot};
use tokio::time::Duration;

#[doc(hidden)]
pub enum FamilySequencerEntry {
    PendingRoot {
        root_sid: String,
    },
    ReadyCommand(Box<crate::model::domain::NormalizedCommand>),
    Checkpoint {
        request: Box<CheckpointRequest>,
        respond_to: Option<oneshot::Sender<Result<u64, GitAiError>>>,
    },
    Canceled,
}

impl std::fmt::Debug for FamilySequencerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PendingRoot { .. } => write!(f, "PendingRoot"),
            Self::ReadyCommand(_) => write!(f, "ReadyCommand(..)"),
            Self::Checkpoint { .. } => write!(f, "Checkpoint {{ .. }}"),
            Self::Canceled => write!(f, "Canceled"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[doc(hidden)]
pub struct FamilySequencerOrder {
    pub(crate) started_at_ns: u128,
    pub(crate) ordinal: u64,
}

#[derive(Debug, Default)]
#[doc(hidden)]
pub struct FamilySequencerState {
    pub(crate) next_ordinal: u64,
    entries: BTreeMap<FamilySequencerOrder, FamilySequencerEntry>,
}

impl FamilySequencerState {
    pub(crate) fn new() -> Self {
        Self {
            next_ordinal: 1,
            ..Self::default()
        }
    }
    pub(crate) fn insert_entry(
        &mut self,
        started_at_ns: u128,
        entry: FamilySequencerEntry,
    ) -> FamilySequencerOrder {
        let order = FamilySequencerOrder {
            started_at_ns,
            ordinal: self.next_ordinal,
        };
        self.next_ordinal = self.next_ordinal.saturating_add(1);
        self.entries.insert(order, entry);
        order
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn ordered_entries(
        &self,
    ) -> impl ExactSizeIterator<Item = (&FamilySequencerOrder, &FamilySequencerEntry)> {
        self.entries.iter()
    }

    pub(super) fn has_non_pending_entries(&self) -> bool {
        self.entries
            .values()
            .any(|entry| !matches!(entry, FamilySequencerEntry::PendingRoot { .. }))
    }

    pub(super) fn replace_pending_root(
        &mut self,
        root_sid: &str,
        slot: &PendingRootSlot,
        replacement: FamilySequencerEntry,
    ) -> Result<(), GitAiError> {
        // Keep the established sequencing diagnostics on an inconsistent slot.
        match self.entries.get_mut(&slot.order) {
            Some(entry @ FamilySequencerEntry::PendingRoot { .. }) => {
                *entry = replacement;
                Ok(())
            }
            Some(_) => Err(GitAiError::Generic(format!(
                "sequencer entry for sid={} family={} order={:?} was not pending",
                root_sid, slot.family, slot.order
            ))),
            None => Err(GitAiError::Generic(format!(
                "missing pending root sequencer entry for sid={} family={} order={:?}",
                root_sid, slot.family, slot.order
            ))),
        }
    }

    pub(super) fn take_ready_entry(
        &mut self,
        order: &FamilySequencerOrder,
    ) -> FamilySequencerEntry {
        self.entries
            .remove(order)
            .expect("selected entry remains queued under the sequencer lock")
    }
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct PendingRootSlot {
    pub(crate) family: String,
    pub(crate) order: FamilySequencerOrder,
}

#[doc(hidden)]
pub(crate) struct AtomicCounterGuard<'a> {
    counter: &'a AtomicUsize,
}

impl<'a> AtomicCounterGuard<'a> {
    pub(crate) fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self { counter }
    }
}

impl Drop for AtomicCounterGuard<'_> {
    fn drop(&mut self) {
        let previous = self.counter.fetch_sub(1, Ordering::Relaxed);
        debug_assert!(previous > 0, "paired daemon counter underflowed");
    }
}

#[doc(hidden)]
pub type CommitFileTimestampSnapshotHandle = tokio::task::JoinHandle<
    Option<crate::operations::authorship::attribution_recovery::FileTimestampsByPath>,
>;
#[doc(hidden)]
pub type CommitFileTimestampSnapshotHandles = HashMap<String, CommitFileTimestampSnapshotHandle>;

#[doc(hidden)]
pub const COMMIT_FILE_TIMESTAMP_SNAPSHOT_WAIT: Duration = Duration::from_millis(500);
#[doc(hidden)]
pub const SESSION_EVENT_RECOVERY_PREFLIGHT_WAIT: Duration = Duration::from_secs(2);
#[doc(hidden)]
pub const SESSION_EVENT_RECOVERY_PREFLIGHT_POLL: Duration = Duration::from_millis(100);
/// Command side-effect passes can perform blocking Git work. Keep two of the
/// daemon runtime's four worker threads available for checkpoint and control
/// traffic even when many repository families are active.
#[doc(hidden)]
pub const COMMAND_SIDE_EFFECT_CONCURRENCY: usize = 2;

#[doc(hidden)]
pub struct CheckpointAdmissionGuard<'a> {
    pub(crate) coordinator: &'a ActorDaemonCoordinator,
}

impl Drop for CheckpointAdmissionGuard<'_> {
    fn drop(&mut self) {
        self.coordinator
            .pending_checkpoint_admissions
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

#[doc(hidden)]
pub fn run_blocking_side_effect<T>(operation: impl FnOnce() -> T) -> T {
    if tokio::runtime::Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(operation)
    } else {
        operation()
    }
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct PendingSquashMerge {
    pub(crate) source_head: String,
    pub(crate) onto: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingRebase {
    pub original_head: String,
    pub onto: Option<String>,
    pub range: crate::operations::authorship::rewrite::RebaseRange,
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct PendingCherryPickNoCommit {
    pub(crate) source_commits: Vec<String>,
    pub(crate) head: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TraceRootKind {
    Ordinary,
    MergeHelper,
}

#[derive(Debug, Default, Clone)]
#[doc(hidden)]
pub struct TraceIngressState {
    pub(crate) completed_roots: super::completed_roots::CompletedRoots<TraceRootKind>,
    pub(crate) routed_children: super::routed_children::RoutedChildren,
    pub(crate) roots_seen_own_start: HashMap<String, TraceRootKind>,
    pub(crate) root_worktrees: HashMap<String, PathBuf>,
    pub(crate) root_families: HashMap<String, String>,
    pub(crate) root_argv: HashMap<String, Vec<String>>,
    pub(crate) root_started_at_ns: HashMap<String, u128>,
    pub(crate) root_reflog_start_offsets: HashMap<String, HashMap<String, u64>>,
    pub(crate) root_mutating: HashMap<String, bool>,
    pub(crate) root_target_repo_only: HashMap<String, bool>,
    pub(crate) root_last_activity_ns: HashMap<String, u64>,
    /// Roots whose start event was identified as definitely read-only. All
    /// subsequent events for these roots (including exit) take the fast path.
    pub(crate) root_definitely_read_only: HashSet<String>,
    pub(crate) root_open_connections: HashMap<String, usize>,
    pub(crate) unidentified_open_connections: usize,
    pub(crate) root_close_markers_enqueued: HashSet<String>,
}

#[doc(hidden)]
pub struct ActorDaemonCoordinator {
    pub(crate) backend: Arc<crate::operations::daemon::git_backend::SystemGitBackend>,
    pub(crate) coordinator: Arc<
        crate::operations::daemon::coordinator::Coordinator<
            crate::operations::daemon::git_backend::SystemGitBackend,
        >,
    >,
    pub(crate) normalizer: super::normalizer_worker::TraceNormalizerWorker,
    pub(crate) pending_rebase_original_head_by_worktree: Mutex<HashMap<String, PendingRebase>>,
    pub(crate) pending_cherry_pick_sources_by_worktree: Mutex<HashMap<String, Vec<String>>>,
    pub(crate) pending_cherry_pick_no_commit_by_worktree:
        Mutex<HashMap<String, PendingCherryPickNoCommit>>,
    /// Successful direct index writes awaiting the next ordinary commit.
    pub(crate) explicit_index_writes:
        Mutex<HashMap<PathBuf, crate::operations::authorship::post_commit::IndexScope>>,
    pub(crate) pending_squash_merge_by_worktree: Mutex<HashMap<String, PendingSquashMerge>>,
    pub(crate) started_at: std::time::Instant,
    pub(crate) control_admission: super::control_admission::ControlAdmission,
    pub(crate) checkpoint_requests_outstanding: AtomicUsize,
    pub(crate) checkpoint_requests_unadmitted: AtomicUsize,
    pub(crate) checkpoint_requests_rejected: AtomicU64,
    pub(crate) trace_payloads_dropped_queue_full: AtomicU64,
    pub(crate) trace_ingest_worker_disconnects: AtomicU64,
    pub(crate) inflight_effects_by_family: Mutex<HashMap<String, usize>>,
    /// Files with an in-flight AI edit (PreFileEdit received, PostFileEdit not yet completed).
    /// Outer key: family. Inner key: absolute file path string. Value: registration timestamp (nanos).
    pub(crate) pending_ai_edits_by_family: Mutex<HashMap<String, HashMap<String, u128>>>,
    pub(crate) family_sequencers_by_family: Mutex<HashMap<String, FamilySequencerState>>,
    pub(crate) pending_root_slots_by_root: Mutex<HashMap<String, PendingRootSlot>>,
    pub(crate) commit_file_timestamp_snapshots_by_root:
        Mutex<HashMap<String, CommitFileTimestampSnapshotHandles>>,
    pub(crate) side_effect_errors_by_family: Mutex<HashMap<String, BTreeMap<u64, String>>>,
    pub(crate) error_log_policy: Mutex<super::error_log_policy::ErrorLogPolicy>,
    pub(crate) side_effect_exec_locks: Mutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    pub(crate) command_side_effect_semaphore: Semaphore,
    pub(crate) notes_push_queue: super::notes_push_queue::NotesPushQueue,
    /// Weak self-reference set by `register_self` after the coordinator is
    /// wrapped in its `Arc` (production daemons and full-daemon tests do
    /// this). Family drains are then scheduled on their own tasks so
    /// independent families progress concurrently; an unregistered
    /// coordinator (bare unit-test rigs) falls back to the historical inline
    /// drain.
    pub(crate) self_ref: std::sync::OnceLock<std::sync::Weak<ActorDaemonCoordinator>>,
    /// Coalescing state for scheduled family drains: present = a drain task
    /// is running for that family; `true` = re-drain requested while running.
    pub(crate) scheduled_family_drains: Mutex<HashMap<String, bool>>,
    pub(crate) bash_sessions: Mutex<crate::operations::daemon::bash_sessions::BashSessionState>,
    pub(crate) test_completion_log_dir: Option<PathBuf>,
    pub(crate) test_completion_log_lock: Mutex<()>,
    // OnceLock: set once at worker start, never cleared. The ingest worker
    // exits via the shutdown select! arm instead of relying on channel closure.
    pub(crate) trace_ingest_tx: std::sync::OnceLock<mpsc::Sender<Value>>,
    pub(crate) telemetry_worker:
        Option<crate::operations::daemon::telemetry_worker::DaemonTelemetryWorkerHandle>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) jj_observer: Option<Arc<super::jj_observer::Observer>>,
    pub(crate) stream_worker: Option<crate::operations::daemon::stream_worker::StreamWorkerHandle>,
    pub(crate) streams_db: Option<Arc<crate::model::repository::streams_db::StreamsDatabase>>,
    // Resolved once at daemon init; None in unit-test constructions (global() is the fallback).
    pub(crate) bash_history_db: Option<
        &'static std::sync::Mutex<crate::model::repository::bash_history_db::BashHistoryDatabase>,
    >,
    pub(crate) metrics_db:
        Option<&'static std::sync::Mutex<crate::model::repository::metrics_db::MetricsDatabase>>,
    pub(crate) next_trace_ingest_seq: AtomicUsize,
    pub(crate) queued_trace_payloads: AtomicUsize,
    pub(crate) queued_trace_payloads_by_root: Mutex<HashMap<String, usize>>,
    pub(crate) processed_trace_ingest_seq: AtomicUsize,
    pub(crate) trace_ingest_progress_notify: Notify,
    pub(crate) commit_editor_waits: Mutex<super::commit_editor_wait::CommitEditorWaits>,
    pub(crate) trace_ingress_state: Mutex<TraceIngressState>,
    pub(crate) accepting_checkpoints: AtomicBool,
    pub(crate) pending_checkpoint_admissions: AtomicUsize,
    pub(crate) shutting_down: AtomicBool,
    pub(crate) shutdown_action: AtomicU8,
    pub(crate) shutdown_notify: Notify,
    pub(crate) shutdown_condvar: std::sync::Condvar,
    pub(crate) shutdown_condvar_mutex: Mutex<()>,
    pub(crate) trace_health_pings_received: std::sync::atomic::AtomicU64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonExitAction {
    Stop,
    Restart,
    RestartAfterUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonSelfUpdateOutcome {
    Installed,
    NoUpdate,
    Failed,
}

impl DaemonExitAction {
    pub(crate) fn as_u8(self) -> u8 {
        match self {
            Self::Stop => 0,
            Self::Restart => 1,
            Self::RestartAfterUpdate => 2,
        }
    }

    pub(crate) fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Restart,
            2 => Self::RestartAfterUpdate,
            _ => Self::Stop,
        }
    }
}

#[doc(hidden)]
pub enum TracePayloadApplyOutcome {
    None,
    QueuedFamily,
}
