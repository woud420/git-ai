use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::repository::metrics_db::skill_turns::SkillTurn;
use crate::model::repository::sqlite::open_with_memory_limits;
use crate::model::stream_types::StreamError;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn read_skill_turns(
    rollout: &Path,
    export: &Path,
    eligible: impl FnMut(&Path) -> Option<(String, String)>,
) -> Result<Vec<SkillTurn>, StreamError> {
    super::read_skill_turns(rollout, export, true, eligible).map(|export| export.skills)
}

fn fixtures() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/codex-skill-invocations/observations.json"
    ))
    .unwrap()
}

// The checked-in capture strips OTLP and rollout envelopes. Restore only the
// fields the client uses to bind a native event to a turn and an injection.
fn write_capture(dir: &Path, cases: &[Value]) -> (PathBuf, PathBuf) {
    let session = &cases[0]["session"];
    let rollout = dir.join(format!("rollout-test-{}.jsonl", session.as_str().unwrap()));
    let export = rollout.with_extension("otel");
    let mut lines = vec![json!({"type":"session_meta","payload":{"id":session}})];
    let mut batches = Vec::new();
    for case in cases {
        let turn = &case["turn"];
        lines.push(json!({"type":"turn_context","payload":{"turn_id":turn,"cwd":dir}}));
        for id in std::iter::once(&case["user_item"]).chain(case.get("steered")) {
            lines.push(json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":turn,"thread_id":session,"item":{"type":"UserMessage","id":id}}}));
        }
        for injected in case["injections"].as_array().unwrap() {
            let metadata = json!({
                "turn_id": turn,
                "content_item_kinds": ["skills.selected_skill_instructions"],
                "content_item_metadata": [{"provenance": {"type": "skills"}}]
            });
            lines.push(json!({"type":"response_item","payload":{
                "type":"message", "role":"user",
                "internal_chat_message_metadata_passthrough": metadata,
                "content":[{"type":"input_text","text":injected}]
            }}));
        }
        lines.push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":turn}}));
        let logs: Vec<_> = case["skill_events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| {
                let attributes: Vec<_> = e
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(key, value)| json!({"key":key,"value":{"stringValue":value}}))
                    .collect();
                json!({"attributes":attributes})
            })
            .collect();
        batches.push(json!({"resourceLogs":[{"scopeLogs":[{"logRecords":logs}]}]}));
    }
    std::fs::write(
        &rollout,
        lines.iter().map(|v| format!("{v}\n")).collect::<String>(),
    )
    .unwrap();
    std::fs::write(
        &export,
        batches.iter().map(Value::to_string).collect::<String>(),
    )
    .unwrap();
    (rollout, export)
}

#[test]
fn codex_skills_untimed_repeat_prevents_claiming_an_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut case = fixtures()["explicit"].clone();
    let mut db = MetricsDatabase::open_at_path(&dir.path().join("metrics.db")).unwrap();
    let session = case["session"].as_str().unwrap().to_owned();
    let turn = case["turn"].as_str().unwrap().to_owned();
    let mut untimed = case["skill_events"][0].clone();
    untimed.as_object_mut().unwrap().remove("event.timestamp");
    for (i, uncertain) in [false, true, true].into_iter().enumerate() {
        if i == 1 {
            case["skill_events"]
                .as_array_mut()
                .unwrap()
                .push(untimed.clone());
        } else if i == 2 {
            case["skill_events"].as_array_mut().unwrap().pop();
        }
        let (rollout, export) = write_capture(dir.path(), std::slice::from_ref(&case));
        let rows = read_skill_turns(&rollout, &export, |_| Some(("w".into(), "p".into()))).unwrap();
        db.persist_skill_turns(&rows, &[]).unwrap();
        let skills = db.codex_turn_skills(&session, &turn).unwrap();
        assert_eq!(skills.len(), 1);
        assert_eq!(skills[0].last_observed_at_ms.is_none(), uncertain);
    }
}

#[test]
fn codex_skills_capture_replay_after_reopen_counts_six_distinct_pairs() {
    let cases = fixtures();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    for _ in 0..2 {
        let mut db = MetricsDatabase::open_at_path(&path).unwrap();
        for case in cases.as_object().unwrap().values() {
            let (rollout, export) = write_capture(dir.path(), std::slice::from_ref(case));
            let rows = read_skill_turns(&rollout, &export, |_| {
                Some(("workspace".into(), "project".into()))
            })
            .unwrap();
            db.persist_skill_turns(&rows, &[]).unwrap();
        }
        let counts = open_with_memory_limits(&path)
            .unwrap()
            .query_row(
                "SELECT count(*), sum(explicit), sum(implicit), sum(explicit AND implicit),
                    count(prompt_id), count(content_sha256) FROM skill_turns",
                [],
                |row| {
                    Ok([
                        row.get::<_, i64>(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ])
                },
            )
            .unwrap();
        assert_eq!(counts, [6, 3, 4, 1, 6, 3]);
        assert_eq!(db.count().unwrap(), 0);
    }
}

#[test]
fn codex_skills_same_session_versions_and_ambiguous_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("metrics.db");
    let mut db = MetricsDatabase::open_at_path(&path).unwrap();
    let original = fixtures()["explicit"].clone();
    let mut cases = vec![original.clone()];
    for (i, (from, to)) in [
        ("Return PROBE.", "Return GREEN."),
        ("  version: \"1.2.0\"", "  owner: team"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut case = original.clone();
        case["turn"] = json!(format!("next-{i}"));
        case["user_item"] = json!(format!("prompt-{i}"));
        case["skill_events"][0]["turn.id"] = case["turn"].clone();
        case["injections"][0] = json!(case["injections"][0].as_str().unwrap().replace(from, to));
        cases.push(case);
    }
    cases[2]["steered"] = json!("second-input");
    let (rollout, export) = write_capture(dir.path(), &cases);
    assert!(
        read_skill_turns(&rollout, &export, |_| None)
            .unwrap()
            .is_empty()
    );
    let rows = read_skill_turns(&rollout, &export, |_| {
        Some(("workspace".into(), "project".into()))
    })
    .unwrap();
    db.persist_skill_turns(&rows, &[]).unwrap();
    let session = original["session"].as_str().unwrap();
    let skills: Vec<_> = cases
        .iter()
        .map(|case| {
            let details = db
                .codex_turn_skills(session, case["turn"].as_str().unwrap())
                .unwrap();
            assert_eq!(details.len(), 1);
            details.into_iter().next().unwrap()
        })
        .collect();
    assert_eq!(
        skills[0].content_sha256.as_deref(),
        Some("89a5d265061bdc31654529ba72c2964230433bc0379fa69160387dc37603c1a7")
    );
    assert!(skills[1].content_sha256.is_some());
    assert_ne!(skills[0].content_sha256, skills[1].content_sha256);
    assert_eq!(skills[0].declared_version.as_deref(), Some("1.2.0"));
    assert_eq!(skills[1].declared_version, skills[0].declared_version);
    assert_eq!(skills[2].declared_version, None);
    assert_eq!(
        skills[0].prompt_id.as_deref(),
        original["user_item"].as_str()
    );
    assert_eq!(skills[2].prompt_id, None);
    let totals = db.codex_skill_summary(0, i64::MAX, None, None).unwrap();
    assert_eq!(
        (totals.total_observed_uses, totals.distinct_prompts),
        (3, 2)
    );
}

#[test]
fn skill_usage_reports_match_capture_across_worktrees_and_replay() {
    let cases = fixtures();
    let dir = tempfile::tempdir().unwrap();
    let mut db = MetricsDatabase::open_at_path(&dir.path().join("metrics.db")).unwrap();
    let project = "/repo/.git";
    for _ in 0..2 {
        for (case_name, case) in cases.as_object().unwrap() {
            let workspace = if case_name == "mixed" {
                "/topic"
            } else {
                "/repo"
            };
            let (rollout, export) = write_capture(dir.path(), std::slice::from_ref(case));
            let rows = read_skill_turns(&rollout, &export, |_| {
                Some((workspace.into(), project.into()))
            })
            .unwrap();
            db.persist_skill_turns(&rows, &[]).unwrap();

            let detail = db
                .codex_turn_skills(
                    case["session"].as_str().unwrap(),
                    case["turn"].as_str().unwrap(),
                )
                .unwrap();
            assert_eq!(
                detail.len(),
                usize::from(!case["skill_events"].as_array().unwrap().is_empty())
            );
            if let Some(skill) = detail.first() {
                assert_eq!(skill.prompt_id.as_deref(), case["user_item"].as_str());
                assert_eq!(skill.workspace, workspace);
                assert_eq!(skill.project, project);
                assert_eq!(
                    skill.content_sha256.is_some(),
                    !case["injections"].as_array().unwrap().is_empty()
                );
            }
        }
        let report = db
            .codex_skill_summary(0, i64::MAX, None, Some(project))
            .unwrap();
        assert_eq!(report.total_observed_uses, 6);
        assert_eq!(report.distinct_prompts, 6);
        assert_eq!(report.skills.len(), 1);
        assert_eq!(report.skills[0].distinct_turns, 6);
        let topic = db
            .codex_skill_summary(0, i64::MAX, Some("/topic"), None)
            .unwrap();
        assert_eq!(topic.total_observed_uses, 1);
        let first_mixed_event = cases["mixed"]["skill_events"][0]["event.timestamp"]
            .as_str()
            .unwrap();
        assert_eq!(
            topic.skills[0].last_used_ms,
            chrono::DateTime::parse_from_rfc3339(first_mixed_event)
                .unwrap()
                .timestamp_millis()
        );
        let main = db
            .codex_skill_summary(0, i64::MAX, Some("/repo"), None)
            .unwrap();
        assert_eq!(
            main.total_observed_uses + topic.total_observed_uses,
            report.total_observed_uses
        );
    }
}

#[test]
fn codex_skills_open_turn_then_closed_and_user_text_without_provenance() {
    let dir = tempfile::tempdir().unwrap();
    let case = fixtures()["explicit"].clone();
    let (rollout, export) = write_capture(dir.path(), std::slice::from_ref(&case));
    let original = std::fs::read_to_string(&rollout).unwrap();
    let read = || {
        let mut rows =
            read_skill_turns(&rollout, &export, |_| Some(("work".into(), "repo".into()))).unwrap();
        assert_eq!(rows.len(), 1);
        rows.pop().unwrap()
    };
    std::fs::write(
        &rollout,
        original
            .lines()
            .filter(|line| !line.contains("task_complete"))
            .collect::<Vec<_>>()
            .join("\n"),
    )
    .unwrap();
    assert_eq!(read().prompt_id, None);
    std::fs::write(
        &rollout,
        original.replace("skills.selected_skill_instructions", "user.text"),
    )
    .unwrap();
    let row = read();
    assert!(row.definition.is_none());
    assert_eq!(row.prompt_id.as_deref(), case["user_item"].as_str());
}
