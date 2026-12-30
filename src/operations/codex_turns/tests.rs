use super::*;
use crate::config::tests::create_test_config;
use crate::metrics::{EventAttributes, MetricEvent, PosEncoded, SessionEventValues};
use crate::model::checkpoint_request::{BaseCommit, CheckpointFile, StreamSource};
use crate::model::repository::metrics_db::skill_turns::SkillTurn;
use crate::model::working_log::{AgentId, CheckpointKind};
use serde_json::json;
use std::fs;

const STABLE: &str = include_str!("../../../tests/fixtures/codex-checkpoint-turns/stable.json");
const PREVIEW: &str = include_str!("../../../tests/fixtures/codex-checkpoint-turns/preview.json");

fn repo() -> (tempfile::TempDir, Config, Scope) {
    let repo = tempfile::tempdir().unwrap();
    let cwd = repo.path().canonicalize().unwrap();
    fs::create_dir(cwd.join(".git")).unwrap();
    fs::write(cwd.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(cwd.join(".git/config"), "[core]\n\tbare = false\n").unwrap();
    let mut config = create_test_config(vec![cwd.to_string_lossy().replace('\\', "/")], vec![]);
    assert!(authorized_scope(&cwd, &config).is_none());
    config.feature_flags.codex_checkpoint_turns = true;
    let scope = authorized_scope(&cwd, &config).unwrap();
    (repo, config, scope)
}

// The captures retained per-file rows. Restore one delivery per trace, just as
// the checkpoint outbox does for a patch that touched more than one file.
fn request(scope: &Scope, row: &Value) -> CheckpointRequest {
    let conversation = row["external_session_id"].as_str().unwrap();
    let trace = row["trace_id"].as_str().unwrap();
    CheckpointRequest {
        trace_id: trace.into(),
        checkpoint_kind: CheckpointKind::AiAgent,
        agent_id: Some(AgentId {
            tool: "codex".into(),
            id: conversation.into(),
            model: "test".into(),
        }),
        files: vec![CheckpointFile {
            path: row["file"].as_str().unwrap().into(),
            content: None,
            repo_work_dir: scope.workspace.clone().into(),
            base_commit: BaseCommit::Initial,
        }],
        path_role: PreparedPathRole::Edited,
        stream_source: Some(StreamSource {
            path: format!("rollout-test-{conversation}.jsonl").into(),
            format: StreamFormat::CodexJsonl,
            session_id: row["session_id"].as_str().unwrap().into(),
            external_session_id: conversation.into(),
            external_parent_session_id: None,
        }),
        metadata: [
            (
                "tool_use_id".into(),
                row["external_tool_use_id"].as_str().unwrap().into(),
            ),
            (
                "edit_kind".into(),
                row["edit_kind"].as_str().unwrap().into(),
            ),
        ]
        .into(),
        delivery_id: Some(format!("delivery-{trace}")),
    }
}

fn import(db: &mut MetricsDatabase, scope: &Scope, capture: &Value) {
    let mut batch = ItemBatch {
        scope: scope.clone(),
        conversation: capture["thread_id"].as_str().unwrap().into(),
        items: vec![],
        contexts: vec![],
        catalog: vec![],
    };
    let attrs = EventAttributes::with_version("test")
        .tool("codex")
        .session_id(capture["session_id"].as_str().unwrap())
        .external_session_id(&batch.conversation)
        .to_sparse();
    let mut events = Vec::new();
    for payload in capture["items"].as_array().unwrap() {
        let raw = json!({"type":"event_msg","payload":payload});
        observe(&mut batch, events.len(), &raw);
        let event = MetricEvent::from_values(
            SessionEventValues::with_ids(raw, None, None, None),
            attrs.clone(),
        );
        events.push(serde_json::to_string(&event).unwrap());
    }
    db.insert_with_items(&events, None, Some(&batch)).unwrap();
}

fn replay(capture: &Value, items_first: bool) -> Vec<(String, String, Option<i64>, Option<i64>)> {
    let (_repo, config, scope) = repo();
    let (mut db, dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    let path = dir.path().join("metrics.db");
    let rows = capture["checkpoints"].as_array().unwrap();
    let edits: Vec<_> = rows
        .iter()
        .map(|row| {
            PendingEdit::from_applied(&scope.project, request(&scope, row), now_secs()).unwrap()
        })
        .collect();
    let keys: Vec<_> = rows
        .iter()
        .map(|r| {
            (
                r["session_id"].as_str().unwrap(),
                r["trace_id"].as_str().unwrap(),
            )
        })
        .collect();
    for first in [true, false] {
        for _ in 0..2 {
            if first == items_first {
                import(&mut db, &scope, capture);
            } else {
                db.store_codex_checkpoints(&authorized_edits(&edits, &config))
                    .unwrap();
            }
        }
        drop(db);
        db = MetricsDatabase::open_at_path(&path).unwrap();
        if first {
            assert_eq!(
                db.codex_checkpoint_turns(&scope, &keys, 0).unwrap(),
                vec![Resolution::Missing; 4]
            );
        }
    }

    let sql = crate::model::repository::sqlite::open_with_memory_limits(&path).unwrap();
    for (table, expected) in [("codex_checkpoints", 3), ("codex_completed_items", 6)] {
        assert_eq!(
            sql.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            expected
        );
    }
    let skills: Vec<_> = capture["invocations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|invocation| SkillTurn {
            conversation: invocation["conversation_id"].as_str().unwrap().into(),
            turn: invocation["turn_id"].as_str().unwrap().into(),
            scope: "repo".into(),
            name: invocation["name"].as_str().unwrap().into(),
            timestamp_ms: Some(
                (now_secs() as i64 - 10) * 1000 + invocation["at_ms"].as_i64().unwrap(),
            ),
            last_timestamp_ms: Some(
                (now_secs() as i64 - 10) * 1000 + invocation["at_ms"].as_i64().unwrap(),
            ),
            workspace: scope.workspace.clone(),
            project: scope.project.clone(),
            prompt_id: Some(capture["turns"][0]["user_item_id"].as_str().unwrap().into()),
            explicit: invocation["invocation_type"] == "explicit",
            implicit: invocation["invocation_type"] == "implicit",
            definition: None,
        })
        .collect();
    db.persist_skill_turns(&skills, &[]).unwrap();
    let results = lookup_with(Path::new(&scope.workspace), &keys, &config, || {
        MetricsDatabase::open_at_path(&path)
    })
    .unwrap();
    assert_eq!(results[0], results[1]);
    let mut actual = Vec::new();
    for (result, row) in results.iter().zip(rows) {
        let Resolution::Verified(link) = result else {
            panic!("missing link: {result:?}")
        };
        let item = capture["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["item"]["id"] == row["external_tool_use_id"])
            .unwrap();
        assert_eq!(link.conversation_id, capture["thread_id"]);
        assert_eq!(link.turn_id, item["turn_id"]);
        assert_eq!(link.tool_use_id, item["item"]["id"]);
        assert_eq!(link.evidence_source, "codex.item_completed");
        assert_eq!(link.started_at_ms, item["started_at_ms"].as_i64());
        assert_eq!(link.completed_at_ms, item["completed_at_ms"].as_i64());
        if link.turn_id == capture["turns"][0]["turn_id"] {
            assert_eq!(link.coverage, SkillCoverage::Observed);
            assert_eq!(
                link.skills
                    .iter()
                    .map(|s| s.name.as_str())
                    .collect::<Vec<_>>(),
                ["alpha", "beta", "gamma"]
            );
            assert!(link.skills[0].explicit && link.skills[0].implicit);
        } else {
            assert_eq!(link.coverage, SkillCoverage::Unknown);
            assert!(link.skills.is_empty());
        }
        actual.push((
            link.delivery_id.clone(),
            link.turn_id.clone(),
            link.started_at_ms,
            link.completed_at_ms,
        ));
    }
    assert_eq!(
        db.codex_skill_summary(0, i64::MAX, None, None)
            .unwrap()
            .total_observed_uses,
        3
    );
    let many = keys.repeat(66);
    assert_eq!(
        db.codex_checkpoint_turns(&scope, &many, 0).unwrap(),
        results
            .iter()
            .cycle()
            .take(many.len())
            .cloned()
            .collect::<Vec<_>>()
    );
    for other in [
        Scope {
            workspace: "/sibling".into(),
            ..scope.clone()
        },
        Scope {
            project: "/other".into(),
            ..scope.clone()
        },
    ] {
        assert_eq!(
            db.codex_checkpoint_turns(&other, &keys, 0).unwrap(),
            vec![Resolution::Missing; 4]
        );
    }
    let mut late = capture.clone();
    late["items"][1]["turn_id"] = json!("different-turn");
    import(&mut db, &scope, &late);
    drop(db);
    let db = MetricsDatabase::open_at_path(&path).unwrap();
    let after = db.codex_checkpoint_turns(&scope, &keys, 0).unwrap();
    assert_eq!(after[..2], [Resolution::Ambiguous, Resolution::Ambiguous]);
    assert_eq!(after[2..], results[2..]);
    actual
}

#[test]
fn both_captures_converge_after_restart_in_either_order() {
    for raw in [STABLE, PREVIEW] {
        let capture: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(replay(&capture, true), replay(&capture, false));
    }
}

#[test]
fn access_rechecked_for_queued_checkpoints_and_lookup_before_open() {
    let (_repo, mut config, scope) = repo();
    let capture: Value = serde_json::from_str(STABLE).unwrap();
    let req = request(&scope, &capture["checkpoints"][0]);
    let mut pending = PendingEdit::from_applied(&scope.project, req, 123).unwrap();
    assert_eq!(pending.edit.observed_ts, 123);
    assert_eq!(
        authorized_edits(std::slice::from_ref(&pending), &config).len(),
        1
    );
    pending.family = "another-project".into();
    assert!(authorized_edits(std::slice::from_ref(&pending), &config).is_empty());
    pending.family = scope.project.clone();
    config.feature_flags.codex_checkpoint_turns = false;
    assert_eq!(collection_scope(&pending.cwd, &config), Some(scope));
    let mut denied = create_test_config(vec![], vec![]);
    denied.feature_flags.codex_checkpoint_turns = true;
    for revoked in [config, denied] {
        assert!(authorized_edits(std::slice::from_ref(&pending), &revoked).is_empty());
        let results = lookup_with(
            &pending.cwd,
            &[(&pending.edit.session, &pending.edit.trace)],
            &revoked,
            || panic!("must deny before opening"),
        )
        .unwrap();
        assert_eq!(results, [Resolution::Unavailable]);
    }
}

#[cfg(unix)]
#[test]
fn project_alias_keeps_old_and_new_skill_counts_without_crossing_worktrees() {
    let (_repo, config, scope) = repo();
    let tmp = tempfile::tempdir().unwrap();
    let alias = tmp.path().join("alias");
    std::os::unix::fs::symlink(&scope.workspace, &alias).unwrap();
    assert_eq!(collection_scope(&alias, &config), Some(scope.clone()));
    let old = alias.join(".git");
    let (mut db, _dir) = MetricsDatabase::new_temp_for_tests().unwrap();
    for (turn, project) in [
        ("old", old.to_str().unwrap()),
        ("new", scope.project.as_str()),
    ] {
        db.persist_skill_turns(
            &[SkillTurn {
                conversation: "thread".into(),
                turn: turn.into(),
                scope: "repo".into(),
                name: "alpha".into(),
                timestamp_ms: Some(1),
                last_timestamp_ms: Some(1),
                workspace: scope.workspace.clone(),
                project: project.into(),
                prompt_id: None,
                explicit: true,
                implicit: false,
                definition: None,
            }],
            &[],
        )
        .unwrap();
    }
    let summary = db.codex_skill_summary(0, 10, None, old.to_str()).unwrap();
    assert_eq!(summary.total_observed_uses, 2);
    assert_eq!(summary.skills[0].distinct_turns, 2);
}

#[test]
fn reject_missing_bindings_and_placeholder_identities() {
    let (_repo, _config, scope) = repo();
    let capture: Value = serde_json::from_str(STABLE).unwrap();
    let req = request(&scope, &capture["checkpoints"][0]);
    for id in [
        "",
        "bash",
        "Bash",
        "unknown",
        "000-000",
        "no-session",
        "arbitrary text",
    ] {
        let mut invalid = req.clone();
        invalid.metadata.insert("tool_use_id".into(), id.into());
        assert!(PendingEdit::from_applied(&scope.project, invalid, 123).is_none());
    }
    let mut invalid = req.clone();
    invalid.stream_source = None;
    assert!(PendingEdit::from_applied(&scope.project, invalid, 123).is_none());
    let mut invalid = req.clone();
    invalid.delivery_id = None;
    assert!(PendingEdit::from_applied(&scope.project, invalid, 123).is_none());
    let mut invalid = req.clone();
    invalid.trace_id = "t_00000000000000".into();
    assert!(PendingEdit::from_applied(&scope.project, invalid, 123).is_none());
    let mut invalid = req;
    invalid.agent_id.as_mut().unwrap().id = "unverified-parent".into();
    assert!(PendingEdit::from_applied(&scope.project, invalid, 123).is_none());
}

#[test]
fn fixture_shell_requires_success_and_discards_reversed_intervals() {
    let (_repo, _config, scope) = repo();
    let capture: Value = serde_json::from_str(STABLE).unwrap();
    let mut batch = ItemBatch {
        scope,
        conversation: capture["thread_id"].as_str().unwrap().into(),
        items: vec![],
        contexts: vec![],
        catalog: vec![],
    };
    let mut raw = json!({"type":"event_msg","payload":capture["items"][3]});
    assert_eq!(raw["payload"]["item"]["id"], "call_shell");
    raw["payload"]["thread_id"] = json!("someone-else");
    observe(&mut batch, 0, &raw);
    assert!(batch.items.is_empty());
    raw["payload"]["thread_id"] = capture["thread_id"].clone();
    raw["payload"]["completed_at_ms"] = json!(1);
    observe(&mut batch, 1, &raw);
    assert_eq!(batch.items[0].kind, Some("bash"));
    assert!(batch.items[0].interval.is_none());
    raw["payload"]["turn_id"] = json!("unknown");
    for exit in [json!(1), json!(null), json!("0")] {
        raw["payload"]["item"]["exit_code"] = exit;
        observe(&mut batch, 2, &raw);
        let item = batch.items.last().unwrap();
        assert!(item.kind.is_none() && item.turn.is_none());
    }
}
