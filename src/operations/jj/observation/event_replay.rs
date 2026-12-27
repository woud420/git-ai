//! Read-only delivery of saved native admissions, independent of observation.

use super::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "event_replay_unix.rs"]
mod engine;

/// A native event identity, scoped to its registered source. Equal commit IDs,
/// file contents, timestamps or receipt generations are not event identities.
/// This native namespace is deliberately separate from Git Trace2 identities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JjOperationKey<'a> {
    source_id: &'a str,
    operation_id: &'a str,
}

impl<'a> JjOperationKey<'a> {
    pub fn source_id(self) -> &'a str {
        self.source_id
    }
    pub fn operation_id(self) -> &'a str {
        self.operation_id
    }
}

/// Hash-verified native operation evidence reachable from integrated heads.
/// Parent edges remain explicit, including virtual-root and baseline boundaries.
/// This is not a workspace transition, a rewrite claim or applied attribution.
/// Evidence may predate registration when a newly integrated branch requires old
/// ancestry; delivery is not proof of execution after the observation cutoff.
#[derive(Debug, Clone, Copy)]
pub struct JjOperationEvent<'a> {
    pub(super) source_id: &'a str,
    pub(super) evidence: &'a JjOperationEvidence,
}

impl<'a> JjOperationEvent<'a> {
    pub fn key(self) -> JjOperationKey<'a> {
        JjOperationKey {
            source_id: self.source_id,
            operation_id: &self.evidence.operation_id,
        }
    }
    pub fn evidence(self) -> &'a JjOperationEvidence {
        self.evidence
    }
}

#[derive(Debug)]
pub enum JjAdmissionReplayStep {
    Verifying,
    Admission(Box<ObservedJjSegment>),
    Finished,
}

/// Pins one saved observation frontier, verifies every admission in a bounded
/// first pass, then delivers them from generation one in a second pass. Each
/// call verifies at most one packet beside the latest/registration snapshot,
/// retaining only a bounded closure. Even complete v1 packets cannot bypass
/// the verification of earlier admissions in this event-delivery API.
///
/// A replacement consumer starts again at generation one. Returned source/op
/// keys support at-least-once deduplication, but this API neither records an
/// application cursor nor acknowledges credit. Any error requires a new replay.
/// Live physical/policy validation occurs at opening and completed replay; pure
/// dependency jobs perform no Git/jj work. Snapshots never survive a return.
pub struct JjAdmissionReplay {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    inner: engine::Replay,
}

impl JjAdmissionReplay {
    pub fn new(
        journal: JjObservationJournal,
        context: WorkspaceContext,
        config: &Config,
        deadline: Instant,
        reads: &mut ReadBudget,
    ) -> Result<Self, JjNativeAdmissionError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            Ok(Self {
                inner: engine::Replay::new(journal, context, config, deadline, reads)?,
            })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (journal, context, config, deadline, reads);
            Err(JjNativeAdmissionError::UnsupportedPlatform)
        }
    }

    /// Yields verification progress, one verified admission, or completion.
    /// No admission can be skipped to recover from missing/corrupt evidence.
    pub fn next(
        &mut self,
        config: &Config,
        deadline: Instant,
        reads: &mut ReadBudget,
    ) -> Result<JjAdmissionReplayStep, JjNativeAdmissionError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.inner.next(config, deadline, reads)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (config, deadline, reads);
            Err(JjNativeAdmissionError::UnsupportedPlatform)
        }
    }
}
