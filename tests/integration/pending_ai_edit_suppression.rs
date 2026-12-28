use crate::bash_attribution::{assert_only_ai_lines, codex_bash_call};
use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use serde_json::json;
use std::fs;
use std::thread;
use std::time::Duration;

/// Uses the agent-v1 preset to fire a generic PreFileEdit (with agent_id),
/// which registers pending AI edit state. This is agent-agnostic: it tests
/// the daemon's suppression logic independent of any specific agent preset.
fn fire_pre_edit_checkpoint(repo: &TestRepo, file_paths: &[&str]) {
    let abs_paths: Vec<String> = file_paths
        .iter()
        .map(|p| repo.path().join(p).to_string_lossy().to_string())
        .collect();
    let payload = json!({
        "type": "human",
        "repo_working_dir": repo.path().to_string_lossy().to_string(),
        "will_edit_filepaths": abs_paths,
    })
    .to_string();
    repo.checkpoint_with_hook_input("agent-v1", &payload)
        .unwrap();
}

fn fire_post_edit_checkpoint(repo: &TestRepo, file_paths: &[&str]) {
    let mut args: Vec<&str> = vec!["checkpoint", "mock_ai"];
    for p in file_paths {
        args.push(p);
    }
    repo.git_ai(&args).unwrap();
}

fn fire_agent_v1_post_edit_checkpoint(repo: &TestRepo, file_paths: &[&str]) {
    let abs_paths: Vec<String> = file_paths
        .iter()
        .map(|p| repo.path().join(p).to_string_lossy().to_string())
        .collect();
    let payload = json!({
        "type": "ai_agent",
        "repo_working_dir": repo.path().to_string_lossy().to_string(),
        "edited_filepaths": abs_paths,
        "agent_name": "agent-v1",
        "model": "test-model",
        "conversation_id": "same-content-race",
    })
    .to_string();
    repo.checkpoint_with_hook_input("agent-v1", &payload)
        .unwrap();
}

/// A tracker may emit KnownHuman after the agent's post-edit event, with the
/// exact same file contents. That duplicate must not replace the AI attribution.
#[test]
fn test_identical_known_human_checkpoint_after_agent_post_keeps_ai_attribution() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("target.txt");

    fs::write(&file_path, "original\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fire_pre_edit_checkpoint(&repo, &["target.txt"]);
    fs::write(&file_path, "original\nai added\n").unwrap();
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.git_ai(&["checkpoint", "mock_known_human", "target.txt"])
        .unwrap();
    repo.stage_all_and_commit("AI edit with identical tracker checkpoint")
        .unwrap();

    let mut file = repo.filename("target.txt");
    file.assert_committed_lines(lines!["original".unattributed_human(), "ai added".ai(),]);
}

/// Core race condition test: a KnownHuman checkpoint arriving between
/// pre-edit and post-edit AI checkpoints should be suppressed.
#[test]
fn test_known_human_suppressed_between_ai_pre_and_post_edit() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("target.txt");

    fs::write(&file_path, "original\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // AI agent fires pre-edit checkpoint (registers pending state)
    fire_pre_edit_checkpoint(&repo, &["target.txt"]);

    // AI edits the file
    fs::write(&file_path, "original\nai added\n").unwrap();

    // IDE fires KnownHuman (spurious save event) — should be suppressed
    repo.git_ai(&["checkpoint", "mock_known_human", "target.txt"])
        .unwrap();

    // AI agent fires post-edit checkpoint (clears pending state)
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.stage_all_and_commit("AI edit with race").unwrap();
    let mut file = repo.filename("target.txt");
    file.assert_committed_lines(lines!["original".unattributed_human(), "ai added".ai(),]);
}

/// Verifies that KnownHuman checkpoints are NOT suppressed when there is
/// no pending AI edit — genuine human edits must be attributed correctly.
#[test]
fn test_known_human_not_suppressed_without_pending_ai_edit() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("genuine.txt");

    fs::write(&file_path, "line one\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Human edits without any AI pre-edit checkpoint
    fs::write(&file_path, "line one\nhuman line\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "genuine.txt"])
        .unwrap();

    repo.stage_all_and_commit("Human edit").unwrap();
    let mut file = repo.filename("genuine.txt");
    file.assert_committed_lines(lines![
        "line one".unattributed_human(),
        "human line".human(),
    ]);
}

/// After a full AI edit cycle completes (pre + post), subsequent KnownHuman
/// checkpoints on the same file must NOT be suppressed.
#[test]
fn test_known_human_works_after_ai_edit_cycle_completes() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("cycle.txt");

    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Full AI edit cycle
    fire_pre_edit_checkpoint(&repo, &["cycle.txt"]);
    fs::write(&file_path, "base\nai line\n").unwrap();
    fire_post_edit_checkpoint(&repo, &["cycle.txt"]);

    // Now a genuine human edit — pending state should be cleared
    fs::write(&file_path, "base\nai line\nhuman line\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "cycle.txt"])
        .unwrap();

    repo.stage_all_and_commit("Mixed edit").unwrap();
    let mut file = repo.filename("cycle.txt");
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "ai line".ai(),
        "human line".human(),
    ]);
}

/// Multiple files: only the file with a pending AI edit should have its
/// KnownHuman suppressed; other files should still get KnownHuman attribution.
#[test]
fn test_suppression_is_per_file_not_global() {
    let repo = TestRepo::new();
    let ai_file = repo.path().join("ai_target.txt");
    let human_file = repo.path().join("human_target.txt");

    fs::write(&ai_file, "ai base\n").unwrap();
    fs::write(&human_file, "human base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Only ai_target.txt gets a pre-edit checkpoint
    fire_pre_edit_checkpoint(&repo, &["ai_target.txt"]);

    // Both files are edited
    fs::write(&ai_file, "ai base\nai new line\n").unwrap();
    fs::write(&human_file, "human base\nhuman new line\n").unwrap();

    // KnownHuman fired for both files
    repo.git_ai(&["checkpoint", "mock_known_human", "ai_target.txt"])
        .unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "human_target.txt"])
        .unwrap();

    // AI post-edit only for ai_target.txt
    fire_post_edit_checkpoint(&repo, &["ai_target.txt"]);

    repo.stage_all_and_commit("Mixed per-file edit").unwrap();

    let mut ai_f = repo.filename("ai_target.txt");
    ai_f.assert_committed_lines(lines!["ai base".unattributed_human(), "ai new line".ai(),]);

    let mut human_f = repo.filename("human_target.txt");
    human_f.assert_committed_lines(lines![
        "human base".unattributed_human(),
        "human new line".human(),
    ]);
}

/// The untracked `human` preset (legacy) should NOT register pending state.
/// A KnownHuman after an untracked checkpoint should still work.
#[test]
fn test_untracked_human_checkpoint_does_not_suppress_known_human() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("untracked.txt");

    fs::write(&file_path, "first\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Untracked checkpoint (no agent_id, should NOT register pending state)
    fs::write(&file_path, "first\nsecond\n").unwrap();
    repo.git_ai(&["checkpoint", "human", "untracked.txt"])
        .unwrap();

    // KnownHuman should NOT be suppressed
    fs::write(&file_path, "first\nsecond\nthird\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "untracked.txt"])
        .unwrap();

    repo.stage_all_and_commit("Untracked then human").unwrap();
    let mut file = repo.filename("untracked.txt");
    file.assert_committed_lines(lines![
        "first".unattributed_human(),
        "second".unattributed_human(),
        "third".human(),
    ]);
}

/// Multiple sequential AI edit cycles on the same file should each work
/// correctly with suppression during each cycle and normal behavior between.
#[test]
fn test_multiple_ai_edit_cycles_on_same_file() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("multi.txt");

    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // First AI edit cycle
    fire_pre_edit_checkpoint(&repo, &["multi.txt"]);
    fs::write(&file_path, "base\nai first\n").unwrap();
    // KnownHuman during first cycle — should be suppressed
    repo.git_ai(&["checkpoint", "mock_known_human", "multi.txt"])
        .unwrap();
    fire_post_edit_checkpoint(&repo, &["multi.txt"]);

    // Human edit between cycles — should NOT be suppressed
    fs::write(&file_path, "base\nai first\nhuman middle\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "multi.txt"])
        .unwrap();

    // Second AI edit cycle
    fire_pre_edit_checkpoint(&repo, &["multi.txt"]);
    fs::write(&file_path, "base\nai first\nhuman middle\nai second\n").unwrap();
    // KnownHuman during second cycle — should be suppressed
    repo.git_ai(&["checkpoint", "mock_known_human", "multi.txt"])
        .unwrap();
    fire_post_edit_checkpoint(&repo, &["multi.txt"]);

    repo.stage_all_and_commit("Multi-cycle edit").unwrap();
    let mut file = repo.filename("multi.txt");
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "ai first".ai(),
        "human middle".human(),
        "ai second".ai(),
    ]);
}

/// When a pre-edit is fired for multiple files at once, KnownHuman should
/// be suppressed for all of them.
#[test]
fn test_multi_file_pre_edit_suppresses_all_files() {
    let repo = TestRepo::new();
    let file_a = repo.path().join("a.txt");
    let file_b = repo.path().join("b.txt");

    fs::write(&file_a, "a base\n").unwrap();
    fs::write(&file_b, "b base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Pre-edit for both files at once
    fire_pre_edit_checkpoint(&repo, &["a.txt", "b.txt"]);

    // Both files edited
    fs::write(&file_a, "a base\na ai line\n").unwrap();
    fs::write(&file_b, "b base\nb ai line\n").unwrap();

    // KnownHuman for both — should be suppressed
    repo.git_ai(&["checkpoint", "mock_known_human", "a.txt"])
        .unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "b.txt"])
        .unwrap();

    // Post-edit for both
    fire_post_edit_checkpoint(&repo, &["a.txt", "b.txt"]);

    repo.stage_all_and_commit("Multi-file AI edit").unwrap();

    let mut fa = repo.filename("a.txt");
    fa.assert_committed_lines(lines!["a base".unattributed_human(), "a ai line".ai(),]);

    let mut fb = repo.filename("b.txt");
    fb.assert_committed_lines(lines!["b base".unattributed_human(), "b ai line".ai(),]);
}

/// A single multi-file KnownHuman checkpoint that bundles files where only
/// SOME have pending AI edits. The pending-AI files should be filtered out
/// (suppressed) while the non-pending files still get KnownHuman attribution.
/// Uses stats --json to verify human_additions (KnownHuman) vs unknown_additions.
#[test]
fn test_multi_file_known_human_partial_suppression() {
    let repo = TestRepo::new();
    let ai_file = repo.path().join("ai_file.txt");
    let human_file = repo.path().join("human_file.txt");

    fs::write(&ai_file, "ai base\n").unwrap();
    fs::write(&human_file, "human base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    // Only ai_file.txt gets a pre-edit checkpoint (pending AI edit)
    fire_pre_edit_checkpoint(&repo, &["ai_file.txt"]);

    // Both files are edited
    fs::write(&ai_file, "ai base\nai new line\n").unwrap();
    fs::write(&human_file, "human base\nhuman new line\n").unwrap();

    // Single KnownHuman checkpoint for BOTH files at once
    repo.git_ai(&[
        "checkpoint",
        "mock_known_human",
        "ai_file.txt",
        "human_file.txt",
    ])
    .unwrap();

    // AI post-edit only for ai_file.txt
    fire_post_edit_checkpoint(&repo, &["ai_file.txt"]);

    repo.stage_all_and_commit("Mixed multi-file checkpoint")
        .unwrap();

    // ai_file.txt: KnownHuman was suppressed for this file, AI post-edit attributed it
    let mut ai_f = repo.filename("ai_file.txt");
    ai_f.assert_committed_lines(lines!["ai base".unattributed_human(), "ai new line".ai(),]);

    // Verify via stats that human_file.txt's line is KnownHuman (not unattributed).
    // human_additions counts lines with KnownHuman attestation;
    // unknown_additions counts unattributed lines.
    let raw = repo
        .git_ai(&["stats", "--json"])
        .expect("stats should succeed");
    let json_start = raw.find('{').unwrap_or(0);
    let json_end = raw.rfind('}').unwrap_or(raw.len().saturating_sub(1));
    let stats: serde_json::Value =
        serde_json::from_str(&raw[json_start..=json_end]).expect("valid stats json");

    assert_eq!(
        stats["human_additions"],
        1,
        "human_file.txt's new line should be KnownHuman-attributed (not suppressed). Stats: {}",
        serde_json::to_string_pretty(&stats).unwrap()
    );
}

/// Fires the checkpoint an IDE integration records when it sees `file` change.
fn fire_known_human_checkpoint(repo: &TestRepo, file: &str) {
    let payload = json!({
        "cwd": repo.path(),
        "edited_filepaths": [file],
        "dirty_files": {file: fs::read_to_string(repo.path().join(file)).unwrap()},
    })
    .to_string();
    repo.checkpoint_with_hook_input("known_human", &payload)
        .unwrap();
}

/// Commits `target.txt` holding one line, "base".
fn repo_with_base_file() -> TestRepo {
    let repo = TestRepo::new();
    write_target(&repo, "base\n");
    repo.stage_all_and_commit("Initial commit").unwrap();
    repo
}

fn write_target(repo: &TestRepo, content: &str) {
    fs::write(repo.path().join("target.txt"), content).unwrap();
}

/// The agent sends no pre-edit checkpoint, so nothing marks the edit as in
/// flight and the IDE's checkpoint for the agent's own edit is recorded first.
#[test]
fn test_agent_post_edit_reclaims_same_content_from_known_human() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nagent line\n");
    fs::write(repo.path().join("new.txt"), "agent file\n").unwrap();
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_known_human_checkpoint(&repo, "new.txt");
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt", "new.txt"]);

    repo.stage_all_and_commit("Agent edit").unwrap();
    repo.filename("target.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "agent line".ai()]);
    repo.filename("new.txt")
        .assert_committed_lines(lines!["agent file".ai()]);
    let raw = repo.git_ai(&["stats", "HEAD", "--json"]).unwrap();
    let stats: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stats["human_additions"], 0);
    assert_eq!(stats["ai_additions"], 2);
}

/// Only the IDE checkpoint that recorded the agent's edit is taken over. What
/// earlier checkpoints credited, to a person or to another agent, stays.
#[test]
fn test_agent_reclaim_keeps_credit_recorded_before_its_edit() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nother agent\n");
    fire_post_edit_checkpoint(&repo, &["target.txt"]);
    write_target(&repo, "base\nother agent\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    write_target(&repo, "base\nother agent\nhuman line\nagent line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.stage_all_and_commit("Human and agent edits").unwrap();
    repo.filename("target.txt").assert_committed_lines(lines![
        "base".unattributed_human(),
        "other agent".ai(),
        "human line".human(),
        "agent line".ai(),
    ]);
    let raw = repo.git_ai(&["stats", "HEAD", "--json"]).unwrap();
    let stats: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(stats["human_additions"], 1);
    assert_eq!(
        stats["tool_model_breakdown"]["agent-v1::test-model"]["ai_additions"],
        1
    );
}

/// A person saves, then the agent edits the same file: the contents differ, so
/// the person's checkpoint is not the agent's edit.
#[test]
fn test_agent_edit_right_after_a_human_save_keeps_the_human_line() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    write_target(&repo, "base\nhuman line\nagent line\n");
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.stage_all_and_commit("Human and agent edits").unwrap();
    repo.filename("target.txt").assert_committed_lines(lines![
        "base".unattributed_human(),
        "human line".human(),
        "agent line".ai(),
    ]);
}

/// The agent's pre-edit checkpoint arrived after the person's save, so the
/// saved content is known to predate the agent. Reporting the file without
/// having changed it must not claim the person's line.
#[test]
fn test_agent_that_changed_nothing_after_its_pre_edit_claims_nothing() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_pre_edit_checkpoint(&repo, &["target.txt"]);
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    assert_target_line_stays_human(&repo);
}

#[test]
fn test_agent_checkpoint_for_another_file_claims_nothing() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fs::write(repo.path().join("other.txt"), "agent line\n").unwrap();
    fire_agent_v1_post_edit_checkpoint(&repo, &["other.txt"]);

    assert_target_line_stays_human(&repo);
    repo.filename("other.txt")
        .assert_committed_lines(lines!["agent line".ai()]);
}

/// Other presets are out of scope even when they name the file.
#[test]
fn test_other_agent_presets_do_not_reclaim_known_human_content() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_post_edit_checkpoint(&repo, &["target.txt"]);

    assert_target_line_stays_human(&repo);
}

#[test]
fn test_agent_does_not_reclaim_an_old_known_human_checkpoint() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    let working_log = repo.current_working_logs();
    let mut checkpoints = working_log.read_all_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 1);
    checkpoints[0].timestamp -= 60;
    working_log.write_all_checkpoints(&checkpoints).unwrap();
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    assert_target_line_stays_human(&repo);
}

/// Uncommitted lines are carried past an unrelated commit, then the IDE reports
/// the unchanged file again. That checkpoint recorded no edit, so there is
/// nothing to take over, not even the line nobody has claimed.
#[test]
fn test_agent_does_not_reclaim_unchanged_lines_carried_over_a_commit() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    write_target(&repo, "base\nhuman line\nunclaimed line\n");
    repo.git_ai(&["checkpoint", "human", "target.txt"]).unwrap();
    fs::write(repo.path().join("other.txt"), "other\n").unwrap();
    repo.git(&["add", "other.txt"]).unwrap();
    repo.commit("Unrelated commit").unwrap();
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.stage_all_and_commit("Carried-over lines").unwrap();
    repo.filename("target.txt").assert_committed_lines(lines![
        "base".unattributed_human(),
        "human line".human(),
        "unclaimed line".unattributed_human(),
    ]);
}

/// Same carried-over line, but now the agent does edit and lose the race.
#[test]
fn test_agent_reclaim_keeps_human_lines_carried_over_a_commit() {
    let repo = repo_with_base_file();
    write_target(&repo, "base\nhuman line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fs::write(repo.path().join("other.txt"), "other\n").unwrap();
    repo.git(&["add", "other.txt"]).unwrap();
    repo.commit("Unrelated commit").unwrap();
    write_target(&repo, "base\nhuman line\nagent line\n");
    fire_known_human_checkpoint(&repo, "target.txt");
    fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);

    repo.stage_all_and_commit("Agent edit").unwrap();
    repo.filename("target.txt").assert_committed_lines(lines![
        "base".unattributed_human(),
        "human line".human(),
        "agent line".ai(),
    ]);
}

fn assert_target_line_stays_human(repo: &TestRepo) {
    repo.stage_all_and_commit("Human edit").unwrap();
    repo.filename("target.txt")
        .assert_committed_lines(lines!["base".unattributed_human(), "human line".human(),]);
}

/// Agent B starts a shell call after agent A wrote a file but before A's
/// post-edit hook. B's pre-shell checkpoint must leave the file to A.
#[test]
fn test_parallel_shell_call_keeps_credit_of_in_flight_ai_edit() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("target.txt");
    fs::write(&file_path, "original\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fire_pre_edit_checkpoint(&repo, &["target.txt"]);
    fs::write(&file_path, "original\nagent a\n").unwrap();
    codex_bash_call(&repo, || {
        fire_agent_v1_post_edit_checkpoint(&repo, &["target.txt"]);
    });

    let commit = repo
        .stage_all_and_commit("Edit during a shell call")
        .unwrap();
    assert_only_ai_lines(&repo, "target.txt", &["agent a"]);
    let tools: Vec<_> = commit
        .authorship_log
        .metadata
        .sessions
        .values()
        .map(|session| session.agent_id.tool.as_str())
        .collect();
    assert_eq!(tools, ["agent-v1"]);
}

/// An announced edit that never happens must not turn a person's edit into AI
/// when a shell call that leaves the file alone runs.
#[test]
fn test_person_edit_after_failed_ai_edit_is_not_credited_to_shell_call() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("target.txt");
    fs::write(&file_path, "original\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fire_pre_edit_checkpoint(&repo, &["target.txt"]);
    fs::write(&file_path, "original\nperson\n").unwrap();
    codex_bash_call(&repo, || {
        fs::write(repo.path().join("other.txt"), "shell\n").unwrap();
    });

    repo.stage_all_and_commit("Person edit after a failed AI edit")
        .unwrap();
    assert_only_ai_lines(&repo, "target.txt", &[]);
    assert_only_ai_lines(&repo, "other.txt", &["shell"]);
}

#[test]
fn scoped_agent_pre_edit_keeps_prior_lines_uncredited_after_shell_move() {
    let repo = TestRepo::new();
    let old = repo.path().join("before.txt");
    let new = repo.path().join("after.txt");
    let body = "one\ntwo\nthree\nfour\nfive\nsix\n";
    fs::write(&old, body).unwrap();
    fs::write(repo.path().join("other.txt"), "other\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let dirty = format!("person\n{body}");
    fs::write(&old, &dirty).unwrap();
    fire_pre_edit_checkpoint(&repo, &["other.txt"]);
    repo.sync_daemon();
    codex_bash_call(&repo, || {
        fs::rename(&old, &new).unwrap();
        fs::write(&new, format!("{dirty}shell\n")).unwrap();
    });

    repo.stage_all_and_commit("Move and append").unwrap();
    assert_only_ai_lines(&repo, "after.txt", &["shell"]);
}

/// A file skipped by one pre-shell checkpoint must still look changed to the
/// next one, even though the first recorded another file.
#[test]
fn test_person_edit_skipped_once_is_recorded_before_a_later_shell_edit() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("target.txt");
    let other_path = repo.path().join("other.txt");
    let body = "one\ntwo\nthree\nfour\nfive\nsix\n";
    fs::write(&file_path, body).unwrap();
    fs::write(&other_path, "original\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fire_pre_edit_checkpoint(&repo, &["target.txt"]);
    fs::write(&file_path, format!("person\n{body}")).unwrap();
    fs::write(&other_path, "original\nperson\n").unwrap();
    codex_bash_call(&repo, || {});
    // The daemon times pending AI edits from when it processes a checkpoint,
    // so start the clock only after it has processed every one above.
    repo.sync_daemon();

    // Outlast the daemon's 10 s limit on pending AI edits.
    thread::sleep(Duration::from_millis(10_500));
    codex_bash_call(&repo, || {
        fs::write(&file_path, format!("person\n{body}shell\n")).unwrap();
    });

    repo.stage_all_and_commit("Person edit, then a later shell edit")
        .unwrap();
    assert_only_ai_lines(&repo, "target.txt", &["shell"]);
    assert_only_ai_lines(&repo, "other.txt", &[]);
}
