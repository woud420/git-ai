//! Replay the captured hooks and rollouts through the real daemon. The offline
//! fixture verifier separately checks duplicate, late and ambiguous evidence.
use crate::commit_metric_metadata::{committed_metric_for_commit, sparse_str};
use crate::repos::test_repo::TestRepo;
use crate::test_utils::{isolated_metrics_db_path, load_fixture};
use git_ai::metrics::{
    PosEncoded, SessionEventValues, attrs::attr_pos, events::checkpoint_pos, types::MetricEventId,
};
use git_ai::model::authorship_log::LineRange;
use git_ai::model::authorship_log_serialization::generate_session_id;
use git_ai::model::repository::metrics_db::MetricsDatabase;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

mod blame;

fn fixture(name: &str) -> Value {
    let file = format!("codex-checkpoint-turns/{name}.json");
    serde_json::from_str(&load_fixture(&file)).unwrap()
}

fn replay_edits(repo: &TestRepo, capture: &Value) {
    let thread = capture["thread_id"].as_str().unwrap();
    let sessions = repo.daemon_home_path().join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join(format!("rollout-test-{thread}.jsonl"));
    let meta =
        json!({"type": "session_meta", "payload": {"id": thread, "cwd": repo.canonical_path()}});
    let mut transcript = format!("{meta}\n");
    for payload in capture["items"].as_array().unwrap() {
        let event = json!({"type": "event_msg", "payload": payload});
        transcript.push_str(&format!("{event}\n"));
    }
    replay_transcript(repo, capture, &rollout, &transcript);
}

fn replay_transcript(repo: &TestRepo, capture: &Value, rollout: &Path, transcript: &str) {
    fs::write(rollout, transcript).unwrap();
    let edits = fixture("edits");
    let hooks = capture["hooks"].as_array().unwrap();
    assert_eq!(hooks.len(), edits.as_array().unwrap().len());
    for (hook, edit) in hooks.iter().zip(edits.as_array().unwrap()) {
        assert_eq!(hook["tool_use_id"], edit["tool_use_id"]);
        let mut input = hook.clone();
        input["cwd"] = json!(repo.canonical_path());
        input["transcript_path"] = json!(rollout);
        input["tool_input"] = edit["tool_input"].clone();
        input["hook_event_name"] = json!("PreToolUse");
        repo.checkpoint_with_hook_input("codex", &input.to_string())
            .unwrap();
        // Apply file states without executing recorded commands.
        for (file, contents) in edit["after"].as_object().unwrap() {
            assert!(matches!(file.as_str(), "story.txt" | "pair.txt"));
            repo.write_file(file, contents.as_str().unwrap());
        }
        input["hook_event_name"] = json!("PostToolUse");
        repo.checkpoint_with_hook_input("codex", &input.to_string())
            .unwrap();
    }
}

fn assert_completed_items(db: &MetricsDatabase, capture: &Value) {
    let events = db
        .get_metric_history(0, None, &[MetricEventId::SessionEvent as u16])
        .unwrap();
    let mut imported = BTreeMap::new();
    for record in events {
        let raw = SessionEventValues::from_sparse(&record.event.values).raw_json;
        let payload = &raw["payload"];
        if raw["type"] != "event_msg" || payload["type"] != "item_completed" {
            continue;
        }
        let thread = sparse_str(&record.event.attrs, attr_pos::EXTERNAL_SESSION_ID).unwrap();
        assert_eq!(thread, capture["thread_id"]);
        assert_eq!(payload["thread_id"], thread);
        let id = payload["item"]["id"].as_str().unwrap();
        if let Some(previous) = imported.insert(id.to_owned(), payload.clone()) {
            assert_eq!(previous, *payload, "conflicting item {id}");
        }
    }
    for payload in capture["items"].as_array().unwrap() {
        let id = payload["item"]["id"].as_str().unwrap();
        assert_eq!(imported[id], *payload);
    }
    for hook in capture["hooks"].as_array().unwrap() {
        let payload = &imported[hook["tool_use_id"].as_str().unwrap()];
        assert_eq!(payload["thread_id"], hook["session_id"]);
        assert_eq!(payload["turn_id"], hook["turn_id"]);
        assert_eq!(payload["item"]["status"], "completed");
        let kind = match hook["tool_name"].as_str().unwrap() {
            "apply_patch" => "FileChange",
            "Bash" => "CommandExecution",
            other => panic!("unexpected tool {other}"),
        };
        assert_eq!(payload["item"]["type"], kind);
    }
}

fn assert_checkpoint_metrics(db: &MetricsDatabase, capture: &Value, traces: &BTreeMap<&str, &str>) {
    let metrics = db
        .get_metric_history(0, None, &[MetricEventId::Checkpoint as u16])
        .unwrap();
    let mut actual = Vec::new();
    for record in &metrics {
        let attrs = &record.event.attrs;
        let values = &record.event.values;
        if sparse_str(values, checkpoint_pos::KIND) != Some("ai_agent") {
            continue;
        }
        let call = sparse_str(values, checkpoint_pos::TOOL_USE_ID).unwrap();
        let file = sparse_str(values, checkpoint_pos::FILE_PATH).unwrap();
        let kind = sparse_str(values, checkpoint_pos::EDIT_KIND).unwrap();
        assert_eq!(
            sparse_str(attrs, attr_pos::EXTERNAL_SESSION_ID),
            capture["thread_id"].as_str()
        );
        assert_eq!(
            sparse_str(attrs, attr_pos::SESSION_ID),
            capture["session_id"].as_str()
        );
        assert_eq!(sparse_str(attrs, attr_pos::TRACE_ID), Some(traces[call]));
        actual.push((file, call, kind));
    }
    let mut expected = Vec::new();
    for row in capture["checkpoints"].as_array().unwrap() {
        expected.push((
            row["file"].as_str().unwrap(),
            row["external_tool_use_id"].as_str().unwrap(),
            row["edit_kind"].as_str().unwrap(),
        ));
    }
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
}

#[rstest::rstest]
#[case::off_by_default(false)]
#[case::write_failed(true)]
fn codex_checkpoint_turns_do_not_gate_authorship(#[case] fail_write: bool) {
    let (_dir, path) = isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env_and_patch(&[("GIT_AI_TEST_METRICS_DB_PATH", &path)], |p| {
            let mut flags = json!({"transcript_sweep": false});
            if fail_write {
                flags["codex_checkpoint_turns"] = json!(true);
            }
            p.feature_flags = Some(flags)
        });
    repo.write_file("story.txt", "baseline\n");
    repo.stage_all_and_commit("Unattributed baseline").unwrap();
    let db = MetricsDatabase::open_at_path(Path::new(&path)).unwrap();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(&path).unwrap();
    if fail_write {
        conn.execute_batch(
            "CREATE TRIGGER reject_links BEFORE INSERT ON codex_checkpoints
             BEGIN SELECT RAISE(ABORT, 'injected link failure'); END;",
        )
        .unwrap();
    }
    let capture = fixture("stable");
    replay_edits(&repo, &capture);
    let commit = repo.stage_all_and_commit("Two Codex turns").unwrap();
    assert_eq!(commit.authorship_log.attestations.len(), 2);
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    assert_completed_items(&db, &capture);
    for (table, expected) in [
        ("codex_checkpoints", 0),
        ("codex_completed_items", if fail_write { 6 } else { 0 }),
        ("codex_turn_scopes", 0),
    ] {
        assert_eq!(
            conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            expected,
            "{table}"
        );
    }
}

#[rstest::rstest]
#[case::stable("stable", false)]
#[case::preview("preview", false)]
#[case::contradictory_hooks("stable", true)]
fn codex_checkpoint_turns_survive_commit(#[case] name: &str, #[case] conflicting: bool) {
    let capture = fixture(name);
    let mut input = capture.clone();
    if conflicting {
        // Reject a different or invalid turn. Older hooks could omit it.
        input["hooks"][0]["turn_id"] = capture["turns"][1]["turn_id"].clone();
        input["hooks"][1]["turn_id"] = json!("unknown");
        input["hooks"][2].as_object_mut().unwrap().remove("turn_id");
    }
    let thread = capture["thread_id"].as_str().unwrap();
    let session = generate_session_id(thread, "codex");
    assert_eq!(capture["session_id"], session);
    let (_dir, path) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_env_and_patch(
        &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        |patch| {
            patch.feature_flags = Some(json!({
                "transcript_sweep": false,
                "codex_checkpoint_turns": true
            }));
        },
    );
    repo.write_file("story.txt", "baseline\n");
    repo.stage_all_and_commit("Unattributed baseline").unwrap();
    replay_edits(&repo, &input);

    // Traces are random on replay. Match by tool ID, never by position.
    let checkpoints = repo.current_working_logs().read_all_checkpoints().unwrap();
    let mut traces = BTreeMap::new();
    for cp in checkpoints.iter().filter(|c| c.kind.is_ai()) {
        let agent = cp.agent_id.as_ref().unwrap();
        assert_eq!(agent.tool, "codex");
        assert_eq!(agent.id, thread);
        let metadata = cp.agent_metadata.as_ref().unwrap();
        assert!(!metadata.contains_key("codex_hook_turn"));
        let call = &metadata["tool_use_id"];
        let trace = cp.trace_id.as_deref().unwrap();
        assert!(traces.insert(call.as_str(), trace).is_none());
    }
    assert_eq!(traces.len(), 3);
    assert_eq!(traces.values().collect::<BTreeSet<_>>().len(), 3);
    let commit = repo.stage_all_and_commit("Two Codex turns").unwrap();
    let log = &commit.authorship_log;
    assert_eq!(log.metadata.sessions[&session].agent_id.id, thread);
    assert_eq!(log.metadata.sessions.len(), 1);
    let mut ranges = Vec::new();
    for file in &log.attestations {
        for entry in &file.entries {
            for line in entry.line_ranges.iter().flat_map(LineRange::expand) {
                ranges.push((file.file_path.as_str(), line, entry.hash.clone()));
            }
        }
    }
    ranges.sort();
    let key = |call: &str| format!("{session}::{}", traces[call]);
    assert_eq!(
        ranges,
        [
            ("pair.txt", 1, key("call_first")),
            ("story.txt", 2, key("call_first")),
            ("story.txt", 3, key("call_shell")),
            ("story.txt", 4, key("call_last")),
        ]
    );

    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    committed_metric_for_commit(&path, &commit.commit_sha);
    let db = MetricsDatabase::open_at_path(Path::new(&path)).unwrap();
    assert_completed_items(&db, &capture);
    assert_checkpoint_metrics(&db, &capture, &traces);

    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(&path).unwrap();
    let mut stmt = conn
        .prepare(
            "SELECT session_id, trace_id, delivery_id, conversation_id, tool_use_id,
                turn_id, started_at_ms, completed_at_ms FROM codex_checkpoint_turns",
        )
        .unwrap();
    let mut rows = stmt.query([]).unwrap();
    let mut seen = BTreeSet::new();
    while let Some(row) = rows.next().unwrap() {
        let call = row.get::<_, String>(4).unwrap();
        assert!(seen.insert(call.clone()));
        let cp = checkpoints
            .iter()
            .find(|c| c.trace_id.as_deref() == Some(traces[call.as_str()]))
            .unwrap();
        assert_eq!(row.get::<_, String>(0).unwrap(), session);
        assert_eq!(row.get::<_, String>(1).unwrap(), traces[call.as_str()]);
        assert_eq!(
            row.get::<_, String>(2).unwrap(),
            cp.delivery_id.as_deref().unwrap()
        );
        assert_eq!(row.get::<_, String>(3).unwrap(), thread);
        let item = capture["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["item"]["id"] == call)
            .unwrap();
        let expected = if conflicting && call != "call_last" {
            None
        } else {
            item["turn_id"].as_str()
        };
        assert_eq!(
            row.get::<_, Option<String>>(5).unwrap().as_deref(),
            expected,
            "{call}"
        );
        assert_eq!(row.get::<_, i64>(6).unwrap(), item["started_at_ms"]);
        assert_eq!(row.get::<_, i64>(7).unwrap(), item["completed_at_ms"]);
    }
    assert_eq!(seen.len(), 3);
}
