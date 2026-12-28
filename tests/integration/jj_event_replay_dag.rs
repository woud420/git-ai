use super::*;

#[test]
fn jj_event_replay_verifies_all_generations_before_delivery_and_yields_without_a_snapshot() {
    run_case("history:admission:event_replay:long", true, Policy::Root);
}

#[test]
fn jj_event_replay_preserves_divergent_heads_and_late_branch_parent_edges() {
    run_case("history:admission:event_replay:dag", false, Policy::Root);
}

fn observe(case: &Case, config: &Config, session: &mut JjObservationSession, heads: &[&str]) {
    case.heads(heads);
    assert!(matches!(
        session
            .step(config, deadline(), &mut admission_budget())
            .unwrap(),
        JjObservationStep::Admitted(_)
    ));
}

pub(super) fn run(case: &Case, config: &Config) {
    let (journal, saved, _) = initial(case, config);
    let a = native::rich_parent();
    write_records(case, std::slice::from_ref(&a));
    let mut observer = JjObservationSession::new(
        journal,
        case.context(),
        config,
        deadline(),
        &mut admission_budget(),
    )
    .unwrap();
    observe(case, config, &mut observer, &[&a.operation_id]);
    if case.name.ends_with(":dag") {
        let late = native::late_branch();
        write_records(case, &[native::first(), native::left(), late.clone()]);
        observe(
            case,
            config,
            &mut observer,
            &[&a.operation_id, &late.operation_id],
        );
        drop(observer);
        let mut replay = open(case, config);
        let first = next(&mut replay, config);
        assert_eq!(first.local_operations(), std::slice::from_ref(&a));
        let second = next(&mut replay, config);
        assert_eq!(second.receipt().captured_head_ids().len(), 2);
        assert_eq!(second.head_closures().len(), 2);
        assert_eq!(
            second.local_operations(),
            &[native::first(), native::left(), late.clone()]
        );
        assert_eq!(
            second.events().last().unwrap().evidence().parent_ids,
            [native::LEFT_ID]
        );
        for closure in second.head_closures() {
            if closure.head_id() == a.operation_id {
                assert_eq!(closure.reached_baseline_ids(), [MERGE_ID]);
                assert!(!closure.reaches_root());
            } else {
                assert_eq!(closure.head_id(), late.operation_id);
                assert!(closure.reached_baseline_ids().is_empty());
                assert!(closure.reaches_root());
            }
        }
        return;
    }
    for generation in 2..=70 {
        let head = if generation % 2 == 0 {
            MERGE_ID
        } else {
            &a.operation_id
        };
        observe(case, config, &mut observer, &[head]);
    }
    drop(observer);
    let mut replay = open(case, config);
    let mut verification_jobs = 0;
    let mut deliveries = 0;
    let mut first_key = None;
    for _ in 0..150 {
        let conn = case.sql();
        conn.busy_timeout(Duration::ZERO).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE; ROLLBACK").unwrap();
        match replay
            .next(config, deadline(), &mut admission_budget())
            .unwrap()
        {
            JjAdmissionReplayStep::Verifying => {
                assert_eq!(deliveries, 0, "unverified prefix escaped");
                verification_jobs += 1;
            }
            JjAdmissionReplayStep::Admission(segment) => {
                assert_eq!(
                    verification_jobs, 71,
                    "not every historical generation was verified first"
                );
                deliveries += 1;
                assert_eq!(segment.receipt().generation(), deliveries);
                if deliveries % 2 == 0 {
                    assert!(segment.local_operations().is_empty());
                } else if let Some(previous) = &first_key {
                    assert_eq!(&keys(&segment), previous);
                } else {
                    first_key = Some(keys(&segment));
                }
            }
            JjAdmissionReplayStep::Finished => {
                assert_eq!(deliveries, 70);
                assert!(
                    case.open()
                        .status(saved.source_id())
                        .unwrap()
                        .applied_heads
                        .is_empty()
                );
                return;
            }
        }
    }
    panic!("long event replay did not finish in bounded jobs");
}
