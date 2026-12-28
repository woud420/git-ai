use super::*;
use crate::model::repository::jj_observation_journal::native_admission::ReplaySelection;
use crate::operations::jj::admission::{unix::read_state_for_replay, verify};
use crate::operations::jj::observation::replay::{
    Prefix, Session, complete, extend, require_snapshot,
};
use crate::operations::jj::registration::unix::policy;

type E = JjNativeAdmissionError;

pub(super) struct Replay {
    session: Session,
    allowed: Vec<glob::Pattern>,
    excluded: Vec<glob::Pattern>,
    prefix: Option<Prefix>,
    epoch: Option<u64>,
    delivering: bool,
    failed: bool,
}

impl Replay {
    pub fn new(
        journal: JjObservationJournal,
        context: WorkspaceContext,
        config: &Config,
        deadline: Instant,
        reads: &mut ReadBudget,
    ) -> Result<Self, E> {
        Ok(Self {
            session: Session::new(journal, context, config, deadline, reads)?,
            allowed: config.allowed_repositories.clone(),
            excluded: config.exclude_repositories.clone(),
            prefix: None,
            epoch: None,
            delivering: false,
            failed: false,
        })
    }

    pub fn next(
        &mut self,
        config: &Config,
        deadline: Instant,
        reads: &mut ReadBudget,
    ) -> Result<JjAdmissionReplayStep, E> {
        if self.failed {
            return Err(E::Input("native event replay requires an explicit restart"));
        }
        let result = self.next_inner(config, deadline, reads);
        if result.is_err() {
            self.failed = true;
            self.prefix = None;
        }
        result
    }

    fn next_inner(
        &mut self,
        config: &Config,
        deadline: Instant,
        reads: &mut ReadBudget,
    ) -> Result<JjAdmissionReplayStep, E> {
        policy::require_opt_in(config)?;
        policy::check_deadline(deadline)?;
        // The live checks bind this replay to the policy used at opening.
        // A nonempty allowlist alone cannot authorize another delivery.
        if self.allowed != config.allowed_repositories
            || self.excluded != config.exclude_repositories
        {
            return Err(E::Input("native event replay repository policy changed"));
        }
        let delivered = self.prefix.as_ref().map_or(0, |p| p.cursor.generation());
        let finished = delivered == self.session.expected.generation();
        let selection = if finished {
            ReplaySelection::Latest
        } else {
            ReplaySelection::Generation(delivered + 1)
        };
        let (epoch, snapshot) = self.session.journal.read_replay_snapshot(
            self.session.expected.source_id(),
            self.session.registered.workspace_name(),
            selection,
            reads,
        )?;
        require_snapshot(
            &snapshot,
            &self.session.expected,
            self.session.receipt.as_deref(),
            &self.session.registered,
        )?;
        if self.epoch.is_some_and(|previous| previous != epoch) {
            return Err(E::Input("native event replay connection changed"));
        }
        self.epoch = Some(epoch);
        if finished {
            drop(snapshot);
            let live = read_state_for_replay(
                &self.session.journal,
                &self.session.context,
                config,
                deadline,
                reads,
            )?;
            if live.cursor() != &self.session.expected
                || live.registration().attachment_id() != self.session.registered.attachment_id()
                || live.registration().workspace_name() != self.session.registered.workspace_name()
            {
                return Err(E::Input("native event replay live scope changed"));
            }
            if !self.delivering {
                self.prefix = None;
                self.delivering = true;
                return Ok(JjAdmissionReplayStep::Verifying);
            }
            return Ok(JjAdmissionReplayStep::Finished);
        }
        let baseline = self.session.registered.baseline().receipt();
        let packet = snapshot
            .requested()
            .ok_or(E::Input("native event replay packet gap"))?;
        let expected_heads = self
            .prefix
            .as_ref()
            .map_or(baseline.captured_head_ids(), |prefix| {
                prefix.cursor.admitted_head_ids()
            });
        if packet.generation != delivered + 1
            || packet.record.expected_admission_generation != delivered
            || packet.record.expected_admitted_head_ids != expected_heads
        {
            return Err(E::Input("native event replay causal predecessor differs"));
        }
        let prefix = if packet.record.previous_admission_id.is_some() {
            extend(
                self.prefix
                    .as_ref()
                    .ok_or(E::Input("native event replay initial dependency gap"))?,
                packet,
            )?
        } else {
            Prefix {
                receipt: Some(packet.admission_id.clone()),
                cursor: verify::receipt(packet).cursor().clone(),
                frontier: complete(baseline, packet)?,
            }
        };
        if prefix.cursor.generation() == self.session.expected.generation()
            && (prefix.cursor != self.session.expected || prefix.receipt != self.session.receipt)
        {
            return Err(E::Input("native event replay final frontier differs"));
        }
        let closures = prefix.frontier.head_closures().to_vec();
        policy::check_deadline(deadline)?;
        if !self.delivering {
            self.prefix = Some(prefix);
            return Ok(JjAdmissionReplayStep::Verifying);
        }
        let (_, _, packet) = snapshot.into_requested();
        let packet = packet.ok_or(E::Input("native event replay packet was not retained"))?;
        let segment = ObservedJjSegment {
            receipt: verify::receipt(&packet),
            local_operations: packet.record.operations,
            head_closures: closures,
        };
        self.prefix = Some(prefix);
        Ok(JjAdmissionReplayStep::Admission(Box::new(segment)))
    }
}
