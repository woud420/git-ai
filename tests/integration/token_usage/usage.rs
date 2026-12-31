use super::fixtures::*;
use super::*;
use crate::test_utils::{extract_json_object, isolated_metrics_db_path};
use git_ai::metrics::{
    CheckpointValues, CommittedValues, EventAttributes, MetricEvent, PosEncoded, SessionEventValues,
};
use git_ai::model::repository::metrics_db::MetricsDatabase;
use git_ai::model::repository::sqlite::open_with_memory_limits;
use serde_json::Value;
use std::path::Path;

fn json_report(repo: &TestRepo, dir: &Path, db: &str) -> Value {
    let result = repo
        .git_ai_with_env(&["usage", "--json"], &claude_env(dir, db))
        .unwrap();
    serde_json::from_str(&extract_json_object(&result)).unwrap()
}

fn priced(id: &str, ms: u64) -> String {
    assistant(id, 9, ms).replace("claude-fixture", "claude-fable-5")
}

#[test]
fn usage_reports_only_finished_history_and_rounds_each_entry_once() {
    let (tmp, db) = isolated_metrics_db_path();
    let dir = tmp.path();
    let env = claude_env(dir, &db);
    let repo = local_repo(dir, &db);
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        31,
    );
    let ms = chrono::Utc::now().timestamp_millis() as u64 - 3_600_000;
    fs::write(
        path,
        format!(
            "{}{}{}",
            priced("first", ms),
            "{}\n".repeat(255),
            priced("second", ms)
        ),
    )
    .unwrap();
    repo.git_ai_with_env(&["backfill-tokens", "--max-batches", "1"], &env)
        .unwrap();
    assert_eq!(ledger(&db), (1, 7, 9));
    let pending = repo
        .git_ai_with_env(&["usage", "--json"], &env)
        .unwrap_err();
    assert!(pending.contains("No activity"), "{pending}");

    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    let report = json_report(&repo, dir, &db);
    let tokens = &report["tokens"];
    assert_eq!(tokens["input"], 14);
    assert_eq!(tokens["output"], 18);
    assert_eq!(tokens["cache_read"], 4);
    assert_eq!(tokens["cache_creation"], 6);
    assert_eq!(tokens["by_model"][0]["sessions"], 1);
    // Two independent estimates of 559.5 micro-USD each round up to 560.
    assert_eq!(tokens["estimated_cost_usd"], 0.001120);
    assert_eq!(tokens["wow_spend"]["this_week_usd"], 0.001120);
    assert_eq!(report["summary"]["favorite_model"], "claude-fable-5");
    assert_eq!(report["sessions"]["total"], 0);
    assert_eq!(*tokens, json_report(&repo, dir, &db)["tokens"]);
    let text = repo.git_ai_with_env(&["usage"], &env).unwrap();
    assert!(
        text.contains("Total tokens: 42") && text.contains("Token spend: "),
        "{text}"
    );
}

fn event(tool: &str, session: &str, raw: &str, ms: u64) -> String {
    let attrs = EventAttributes::with_version("test")
        .tool(tool)
        .repo_url("acme/project")
        .session_id(format!("internal-{session}"))
        .external_session_id(session);
    serde_json::to_string(&MetricEvent::from_values_with_timestamp(
        SessionEventValues::new(serde_json::from_str(raw).unwrap()),
        attrs.to_sparse(),
        Some((ms / 1000) as u32),
    ))
    .unwrap()
}

fn seed_v6(db_path: &Path, ms: u64, first: &str, second: &str) {
    let events = [first, second, first].map(|raw| event("claude", "fixture-session", raw, ms));
    let attrs = EventAttributes::with_version("test")
        .tool("claude")
        .repo_url("acme/project")
        .to_sparse();
    let ts = Some((ms / 1000) as u32);
    let activity = [
        MetricEvent::from_values_with_timestamp(
            CheckpointValues::new()
                .kind("ai_agent")
                .file_path("app.rs")
                .lines_added(12),
            attrs.clone(),
            ts,
        ),
        MetricEvent::from_values_with_timestamp(
            CommittedValues::new()
                .human_additions(2)
                .git_diff_added_lines(12)
                .tool_model_pairs(vec!["all".into(), "claude::claude-fable-5".into()])
                .ai_additions(vec![10, 10]),
            attrs,
            ts,
        ),
    ];
    let conn = MetricsDatabase::open_at_version_for_test(db_path, 6).unwrap();
    for event in events
        .into_iter()
        .chain(activity.map(|e| serde_json::to_string(&e).unwrap()))
    {
        conn.execute(
            "INSERT INTO metrics(event_json, delivered_ts) VALUES (?1, ?2)",
            rusqlite::params![event, ms / 1000],
        )
        .unwrap();
    }
}

fn assert_covered_report(raw: &Value, report: &Value) {
    for key in [
        "sessions",
        "checkpoints",
        "commits",
        "hourly",
        "daily",
        "buckets",
    ] {
        assert_eq!(raw[key], report[key], "{key}");
    }
    let tokens = &report["tokens"];
    assert_eq!(tokens["input"], 14);
    assert_eq!(tokens["output"], 18);
    assert_eq!(tokens["estimated_cost_usd"], 0.001120);
    assert_eq!(tokens["by_model"][0]["estimated_cost_usd"], 0.001120);
    assert_eq!(report["calendar"][0]["estimated_cost_usd"], 0.001120);
    assert_eq!(report["calendar"][0]["ai_lines"], 10);
    let mut summary = raw["summary"].clone();
    assert_eq!(summary["most_active_day"]["estimated_cost_usd"], 0.001119);
    summary["most_active_day"]["estimated_cost_usd"] = json!(0.001120);
    assert_eq!(report["summary"], summary);
    assert_eq!(report["repos"][0]["estimated_cost_usd"], 0.001120);
    assert_eq!(report["repos"][0]["sessions"], 1);
}

fn remove_eof_evidence(db: &str) {
    let conn = open_with_memory_limits(db).unwrap();
    let saved: Vec<u8> = conn
        .query_row("SELECT cursor FROM token_usage_sources", [], |row| {
            row.get(0)
        })
        .unwrap();
    let mut old: Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        old.as_object_mut().unwrap().remove("at_end"),
        Some(json!(true))
    );
    conn.execute(
        "UPDATE token_usage_sources SET cursor=?1",
        [serde_json::to_vec(&old).unwrap()],
    )
    .unwrap();
}

#[test]
fn usage_upgrades_v6_and_switches_the_entire_report_only_when_covered() {
    let (tmp, daemon_db) = isolated_metrics_db_path();
    let dir = tmp.path();
    let repo = local_repo(dir, &daemon_db);
    // Only the CLI opens this file. The daemon must not migrate it first.
    let db_path = dir.join("old-metrics.db");
    let db = db_path.to_str().unwrap();
    let env = claude_env(dir, db);
    let ms = chrono::Utc::now().timestamp_millis() as u64 - 3_600_000;
    let first = priced("first", ms);
    let second = priced("second", ms);
    seed_v6(&db_path, ms, &first, &second);

    let raw = json_report(&repo, dir, db);
    assert_eq!(raw["tokens"]["output"], 18);
    assert_eq!(raw["tokens"]["estimated_cost_usd"], 0.001119);
    assert_eq!(raw["sessions"]["total"], 1);
    assert_eq!(raw["commits"]["ai_lines"], 10);
    assert_eq!(raw["checkpoints"]["ai_lines_added"], 12);
    assert_eq!(ledger(db), (0, 0, 0));

    // EOF alone does not prove coverage. The other raw message is missing.
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        31,
    );
    fs::write(&path, &first).unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(db), (1, 7, 9));
    let incomplete = json_report(&repo, dir, db);
    for key in ["tokens", "calendar", "repos"] {
        assert_eq!(raw[key], incomplete[key], "{key}");
    }

    File::options()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(second.as_bytes())
        .unwrap();
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    let report = json_report(&repo, dir, db);
    assert_covered_report(&raw, &report);

    // Pre-cutover cursors have no proof of EOF. The same file can establish
    // it without growing or duplicating either contribution.
    remove_eof_evidence(db);
    assert_eq!(json_report(&repo, dir, db)["tokens"], raw["tokens"]);
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(json_report(&repo, dir, db)["tokens"], report["tokens"]);
    assert_eq!(ledger(db), (2, 14, 18));

    // A new, uncovered session rolls all views back together.
    let other = event(
        "claude",
        "other",
        &priced("other", ms).replace("fixture-session", "other"),
        ms,
    );
    MetricsDatabase::open_at_path(&db_path)
        .unwrap()
        .insert_events_with_delivered_ts(&[other], Some(ms / 1000))
        .unwrap();
    let missing = json_report(&repo, dir, db);
    assert_eq!(missing["tokens"]["output"], 27);
    assert_eq!(missing["tokens"]["estimated_cost_usd"], 0.0016785);
    assert_eq!(missing["repos"][0]["estimated_cost_usd"], 0.0016785);
}

#[cfg(debug_assertions)]
#[test]
fn usage_compares_claude_and_codex_per_entry_without_changing_stdout() {
    use super::worker::{SESSION, checkpoint, report, rollout};
    let (tmp, daemon_db) = isolated_metrics_db_path();
    let dir = tmp.path();
    let repo = local_repo(dir, &daemon_db);
    fs::write(repo.path().join("tracked.txt"), "base\n").unwrap();
    repo.stage_all_and_commit("seed").unwrap();
    let path = rollout(&repo);
    let meta = json!({
        "type":"session_meta",
        "payload":{"id":SESSION,"cwd":repo.canonical_path(),"model":"gpt-5"}
    })
    .to_string();
    let first = report(1, 2, 2);
    let second = report(2, 4, 3);
    fs::write(&path, format!("{meta}\n{first}{second}")).unwrap();
    checkpoint(&repo, &path, 1);

    let ms = chrono::Utc::now().timestamp_millis() as u64 - 3_600_000;
    let claude = priced("priced", ms);
    let unknown = assistant("unpriced", 4, ms);
    let path = register(
        &repo,
        dir,
        "fixture-session",
        Some(repo.canonical_path()),
        31,
    );
    fs::write(path, format!("{claude}{unknown}")).unwrap();

    // Keep the paired event fixture independent of daemon upload settings.
    let db_path = dir.join("comparison.db");
    let db = db_path.to_str().unwrap();
    let env = claude_env(dir, db);
    let events = [
        event("claude", "fixture-session", &claude, ms),
        event("claude", "fixture-session", &unknown, ms),
        event("codex", SESSION, &meta, ms),
        event("codex", SESSION, &first, ms),
        event("codex", SESSION, &second, ms),
    ];
    MetricsDatabase::open_at_path(&db_path)
        .unwrap()
        .insert_events_with_delivered_ts(&events, Some(ms / 1000))
        .unwrap();
    let compare = |expected: &str| {
        let output = repo
            .git_ai_command_without_pre_sync_for_test(&["usage", "--json"], &env)
            .env("GIT_AI_USAGE_COMPARE_TOKENS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            output.status.success() && stderr.contains(expected),
            "{stderr}"
        );
        assert!(!stderr.contains("fixture-session") && !stderr.contains("never retain"));
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["tokens"], json_report(&repo, dir, db)["tokens"]);
        result
    };
    let legacy = compare("token comparison incomplete");
    repo.git_ai_with_env(&["backfill-tokens"], &env).unwrap();
    assert_eq!(ledger(db), (4, 18, 16));
    let result = compare("token comparison matched");
    // Claude 559.5 and two cumulative Codex increments of 22.5 and 12.5.
    assert_eq!(result["tokens"]["estimated_cost_usd"], 0.000596);
    assert_eq!(result["repos"][0]["estimated_cost_usd"], 0.000596);
    assert_eq!(result["tokens"]["by_model"][1]["model"], "claude-fixture");
    assert!(result["tokens"]["by_model"][1]["estimated_cost_usd"].is_null());
    // Prove that the check detects a disagreement and the live report reads
    // the stored price, even when the current catalog would price it differently.
    let conn = open_with_memory_limits(db).unwrap();
    conn.execute(
        "UPDATE token_usage_buckets SET cost_micro_usd=cost_micro_usd+1 WHERE model='claude-fable-5'",
        [],
    ).unwrap();
    let mismatch = compare("token comparison mismatch");
    assert_eq!(mismatch["tokens"]["estimated_cost_usd"], 0.000597);

    conn.execute(
        "DELETE FROM token_usage_buckets WHERE model='claude-fable-5'",
        [],
    )
    .unwrap();
    let gap = compare("token comparison incomplete");
    assert_eq!(gap["tokens"]["input"], legacy["tokens"]["input"]);
    assert_eq!(gap["tokens"]["output"], legacy["tokens"]["output"]);
    assert_eq!(
        gap["tokens"]["estimated_cost_usd"],
        legacy["tokens"]["estimated_cost_usd"]
    );
}
