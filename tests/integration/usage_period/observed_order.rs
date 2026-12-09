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
}
