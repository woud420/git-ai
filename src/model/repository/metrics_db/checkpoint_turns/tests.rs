use super::*;
use crate::model::repository::metrics_db::test_support::{
    event_json, pending_event_jsons, unix_now,
};

fn scope() -> Scope {
    Scope {
        project: "/repo/.git".into(),
        workspace: "/repo".into(),
    }
}

fn edit(now: u64) -> AppliedEdit {
    AppliedEdit {
        session: "s_example".into(),
        trace: "t_example".into(),
        delivery: "delivery".into(),
        hook_turn: None,
        conversation: "thread".into(),
        call: "call_one".into(),
        kind: "file_edit".into(),
        observed_ts: now,
    }
}

fn items() -> ItemBatch {
    ItemBatch {
        scope: scope(),
        conversation: "thread".into(),
        contexts: vec![],
        catalog: vec![],
        items: vec![CompletedItem {
            index: 1,
            call: "call_one".into(),
            turn: Some("turn".into()),
            kind: Some("file_edit"),
            interval: Some((42, 47)),
            read_paths: vec![],
        }],
    }
}

fn lookup(db: &MetricsDatabase, cutoff: u64) -> Resolution {
    db.codex_checkpoint_turns(&scope(), &[("s_example", "t_example")], cutoff)
        .unwrap()
        .remove(0)
}

#[test]
fn replay_in_another_worktree_cannot_replace_a_verified_turns_prompt() {
    use super::super::skill_turns::SkillTurn;
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let now = unix_now();
    db.store_codex_checkpoints(&[(scope(), edit(now))]).unwrap();
    db.insert_with_items(&vec![event_json(now as u32); 2], None, Some(&items()))
        .unwrap();
    let mut row = SkillTurn {
        conversation: "thread".into(),
        turn: "turn".into(),
        scope: "repo".into(),
        name: "alpha".into(),
        timestamp_ms: Some(1000),
        last_timestamp_ms: Some(1000),
        workspace: scope().workspace,
        project: scope().project,
        prompt_id: Some("original".into()),
        explicit: true,
        implicit: false,
        definition: None,
    };
    db.persist_skill_turns(std::slice::from_ref(&row), &[])
        .unwrap();
    let before = lookup(&db, 0);
    assert!(matches!(&before, Resolution::Verified(link) if link.skills.len() == 1));
    row.prompt_id = Some("foreign".into());
    row.implicit = true;
    for (workspace, project) in [("/other", "/repo/.git"), ("/repo", "/other/.git")] {
        row.workspace = workspace.into();
        row.project = project.into();
        db.persist_skill_turns(std::slice::from_ref(&row), &[])
            .unwrap();
        assert_eq!(lookup(&db, 0), before);
    }
}

#[test]
fn lookup_plan_seeks_full_keys_for_each_requested_trace() {
    check_plan(
        LOOKUP,
        &[("c", "trace_id"), ("i", "tool_use_id"), ("s", "turn_id")],
    );
    check_plan(
        TURN_DETAILS,
        &[
            ("i", "turn_id"),
            ("catalog", "path_hash"),
            ("exported", "tool_use_id"),
        ],
    );
}

fn check_plan(query: &str, keys: &[(&str, &str)]) {
    let (db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let plan = db
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
        .unwrap()
        .query_map(params!["p", "w", "[]", 0], |r| r.get::<_, String>(3))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
        .join("\n");
    for (alias, last_column) in keys {
        assert!(
            plan.lines()
                .any(|line| line.starts_with(&format!("SEARCH {alias} "))
                    && line.contains(&format!("{last_column}=?"))),
            "{plan}"
        );
    }
}

#[test]
fn only_retained_unambiguous_manifest_matches_and_successful_exports_count() {
    use super::super::skill_turns::ExportedTool;
    let (mut db, dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let now = unix_now();
    let events = [event_json((now - 100) as u32), event_json(now as u32)];
    db.store_codex_checkpoints(&[(scope(), edit(now))]).unwrap();
    let mut catalog = items();
    catalog.items.clear();
    catalog.catalog.push((0, "digest".into(), "alpha".into()));
    db.insert_with_items(&events, None, Some(&catalog)).unwrap();
    drop(db);
    let mut db = MetricsDatabase::open_at_path(&dir.path().join("metrics.db")).unwrap();
    let mut batch = items();
    batch.items.push(CompletedItem {
        index: 1,
        call: "read".into(),
        turn: Some("turn".into()),
        kind: Some("bash"),
        interval: Some((2, 3)),
        read_paths: vec!["digest".into()],
    });
    batch.items.push(CompletedItem {
        index: 1,
        call: "failed".into(),
        turn: Some("turn".into()),
        kind: None,
        interval: None,
        read_paths: vec![],
    });
    let export = |call: &str| ExportedTool {
        project: scope().project,
        workspace: scope().workspace,
        conversation: "thread".into(),
        turn: "turn".into(),
        call: call.into(),
        timestamp_ms: (now as i64 - 100) * 1000,
    };
    db.persist_skill_turns(&[], &[export("failed")]).unwrap();
    db.insert_with_items(&events, None, Some(&batch)).unwrap();
    let verified = |db: &MetricsDatabase, cutoff| match lookup(db, cutoff) {
        Resolution::Verified(link) => link,
        other => panic!("{other:?}"),
    };
    assert_eq!(verified(&db, 0).coverage, SkillCoverage::Unknown);
    for _ in 0..2 {
        db.persist_skill_turns(&[], &[export("read")]).unwrap();
        db.insert_with_items(&events, None, Some(&batch)).unwrap();
    }
    let turn = verified(&db, now - 100);
    assert_eq!(turn.coverage, SkillCoverage::Covered);
    assert_eq!(turn.reads.len(), 1);
    assert_eq!(turn.reads[0].name, "alpha");
    let expired = verified(&db, now - 99);
    assert!(expired.reads.is_empty());
    assert_eq!(expired.coverage, SkillCoverage::Unknown);
    batch.items[1].interval = Some((2, 7));
    db.insert_with_items(&events, None, Some(&batch)).unwrap();
    assert_eq!(verified(&db, 0).reads[0].started_at_ms, None);
    for name in ["other", "alpha"] {
        catalog.catalog[0].2 = name.into();
        db.insert_with_items(&events, None, Some(&catalog)).unwrap();
        assert!(verified(&db, 0).reads.is_empty());
    }
    db.prune_expired_metrics(now + 86_400 - 99, 1).unwrap();
    assert_eq!(verified(&db, 0).coverage, SkillCoverage::Unknown);
    for table in ["codex_skill_catalog", "codex_tool_exports"] {
        let count: i64 = db
            .conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }
}

#[test]
fn retained_source_controls_expiry_and_projection_never_enters_queue() {
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let now = unix_now();
    let events = vec![event_json(now as u32), event_json((now - 100) as u32)];
    db.store_codex_checkpoints(&[(scope(), edit(now))]).unwrap();
    assert_eq!(db.count_retryable().unwrap(), 0);
    let ids = db.insert_with_items(&events, None, Some(&items())).unwrap();
    assert_eq!(
        pending_event_jsons(&db),
        [events[1].clone(), events[0].clone()]
    );
    assert!(matches!(lookup(&db, now - 100), Resolution::Verified(_)));
    assert_eq!(lookup(&db, now - 99), Resolution::Missing);
    // A later replay must not extend the first observation's lifetime.
    db.insert_with_items(
        &[events[0].clone(), events[0].clone()],
        Some(now),
        Some(&items()),
    )
    .unwrap();
    assert_eq!(lookup(&db, now - 99), Resolution::Missing);
    db.conn
        .execute("DELETE FROM metrics WHERE id=?1", [ids[0]])
        .unwrap();
    assert!(matches!(lookup(&db, 0), Resolution::Verified(_)));
    db.prune_expired_metrics(now + 86_400 - 99, 1).unwrap();
    assert_eq!(lookup(&db, 0), Resolution::Missing);
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM codex_completed_items", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    db.prune_expired_metrics(now + 86_401, 1).unwrap();
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM codex_checkpoints", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn contradictory_checkpoint_or_item_remains_ambiguous_after_replay() {
    let now = unix_now();
    for column in [
        "delivery",
        "hook",
        "conversation",
        "call",
        "kind",
        "turn",
        "status",
        "item-kind",
    ] {
        let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
        let events = vec![event_json(now as u32); 2];
        let mut cp = edit(now);
        let mut batch = items();
        db.store_codex_checkpoints(&[(scope(), cp.clone())])
            .unwrap();
        db.insert_with_items(&events, None, Some(&batch)).unwrap();
        assert!(matches!(lookup(&db, 0), Resolution::Verified(_)));
        match column {
            "delivery" => cp.delivery = "other".into(),
            "hook" => cp.hook_turn = Some("other".into()),
            "conversation" => cp.conversation = "other".into(),
            "call" => cp.call = "other".into(),
            "kind" => cp.kind = "bash".into(),
            "turn" => batch.items[0].turn = Some("other".into()),
            "status" => batch.items[0].kind = None,
            "item-kind" => batch.items[0].kind = Some("bash"),
            _ => unreachable!(),
        }
        db.store_codex_checkpoints(&[(scope(), cp), (scope(), edit(now))])
            .unwrap();
        db.insert_with_items(&events, None, Some(&batch)).unwrap();
        db.insert_with_items(&events, None, Some(&items())).unwrap();
        assert_eq!(lookup(&db, 0), Resolution::Ambiguous, "{column}");
    }
}

#[test]
fn correcting_a_hook_id_cannot_clear_a_conflict() {
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let now = unix_now();
    db.insert_with_items(&vec![event_json(now as u32); 2], None, Some(&items()))
        .unwrap();
    for turn in ["turn", "different", "turn"] {
        let mut cp = edit(now);
        cp.hook_turn = Some(turn.into());
        db.store_codex_checkpoints(&[(scope(), cp)]).unwrap();
    }
    assert_eq!(lookup(&db, 0), Resolution::Ambiguous);
}

#[test]
fn conflicting_or_missing_time_preserves_only_the_verified_turn() {
    let now = unix_now();
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    db.store_codex_checkpoints(&[(scope(), edit(now))]).unwrap();
    let events = vec![event_json(now as u32); 2];
    for interval in [Some((42, 47)), Some((42, 48)), None, Some((42, 47))] {
        let mut batch = items();
        batch.items[0].interval = interval;
        db.insert_with_items(&events, None, Some(&batch)).unwrap();
    }
    let Resolution::Verified(link) = lookup(&db, 0) else {
        panic!("expected a turn")
    };
    assert_eq!(link.turn_id, "turn");
    assert_eq!((link.started_at_ms, link.completed_at_ms), (None, None));
    assert_eq!(link.coverage, SkillCoverage::Unknown);
}

#[test]
fn checkpoint_expiration_is_independent_of_newer_item_source() {
    let now = unix_now();
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    db.store_codex_checkpoints(&[(scope(), edit(now - 100)), (scope(), edit(now))])
        .unwrap();
    db.insert_with_items(&vec![event_json(now as u32); 2], None, Some(&items()))
        .unwrap();
    assert_eq!(lookup(&db, now - 99), Resolution::Missing);
    assert!(matches!(lookup(&db, now - 100), Resolution::Verified(_)));
    db.prune_expired_metrics(now + 86_400 - 99, 1).unwrap();
    assert_eq!(lookup(&db, 0), Resolution::Missing);
    assert_eq!(db.count().unwrap(), 2);
}

#[test]
fn turn_scope_survives_split_batches_and_invalidates_earlier_matches() {
    let now = unix_now();
    let events = vec![event_json(now as u32); 2];
    for context_first in [false, true] {
        let (mut db, dir) = MetricsDatabase::new_temp_for_tests().unwrap();
        db.store_codex_checkpoints(&[(scope(), edit(now))]).unwrap();
        let mut context = items();
        context.items.clear();
        context.contexts.push(TurnContext {
            index: 0,
            turn: "turn".into(),
            same_worktree: false,
        });
        if !context_first {
            db.insert_with_items(&events, None, Some(&items())).unwrap();
            assert!(matches!(lookup(&db, 0), Resolution::Verified(_)));
        }
        db.insert_with_items(&events, None, Some(&context)).unwrap();
        drop(db);
        let mut db = MetricsDatabase::open_at_path(&dir.path().join("metrics.db")).unwrap();
        context.contexts[0].same_worktree = true;
        db.insert_with_items(&events, None, Some(&context)).unwrap();
        db.insert_with_items(&events, None, Some(&items())).unwrap();
        assert_eq!(lookup(&db, 0), Resolution::Missing);
        let blocked: bool = db
            .conn
            .query_row(
                "SELECT length(turn_key)=32 AND project IS NULL AND workspace IS NULL
             FROM codex_turn_scopes",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(blocked);
        db.prune_expired_metrics(now + 86_401, 1).unwrap();
        assert!(
            !db.conn
                .query_row("SELECT EXISTS(SELECT 1 FROM codex_turn_scopes)", [], |r| {
                    r.get::<_, bool>(0)
                })
                .unwrap()
        );
    }
}
