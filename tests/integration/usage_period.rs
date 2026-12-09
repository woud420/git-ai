use crate::commit_metric_metadata::isolated_metrics_db_path;
use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use crate::test_utils::extract_json_object;
use chrono::NaiveDate;
use serde_json::Value;
use std::time::{Duration, Instant};

fn seed_ai_commit(repo: &TestRepo) {
    let mut file = repo.filename("app.rs");
    file.set_contents(crate::lines!["fn main() {}", "let answer = 42;".ai()]);
    repo.stage_all_and_commit("AI commit")
        .expect("AI commit should succeed");
    file.assert_committed_lines(crate::lines![
        "fn main() {}".human(),
        "let answer = 42;".ai()
    ]);
}

/// Run `git-ai usage` against the daemon's isolated metrics database, retrying
/// until the committed activity is visible or the deadline passes.
fn usage_json(repo: &TestRepo, metrics_db_path: &str, extra_args: &[&str]) -> Value {
    let mut args = vec!["usage"];
    args.extend_from_slice(extra_args);
    args.push("--json");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        repo.sync_daemon_force();
        let result =
            repo.git_ai_with_env(&args, &[("GIT_AI_TEST_METRICS_DB_PATH", metrics_db_path)]);
        if let Ok(output) = &result {
            let json = extract_json_object(output);
            if let Ok(value) = serde_json::from_str::<Value>(&json) {
                return value;
            }
        }

        if Instant::now() >= deadline {
            panic!("usage {args:?} did not return activity data: {result:?}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The window spans `calendar_start` to `calendar_end` as local dates. Around a
/// DST boundary, subtracting whole 24-hour periods can shift the date span by one.
fn window_span_days(value: &Value) -> i64 {
    let parse = |key: &str| {
        let text = value[key].as_str().expect("date field should be a string");
        NaiveDate::parse_from_str(text, "%Y-%m-%d").expect("date field should parse")
    };
    (parse("calendar_end") - parse("calendar_start")).num_days()
}

fn assert_window(value: &Value, expected_label: &str, expected_days: i64) {
    assert_eq!(value["period_label"].as_str().unwrap(), expected_label);
    let span = window_span_days(value);
    assert!(
        (expected_days - 1..=expected_days).contains(&span),
        "expected a {expected_days}-day window (tolerating one DST day), got span {span}"
    );
}

#[test]
fn usage_period_valid_tokens_report_their_label_and_window() {
    let (_metrics_db_dir, metrics_db_path) = isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", metrics_db_path.as_str())]);
    seed_ai_commit(&repo);

    for (token, expected_label, expected_days) in [
        ("1d", "last 24 hours", 1),
        ("3d", "last 3 days", 3),
        ("7d", "last 7 days", 7),
        ("30d", "last 30 days", 30),
    ] {
        let value = usage_json(&repo, &metrics_db_path, &["--period", token]);
        assert_window(&value, expected_label, expected_days);
    }
}

#[test]
fn usage_period_accepts_the_equals_form() {
    let (_metrics_db_dir, metrics_db_path) = isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", metrics_db_path.as_str())]);
    seed_ai_commit(&repo);

    let value = usage_json(&repo, &metrics_db_path, &["--period=3d"]);

    assert_window(&value, "last 3 days", 3);
}

#[test]
fn usage_without_period_defaults_to_thirty_day_window() {
    let (_metrics_db_dir, metrics_db_path) = isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", metrics_db_path.as_str())]);
    seed_ai_commit(&repo);

    let value = usage_json(&repo, &metrics_db_path, &[]);

    assert_window(&value, "last 30 days", 30);
}

#[test]
fn usage_period_invalid_token_exits_nonzero_with_message() {
    let repo = TestRepo::new();

    let err = repo
        .git_ai(&["usage", "--period", "90d"])
        .expect_err("an invalid --period value should exit non-zero");

    assert!(
        err.contains("Invalid --period value: 90d. Expected one of 1d, 3d, 7d, 30d."),
        "unexpected error output: {err}"
    );
}

#[test]
fn usage_period_missing_value_exits_nonzero_with_message() {
    let repo = TestRepo::new();

    let err = repo
        .git_ai(&["usage", "--period"])
        .expect_err("a missing --period value should exit non-zero");

    assert!(
        err.contains("Missing value for --period."),
        "unexpected error output: {err}"
    );
}

#[test]
fn usage_help_documents_period_values_and_default() {
    let repo = TestRepo::new();

    for args in [&["--help"][..], &["usage", "--help"][..]] {
        let help = repo.git_ai(args).expect("help should exit successfully");
        assert!(
            help.contains("--period <1d|3d|7d|30d>") && help.contains("default: 30d"),
            "help for {args:?} did not document the period contract:\n{help}"
        );
    }
}

#[test]
fn usage_skills_cli_reconciles_linked_worktrees_period_and_prompt_history() {
    use git_ai::model::repository::metrics_db::MetricsDatabase;
    use git_ai::model::repository::sqlite::open_with_memory_limits;
    use std::path::Path;
    let repo = TestRepo::new_worktree();
    let (_dir, path) = isolated_metrics_db_path();
    MetricsDatabase::open_at_path(Path::new(&path)).unwrap();
    let db = open_with_memory_limits(&path).unwrap();
    let workspace = repo.canonical_path();
    let project = git_ai::operations::git::repo_state::common_dir_for_worktree(&workspace).unwrap();
    let main = project.parent().unwrap().canonicalize().unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    let digest = "a".repeat(64);
    let day = 86_400_000;
    for (turn, name, scope, cwd, time, sha) in [
        (
            "turn-a",
            "review",
            "repo",
            &workspace,
            now - 60_000,
            Some(digest.as_str()),
        ),
        ("turn-a", "review", "user", &workspace, now - 120_000, None),
        ("turn-b", "review", "repo", &main, now - day * 2, None),
    ] {
        db.execute("INSERT INTO skill_turns (agent,conversation_id,turn_id,skill_name,skill_scope,workspace,project,observed_at_ms,prompt_id,explicit,implicit,content_sha256)
            VALUES ('codex','conversation',?1,?2,?3,?4,?5,?6,?1,1,1,?7)",
            rusqlite::params![turn,name,scope,cwd.to_str(),project.to_str(),time,sha]).unwrap();
    }
    let env = [("GIT_AI_TEST_METRICS_DB_PATH", path.as_str())];
    let run = |args: &[&str]| repo.git_ai_with_env(args, &env).unwrap();
    let json =
        |args: &[&str]| serde_json::from_str::<Value>(&extract_json_object(&run(args))).unwrap();
    let family = json(&["usage", "skills", "--project", ".", "--json"]);
    assert_eq!(family["total_observed_uses"], 3);
    assert_eq!(family["distinct_prompts"], 2);
    assert_eq!(family["distinct_skills"], 2);
    assert_eq!(family["skills"][0]["distinct_turns"], 2);
    assert_eq!(family["last_used_ms"], now - 60_000);
    let local = json(&["usage", "skills", "--workspace=.", "--json"]);
    assert_eq!(local["total_observed_uses"], 2);
    let recent = json(&["usage", "skills", "--project", ".", "--period=1d", "--json"]);
    assert_eq!(recent["total_observed_uses"], 2);
    assert_eq!(recent["distinct_prompts"], 1);
    let detail = json(&[
        "usage",
        "skills",
        "turn",
        "conversation",
        "turn-a",
        "--json",
    ]);
    assert_eq!(detail["skills"].as_array().unwrap().len(), 2);
    assert_eq!(detail["skills"][0]["content_sha256"], digest);
    assert!(detail["skills"][1]["content_sha256"].is_null());
    let text = run(&["usage", "skills", "turn", "conversation", "turn-a"]);
    assert!(text.contains(&digest) && text.contains("implicit") && text.contains("unknown"));
    let text = run(&["usage", "skills", "--workspace", "."]);
    assert!(text.contains("2 observed uses") && text.contains("1 distinct linked prompt"));
    let empty = json(&[
        "usage",
        "skills",
        "--workspace",
        "/historical/missing",
        "--json",
    ]);
    assert_eq!(empty["distinct_skills"], 0);
    assert!(empty["last_used_ms"].is_null());
    assert!(empty["skills"].as_array().unwrap().is_empty());
    let absent = json(&[
        "usage",
        "skills",
        "turn",
        "other-conversation",
        "turn-a",
        "--json",
    ]);
    assert_eq!(absent["skills"], serde_json::json!([]));
}

#[test]
fn usage_mcp_reports_call_outcomes_and_distinguishes_skill_relationships() {
    use git_ai::model::repository::metrics_db::MetricsDatabase;
    use serde_json::json;
    let (_dir, metrics) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_scope(crate::repos::test_repo::DaemonTestScope::NoDaemon);
    let mut db = MetricsDatabase::open_at_path(std::path::Path::new(&metrics)).unwrap();
    let now = git_ai::model::clock::now_secs();
    let event = |agent: &str, session: &str, raw: Value| {
        json!({"t": now, "e":5, "a":{"20":agent, "23":session}, "v":{"0":raw}}).to_string()
    };
    let call = |id: &str| {
        event(
            "codex",
            "one",
            json!({"type":"event_msg","payload":{
                "type":"item_completed","thread_id":"one","turn_id":"turn","item":{
                    "type":"McpToolCall","id":id,"server":"linear","tool":"get_issue","status":"completed"}
            }}),
        )
    };
    let claude_call = event(
        "claude",
        "two",
        json!({"type":"assistant","attributionSkill":"review",
        "message":{"content":[{"type":"tool_use","id":"a","name":"mcp__linear__get_issue"},
                              {"type":"tool_use","id":"b","name":"mcp__linear__get_issue"}]}}),
    );
    let skill = event(
        "claude",
        "two",
        json!({"type":"assistant","attributionMcpServer":"linear",
        "attributionMcpTool":"get_issue","message":{"content":[{"type":"tool_use","id":"s",
        "name":"Skill","input":{"skill":"triage"}}]}}),
    );
    db.insert_events(&[
        event("claude","two",json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","is_error":true}]}})),
        call("a"), call("a"), call("b"),
        event("codex","one",json!({"type":"response_item","payload":{"type":"function_call","call_id":"a","namespace":"mcp__linear","name":"lookup"}})),
        event("codex","one",json!({"type":"response_item","payload":{"type":"function_call","call_id":"c","name":"mcp__linear__get_issue"}})),
        claude_call.clone(), claude_call, skill.clone(), skill,
        event("claude","two",json!({"type":"api-request-blob","message":{"content":[{"type":"tool_use","id":"mirror","name":"mcp__linear__get_issue"}]}})),
        event("claude","other",json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"a"}]}})),
    ]).unwrap();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(&metrics).unwrap();
    for session in ["one", "other"] {
        conn.execute("INSERT INTO skill_turns (agent,conversation_id,turn_id,skill_scope,skill_name,observed_at_ms,workspace,project,explicit,implicit) VALUES ('codex',?1,'turn','repo',?1,0,'w','p',1,0)",[session]).unwrap();
    }
    let env = [("GIT_AI_TEST_METRICS_DB_PATH", metrics.as_str())];
    let output = repo
        .git_ai_with_env(&["usage", "--mcp", "--period=1d", "--json"], &env)
        .unwrap();
    let report: Value = serde_json::from_str(&extract_json_object(&output)).unwrap();
    assert_eq!(
        report["calls"],
        json!([
            {"agent":"claude","server":"linear","tool":"get_issue","calls":2,"sessions":1,"completed":0,"failed":1,"unknown":1},
            {"agent":"codex","server":"linear","tool":"get_issue","calls":3,"sessions":1,"completed":2,"failed":0,"unknown":1}
        ])
    );
    let filtered = repo
        .git_ai_with_env(
            &[
                "usage",
                "--mcp",
                "--skill",
                "review",
                "--tool",
                "get_issue",
                "--json",
            ],
            &env,
        )
        .unwrap();
    let filtered: Value = serde_json::from_str(&extract_json_object(&filtered)).unwrap();
    assert_eq!(filtered["calls"], json!([]));
    assert_eq!(filtered["relationships"].as_array().unwrap().len(), 1);
    assert_eq!(filtered["relationships"][0]["count"], 2);
    let links = report["relationships"].as_array().unwrap();
    assert_eq!(links.len(), 3);
    for (kind, skill, count) in [
        ("skill_attributed_call", "review", 2),
        ("mcp_attributed_skill_invocation", "triage", 1),
        ("same_turn", "one", 1),
    ] {
        let link = links.iter().find(|l| l["kind"] == kind).unwrap();
        assert_eq!(link["tool"], "get_issue");
        assert_eq!(link["skill"], skill);
        assert_eq!(link["count"], count);
    }
}

#[test]
fn usage_mcp_same_turn_and_tool_filter_work_for_both_agents() {
    use git_ai::model::repository::metrics_db::MetricsDatabase;
    use serde_json::json;

    let (_dir, path) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_scope(crate::repos::test_repo::DaemonTestScope::NoDaemon);
    let mut db = MetricsDatabase::open_at_path(std::path::Path::new(&path)).unwrap();
    let now = git_ai::model::clock::now_secs();
    let event = |agent, raw: Value| {
        json!({"t":now,"e":5,"a":{"20":agent,"23":"session"},"v":{"0":raw}}).to_string()
    };
    let result = |id, turn, failed| {
        event(
            "claude",
            json!({
                "type":"user", "promptId":turn, "message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":failed}]}
            }),
        )
    };
    let skill = |id, name| {
        event(
            "claude",
            json!({
                "type":"assistant","message":{"content":[{"type":"tool_use","id":id,"name":"Skill","input":{"skill":name}}]}
            }),
        )
    };
    let codex_call = event(
        "codex",
        json!({"type":"event_msg","payload":{
            "type":"item_completed","thread_id":"session","turn_id":"turn",
            "item":{"type":"McpToolCall","id":"c","server":"codex_apps","tool":"linear.get_issue","actionName":"get_issue","status":"completed"}
        }}),
    );
    let claude_call = |id| {
        event(
            "claude",
            json!({"type":"assistant","message":{"content":[
                {"type":"tool_use","id":id,"name":"mcp__linear__get_issue"}
            ]}}),
        )
    };
    db.insert_events(&[
        result("s", "turn", false),
        skill("s", "triage"),
        skill("s", "triage"),
        result("a", "turn", false),
        claude_call("a"),
        claude_call("b"),
        result("b", "turn", false),
        skill("f", "failed"),
        result("f", "turn", true),
        skill("d", "different"),
        result("d", "another", false),
        skill("x", "ambiguous"),
        result("x", "turn", false),
        result("x", "another", false),
        codex_call,
    ])
    .unwrap();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(&path).unwrap();
    conn.execute("INSERT INTO skill_turns (agent,conversation_id,turn_id,skill_scope,skill_name,observed_at_ms,workspace,project,explicit,implicit)
                  VALUES ('codex','session','turn','repo','triage',0,'w','p',1,0)",[]).unwrap();
    let output = repo
        .git_ai_with_env(
            &["usage", "--mcp", "--tool", "get_issue", "--json"],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    let report: Value = serde_json::from_str(&extract_json_object(&output)).unwrap();
    let calls = report["calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["calls"], 2);
    assert_eq!(calls[1]["tool"], "linear.get_issue");
    let links = report["relationships"].as_array().unwrap();
    assert_eq!(links.len(), 3);
    let order = links
        .iter()
        .find(|row| row["kind"] == "undetermined")
        .unwrap();
    assert_eq!(order["agent"], "claude");
    assert_eq!(order["evidence"], "observed_order");
    for (link, agent) in links
        .iter()
        .filter(|row| row["kind"] == "same_turn")
        .zip(["claude", "codex"])
    {
        assert_eq!(link["agent"], agent);
        assert_eq!(link["kind"], "same_turn");
        assert_eq!(link["skill"], "triage");
        assert_eq!(link["count"], 1);
    }
}

mod observed_order;
