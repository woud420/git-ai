use crate::commit_metric_metadata::sparse_str;
use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use crate::test_utils::{
    CodexHookInput, checkpoint_codex, fixture_path, isolated_bash_history_db_path,
    isolated_metrics_db_path,
};
use git_ai::metrics::MetricEvent;
use git_ai::metrics::attrs::attr_pos;
use git_ai::metrics::events::checkpoint_pos;
use git_ai::metrics::types::MetricEventId;
use git_ai::model::repository::bash_history_db::BashHistoryDatabase;
use git_ai::model::repository::metrics_db::MetricsDatabase;
use git_ai::model::working_log::AgentId;
use git_ai::operations::commands::checkpoint_agent::bash_tool::{
    BashCheckpointAction, handle_bash_post_tool_use, handle_bash_pre_tool_use_with_context,
    reset_timeout_overrides_for_test, set_daemon_socket_for_test, set_walk_timeout_ms_for_test,
};
use serde_json::json;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

#[test]
fn test_bash_pre_legacy_checkpoint_recovers_dirty_edge_attribution() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("example.txt");

    let initial = "original line\n";
    fs::write(&file_path, initial).unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file = repo.filename("example.txt");
    file.assert_committed_lines(lines!["original line".unattributed_human()]);

    let after_dirty_edit = "original line\ndirty pre-bash line\n";
    fs::write(&file_path, after_dirty_edit).unwrap();
    repo.git_ai(&["checkpoint", "human", "example.txt"])
        .unwrap();

    let after_bash = "original line\ndirty pre-bash line\nai bash line\n";
    fs::write(&file_path, after_bash).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "example.txt"])
        .unwrap();

    repo.stage_all_and_commit("After bash").unwrap();
    file.assert_committed_lines(lines![
        "original line".unattributed_human(),
        "dirty pre-bash line".ai(),
        "ai bash line".ai(),
    ]);
}

#[test]
fn test_bash_clean_files_only_bash_changes_get_ai_attribution() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("clean.txt");

    let initial = "committed line\n";
    fs::write(&file_path, initial).unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file = repo.filename("clean.txt");
    file.assert_committed_lines(lines!["committed line".unattributed_human()]);

    repo.git_ai(&["checkpoint", "human", "clean.txt"]).unwrap();

    let after_bash = "committed line\nbash added this\n";
    fs::write(&file_path, after_bash).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "clean.txt"])
        .unwrap();

    repo.stage_all_and_commit("After bash").unwrap();
    file.assert_committed_lines(lines![
        "committed line".unattributed_human(),
        "bash added this".ai(),
    ]);
}

#[test]
fn test_bash_multiple_files_mixed_dirty_state() {
    let repo = TestRepo::new();
    let a_path = repo.path().join("a.txt");
    let b_path = repo.path().join("b.txt");

    fs::write(&a_path, "line a\n").unwrap();
    fs::write(&b_path, "line b\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file_a = repo.filename("a.txt");
    let mut file_b = repo.filename("b.txt");
    file_a.assert_committed_lines(lines!["line a".unattributed_human()]);
    file_b.assert_committed_lines(lines!["line b".unattributed_human()]);

    fs::write(&a_path, "line a\ndirty touched a\n").unwrap();

    repo.git_ai(&["checkpoint", "human", "a.txt"]).unwrap();
    repo.git_ai(&["checkpoint", "human", "b.txt"]).unwrap();

    fs::write(&a_path, "line a\ndirty touched a\nbash touched a\n").unwrap();
    fs::write(&b_path, "line b\nbash touched b\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "a.txt"]).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "b.txt"]).unwrap();

    repo.stage_all_and_commit("After bash").unwrap();
    file_a.assert_committed_lines(lines![
        "line a".unattributed_human(),
        "dirty touched a".ai(),
        "bash touched a".ai(),
    ]);
    file_b.assert_committed_lines(lines!["line b".unattributed_human(), "bash touched b".ai()]);
}

/// Orchestrator-level regression test: fires through the real codex
/// preset/orchestrator path (not manual `git-ai checkpoint human` CLI
/// calls). The bash history recovery pass intentionally minimizes untracked
/// lines, so pre-bash dirty content committed with the bash result is recovered
/// as AI when the bash invocation is the nearest candidate.
#[test]
fn test_codex_preset_bash_recovery_minimizes_dirty_untracked_attribution() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    let file_path = repo_root.join("example.txt");

    fs::write(&file_path, "original line\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file = repo.filename("example.txt");
    file.assert_committed_lines(lines!["original line".unattributed_human()]);

    // Dirty untracked content exists before the AI bash tool runs.
    fs::write(&file_path, "original line\ndirty pre-bash line\n").unwrap();

    let simple_fixture = fixture_path("codex-session-simple.jsonl");
    let transcript_path = repo_root.join("codex-transcript.jsonl");
    fs::copy(&simple_fixture, &transcript_path).unwrap();

    checkpoint_codex(
        &repo,
        CodexHookInput::pre_bash("attr-pre-sess", &repo_root, "attr-bash-1", "echo hello")
            .with_transcript_path(&transcript_path),
    );

    // AI bash tool edits the file.
    fs::write(
        &file_path,
        "original line\ndirty pre-bash line\nai bash line\n",
    )
    .unwrap();

    checkpoint_codex(
        &repo,
        CodexHookInput::post_bash("attr-pre-sess", &repo_root, "attr-bash-1", "echo hello")
            .with_transcript_path(&transcript_path),
    );

    repo.stage_all_and_commit("After codex bash").unwrap();
    file.assert_committed_lines(lines![
        "original line".unattributed_human(),
        "dirty pre-bash line".ai(),
        "ai bash line".ai(),
    ]);
}

#[test]
fn test_bash_checkpoints_v2_records_for_recovery_without_working_log_checkpoints() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let mut repo = TestRepo::new_with_daemon_env(&env);
    repo.patch_git_ai_config(|patch| {
        patch.feature_flags = Some(json!({"bash_checkpoints_v2": true}));
    });
    let repo_root = repo.canonical_path();
    let file_path = repo_root.join("example.txt");

    fs::write(&file_path, "original line\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file = repo.filename("example.txt");
    file.assert_committed_lines(lines!["original line".unattributed_human()]);

    let simple_fixture = fixture_path("codex-session-simple.jsonl");
    let transcript_path = repo_root.join("codex-transcript.jsonl");
    fs::copy(&simple_fixture, &transcript_path).unwrap();

    checkpoint_codex(
        &repo,
        CodexHookInput::pre_bash(
            "bash-v2-session",
            &repo_root,
            "bash-v2-tool",
            "printf 'written by bash\\n' >> example.txt",
        )
        .with_transcript_path(&transcript_path),
    );

    // Mtimes come from the kernel tick clock (4 ms at Linux HZ=250, ~15.6 ms on
    // Windows) but the call's start is precise. A write in the pre hook's own
    // tick gets an mtime before start, which recovery treats as a manual edit
    // made before the call (see
    // test_bash_recovery_does_not_attribute_manual_edit_before_unrelated_bash).
    thread::sleep(Duration::from_millis(20));
    fs::write(&file_path, "original line\nwritten by bash\n").unwrap();

    checkpoint_codex(
        &repo,
        CodexHookInput::post_bash(
            "bash-v2-session",
            &repo_root,
            "bash-v2-tool",
            "printf 'written by bash\\n' >> example.txt",
        )
        .with_transcript_path(&transcript_path),
    );

    let checkpoints = repo.current_working_logs().read_all_checkpoints().unwrap();
    assert!(
        checkpoints.is_empty(),
        "bash checkpoints v2 should only record recovery metadata, not normal checkpoints"
    );

    repo.stage_all_and_commit("After bash v2").unwrap();
    file.assert_committed_lines(lines![
        "original line".unattributed_human(),
        "written by bash".ai(),
    ]);

    let db = BashHistoryDatabase::open_at_path(std::path::Path::new(&bash_db_path)).unwrap();
    let calls = db.all_calls_for_test().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].session_id, "bash-v2-session");
    assert_eq!(calls[0].tool_use_id, "bash-v2-tool");
    assert_eq!(
        calls[0].repo_work_dir.as_deref(),
        Some(repo_root.to_string_lossy().as_ref())
    );
    assert!(calls[0].start_trace_id.is_some());
    assert!(calls[0].end_trace_id.is_some());
}

#[test]
fn test_bash_checkpoints_v2_denies_before_attempt_persistence() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let mut repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({
            "bash_checkpoints_v2": true,
            "checkpoint_debug_log": true
        }));
    });
    let malformed = repo.path().join("malformed");
    fs::create_dir_all(&malformed).unwrap();
    fs::write(malformed.join(".git"), "not a gitdir pointer\n").unwrap();
    let hook_input = json!({
        "session_id": "malformed-bash-session",
        "cwd": malformed.to_string_lossy(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "malformed-bash-tool",
        "tool_input": { "command": "printf sensitive >> private.txt" }
    })
    .to_string();

    let output = repo
        .checkpoint_with_hook_input("codex", &hook_input)
        .expect("an authorization denial should preserve the hook exit-zero contract");

    assert!(output.contains("repository authorization could not be verified"));
    let db = BashHistoryDatabase::open_at_path(std::path::Path::new(&bash_db_path)).unwrap();
    assert!(
        db.all_calls_for_test().unwrap().is_empty(),
        "a malformed-repository bash hook must not persist an attempt"
    );

    repo.patch_git_ai_config(|patch| {
        patch.allowed_repositories = Some(Vec::new());
    });
    let hook_input = json!({
        "session_id": "denied-bash-session",
        "cwd": repo.canonical_path().to_string_lossy(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "denied-bash-tool",
        "tool_input": { "command": "printf sensitive >> private.txt" }
    })
    .to_string();
    let output = repo
        .checkpoint_with_hook_input("codex", &hook_input)
        .expect("an authorization denial should preserve the hook exit-zero contract");

    assert!(output.contains("no repositories are allowed"));
    let db = BashHistoryDatabase::open_at_path(std::path::Path::new(&bash_db_path)).unwrap();
    assert!(
        db.all_calls_for_test().unwrap().is_empty(),
        "an empty-allowlist bash hook must not persist an attempt"
    );
    assert!(
        !repo
            .test_home_path()
            .join(".git-ai/internal/checkpoint-debug-logs")
            .exists(),
        "a malformed-repository bash hook must not persist its raw hook input"
    );
}

#[test]
fn test_bash_recovery_uses_commit_time_file_timestamps_when_processing_is_delayed() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [
        ("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str()),
        (
            "GIT_AI_TEST_DELAY_SIDE_EFFECT_MS_FOR_COMMAND",
            "remote=6500",
        ),
    ];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    let file_path = repo_root.join("delayed.txt");

    fs::write(&file_path, "dirty pre-bash line\n").unwrap();

    let simple_fixture = fixture_path("codex-session-simple.jsonl");
    let transcript_path = repo_root.join("codex-transcript.jsonl");
    fs::copy(&simple_fixture, &transcript_path).unwrap();

    let pre_hook_input = json!({
        "session_id": "delayed-commit-session",
        "cwd": repo_root.to_string_lossy().to_string(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "delayed-commit-tool",
        "tool_input": { "command": "printf 'ai bash line\\n' >> delayed.txt" },
        "transcript_path": transcript_path.to_string_lossy().to_string()
    })
    .to_string();
    repo.checkpoint_with_hook_input("codex", &pre_hook_input)
        .expect("codex pre-hook checkpoint should succeed");

    fs::write(&file_path, "dirty pre-bash line\nai bash line\n").unwrap();

    let post_hook_input = json!({
        "session_id": "delayed-commit-session",
        "cwd": repo_root.to_string_lossy().to_string(),
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "delayed-commit-tool",
        "tool_input": { "command": "printf 'ai bash line\\n' >> delayed.txt" },
        "transcript_path": transcript_path.to_string_lossy().to_string()
    })
    .to_string();
    repo.checkpoint_with_hook_input("codex", &post_hook_input)
        .expect("codex post-hook checkpoint should succeed");

    repo.git_without_test_sync_for_test(
        &[
            "remote",
            "add",
            "delayed-side-effect",
            "https://example.invalid/repo.git",
        ],
        &[],
    )
    .expect("remote add should succeed");
    repo.git_without_test_sync_for_test(&["add", "-A"], &[])
        .expect("add should succeed");
    repo.git_without_test_sync_for_test(&["commit", "-m", "Delayed commit"], &[])
        .expect("commit should succeed");

    thread::sleep(Duration::from_millis(3500));
    fs::write(
        &file_path,
        "dirty pre-bash line\nai bash line\nmanual edit after commit\n",
    )
    .unwrap();

    let mut file = repo.filename("delayed.txt");
    file.assert_committed_lines(lines!["dirty pre-bash line".ai(), "ai bash line".ai(),]);
}

#[test]
fn test_codex_parent_cwd_bash_attempt_is_denied_before_persistence() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env_and_patch(&env, |patch| {
        patch.feature_flags = Some(json!({"checkpoint_debug_log": true}));
    });
    let repo_root = repo.canonical_path();
    let parent_cwd = repo_root.parent().unwrap().to_path_buf();
    let repo_name = repo_root.file_name().unwrap().to_string_lossy().to_string();

    fs::write(repo_root.join("README.md"), "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fs::create_dir_all(repo_root.join("src")).unwrap();
    let command = format!("cd {repo_name} && printf x >> src/parent-cwd.txt");
    let pre_hook_input = json!({
        "session_id": "parent-cwd-session",
        "cwd": parent_cwd.to_string_lossy().to_string(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "parent-cwd-tool",
        "tool_input": { "command": command },
        "model": "gpt-5"
    })
    .to_string();

    let pre_output = repo
        .git_ai_from_working_dir(
            &parent_cwd,
            &["checkpoint", "codex", "--hook-input", &pre_hook_input],
        )
        .expect("parent-cwd authorization denial should preserve hook exit zero");
    assert!(pre_output.contains("repository authorization could not be verified"));

    fs::write(repo_root.join("src/parent-cwd.txt"), "x\n").unwrap();

    let post_hook_input = json!({
        "session_id": "parent-cwd-session",
        "cwd": parent_cwd.to_string_lossy().to_string(),
        "hook_event_name": "PostToolUse",
        "tool_name": "Bash",
        "tool_use_id": "parent-cwd-tool",
        "tool_input": { "command": command },
        "model": "gpt-5"
    })
    .to_string();

    let post_output = repo
        .git_ai_from_working_dir(
            &parent_cwd,
            &["checkpoint", "codex", "--hook-input", &post_hook_input],
        )
        .expect("parent-cwd authorization denial should preserve hook exit zero");
    assert!(post_output.contains("repository authorization could not be verified"));

    let commit = repo
        .stage_all_and_commit("Parent cwd bash write")
        .expect("commit should succeed");

    let mut file = repo.filename("src/parent-cwd.txt");
    file.assert_committed_lines(lines!["x".unattributed_human()]);
    assert!(
        commit.authorship_log.metadata.sessions.is_empty(),
        "a denied parent-cwd hook must not create false AI session attribution"
    );

    let db = BashHistoryDatabase::open_at_path(std::path::Path::new(&bash_db_path)).unwrap();
    assert!(
        db.all_calls_for_test().unwrap().is_empty(),
        "a denied parent-cwd hook must not persist BashHookAttempt metadata"
    );
    assert!(
        !repo
            .test_home_path()
            .join(".git-ai/internal/checkpoint-debug-logs")
            .exists(),
        "a denied parent-cwd hook must not persist raw debug input"
    );
}

const WINDOW_BODY: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten\n";

/// Commits `WINDOW_BODY`, then adds an AI line on top with a checkpoint, so
/// that what follows happens right after a checkpoint of the same file.
fn commit_then_ai_checkpoint(repo: &TestRepo, file_path: &Path) {
    fs::write(file_path, WINDOW_BODY).unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();
    fs::write(file_path, format!("ai edit\n{WINDOW_BODY}")).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "example.txt"])
        .unwrap();
}

pub(crate) fn codex_bash_call(repo: &TestRepo, shell_effect: impl FnOnce()) {
    let root = repo.canonical_path();
    let (session, tool, command) = ("right-after-session", "right-after-tool", "edit files");
    checkpoint_codex(
        repo,
        CodexHookInput::pre_bash(session, &root, tool, command).with_model("gpt-5"),
    );
    shell_effect();
    checkpoint_codex(
        repo,
        CodexHookInput::post_bash(session, &root, tool, command).with_model("gpt-5"),
    );
}

#[test]
fn test_bash_checkpointed_move_with_history_only_credits_new_edits() {
    let (_dir, database) = isolated_bash_history_db_path();
    let repo = TestRepo::new_with_daemon_env(&[(
        "GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH",
        database.as_str(),
    )]);
    let root = repo.canonical_path();
    let old = root.join("before.txt");
    let new = root.join("after.txt");
    fs::write(&old, WINDOW_BODY).unwrap();
    repo.stage_all_and_commit("track").unwrap();
    let dirty = WINDOW_BODY.replace("five\n", "five\nprior\n");
    fs::write(&old, &dirty).unwrap();

    codex_bash_call(&repo, || {
        fs::rename(&old, &new).unwrap();
        fs::write(&new, format!("{dirty}new\n")).unwrap();
    });
    assert!(
        !BashHistoryDatabase::open_at_path(Path::new(&database))
            .unwrap()
            .all_calls_for_test()
            .unwrap()
            .is_empty()
    );
    repo.stage_all_and_commit("move and edit").unwrap();
    assert_only_ai_lines(&repo, "after.txt", &["new"]);
}

#[test]
fn test_bash_checkpointed_move_preserves_uncredited_edits() {
    let repo = TestRepo::new();
    let root = repo.canonical_path();
    let old = root.join("before.txt");
    fs::write(&old, WINDOW_BODY).unwrap();
    repo.stage_all_and_commit("track").unwrap();
    fs::write(&old, WINDOW_BODY.replace("five\n", "five\nprior\n")).unwrap();

    codex_bash_call(&repo, || {
        fs::rename(&old, root.join("after.txt")).unwrap();
    });

    repo.stage_all_and_commit("move").unwrap();
    assert_only_ai_lines(&repo, "after.txt", &[]);
}

/// The shell line is far from the AI line and bash history is off, so only the
/// shell call's own checkpoint can credit it.
#[test]
fn test_bash_edit_right_after_ai_checkpoint_of_same_file_is_ai() {
    let repo = TestRepo::new();
    let file_path = repo.canonical_path().join("example.txt");
    commit_then_ai_checkpoint(&repo, &file_path);

    codex_bash_call(&repo, || {
        fs::write(&file_path, format!("ai edit\n{WINDOW_BODY}shell edit\n")).unwrap();
    });

    repo.stage_all_and_commit("AI edit then shell edit")
        .unwrap();
    assert_only_ai_lines(&repo, "example.txt", &["ai edit", "shell edit"]);
}

#[test]
fn test_bash_file_created_right_after_full_checkpoint_is_ai() {
    let repo = TestRepo::new();
    let root = repo.canonical_path();
    fs::write(root.join("base.txt"), "one\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();
    fs::write(root.join("base.txt"), "one\ntwo\n").unwrap();
    repo.git_ai(&["checkpoint", "human"]).unwrap();

    codex_bash_call(&repo, || {
        fs::write(root.join("created.txt"), "made\nby shell\n").unwrap();
    });

    repo.stage_all_and_commit("Human edit then shell creates a file")
        .unwrap();
    assert_only_ai_lines(&repo, "base.txt", &[]);
    assert_only_ai_lines(&repo, "created.txt", &["made", "by shell"]);
}

/// Recovery at commit matches the file's mtime to a recent shell call. A later
/// edit moves the mtime out of reach, so the credit must already be recorded.
/// The person's line pending before the shell call must stay uncredited.
#[test]
fn test_bash_edit_right_after_checkpoint_survives_later_edit_without_crediting_person() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let repo = TestRepo::new_with_daemon_env(&[(
        "GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH",
        bash_db_path.as_str(),
    )]);
    let file_path = repo.canonical_path().join("example.txt");
    commit_then_ai_checkpoint(&repo, &file_path);

    let pending = WINDOW_BODY.replace("five\n", "five\npending person edit\n");
    fs::write(&file_path, format!("ai edit\n{pending}")).unwrap();
    codex_bash_call(&repo, || {
        fs::write(&file_path, format!("ai edit\n{pending}shell edit\n")).unwrap();
    });

    thread::sleep(Duration::from_millis(4200));
    let later = pending.replace("five\n", "later person edit\nfive\n");
    fs::write(&file_path, format!("ai edit\n{later}shell edit\n")).unwrap();

    repo.stage_all_and_commit("Shell edit then a later edit")
        .unwrap();
    assert_only_ai_lines(&repo, "example.txt", &["ai edit", "shell edit"]);
}

/// A coarse or skewed clock can make an unchanged file look newer than its
/// checkpoint. The extra pre-shell checkpoint must not cost the AI its credit.
#[test]
fn test_bash_call_keeps_ai_credit_when_only_the_mtime_moved() {
    let repo = TestRepo::new();
    let file_path = repo.canonical_path().join("example.txt");
    commit_then_ai_checkpoint(&repo, &file_path);

    let file = fs::File::options().write(true).open(&file_path).unwrap();
    let mtime = file.metadata().unwrap().modified().unwrap();
    file.set_modified(mtime + Duration::from_secs(1)).unwrap();
    codex_bash_call(&repo, || {});

    repo.stage_all_and_commit("AI edit with a moved mtime")
        .unwrap();
    assert_only_ai_lines(&repo, "example.txt", &["ai edit"]);
}

pub(crate) fn assert_only_ai_lines(repo: &TestRepo, file_name: &str, ai_lines: &[&str]) {
    let content = fs::read_to_string(repo.path().join(file_name)).unwrap();
    let expected = content
        .lines()
        .map(|line| {
            if ai_lines.contains(&line) {
                line.ai()
            } else {
                line.unattributed_human()
            }
        })
        .collect();
    repo.filename(file_name).assert_committed_lines(expected);
}

#[test]
fn test_bash_recovery_does_not_attribute_manual_edit_after_unrelated_bash() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    set_daemon_socket_for_test(repo.daemon_control_socket_path());

    repo.git(&["commit", "--allow-empty", "-m", "initial"])
        .expect("initial commit should succeed");

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "manual-after-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };

    handle_bash_pre_tool_use_with_context(
        &repo_root,
        "manual-after-bash-session",
        "manual-after-bash-tool-1",
        &agent,
        None,
        "t_manualpre000",
        Some("true"),
    )
    .expect("pre bash hook should record durable start");

    let post_result = handle_bash_post_tool_use(
        &repo_root,
        "manual-after-bash-session",
        "manual-after-bash-tool-1",
        &agent,
        None,
        "t_manualpost00",
        Some("true"),
    )
    .expect("post bash hook should record durable end");
    assert!(
        matches!(post_result.action, BashCheckpointAction::NoChanges),
        "bash call should not emit a normal checkpoint"
    );

    fs::write(repo_root.join("manual-after.txt"), "manual after bash\n").unwrap();
    repo.stage_all_and_commit("Manual edit after bash").unwrap();

    let mut file = repo.filename("manual-after.txt");
    file.assert_committed_lines(lines!["manual after bash".unattributed_human()]);
}

#[test]
fn test_bash_recovery_does_not_attribute_manual_edit_before_unrelated_bash() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    set_daemon_socket_for_test(repo.daemon_control_socket_path());

    repo.git(&["commit", "--allow-empty", "-m", "initial"])
        .expect("initial commit should succeed");

    fs::write(repo_root.join("manual-before.txt"), "manual before bash\n").unwrap();

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "manual-before-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };

    handle_bash_pre_tool_use_with_context(
        &repo_root,
        "manual-before-bash-session",
        "manual-before-bash-tool-1",
        &agent,
        None,
        "t_manualbefpre",
        Some("true"),
    )
    .expect("pre bash hook should record durable start");

    let post_result = handle_bash_post_tool_use(
        &repo_root,
        "manual-before-bash-session",
        "manual-before-bash-tool-1",
        &agent,
        None,
        "t_manualbefpst",
        Some("true"),
    )
    .expect("post bash hook should record durable end");
    assert!(
        matches!(post_result.action, BashCheckpointAction::NoChanges),
        "bash call should not emit a normal checkpoint"
    );

    repo.stage_all_and_commit("Manual edit before bash")
        .unwrap();

    let mut file = repo.filename("manual-before.txt");
    file.assert_committed_lines(lines!["manual before bash".unattributed_human()]);
}

#[test]
fn test_bash_history_recovers_untracked_lines_when_post_snapshot_fails() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    set_daemon_socket_for_test(repo.daemon_control_socket_path());

    let initial_path = repo_root.join("base.txt");
    fs::write(&initial_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "recover-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };

    handle_bash_pre_tool_use_with_context(
        &repo_root,
        "recover-bash-session",
        "recover-tool-1",
        &agent,
        None,
        "t_recoverpre000",
        Some("printf recovered > recovered.txt"),
    )
    .expect("pre bash hook should record durable start");

    let recovered_path = repo_root.join("recovered.txt");
    fs::write(&recovered_path, "recovered by bash\n").unwrap();

    set_walk_timeout_ms_for_test(0);
    let post_result = handle_bash_post_tool_use(
        &repo_root,
        "recover-bash-session",
        "recover-tool-1",
        &agent,
        None,
        "t_recoverpost00",
        Some("printf recovered > recovered.txt"),
    )
    .expect("post bash hook should degrade gracefully");
    reset_timeout_overrides_for_test();
    assert!(
        matches!(post_result.action, BashCheckpointAction::SnapshotFailed),
        "post hook should not emit a normal checkpoint in this regression setup"
    );

    repo.stage_all_and_commit("Recover bash attribution")
        .unwrap();

    let mut recovered = repo.filename("recovered.txt");
    recovered.assert_committed_lines(lines!["recovered by bash".ai()]);
}

#[test]
fn test_bash_history_recovers_when_bash_checkpoint_was_recorded_elsewhere() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let source_repo = TestRepo::new_with_daemon_env(&env);
    let target_repo = TestRepo::new_with_daemon_env(&env);

    let source_root = source_repo.canonical_path();
    let target_root = target_repo.canonical_path();
    set_daemon_socket_for_test(source_repo.daemon_control_socket_path());

    let target_file = target_root.join("elsewhere.txt");
    fs::write(&target_file, "base\n").unwrap();
    target_repo
        .stage_all_and_commit("Initial target commit")
        .unwrap();

    let mut target = target_repo.filename("elsewhere.txt");
    target.assert_committed_lines(lines!["base".unattributed_human()]);

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "cross-repo-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };
    let command = format!("printf 'from elsewhere\\n' >> {}", target_file.display());

    handle_bash_pre_tool_use_with_context(
        &source_root,
        "cross-repo-bash-session",
        "cross-repo-tool-1",
        &agent,
        None,
        "t_crosspre000",
        Some(&command),
    )
    .expect("pre bash hook should record durable start from source repo");

    fs::write(&target_file, "base\nfrom elsewhere\n").unwrap();

    set_walk_timeout_ms_for_test(0);
    let post_result = handle_bash_post_tool_use(
        &source_root,
        "cross-repo-bash-session",
        "cross-repo-tool-1",
        &agent,
        None,
        "t_crosspost00",
        Some(&command),
    )
    .expect("post bash hook should degrade gracefully");
    reset_timeout_overrides_for_test();
    assert!(
        matches!(post_result.action, BashCheckpointAction::SnapshotFailed),
        "post hook should not emit a normal checkpoint in this regression setup"
    );

    target_repo
        .stage_all_and_commit("Recover cross-repo bash attribution")
        .unwrap();
    target.assert_committed_lines(lines!["base".unattributed_human(), "from elsewhere".ai()]);
}

#[test]
fn test_bash_history_recovers_dirty_lines_present_before_bash() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    set_daemon_socket_for_test(repo.daemon_control_socket_path());

    let file_path = repo_root.join("mixed.txt");
    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fs::write(&file_path, "base\ndirty before bash\n").unwrap();
    repo.git_ai(&["checkpoint", "human", "mixed.txt"])
        .expect("legacy pre-bash checkpoint should record dirty untracked content");

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "recover-mixed-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };

    handle_bash_pre_tool_use_with_context(
        &repo_root,
        "recover-mixed-bash-session",
        "recover-mixed-tool-1",
        &agent,
        None,
        "t_mixedpre0000",
        Some("printf recovered >> mixed.txt"),
    )
    .expect("pre bash hook should record durable start");

    fs::write(&file_path, "base\ndirty before bash\nbash recovered line\n").unwrap();

    set_walk_timeout_ms_for_test(0);
    let post_result = handle_bash_post_tool_use(
        &repo_root,
        "recover-mixed-bash-session",
        "recover-mixed-tool-1",
        &agent,
        None,
        "t_mixedpost000",
        Some("printf recovered >> mixed.txt"),
    )
    .expect("post bash hook should degrade gracefully");
    reset_timeout_overrides_for_test();
    assert!(
        matches!(post_result.action, BashCheckpointAction::SnapshotFailed),
        "post hook should not emit a normal checkpoint in this regression setup"
    );

    repo.stage_all_and_commit("Recover dirty and bash lines")
        .unwrap();

    let mut file = repo.filename("mixed.txt");
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "dirty before bash".ai(),
        "bash recovered line".ai(),
    ]);
}

#[test]
fn test_bash_history_recovers_shifted_dirty_lines_present_before_bash() {
    let (_bash_db_dir, bash_db_path) = isolated_bash_history_db_path();
    let env = [("GIT_AI_TEST_BASH_CHECKPOINT_DB_PATH", bash_db_path.as_str())];
    let repo = TestRepo::new_with_daemon_env(&env);
    let repo_root = repo.canonical_path();
    set_daemon_socket_for_test(repo.daemon_control_socket_path());

    let file_path = repo_root.join("shifted.txt");
    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fs::write(&file_path, "base\ndirty before bash\n").unwrap();
    repo.git_ai(&["checkpoint", "human", "shifted.txt"])
        .expect("legacy pre-bash checkpoint should record dirty untracked content");

    let agent = AgentId {
        tool: "codex".to_string(),
        id: "recover-shifted-bash-session".to_string(),
        model: "gpt-5".to_string(),
    };

    handle_bash_pre_tool_use_with_context(
        &repo_root,
        "recover-shifted-bash-session",
        "recover-shifted-tool-1",
        &agent,
        None,
        "t_shiftpre000",
        Some("python - <<'PY'\nfrom pathlib import Path\np = Path('shifted.txt')\np.write_text('bash recovered line\\n' + p.read_text())\nPY"),
    )
    .expect("pre bash hook should record durable start");

    fs::write(&file_path, "bash recovered line\nbase\ndirty before bash\n").unwrap();

    set_walk_timeout_ms_for_test(0);
    let post_result = handle_bash_post_tool_use(
        &repo_root,
        "recover-shifted-bash-session",
        "recover-shifted-tool-1",
        &agent,
        None,
        "t_shiftpost00",
        Some("python - <<'PY'\nfrom pathlib import Path\np = Path('shifted.txt')\np.write_text('bash recovered line\\n' + p.read_text())\nPY"),
    )
    .expect("post bash hook should degrade gracefully");
    reset_timeout_overrides_for_test();
    assert!(
        matches!(post_result.action, BashCheckpointAction::SnapshotFailed),
        "post hook should not emit a normal checkpoint in this regression setup"
    );

    repo.stage_all_and_commit("Recover shifted dirty and bash lines")
        .unwrap();

    let mut file = repo.filename("shifted.txt");
    file.assert_committed_lines(lines![
        "bash recovered line".ai(),
        "base".unattributed_human(),
        "dirty before bash".ai(),
    ]);
}

#[test]
fn test_edge_extension_recovers_unknown_gap_between_ai_attributions() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("edge.txt");

    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fs::write(&file_path, "base\nai before\nunknown gap\nai after\n").unwrap();
    repo.git_ai(&["checkpoint", "human", "edge.txt"])
        .expect("legacy human checkpoint should mark current content untracked");

    fs::write(
        &file_path,
        "base\nai before edited\nunknown gap\nai after edited\n",
    )
    .unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "edge.txt"])
        .expect("AI checkpoint should only directly attribute the edited lines");

    repo.stage_all_and_commit("Recover edge attribution")
        .unwrap();

    let mut file = repo.filename("edge.txt");
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "ai before edited".ai(),
        "unknown gap".ai(),
        "ai after edited".ai(),
    ]);
}

#[test]
fn test_edge_extension_recovers_leading_and_trailing_unknown_lines_near_ai_block() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("edge-fringes.txt");

    fs::write(&file_path, "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    fs::write(
        &file_path,
        "\
base
leading dirty
ai one placeholder
ai two placeholder
ai three placeholder
trailing dirty 1
trailing dirty 2
trailing dirty 3
trailing dirty 4
",
    )
    .unwrap();
    repo.git_ai(&["checkpoint", "human", "edge-fringes.txt"])
        .expect("legacy human checkpoint should mark current content untracked");

    fs::write(
        &file_path,
        "\
base
leading dirty
ai one
ai two
ai three
trailing dirty 1
trailing dirty 2
trailing dirty 3
trailing dirty 4
",
    )
    .unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "edge-fringes.txt"])
        .expect("AI checkpoint should only directly attribute the edited block");

    repo.stage_all_and_commit("Recover edge fringes").unwrap();

    let mut file = repo.filename("edge-fringes.txt");
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "leading dirty".ai(),
        "ai one".ai(),
        "ai two".ai(),
        "ai three".ai(),
        "trailing dirty 1".ai(),
        "trailing dirty 2".ai(),
        "trailing dirty 3".ai(),
        "trailing dirty 4".unattributed_human(),
    ]);
}

fn claude_edge_file_edit_checkpoint(
    repo: &TestRepo,
    file_path: &Path,
    transcript_path: &Path,
    hook_event_name: &str,
    external_session_id: &str,
) {
    let hook_input = json!({
        "cwd": repo.canonical_path(),
        "hook_event_name": hook_event_name,
        "tool_name": "Write",
        "tool_use_id": format!("toolu_{external_session_id}"),
        "session_id": external_session_id,
        "transcript_path": transcript_path,
        "tool_input": {
            "file_path": file_path,
        },
    })
    .to_string();

    repo.checkpoint_with_hook_input("claude", &hook_input)
        .expect("Claude checkpoint should succeed");
}

pub(crate) fn prepare_edge_recovery(
    repo: &TestRepo,
    file_name: &str,
    transcript_path: &Path,
    external_session_id: &str,
) {
    let file_path = repo.path().join(file_name);

    for (before, after) in [
        ("base\nai before\n", "base\nai before edited\n"),
        (
            "base\nai before edited\nai after\n",
            "base\nai before edited\nai after edited\n",
        ),
    ] {
        fs::write(&file_path, before).unwrap();
        claude_edge_file_edit_checkpoint(
            repo,
            &file_path,
            transcript_path,
            "PreToolUse",
            external_session_id,
        );
        fs::write(&file_path, after).unwrap();
        claude_edge_file_edit_checkpoint(
            repo,
            &file_path,
            transcript_path,
            "PostToolUse",
            external_session_id,
        );
    }

    fs::write(
        &file_path,
        "base\nai before edited\nunknown gap\nai after edited\n",
    )
    .unwrap();
}

pub(crate) fn wait_for_edge_recovery_metric(db_path: &str, file_path: &str) -> MetricEvent {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let db = MetricsDatabase::open_at_path(Path::new(db_path))
            .expect("metrics db should open at isolated path");
        let records = db
            .get_metric_history(0, None, &[MetricEventId::Checkpoint as u16])
            .expect("checkpoint metric history should load");
        if let Some(record) = records.into_iter().find(|record| {
            sparse_str(&record.event.values, checkpoint_pos::CHECKPOINT_TYPE)
                == Some("recovered_edge_extension")
                && sparse_str(&record.event.values, checkpoint_pos::FILE_PATH) == Some(file_path)
        }) {
            return record.event;
        }

        if Instant::now() >= deadline {
            panic!("recovered_edge_extension checkpoint metric for {file_path} was not persisted");
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub(crate) fn claude_model_transcript() -> tempfile::NamedTempFile {
    let transcript = tempfile::Builder::new()
        .suffix(".jsonl")
        .tempfile()
        .expect("Claude transcript tempfile should be created");
    fs::write(
        transcript.path(),
        r#"{"message":{"role":"assistant","model":"claude-sonnet-4"}}
"#,
    )
    .unwrap();
    transcript
}

struct EdgeRecoveryMetricFixture {
    repo: TestRepo,
    _transcript: tempfile::NamedTempFile,
    _metrics_db_dir: tempfile::TempDir,
    metrics_db_path: String,
}

fn edge_recovery_metric_fixture(
    file_name: &str,
    external_session_id: &str,
) -> EdgeRecoveryMetricFixture {
    let (metrics_db_dir, metrics_db_path) = isolated_metrics_db_path();
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", metrics_db_path.as_str())]);
    let transcript = claude_model_transcript();

    fs::write(repo.path().join(file_name), "base\n").unwrap();
    repo.stage_all_and_commit("Initial commit").unwrap();

    let mut file = repo.filename(file_name);
    file.assert_committed_lines(lines!["base".unattributed_human()]);
    prepare_edge_recovery(&repo, file_name, transcript.path(), external_session_id);

    EdgeRecoveryMetricFixture {
        repo,
        _transcript: transcript,
        _metrics_db_dir: metrics_db_dir,
        metrics_db_path,
    }
}

fn assert_edge_recovery_attribution(repo: &TestRepo, file_name: &str) {
    let mut file = repo.filename(file_name);
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "ai before edited".ai(),
        "unknown gap".ai(),
        "ai after edited".ai(),
    ]);
}

#[test]
fn test_edge_extension_recovery_metric_preserves_known_identity() {
    const FILE_NAME: &str = "known-edge.txt";
    const SESSION_ID: &str = "known-edge-session";

    let fixture = edge_recovery_metric_fixture(FILE_NAME, SESSION_ID);
    fixture
        .repo
        .stage_all_and_commit("Recover edge attribution")
        .unwrap();
    assert_edge_recovery_attribution(&fixture.repo, FILE_NAME);

    let event = wait_for_edge_recovery_metric(&fixture.metrics_db_path, FILE_NAME);
    assert_eq!(sparse_str(&event.attrs, attr_pos::TOOL), Some("claude"));
    assert_eq!(
        sparse_str(&event.attrs, attr_pos::MODEL),
        Some("claude-sonnet-4")
    );
    assert_eq!(
        sparse_str(&event.attrs, attr_pos::EXTERNAL_SESSION_ID),
        Some(SESSION_ID)
    );
}

#[test]
fn test_edge_extension_recovery_metric_keeps_unknown_identity_sparse() {
    const FILE_NAME: &str = "unknown-edge.txt";
    const SESSION_ID: &str = "unknown-edge-session";

    let fixture = edge_recovery_metric_fixture(FILE_NAME, SESSION_ID);

    let working_log = fixture.repo.current_working_logs();
    let mut cleared_agent_ids = 0;
    let checkpoints = working_log
        .mutate_all_checkpoints(|checkpoints| {
            for checkpoint in checkpoints {
                if checkpoint
                    .agent_id
                    .as_ref()
                    .is_some_and(|agent_id| agent_id.id == SESSION_ID)
                {
                    checkpoint.agent_id = None;
                    cleared_agent_ids += 1;
                }
            }
            Ok(())
        })
        .unwrap();
    assert!(
        cleared_agent_ids > 0,
        "fixture should remove the unknown session's existing identity"
    );
    assert!(checkpoints.iter().all(|checkpoint| {
        checkpoint
            .agent_id
            .as_ref()
            .is_none_or(|agent_id| agent_id.id != SESSION_ID)
    }));

    fixture
        .repo
        .stage_all_and_commit("Recover edge attribution")
        .unwrap();
    let mut file = fixture.repo.filename(FILE_NAME);
    file.assert_committed_lines(lines![
        "base".unattributed_human(),
        "ai before edited".unattributed_human(),
        "unknown gap".unattributed_human(),
        "ai after edited".unattributed_human(),
    ]);

    let unknown_event = wait_for_edge_recovery_metric(&fixture.metrics_db_path, FILE_NAME);
    for pos in [
        attr_pos::TOOL,
        attr_pos::MODEL,
        attr_pos::EXTERNAL_SESSION_ID,
    ] {
        assert!(
            !unknown_event.attrs.contains_key(&pos.to_string()),
            "unknown identity field at position {pos} should stay sparse"
        );
    }
}
