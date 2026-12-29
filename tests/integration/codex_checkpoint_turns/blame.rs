use super::{fixture, replay_transcript};
use crate::repos::test_repo::TestRepo;
use crate::test_utils::{extract_json_object, isolated_metrics_db_path};
use serde_json::{Value, json};
use std::fs;

fn replay(repo: &TestRepo, capture: &Value, with_export: bool) {
    let thread = &capture["thread_id"];
    let sessions = repo.daemon_home_path().join(".codex/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join(format!("rollout-test-{}.jsonl", thread.as_str().unwrap()));
    let cwd = repo.canonical_path();
    let root = "/recorded checkout";
    let mut transcript = vec![json!({"type":"session_meta","payload":{"id":thread,"cwd":cwd}})];
    // Restore the envelopes stripped from the fixtures. No production code
    // should trust read_skill, skill_telemetry, or a current file on disk.
    let catalog = format!(
        "<skills_instructions>\n### Skill roots\n- `r1` = `{root}/.agents/skills`\n### Available skills\n- alpha: (file: r1/alpha/SKILL.md)\n- beta: (file: r1/beta/SKILL.md)\n- gamma: (file: r1/gamma/SKILL.md)\n</skills_instructions>"
    );
    transcript.push(
        json!({"type":"response_item","payload":{"type":"message","role":"developer",
        "content":[{"type":"input_text","text":catalog}]}}),
    );
    let offset = chrono::Utc::now().timestamp_millis() - 5000;
    for turn in capture["turns"].as_array().unwrap() {
        let id = &turn["turn_id"];
        transcript.push(json!({"type":"turn_context","payload":{"turn_id":id,"cwd":cwd}}));
        transcript.push(
            json!({"type":"event_msg","payload":{"type":"item_completed","thread_id":thread,
            "turn_id":id,"item":{"type":"UserMessage","id":turn["user_item_id"]}}}),
        );
        if turn == &capture["turns"][0] {
            let text = format!(
                "<skill>\n<name>alpha</name>\n<path>{root}/.agents/skills/alpha/SKILL.md</path>\n---\nmetadata:\n  version: \"1.2.0\"\n---\nPrivate body\n</skill>"
            );
            transcript.push(
                json!({"type":"response_item","payload":{"type":"message","role":"user",
                "internal_chat_message_metadata_passthrough":{"turn_id":id,
                "content_item_kinds":["skills.selected_skill_instructions"],
                "content_item_metadata":[{"provenance":{"type":"skills"}}]},
                "content":[{"type":"input_text","text":text}]}}),
            );
        }
        for p in capture["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["turn_id"] == *id)
        {
            let mut p = p.clone();
            for t in ["started_at_ms", "completed_at_ms"] {
                p[t] = json!(offset + p[t].as_i64().unwrap());
            }
            if let Some(name) = p["item"].as_object_mut().unwrap().remove("read_skill") {
                let cmd = format!("cat .agents/skills/{}/SKILL.md", name.as_str().unwrap());
                p["item"]["command"] = json!(["/bin/zsh", "-lc", cmd]);
                p["item"]["cwd"] = json!("file:///recorded%20checkout/");
            }
            transcript.push(json!({"type":"event_msg","payload":p}));
        }
        transcript
            .push(json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":id}}));
    }
    if with_export {
        let mut logs = Vec::new();
        let mut emit = |at: Option<i64>, mut attrs: Value| {
            if let Some(at) = at {
                attrs["event.timestamp"] = json!(
                    chrono::DateTime::from_timestamp_millis(offset + at)
                        .unwrap()
                        .to_rfc3339()
                );
            }
            attrs["conversation.id"] = thread.clone();
            let attributes: Vec<_> = attrs
                .as_object()
                .unwrap()
                .iter()
                .map(|(key, v)| json!({"key":key,"value":{"stringValue":v}}))
                .collect();
            logs.push(json!({"attributes":attributes}));
        };
        for e in capture["invocations"].as_array().unwrap() {
            emit(
                e["at_ms"].as_i64(),
                json!({"event.name":"codex.skill_invocation",
                "turn.id":e["turn_id"],"skill.name":e["name"],"skill.scope":"repo",
                "skill.invocation_type":e["invocation_type"]}),
            );
        }
        // Only the first turn has a tool result in this export.
        emit(
            Some(1350),
            json!({"event.name":"codex.tool_result","call_id":"call_first"}),
        );
        fs::write(
            rollout.with_extension("otel"),
            json!({"resourceLogs":[{"scopeLogs":[{"logRecords":logs}]}]}).to_string(),
        )
        .unwrap();
    }
    replay_transcript(
        repo,
        capture,
        &rollout,
        &transcript
            .iter()
            .map(|e| format!("{e}\n"))
            .collect::<String>(),
    );
}

fn setup(path: &str) -> TestRepo {
    let repo =
        TestRepo::new_with_daemon_env_and_patch(&[("GIT_AI_TEST_METRICS_DB_PATH", path)], |p| {
            p.feature_flags = Some(json!({"transcript_sweep":false,"codex_checkpoint_turns":true}));
        });
    repo.write_file("story.txt", "baseline\n");
    repo.stage_all_and_commit("baseline").unwrap();
    repo
}

fn blame(repo: &TestRepo, path: &str, args: &[&str]) -> Value {
    let mut cmd = vec!["blame", "--json", "--show-skills"];
    cmd.extend_from_slice(args);
    let output = repo
        .git_ai_with_env(&cmd, &[("GIT_AI_TEST_METRICS_DB_PATH", path)])
        .unwrap();
    serde_json::from_str(&extract_json_object(&output)).unwrap()
}

fn context<'a>(out: &'a Value, line: &str) -> &'a Value {
    let key = out["lines"][line].as_str().unwrap();
    assert!(key.starts_with("s_") && key.contains("::t_"));
    &out["codex_context"][key]
}

#[test]
fn skills_are_relative_to_each_edit_and_never_leak_to_the_resumed_turn() {
    let (dir, path) = isolated_metrics_db_path();
    let mut repo = setup(&path);
    let capture = fixture("stable");
    replay(&repo, &capture, true);
    repo.stage_all_and_commit("two turns").unwrap();
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    let plain = repo.git_ai(&["blame", "--json", "story.txt"]).unwrap();
    let plain: Value = serde_json::from_str(&extract_json_object(&plain)).unwrap();
    assert!(plain.get("codex_context").is_none());
    let mut out = blame(&repo, &path, &["story.txt"]);
    let first = context(&out, "2");
    let shell = context(&out, "3");
    let last = context(&out, "4");
    assert_eq!(out["codex_context"].as_object().unwrap().len(), 3);
    for (edit, call, beta) in [
        (first, "call_first", "after"),
        (shell, "call_shell", "before"),
    ] {
        assert_eq!(edit["status"], "verified", "{edit}");
        assert_eq!(edit["conversation_id"], capture["thread_id"]);
        assert_eq!(edit["turn_id"], capture["turns"][0]["turn_id"]);
        assert_eq!(edit["prompt_id"], capture["turns"][0]["user_item_id"]);
        assert_eq!(edit["tool_use_id"], call);
        assert_eq!(edit["skill_coverage"], "observed");
        for (name, order) in [("alpha", "before"), ("beta", beta), ("gamma", "after")] {
            for source in ["native", "reads"] {
                let row = edit[source]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|r| r["name"] == name)
                    .unwrap_or_else(|| panic!("missing {source} {name} in {edit}"));
                assert_eq!(row["order"], order, "{edit}");
            }
        }
        let alpha = &edit["native"][0];
        assert_eq!(alpha["scope"], "repo");
        assert_eq!(alpha["explicit"], true);
        assert_eq!(alpha["implicit"], true);
        assert_eq!(alpha["declared_version"], "1.2.0");
        assert_eq!(alpha["content_sha256"].as_str().unwrap().len(), 64);
    }
    assert_eq!(last["turn_id"], capture["turns"][1]["turn_id"]);
    assert_eq!(last["prompt_id"], capture["turns"][1]["user_item_id"]);
    assert_eq!(last["skill_coverage"], "unknown");
    assert_eq!(last["native"], json!([]));
    assert_eq!(last["reads"], json!([]));
    assert!(!out["codex_context"].to_string().contains("Private body"));
    assert!(!out["codex_context"].to_string().contains(".agents/"));
    out.as_object_mut().unwrap().remove("codex_context");
    assert_eq!(plain, out);
    let single = blame(&repo, &path, &["-L", "3,3", "--", "story.txt"]);
    assert_eq!(single["codex_context"].as_object().unwrap().len(), 1);
    assert_eq!(context(&single, "3")["tool_use_id"], "call_shell");
    let terminal = repo
        .git_ai_with_env(
            &["blame", "--show-skills", "-L", "2,3", "story.txt"],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    assert!(
        terminal.contains("beta (after)") && terminal.contains("beta (before)"),
        "{terminal}"
    );
    assert!(terminal.contains("1.2.0") && terminal.contains("SHA-256"));
    assert!(!terminal.contains(capture["turns"][1]["turn_id"].as_str().unwrap()));
    let absent = dir.path().join("absent.db");
    let gap = blame(&repo, absent.to_str().unwrap(), &["story.txt"]);
    assert_eq!(gap["lines"], plain["lines"]);
    assert_eq!(context(&gap, "2")["status"], "unavailable");
    assert!(!absent.exists());
    repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(Vec::new()));
    let revoked = blame(&repo, &path, &["story.txt"]);
    assert_eq!(revoked["lines"], plain["lines"]);
    assert_eq!(revoked["codex_context"], gap["codex_context"]);
}

#[test]
fn native_repeats_and_reads_touching_the_edit_have_undetermined_order() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = setup(&path);
    let mut capture = fixture("stable");
    capture["invocations"][1]["at_ms"] = json!(1500);
    capture["invocations"][3]["at_ms"] = Value::Null;
    capture["items"][2]["started_at_ms"] = capture["items"][1]["completed_at_ms"].clone();
    capture["items"][4]["item"]["exit_code"] = json!(1);
    replay(&repo, &capture, true);
    repo.stage_all_and_commit("conflicting observations")
        .unwrap();
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    let out = blame(&repo, &path, &["story.txt"]);
    for (line, order) in [("2", "undetermined"), ("3", "before")] {
        let edit = context(&out, line);
        assert_eq!(edit["native"][0]["name"], "alpha");
        assert_eq!(edit["native"][0]["order"], order, "{edit}");
        assert_eq!(edit["reads"][1]["name"], "beta");
        assert_eq!(edit["reads"][1]["order"], order, "{edit}");
        assert_eq!(edit["reads"].as_array().unwrap().len(), 2);
        assert_eq!(edit["native"].as_array().unwrap().len(), 3);
        assert_eq!(edit["native"][2]["name"], "gamma");
        assert_eq!(edit["native"][2]["order"], "undetermined");
    }
    let summary = repo
        .git_ai_with_env(
            &["usage", "skills", "--json"],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    let report: Value = serde_json::from_str(&extract_json_object(&summary)).unwrap();
    assert_eq!(report["total_observed_uses"], 2);
}

#[test]
fn human_untracked_and_other_agent_lines_keep_default_blame() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = setup(&path);
    repo.write_file("mixed.txt", "typed\n");
    repo.git_ai(&["checkpoint", "mock_known_human", "mixed.txt"])
        .unwrap();
    repo.write_file("mixed.txt", "typed\nother agent\n");
    repo.git_ai(&["checkpoint", "mock_ai", "mixed.txt"])
        .unwrap();
    repo.write_file("mixed.txt", "typed\nother agent\nuntracked\n");
    let commit = repo.stage_all_and_commit("mixed provenance").unwrap();
    assert!(!commit.authorship_log.metadata.humans.is_empty());
    let mut with_context = blame(&repo, &path, &["mixed.txt"]);
    assert_eq!(
        with_context
            .as_object_mut()
            .unwrap()
            .remove("codex_context"),
        Some(json!({}))
    );
    assert!(with_context["lines"].get("2").is_some());
    let plain = repo.git_ai(&["blame", "--json", "mixed.txt"]).unwrap();
    assert_eq!(
        with_context,
        serde_json::from_str::<Value>(&extract_json_object(&plain)).unwrap()
    );
    let terminal = repo
        .git_ai(&["blame", "--show-skills", "mixed.txt"])
        .unwrap();
    assert!(!terminal.contains("Codex turn context"));
}

#[test]
fn only_surviving_ranges_at_the_requested_revision_have_context() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = setup(&path);
    let capture = fixture("preview");
    replay(&repo, &capture, false);
    // Hold back the last edit in story.txt, preserving the working copy.
    let full = fs::read_to_string(repo.path().join("story.txt")).unwrap();
    repo.write_file("story.txt", full.strip_suffix("resumed edit\n").unwrap());
    repo.git(&["add", "story.txt", "pair.txt"]).unwrap();
    repo.write_file("story.txt", &full);
    let first = repo.commit("stage only turn one").unwrap();
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    let partial = blame(&repo, &path, &["story.txt"]);
    assert_eq!(
        partial["codex_context"].as_object().unwrap().len(),
        2,
        "{partial}"
    );
    assert_eq!(context(&partial, "2")["tool_use_id"], "call_first");
    assert_eq!(context(&partial, "3")["tool_use_id"], "call_shell");
    assert_eq!(context(&partial, "3")["skill_coverage"], "unknown");
    assert_eq!(context(&partial, "3")["reads"].as_array().unwrap().len(), 3);
    assert_eq!(
        partial["lines"]["2"],
        blame(&repo, &path, &["pair.txt"])["lines"]["1"]
    );
    assert!(partial["lines"].get("4").is_none());
    repo.stage_all_and_commit("commit resumed turn").unwrap();
    let before = blame(&repo, &path, &["story.txt"]);
    assert_eq!(
        context(&before, "4")["tool_use_id"],
        "call_last",
        "{before}"
    );
    repo.git(&["commit", "--amend", "-m", "rename the second commit"])
        .unwrap();
    let rewritten = blame(&repo, &path, &["story.txt"]);
    assert_eq!(rewritten["codex_context"], before["codex_context"]);
    let second = repo.git(&["rev-parse", "HEAD"]).unwrap();
    repo.git(&["mv", "story.txt", "renamed.txt"]).unwrap();
    repo.write_file("renamed.txt", &format!("header\n{full}"));
    repo.stage_all_and_commit("rename and shift lines").unwrap();
    let renamed = blame(&repo, &path, &["-L", "3,5", "--", "renamed.txt"]);
    for line in 2..=4 {
        assert_eq!(
            context(&renamed, &(line + 1).to_string()),
            context(&before, &line.to_string()),
            "{renamed}"
        );
    }
    let old = blame(&repo, &path, &[&first.commit_sha, "--", "story.txt"]);
    assert_eq!(old["codex_context"], partial["codex_context"]);
    // Windows runners may spell the checkout using short directory names.
    // Exercise a different spelling on Unix even when the leaf no longer exists.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let alias = dir.path().join("alias");
        std::os::unix::fs::symlink(repo.path(), &alias).unwrap();
        let historical = alias.join("story.txt");
        let old = blame(
            &repo,
            &path,
            &[&first.commit_sha, "--", historical.to_str().unwrap()],
        );
        assert_eq!(old["codex_context"], partial["codex_context"]);

        // A symlink added later must not redirect blame to another file.
        std::os::unix::fs::symlink(repo.path(), repo.path().join("loop")).unwrap();
        let missing = alias.join("loop/story.txt");
        let err = repo
            .git_ai_with_env(
                &[
                    "blame",
                    "--json",
                    "--show-skills",
                    &first.commit_sha,
                    "--",
                    missing.to_str().unwrap(),
                ],
                &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
            )
            .unwrap_err();
        assert!(
            err.contains("'loop/story.txt' not found in commit"),
            "{err}"
        );
    }
    let nested = repo.path().join("nested");
    fs::create_dir(&nested).unwrap();
    let subdir = repo
        .git_ai_command_without_pre_sync_for_test(
            &[
                "blame",
                "--json",
                "--show-skills",
                &first.commit_sha,
                "--",
                "../story.txt",
            ],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .current_dir(&nested)
        .output()
        .unwrap();
    assert!(
        subdir.status.success(),
        "{}",
        String::from_utf8_lossy(&subdir.stderr)
    );
    let nested_blame: Value = serde_json::from_slice(&subdir.stdout).unwrap();
    assert_eq!(nested_blame["codex_context"], partial["codex_context"]);
    repo.git(&["revert", "--no-edit", second.trim()]).unwrap();
    let surviving = blame(&repo, &path, &["renamed.txt"]);
    assert_eq!(
        surviving["codex_context"], partial["codex_context"],
        "{surviving}"
    );
    assert!(surviving["lines"].get("5").is_none());
    let historical = blame(
        &repo,
        &path,
        &["-L", "4,4", second.trim(), "--", "story.txt"],
    );
    assert_eq!(context(&historical, "4")["tool_use_id"], "call_last");
}

#[test]
fn evidence_gaps_never_change_attribution_or_imply_zero_skills() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = setup(&path);
    let mut capture = fixture("stable");
    capture["invocations"] = json!([]);
    capture["items"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["item"].get("read_skill").is_none());
    replay(&repo, &capture, true);
    repo.stage_all_and_commit("covered first turn and unobserved resume")
        .unwrap();
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    let out = blame(&repo, &path, &["story.txt"]);
    assert_eq!(context(&out, "2")["skill_coverage"], "covered", "{out}");
    assert_eq!(context(&out, "3")["skill_coverage"], "covered");
    assert_eq!(context(&out, "4")["skill_coverage"], "unknown");
    let db = git_ai::model::repository::sqlite::open_with_memory_limits(&path).unwrap();
    // A second user message makes only this turn's prompt reference ambiguous.
    assert_eq!(
        context(&out, "2")["prompt_id"],
        capture["turns"][0]["user_item_id"]
    );
    db.execute_batch(
        "INSERT INTO codex_completed_items
            (project, workspace, conversation_id, tool_use_id, turn_id, edit_kind, source_id, observed_ts)
         SELECT project, workspace, conversation_id, 'steering-input', turn_id, 'prompt', source_id, observed_ts
         FROM codex_completed_items WHERE tool_use_id='call_first';",
    )
    .unwrap();
    let steered = blame(&repo, &path, &["story.txt"]);
    assert_eq!(context(&steered, "2")["status"], "verified");
    assert!(context(&steered, "2")["prompt_id"].is_null());
    assert_eq!(
        context(&steered, "4")["prompt_id"],
        capture["turns"][1]["user_item_id"]
    );
    db.execute_batch(
        "UPDATE codex_completed_items SET conflict=1 WHERE tool_use_id='call_first';
         DELETE FROM codex_checkpoints WHERE tool_use_id='call_shell';",
    )
    .unwrap();
    let gaps = blame(&repo, &path, &["story.txt"]);
    assert_eq!(out["lines"], gaps["lines"]);
    assert_eq!(context(&gaps, "2"), &json!({"status":"ambiguous"}));
    assert_eq!(context(&gaps, "3"), &json!({"status":"missing"}));
    assert_eq!(context(&gaps, "4")["status"], "verified");
    let terminal = repo
        .git_ai_with_env(
            &["blame", "--show-skills", "story.txt"],
            &[("GIT_AI_TEST_METRICS_DB_PATH", &path)],
        )
        .unwrap();
    assert!(
        terminal.contains("Ambiguous")
            && terminal.contains("No matching checkpoint")
            && terminal.contains("Native skill capture unavailable"),
        "{terminal}"
    );
}

#[test]
fn a_conflicting_native_hook_turn_vetoes_an_otherwise_unique_rollout() {
    let (_dir, path) = isolated_metrics_db_path();
    let repo = setup(&path);
    let mut capture = fixture("stable");
    capture["hooks"][0]["turn_id"] = capture["turns"][1]["turn_id"].clone();
    capture["hooks"][1]["turn_id"] = capture["turns"][1]["turn_id"].clone();
    capture["hooks"][2]
        .as_object_mut()
        .unwrap()
        .remove("turn_id");
    replay(&repo, &capture, true);
    let commit = repo
        .stage_all_and_commit("hook and rollout disagree")
        .unwrap();
    assert_eq!(commit.authorship_log.attestations.len(), 2);
    repo.git_ai(&["await", "--timeout", "60"]).unwrap();
    let out = blame(&repo, &path, &["story.txt"]);
    for line in ["2", "3"] {
        assert_eq!(
            context(&out, line),
            &json!({"status":"ambiguous"}),
            "line {line}"
        );
    }
    assert_eq!(context(&out, "4")["status"], "verified");
}
