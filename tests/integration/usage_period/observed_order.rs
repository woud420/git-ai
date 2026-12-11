use super::*;
use git_ai::model::repository::metrics_db::MetricsDatabase;
use serde_json::json;

#[test]
fn usage_mcp_observed_order_uses_completed_intervals_for_both_agents() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_scope(crate::repos::test_repo::DaemonTestScope::NoDaemon);
    let mut db = MetricsDatabase::open_at_path(std::path::Path::new(&path)).unwrap();
    let mut events = vec![];
    let mut record = |agent: &str, raw: Value| {
        events.push(
            json!({"t":git_ai::model::clock::now_secs(),"e":5,
            "a":{"20":agent,"23":"session"},"v":{"0":raw}})
            .to_string(),
        );
    };
    let catalog = "<skills_instructions>\n### Skill roots\n- `r0` = `/skills here`\n### Available skills\n- linear-issue: Review an issue. (file: r0/review/SKILL.md)\n</skills_instructions>";
    for (turn, start, end) in [
        ("forward", 1, 2),
        ("reverse", 5, 6),
        ("touching", 2, 3),
        ("repeated", 1, 2),
    ] {
        let mcp = json!({"type":"McpToolCall","server":"linear","tool":"get_issue","actionName":"get_issue"});
        let read = json!({"type":"CommandExecution","exitCode":0,
            "command":["/bin/zsh","-lc","cat /other/file '/skills here/review/SKILL.md' /unknown/fake/SKILL.md"]});
        let mut codex = |id: &str, mut item: Value, start: i64, end: i64| {
            item["id"] = json!(format!("{turn}-{id}"));
            item["status"] = json!("completed");
            record(
                "codex",
                json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":"session",
                "turn_id":turn,"started_at_ms":start,"completed_at_ms":end,"item":item}}),
            );
        };
        codex("m", mcp.clone(), 3, 4);
        codex("s", read.clone(), start, end);
        codex("s", read, start, end);
        if turn == "repeated" {
            codex("m2", mcp, 7, 8);
        }
        let mut claude = |id: &str, name: &str, start: i64, end: i64| {
            let id = format!("{turn}-{id}");
            let stamp = |second| format!("2026-12-08T00:00:{second:02}Z");
            record(
                "claude",
                json!({"type":"user","promptId":turn,"timestamp":stamp(end),
                "message":{"content":[{"type":"tool_result","tool_use_id":id}]}}),
            );
            record(
                "claude",
                json!({"type":"assistant","timestamp":stamp(start),"message":{
                "content":[{"type":"tool_use","id":id,"name":name,"input":{"skill":"linear-issue"}}]}}),
            );
        };
        claude("s", "Skill", start, end);
        claude("m", "mcp__linear__get_issue", 3, 4);
        if turn == "repeated" {
            claude("m2", "mcp__linear__get_issue", 7, 8);
        }
    }
    record(
        "codex",
        json!({"type":"response_item","payload":{"type":"message","role":"developer",
        "content":[{"type":"input_text","text":catalog}]}}),
    );
    db.insert_events(&events).unwrap();
    let output = repo
        .git_ai_with_env(
            &["usage", "--mcp", "--tool", "get_issue", "--json"],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    let report: Value = serde_json::from_str(&extract_json_object(&output)).unwrap();
    for agent in ["claude", "codex"] {
        let links: Vec<_> = report["relationships"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["agent"] == agent && r["evidence"] == "observed_order")
            .collect();
        assert_eq!(links.len(), 3, "{agent}: {report}");
        for (kind, count) in [
            ("skill_read_before_mcp", 1),
            ("mcp_before_skill_read", 1),
            ("undetermined", 2),
        ] {
            assert!(
                links.iter().any(|r| r["kind"] == kind
                    && r["count"] == count
                    && r["skill"] == "linear-issue"),
                "{report}"
            );
        }
    }

    let output = repo
        .git_ai_with_env(
            &[
                "usage",
                "--mcp",
                "--per-call",
                "session",
                "--skill",
                "linear-issue",
                "--json",
            ],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    let details: Value = serde_json::from_str(&extract_json_object(&output)).unwrap();
    let calls = details["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 10);
    for agent in ["claude", "codex"] {
        for (id, order) in [
            ("forward-m", "skill_read_before_mcp"),
            ("reverse-m", "mcp_before_skill_read"),
            ("touching-m", "undetermined"),
            ("repeated-m", "skill_read_before_mcp"),
            ("repeated-m2", "skill_read_before_mcp"),
        ] {
            let call = calls
                .iter()
                .find(|r| r["agent"] == agent && r["call_id"] == id)
                .unwrap();
            let reads = call["skill_reads"].as_array().unwrap();
            assert_eq!(reads.len(), 1);
            assert_eq!(reads[0]["order"], order);
            assert!(call["attributed_skill"].is_null());
        }
    }
}

#[test]
fn usage_mcp_per_call_distinguishes_repeated_lookups_and_their_skill_reads() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_scope(crate::repos::test_repo::DaemonTestScope::NoDaemon);
    let mut db = MetricsDatabase::open_at_path(std::path::Path::new(&path)).unwrap();
    let mut events = Vec::new();
    for (id, name, skill, second) in [
        ("s1", "Skill", "linear-issue", 10),
        ("m1", "mcp__linear__get_issue", "linear-issue", 20),
        ("s2", "Skill", "session-review", 30),
        ("m2", "mcp__linear__get_issue", "session-review", 40),
    ] {
        let stamp = |s| format!("2026-12-09T20:00:{s:02}Z");
        let start = json!({"type":"assistant","timestamp":stamp(second),"attributionSkill":skill,
            "message":{"content":[{"type":"tool_use","id":id,"name":name,"input":{"skill":skill}}]}});
        let end = json!({"type":"user","timestamp":stamp(second+1),"promptId":"turn",
            "message":{"content":[{"type":"tool_result","tool_use_id":id}]}});
        for raw in [&end, &start, &start] {
            events.push(json!({"t":git_ai::model::clock::now_secs(),"e":5,"a":{"20":"claude","23":"trial"},"v":{"0":raw}}).to_string());
        }
    }
    let other: Vec<_> = events
        .iter()
        .map(|s| s.replace("trial", "another-session"))
        .collect();
    events.extend(other);
    db.insert_events(&events).unwrap();
    let output = repo
        .git_ai_with_env(
            &[
                "usage",
                "--mcp",
                "--per-call",
                "trial",
                "--tool",
                "get_issue",
                "--json",
            ],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    let report: Value = serde_json::from_str(&extract_json_object(&output)).unwrap();
    assert!(report.get("session_id").is_none());
    let calls = report["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["call_id"], "m1");
    assert_eq!(calls[0]["attributed_skill"], "linear-issue");
    assert_eq!(calls[1]["call_id"], "m2");
    assert_eq!(calls[1]["attributed_skill"], "session-review");
    for call in calls {
        assert_eq!(call["turn_id"], "turn");
        assert_eq!(call["skill_reads"][0]["skill"], "linear-issue");
        assert_eq!(call["skill_reads"][0]["order"], "skill_read_before_mcp");
        assert_eq!(call["skill_reads"][1]["skill"], "session-review");
    }
    assert_eq!(calls[0]["skill_reads"][1]["order"], "mcp_before_skill_read");
    assert_eq!(calls[1]["skill_reads"][1]["order"], "skill_read_before_mcp");
}
