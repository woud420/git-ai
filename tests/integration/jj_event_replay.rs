use super::*;
use git_ai::operations::jj::observation::{
    JjAdmissionReplay, JjAdmissionReplayStep, JjObservationSession, JjObservationStep,
    ObservedJjSegment,
};

#[path = "jj_event_replay_dag.rs"]
mod dag;

#[test]
fn jj_event_replay_delivers_every_segment_in_order_after_partial_consumption_and_native_gc() {
    for colocated in [true, false] {
        run_case(
            "history:admission:event_replay:chain",
            colocated,
            Policy::Root,
        );
    }
}

#[test]
fn jj_event_replay_keeps_repeated_v1_operations_identical_and_preserves_parent_edges() {
    for kind in ["v1", "v1_gap"] {
        run_case(
            &format!("history:admission:event_replay:{kind}"),
            true,
            Policy::Root,
        );
    }
}

#[test]
fn jj_event_replay_rejects_short_budgets_missing_generations_and_external_changes() {
    for kind in ["budget", "missing", "external", "cursor", "policy"] {
        run_case(
            &format!("history:admission:event_replay:{kind}"),
            false,
            Policy::Root,
        );
    }
}

fn open(case: &Case, config: &Config) -> JjAdmissionReplay {
    JjAdmissionReplay::new(
        case.open(),
        case.context(),
        config,
        deadline(),
        &mut admission_budget(),
    )
    .unwrap()
}

fn next(replay: &mut JjAdmissionReplay, config: &Config) -> ObservedJjSegment {
    for _ in 0..200 {
        match replay
            .next(config, deadline(), &mut admission_budget())
            .unwrap()
        {
            JjAdmissionReplayStep::Verifying => {}
            JjAdmissionReplayStep::Admission(segment) => return *segment,
            JjAdmissionReplayStep::Finished => panic!("event replay skipped a saved admission"),
        }
    }
    panic!("bounded verification did not finish within the fixture limit")
}

fn keys(segment: &ObservedJjSegment) -> Vec<(String, String)> {
    segment
        .events()
        .map(|event| {
            let key = event.key();
            assert_eq!(key.operation_id(), event.evidence().operation_id);
            (key.source_id().to_owned(), key.operation_id().to_owned())
        })
        .collect()
}

pub(super) fn run(case: &Case, config: &Config) {
    if case.name.ends_with(":long") || case.name.ends_with(":dag") {
        return dag::run(case, config);
    }
    let (journal, saved, zero) = initial(case, config);
    let kind = case.name.rsplit(':').next().unwrap();
    if kind.starts_with("v1") {
        let mut journal = journal;
        let a = native::rich_parent();
        let b = native::rich_child();
        select(case, std::slice::from_ref(&a), &[&a.operation_id], None);
        let first = outcome(admit_now(case, &mut journal, config, &zero), false);
        select(case, std::slice::from_ref(&b), &[&b.operation_id], None);
        outcome(
            admit_now(case, &mut journal, config, first.current_cursor()),
            false,
        );
        if kind == "v1_gap" {
            case.sql()
                .execute("DELETE FROM jj_native_admissions WHERE generation=1", [])
                .unwrap();
            assert!(
                open(case, config)
                    .next(config, deadline(), &mut admission_budget())
                    .is_err(),
                "a complete latest v1 packet must not bypass earlier event history"
            );
            return;
        }
        let before = total_state(case);
        let mut replay = open(case, config);
        let first = next(&mut replay, config);
        let second = next(&mut replay, config);
        assert_eq!(first.receipt().generation(), 1);
        assert_eq!(second.receipt().generation(), 2);
        assert_eq!(keys(&first), keys(&second)[..1]);
        assert_eq!(second.local_operations(), &[a, b]);
        assert!(matches!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .unwrap(),
            JjAdmissionReplayStep::Finished
        ));
        assert!(
            total_state(case) == before,
            "event replay wrote durable state"
        );
        return;
    }
    let records = native::chain(257);
    write_records(case, &records);
    let mut observer = JjObservationSession::new(
        journal,
        case.context(),
        config,
        deadline(),
        &mut admission_budget(),
    )
    .unwrap();
    for head in [127, 256] {
        case.heads(&[&records[head].operation_id]);
        assert!(matches!(
            observer
                .step(config, deadline(), &mut admission_budget())
                .unwrap(),
            JjObservationStep::Admitted(_)
        ));
    }
    drop(observer);
    let mut replay = open(case, config);
    if kind == "budget" {
        assert!(
            replay
                .next(config, deadline(), &mut ReadBudget::new(1))
                .is_err()
        );
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err(),
            "failed replay must require an explicit restart"
        );
        assert_eq!(
            next(&mut open(case, config), config).receipt().generation(),
            1
        );
        return;
    }
    if kind == "missing" {
        case.sql()
            .execute("DELETE FROM jj_native_admissions WHERE generation=1", [])
            .unwrap();
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err()
        );
        return;
    }
    let first = next(&mut replay, config);
    assert_eq!(first.receipt().generation(), 1);
    assert_eq!(first.local_operations(), &records[..128]);
    assert!(
        keys(&first)
            .iter()
            .all(|(source, _)| source == saved.source_id())
    );
    if kind == "policy" {
        let path = case.test_home.join(".git-ai/config.json");
        let mut file: git_ai::config::FileConfig =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        file.exclude_repositories = Some(vec![case.root.to_str().unwrap().to_owned()]);
        fs::write(&path, serde_json::to_vec(&file).unwrap()).unwrap();
        let denied = Config::fresh();
        assert!(denied.has_allowed_repositories());
        assert!(
            JjAdmissionReplay::new(
                case.open(),
                case.context(),
                &denied,
                deadline(),
                &mut admission_budget()
            )
            .is_err(),
            "the new policy must actually exclude this workspace"
        );
        assert!(
            replay
                .next(&denied, deadline(), &mut admission_budget())
                .is_err(),
            "a new exclusion must take effect before yielding another segment"
        );
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err(),
            "changing policy requires a new replay"
        );
        return;
    }
    if kind == "external" {
        let external = case.sql();
        external
            .execute(
                "UPDATE jj_native_admissions SET checksum=checksum||'x' WHERE generation=1",
                [],
            )
            .unwrap();
        external
            .execute(
                "UPDATE jj_native_admissions SET checksum=substr(checksum,1,64) WHERE generation=1",
                [],
            )
            .unwrap();
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err()
        );
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err()
        );
        assert_eq!(keys(&next(&mut open(case, config), config)), keys(&first));
        return;
    }
    if kind == "cursor" {
        let mut observer = JjObservationSession::new(
            case.open(),
            case.context(),
            config,
            deadline(),
            &mut admission_budget(),
        )
        .unwrap();
        while matches!(
            observer
                .replay_step(config, deadline(), &mut admission_budget())
                .unwrap(),
            JjObservationStep::Replaying
        ) {}
        case.heads(&[MERGE_ID]);
        assert!(matches!(
            observer
                .step(config, deadline(), &mut admission_budget())
                .unwrap(),
            JjObservationStep::Admitted(_)
        ));
        assert!(
            replay
                .next(config, deadline(), &mut admission_budget())
                .is_err()
        );
        return;
    }
    // No snapshot or writer reservation may survive a yielded admission.
    case.sql()
        .execute_batch("BEGIN IMMEDIATE; ROLLBACK")
        .unwrap();
    // The consumer stops after receiving the first admission. A replacement
    // reader must redeliver that same event key before continuing to the second.
    drop(replay);
    let mut replay = open(case, config);
    assert_eq!(keys(&next(&mut replay, config)), keys(&first));
    let second = next(&mut replay, config);
    assert_eq!(second.receipt().generation(), 2);
    assert_eq!(second.local_operations(), &records[128..]);
    assert!(matches!(
        replay
            .next(config, deadline(), &mut admission_budget())
            .unwrap(),
        JjAdmissionReplayStep::Finished
    ));
    drop(replay);
    for record in &records[..256] {
        fs::remove_file(op_path(case, &record.operation_id)).unwrap();
    }
    let before = total_state(case);
    // Persisted bytes also recover the same keys after native history GC.
    let mut restarted = open(case, config);
    assert_eq!(keys(&next(&mut restarted, config)), keys(&first));
    assert_eq!(keys(&next(&mut restarted, config)), keys(&second));
    assert!(matches!(
        restarted
            .next(config, deadline(), &mut admission_budget())
            .unwrap(),
        JjAdmissionReplayStep::Finished
    ));
    assert!(total_state(case) == before);
    assert!(
        case.open()
            .status(saved.source_id())
            .unwrap()
            .applied_heads
            .is_empty()
    );
}
