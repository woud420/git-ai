// Submodules declared before the original extraction (pre-existing).
pub mod analyzers;
pub mod bash_sessions;
pub mod checkpoint;
pub mod checkpoint_transport;
pub mod control_api;
pub mod coordinator;
pub mod daemon_log_layer;
pub mod family_actor;
pub mod git_backend;
pub mod global_actor;
pub mod reducer;
pub mod ref_cursor;
mod reset_discard;
pub mod rewrite_metrics;
pub mod sentry_layer;
pub mod stream_worker;
pub mod sweep_coordinator;
pub mod telemetry_handle;
pub mod telemetry_worker;
pub mod test_sync;
mod token_retention;
mod token_worker;
pub mod trace_normalizer;
pub mod transcript_redaction;

// New submodules created by decomposing the monolithic daemon.rs body.
// The impl-block-only modules (actor_coordinator_*) add methods to
// ActorDaemonCoordinator; they need no re-export since callers access those
// methods via the type itself.
pub(crate) mod actor_coordinator_base;
pub(crate) mod actor_coordinator_control;
pub(crate) mod actor_coordinator_control_requests;
pub(crate) mod actor_coordinator_drain;
pub(crate) mod actor_coordinator_fences;
pub(crate) mod actor_coordinator_ingest;
pub(crate) mod actor_coordinator_query;
pub(crate) mod actor_coordinator_rewrites;
pub(crate) mod actor_coordinator_seq;
pub(crate) mod actor_coordinator_side_effects;
pub(crate) mod actor_coordinator_trace;
pub(crate) mod actor_coordinator_worktree;
pub(crate) mod actor_types;
mod completed_roots;
pub(crate) mod routed_children;
// Compiled out of test-support library builds: the checkpoint path's
// test-support stub never consults the limiter, while lib unit tests
// (cfg(test)) exercise it directly.
#[cfg(any(test, not(feature = "test-support")))]
pub(crate) mod agent_usage_limiter;
pub(crate) mod attribution_self_check;
pub(crate) mod error_log_policy;
// The outbox publish/consume storage layer is unix-only; on other platforms
// clients get UnsupportedPlatform at publish time and there is nothing to
// replay.
pub(crate) mod checkout_discard;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod checkpoint_outbox_worker;
pub(crate) mod checkpoint_stream_authority;
pub(crate) mod cherry_pick_helpers;
pub(crate) mod client_helpers;
pub(crate) mod commit_editor_wait;
pub(crate) mod control_admission;
pub(crate) mod control_connection;
pub(crate) mod daemon_config;
mod git_history;
pub(crate) mod git_op_side_effects;
pub(crate) mod health;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod jj_observer;
pub(crate) mod jj_observer_control;
pub(crate) mod json_lines;
pub(crate) mod lifecycle;
pub(crate) mod log_setup;
pub(crate) mod memory_watchdog;
pub(crate) mod mv_carryover;
pub(crate) mod normalizer_worker;
mod notes_push_queue;
mod orphan_branch;
pub(crate) mod parent_diff_batch;
pub(crate) mod revert_rebase_helpers;
pub(crate) mod self_check;
pub(crate) mod side_effect_helpers;
#[cfg(feature = "test-support")]
mod side_effect_test_hooks;
pub(crate) mod side_effects_commit;
pub(crate) mod side_effects_git_ops;
pub(crate) mod socket_health;
pub(crate) mod socket_listeners;
pub(crate) mod state_error;
mod stranded_working_log;
mod switch_discard;
pub(crate) mod trace2_validation;
pub(crate) mod trace_connection;
pub(crate) mod trace_helpers;
pub(crate) mod transport_error;
mod transport_notes;
mod working_log_discard;
mod workspace_side_effects;
mod worktree_add;

// Re-export types and functions that external code accesses as
// `crate::operations::daemon::X`.  Only modules that define such public items
// need a glob re-export here; impl-block-only modules are omitted.
#[doc(hidden)]
pub use actor_types::*;
pub use checkpoint_transport::{
    CheckpointTransport, send_checkpoint_delivery, send_checkpoint_delivery_with_transport,
};
#[doc(hidden)]
pub use client_helpers::*;
#[doc(hidden)]
pub use control_connection::*;
#[doc(hidden)]
pub use daemon_config::*;
#[doc(hidden)]
pub use git_op_side_effects::*;
#[doc(hidden)]
pub use json_lines::*;
#[doc(hidden)]
pub use lifecycle::*;
#[doc(hidden)]
pub use log_setup::*;
#[doc(hidden)]
pub use side_effect_helpers::*;
#[doc(hidden)]
pub use socket_listeners::*;
#[doc(hidden)]
pub use trace_connection::*;
#[doc(hidden)]
pub use trace_helpers::*;

// Public re-exports (original, unchanged).
pub use control_api::{
    BashSessionQueryResponse, BashSnapshotQueryResponse, ControlRequest, ControlResponse,
    FamilyStatus,
};
// `TelemetryEnvelope` is a pure DTO owned by `model`; re-exported here so the
// existing `operations::daemon::TelemetryEnvelope` path keeps resolving.
pub use crate::model::telemetry::TelemetryEnvelope;

// Test modules.
#[cfg(test)]
mod checkpoint_stream_authority_tests;
#[cfg(test)]
mod stream_worker_tests;
#[cfg(test)]
mod telemetry_worker_tests;

#[cfg(test)]
mod tests_completed_roots;
#[cfg(test)]
mod tests_coordinator;
#[cfg(test)]
mod tests_coordinator_drain;
#[cfg(test)]
mod tests_coordinator_fences;
#[cfg(test)]
mod tests_daemon_units;
#[cfg(test)]
mod tests_fetch_pack;
#[cfg(test)]
pub(crate) mod tests_fixtures;
#[cfg(test)]
mod tests_ingress;
#[cfg(test)]
mod tests_reflog_origin;
#[cfg(test)]
mod tests_send_pack;
