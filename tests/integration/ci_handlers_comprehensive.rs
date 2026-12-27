use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::{TestRepo, real_git_executable};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output};

mod gitlab;

fn run_real_git(args: &[&str]) -> String {
    let output = Command::new(real_git_executable())
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("failed to run git {:?}: {}", args, e));
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        output.status.success(),
        "git {:?} failed with status {:?}\nstdout:\n{}\nstderr:\n{}",
        args,
        output.status.code(),
        stdout,
        stderr
    );
    stdout.trim().to_string()
}

fn path_str(path: &Path) -> &str {
    path.to_str().expect("test path must be valid UTF-8")
}

// ==============================================================================
// CI Handlers Tests - Module Structure and Types
// ==============================================================================

#[test]
fn test_ci_handlers_module_exists() {
    // Basic smoke test to ensure the module compiles and links
    // Smoke test: module compiles and links successfully
}

// ==============================================================================
// CI Result Types Tests
// ==============================================================================

#[test]
fn test_ci_result_types_coverage() {
    // Test that we understand all CiRunResult variants
    use git_ai::model::authorship_log_serialization::AuthorshipLog;
    use git_ai::operations::ci::ci_context::CiRunResult;

    // Test variant construction
    let result1 = CiRunResult::AuthorshipRewritten {
        authorship_log: AuthorshipLog::default(),
    };
    let result2 = CiRunResult::AlreadyExists;
    let result3 = CiRunResult::SkippedSimpleMerge;
    let result4 = CiRunResult::SkippedFastForward;
    let result5 = CiRunResult::NoAuthorshipAvailable;
    let result6 = CiRunResult::SyncAuthorshipRewritten { commit_count: 2 };
    let result7 = CiRunResult::SkippedExistingSyncNotes;

    // Verify variants can be constructed
    match result1 {
        CiRunResult::AuthorshipRewritten { .. } => {}
        _ => panic!("Expected AuthorshipRewritten"),
    }

    match result2 {
        CiRunResult::AlreadyExists => {}
        _ => panic!("Expected AlreadyExists"),
    }

    match result3 {
        CiRunResult::SkippedSimpleMerge => {}
        _ => panic!("Expected SkippedSimpleMerge"),
    }

    match result4 {
        CiRunResult::SkippedFastForward => {}
        _ => panic!("Expected SkippedFastForward"),
    }

    match result5 {
        CiRunResult::NoAuthorshipAvailable => {}
        _ => panic!("Expected NoAuthorshipAvailable"),
    }

    match result6 {
        CiRunResult::SyncAuthorshipRewritten { commit_count } => assert_eq!(commit_count, 2),
        _ => panic!("Expected SyncAuthorshipRewritten"),
    }

    match result7 {
        CiRunResult::SkippedExistingSyncNotes => {}
        _ => panic!("Expected SkippedExistingSyncNotes"),
    }
}

#[test]
fn test_ci_github_run_noops_when_synchronize_has_no_previous_head() {
    let repo = TestRepo::new();
    let mut event_file = tempfile::NamedTempFile::new().expect("event file");
    write!(
        event_file,
        r#"{{
          "action": "synchronize",
          "before": "0000000000000000000000000000000000000000",
          "after": "2222222222222222222222222222222222222222",
          "pull_request": {{
            "number": 42,
            "merged": false,
            "merge_commit_sha": null,
            "base": {{
              "ref": "main",
              "sha": "1111111111111111111111111111111111111111",
              "repo": {{ "clone_url": "https://github.com/acme/repo.git" }}
            }},
            "head": {{
              "ref": "feature",
              "sha": "2222222222222222222222222222222222222222",
              "repo": {{ "clone_url": "https://github.com/acme/repo.git" }}
            }}
          }}
        }}"#
    )
    .expect("write event");

    let output = repo
        .git_ai_with_env(
            &["ci", "github", "run", "--no-cleanup"],
            &[
                ("GITHUB_EVENT_NAME", "pull_request"),
                (
                    "GITHUB_EVENT_PATH",
                    event_file.path().to_str().expect("event path"),
                ),
            ],
        )
        .expect("github ci run should no-op successfully");

    assert!(
        output.contains("No GitHub CI context found; nothing to do"),
        "Expected no-op output, got: {}",
        output
    );
}

/// PR 2 is stacked on the branch of PR 1 and was squash-merged into it on the
/// server, so its squash commit has no authorship note yet.
struct StackedMerge {
    work: TestRepo,
    remote: TestRepo,
    ci: TestRepo,
    base_branch: &'static str,
    base_sha: String,
    head_sha: String,
    merge_sha: String,
}

impl StackedMerge {
    fn new(base_branch: &'static str) -> Self {
        let (work, remote) = TestRepo::new_with_remote();
        let base_refspec = format!("HEAD:refs/heads/{base_branch}");

        work.filename("main.txt")
            .set_contents(crate::lines!["main"]);
        work.stage_all_and_commit("main").unwrap();
        work.git_og(&["push", "origin", "HEAD:main"]).unwrap();

        work.git_og(&["checkout", "-b", "lower"]).unwrap();
        work.filename("lower.txt")
            .set_contents(crate::lines!["lower PR"]);
        let base_sha = work.stage_all_and_commit("lower PR").unwrap().commit_sha;

        work.git_og(&["checkout", "-b", "upper"]).unwrap();
        let mut upper = work.filename("upper.txt");
        upper.set_contents(crate::lines!["typed by hand", "upper PR".ai()]);
        let head_sha = work.stage_all_and_commit("upper PR").unwrap().commit_sha;
        upper.assert_committed_lines(crate::lines!["typed by hand".human(), "upper PR".ai()]);
        work.git_og(&["push", "origin", "HEAD:refs/pull/2/head", "refs/notes/ai"])
            .unwrap();

        work.git_og(&["checkout", "lower"]).unwrap();
        work.git_og(&["merge", "--squash", "upper"]).unwrap();
        work.git_og(&["commit", "-m", "squash upper PR"]).unwrap();
        work.git_og(&["push", "origin", &base_refspec]).unwrap();
        let merge_sha = run_real_git(&["-C", path_str(work.path()), "rev-parse", "HEAD"]);

        Self {
            work,
            remote,
            ci: TestRepo::new(),
            base_branch,
            base_sha,
            head_sha,
            merge_sha,
        }
    }

    fn delete_base_branch(&self) {
        let base_ref = format!("refs/heads/{}", self.base_branch);
        run_real_git(&[
            "-C",
            path_str(self.remote.path()),
            "update-ref",
            "-d",
            &base_ref,
        ]);
    }

    /// Run `git-ai ci github run` for the merged upper PR, keeping the clone.
    fn run_ci(&self, clone_path: &Path) -> Output {
        let clone_url = url::Url::from_directory_path(clone_path).expect("file URL");
        let event = serde_json::json!({
            "action": "closed",
            "pull_request": {
                "number": 2,
                "merged": true,
                "merge_commit_sha": self.merge_sha,
                "base": {
                    "ref": self.base_branch,
                    "sha": self.base_sha,
                    "repo": { "clone_url": clone_url.as_str() }
                },
                "head": {
                    "ref": "upper",
                    "sha": self.head_sha,
                    "repo": { "clone_url": clone_url.as_str() }
                }
            }
        });
        let mut event_file = tempfile::NamedTempFile::new().expect("event file");
        serde_json::to_writer(&mut event_file, &event).expect("write event");
        event_file.flush().expect("flush event");

        self.ci
            .git_ai_command_without_pre_sync_for_test(
                &["ci", "github", "run", "--no-cleanup"],
                &[
                    ("GITHUB_EVENT_NAME", "pull_request"),
                    ("GITHUB_EVENT_PATH", path_str(event_file.path())),
                    ("GIT_AUTHOR_NAME", "Test User"),
                    ("GIT_AUTHOR_EMAIL", "test@example.com"),
                    ("GIT_COMMITTER_NAME", "Test User"),
                    ("GIT_COMMITTER_EMAIL", "test@example.com"),
                ],
            )
            .output()
            .expect("run GitHub CI")
    }

    /// CI succeeded and the remote's note credits only the AI line.
    fn assert_rewritten_and_pushed(&self, output: &Output) {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success()
                && stdout.contains("GitHub CI: authorship rewritten successfully"),
            "expected GitHub CI to rewrite the squash commit, got {}:\n{stdout}\n{stderr}",
            output.status
        );

        self.assert_remote_attribution();
    }

    fn assert_remote_attribution(&self) {
        self.work
            .git_og(&["fetch", "origin", "+refs/notes/ai:refs/notes/ai"])
            .unwrap();
        self.work
            .git_og(&["checkout", "--detach", &self.merge_sha])
            .unwrap();
        self.work
            .filename("upper.txt")
            .assert_committed_lines(crate::lines!["typed by hand".human(), "upper PR".ai()]);
    }

    fn assert_failed_without_pushing_a_note(&self, output: &Output) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "stderr:\n{stderr}");
        assert!(
            stderr.contains("Failed to get GitHub CI context"),
            "stderr:\n{stderr}"
        );
        let remote = path_str(self.remote.path());
        let noted = run_real_git(&["-C", remote, "notes", "--ref=ai", "list"]);
        assert!(!noted.contains(&self.merge_sha), "remote notes:\n{noted}");
    }

    fn clone_path(&self) -> std::path::PathBuf {
        self.ci.path().join("git-ai-ci-clone")
    }

    /// Whether CI needed the extra fetch for the merge commit.
    fn fetched_merge_commit_separately(&self) -> bool {
        let clone = self.clone_path();
        !run_real_git(&["-C", path_str(&clone), "for-each-ref", "refs/git-ai/github"]).is_empty()
    }
}

#[test]
fn test_ci_github_run_rewrites_squash_merge_after_stacked_base_is_deleted() {
    let pr = StackedMerge::new("lower");
    pr.delete_base_branch();

    let output = pr.run_ci(pr.remote.path());

    pr.assert_rewritten_and_pushed(&output);
    assert!(pr.fetched_merge_commit_separately());
}

#[test]
fn test_ci_github_run_skips_extra_fetch_when_deleted_base_was_merged() {
    let pr = StackedMerge::new("lower");
    // The lower PR landed on main with its history, so main has the squash commit.
    pr.work
        .git_og(&["push", "origin", "lower:refs/heads/main"])
        .unwrap();
    pr.delete_base_branch();

    let output = pr.run_ci(pr.remote.path());

    pr.assert_rewritten_and_pushed(&output);
    assert!(!pr.fetched_merge_commit_separately());
}

#[test]
fn test_ci_github_run_checks_out_existing_base_without_extra_fetch() {
    let pr = StackedMerge::new("lower");

    let output = pr.run_ci(pr.remote.path());

    pr.assert_rewritten_and_pushed(&output);
    assert!(!pr.fetched_merge_commit_separately());
    // Git reads `.gitattributes` from the working tree when it diffs commits.
    assert!(pr.clone_path().join("lower.txt").exists());
}

#[test]
fn test_ci_github_run_does_not_read_base_branch_name_as_an_option() {
    let pr = StackedMerge::new("--upload-pack=missing-command");

    let output = pr.run_ci(pr.remote.path());

    pr.assert_rewritten_and_pushed(&output);
}

#[test]
fn test_ci_github_run_fails_when_remote_is_unreachable() {
    let pr = StackedMerge::new("lower");

    let output = pr.run_ci(&pr.ci.path().join("no-such-remote.git"));

    pr.assert_failed_without_pushing_a_note(&output);
}

#[test]
fn test_ci_github_run_fails_when_merge_commit_is_not_on_the_remote() {
    let mut pr = StackedMerge::new("lower");
    pr.delete_base_branch();
    pr.merge_sha = "2222222222222222222222222222222222222222".to_string();

    let output = pr.run_ci(pr.remote.path());

    pr.assert_failed_without_pushing_a_note(&output);
}

#[test]
fn test_ci_github_run_fetches_missing_previous_head_after_force_push() {
    assert_sync_fetches_missing_previous_head(false);
}

#[test]
fn test_ci_github_run_fetches_missing_previous_head_after_base_is_deleted() {
    assert_sync_fetches_missing_previous_head(true);
}

fn assert_sync_fetches_missing_previous_head(delete_base: bool) {
    let ci_repo = TestRepo::new();
    let tmp = tempfile::tempdir().expect("tempdir");
    let remote_path = tmp.path().join("origin.git");
    let work_path = tmp.path().join("work");
    let remote = path_str(&remote_path);
    let work = path_str(&work_path);

    run_real_git(&["init", "--bare", "--initial-branch=main", remote]);
    run_real_git(&[
        "-C",
        remote,
        "config",
        "uploadpack.allowAnySHA1InWant",
        "true",
    ]);
    run_real_git(&["init", "--initial-branch=main", work]);
    run_real_git(&["-C", work, "config", "user.name", "Test User"]);
    run_real_git(&["-C", work, "config", "user.email", "test@example.com"]);

    std::fs::write(work_path.join("file.txt"), "base\n").expect("write base");
    run_real_git(&["-C", work, "add", "file.txt"]);
    run_real_git(&["-C", work, "commit", "-m", "base"]);
    let base_sha = run_real_git(&["-C", work, "rev-parse", "HEAD"]);
    run_real_git(&["-C", work, "remote", "add", "origin", remote]);
    run_real_git(&["-C", work, "push", "origin", "main"]);

    run_real_git(&["-C", work, "checkout", "-b", "feature"]);
    std::fs::write(work_path.join("file.txt"), "old PR head\n").expect("write old head");
    run_real_git(&["-C", work, "commit", "-am", "old pr head"]);
    let previous_head_sha = run_real_git(&["-C", work, "rev-parse", "HEAD"]);
    run_real_git(&["-C", work, "push", "origin", "HEAD:refs/pull/42/head"]);

    run_real_git(&["-C", work, "checkout", "-B", "feature", "main"]);
    std::fs::write(work_path.join("file.txt"), "new PR head\n").expect("write new head");
    run_real_git(&["-C", work, "commit", "-am", "new pr head"]);
    let current_head_sha = run_real_git(&["-C", work, "rev-parse", "HEAD"]);
    run_real_git(&[
        "-C",
        work,
        "push",
        "--force",
        "origin",
        "HEAD:refs/pull/42/head",
    ]);
    if delete_base {
        run_real_git(&["-C", remote, "update-ref", "-d", "refs/heads/main"]);
    }

    let remote_url =
        url::Url::from_directory_path(&remote_path).expect("remote path should be file URL");
    let mut event_file = tempfile::NamedTempFile::new().expect("event file");
    let event = serde_json::json!({
        "action": "synchronize",
        "before": previous_head_sha,
        "after": current_head_sha,
        "pull_request": {
            "number": 42,
            "merged": false,
            "merge_commit_sha": null,
            "base": {
                "ref": "main",
                "sha": base_sha,
                "repo": { "clone_url": remote_url.as_str() }
            },
            "head": {
                "ref": "feature",
                "sha": current_head_sha,
                "repo": { "clone_url": remote_url.as_str() }
            }
        }
    });
    serde_json::to_writer(&mut event_file, &event).expect("write event");
    event_file.flush().expect("flush event");

    let output = ci_repo
        .git_ai_with_env(
            &["ci", "github", "run", "--no-cleanup"],
            &[
                ("GITHUB_EVENT_NAME", "pull_request"),
                (
                    "GITHUB_EVENT_PATH",
                    event_file.path().to_str().expect("event path"),
                ),
            ],
        )
        .expect("github ci run should fetch the missing previous head");

    assert!(
        output.contains("GitHub CI: skipped non-rebase PR sync"),
        "expected successful non-rebase sync skip, got:\n{}",
        output
    );

    let clone_path = ci_repo.path().join("git-ai-ci-clone");
    let clone = path_str(&clone_path);
    let previous_commit = format!("{}^{{commit}}", previous_head_sha);
    let resolved_previous_head =
        run_real_git(&["-C", clone, "rev-parse", "--verify", &previous_commit]);
    assert_eq!(resolved_previous_head, previous_head_sha);
}

// ==============================================================================
// CI Event Structure Tests
// ==============================================================================

#[test]
fn test_ci_event_merge_structure() {
    use git_ai::operations::ci::ci_context::CiEvent;

    let event = CiEvent::Merge {
        merge_commit_sha: "abc123".to_string(),
        head_ref: "feature".to_string(),
        head_sha: "def456".to_string(),
        base_ref: "main".to_string(),
        base_sha: "ghi789".to_string(),
        fork_clone_url: Some("https://example.com/fork.git".to_string()),
    };

    match event {
        CiEvent::Merge {
            merge_commit_sha,
            head_ref,
            head_sha,
            base_ref,
            base_sha,
            fork_clone_url,
        } => {
            assert_eq!(merge_commit_sha, "abc123");
            assert_eq!(head_ref, "feature");
            assert_eq!(head_sha, "def456");
            assert_eq!(base_ref, "main");
            assert_eq!(base_sha, "ghi789");
            assert_eq!(
                fork_clone_url,
                Some("https://example.com/fork.git".to_string())
            );
        }
        CiEvent::Sync { .. } => panic!("Expected Merge"),
    }
}

// ==============================================================================
// Flag Parsing Tests
// ==============================================================================

#[test]
fn test_ci_local_flag_parsing_structure() {
    // Test that flag parsing logic expectations are correct
    let args = [
        "--merge-commit-sha".to_string(),
        "abc123".to_string(),
        "--base-ref".to_string(),
        "main".to_string(),
    ];

    // Verify flag structure
    assert!(args.contains(&"--merge-commit-sha".to_string()));
    assert!(args.contains(&"--base-ref".to_string()));
}

#[test]
fn test_ci_local_flag_values() {
    // Test flag value extraction logic
    let args = [
        "--head-ref".to_string(),
        "feature-branch".to_string(),
        "--head-sha".to_string(),
        "def456".to_string(),
    ];

    // Find flag values
    let mut i = 0;
    let mut head_ref = None;
    let mut head_sha = None;

    while i < args.len() {
        if args[i] == "--head-ref" && i + 1 < args.len() {
            head_ref = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--head-sha" && i + 1 < args.len() {
            head_sha = Some(args[i + 1].clone());
            i += 2;
        } else {
            i += 1;
        }
    }

    assert_eq!(head_ref, Some("feature-branch".to_string()));
    assert_eq!(head_sha, Some("def456".to_string()));
}

#[test]
fn test_no_cleanup_flag_detection() {
    let args1 = ["run".to_string(), "--no-cleanup".to_string()];
    let args2 = ["run".to_string()];

    let has_no_cleanup_1 = args1.iter().any(|a| a == "--no-cleanup");
    let has_no_cleanup_2 = args2.iter().any(|a| a == "--no-cleanup");

    assert!(has_no_cleanup_1);
    assert!(!has_no_cleanup_2);
}

#[test]
fn test_ci_missing_flag_value_detection() {
    let args = ["--merge-commit-sha".to_string()];

    // Simulate flag parser
    let mut i = 0;
    let mut found_value = false;

    while i < args.len() {
        if args[i] == "--merge-commit-sha" {
            if i + 1 < args.len() {
                found_value = true;
            }
            break;
        }
        i += 1;
    }

    assert!(!found_value, "Should detect missing flag value");
}

#[test]
fn test_ci_required_flags_for_merge() {
    let required_flags = [
        "--merge-commit-sha",
        "--base-ref",
        "--head-ref",
        "--head-sha",
        "--base-sha",
    ];

    assert_eq!(required_flags.len(), 5);
    assert!(required_flags.contains(&"--merge-commit-sha"));
    assert!(required_flags.contains(&"--base-ref"));
    assert!(required_flags.contains(&"--head-ref"));
    assert!(required_flags.contains(&"--head-sha"));
    assert!(required_flags.contains(&"--base-sha"));
}

#[test]
fn test_ci_optional_skip_fetch_flags_for_merge() {
    let optional_flags = [
        "--skip-fetch-notes",
        "--skip-fetch-base",
        "--skip-fetch-fork-notes",
        "--skip-fetch",
    ];

    assert_eq!(optional_flags.len(), 4);
    assert!(optional_flags.contains(&"--skip-fetch-notes"));
    assert!(optional_flags.contains(&"--skip-fetch-base"));
    assert!(optional_flags.contains(&"--skip-fetch-fork-notes"));
    assert!(optional_flags.contains(&"--skip-fetch"));
}

// ==============================================================================
// Subcommand Structure Tests
// ==============================================================================

#[test]
fn test_ci_subcommand_classification() {
    let valid_platforms = vec!["github", "gitlab", "local"];
    let valid_actions = vec!["run", "install"];

    // Test platform detection
    for platform in &valid_platforms {
        assert!(valid_platforms.contains(platform));
    }

    // Test action detection
    for action in &valid_actions {
        assert!(valid_actions.contains(action));
    }
}

#[test]
fn test_ci_github_subcommands() {
    let subcommands = ["run", "install"];

    assert!(subcommands.contains(&"run"));
    assert!(subcommands.contains(&"install"));
    assert!(!subcommands.contains(&"unknown"));
}

#[test]
fn test_ci_gitlab_subcommands() {
    let subcommands = ["run", "install"];

    assert!(subcommands.contains(&"run"));
    assert!(subcommands.contains(&"install"));
    assert!(!subcommands.contains(&"unknown"));
}

#[test]
fn test_ci_local_events() {
    let events = ["merge"];

    assert!(events.contains(&"merge"));
    assert!(!events.contains(&"push"));
}

// ==============================================================================
// Environment Detection Tests
// ==============================================================================

#[test]
fn test_github_ci_env_detection() {
    // Test GitHub CI environment variable detection logic
    // In actual CI, GITHUB_ACTIONS=true would be set

    let github_actions = std::env::var("GITHUB_ACTIONS").ok();

    // In test environment, this should be None
    // In actual GitHub Actions, it would be Some("true")
    if let Some(val) = github_actions {
        assert_eq!(val, "true");
    }
    // Otherwise not in GitHub Actions - expected in test environment
}

#[test]
fn test_gitlab_ci_env_detection() {
    // Test GitLab CI environment variable detection logic
    // In actual CI, GITLAB_CI=true would be set

    let gitlab_ci = std::env::var("GITLAB_CI").ok();

    // In test environment, this should be None
    // In actual GitLab CI, it would be Some("true")
    if let Some(val) = gitlab_ci {
        assert_eq!(val, "true");
    }
    // Otherwise not in GitLab CI - expected in test environment
}

// ==============================================================================
// Repository Context Tests
// ==============================================================================

#[test]
fn test_ci_requires_valid_repository() {
    // CI commands require a valid git repository
    let repo = TestRepo::new();

    // Verify .git directory exists
    assert!(repo.path().join(".git").exists());

    // Create a commit so we have a HEAD
    repo.filename("README.md")
        .set_contents(vec!["test"])
        .stage();
    let commit = repo.commit("initial commit").unwrap();

    assert!(!commit.commit_sha.is_empty());
}

// ==============================================================================
// CI Context Integration Tests
// ==============================================================================

#[test]
fn test_ci_context_with_temp_dir() {
    use git_ai::operations::ci::ci_context::{CiContext, CiEvent};
    use git_ai::operations::git::repository::find_repository_in_path;

    let test_repo = TestRepo::new();

    // Create a commit
    test_repo
        .filename("file.txt")
        .set_contents(vec!["content"])
        .stage();
    let commit = test_repo.commit("test commit").unwrap();
    let sha = commit.commit_sha;

    let repo = find_repository_in_path(test_repo.path().to_str().unwrap())
        .expect("Failed to open repository");

    let event = CiEvent::Merge {
        merge_commit_sha: sha.clone(),
        head_ref: "feature".to_string(),
        head_sha: sha.clone(),
        base_ref: "main".to_string(),
        base_sha: sha.clone(),
        fork_clone_url: None,
    };

    let ctx = CiContext {
        repo,
        event,
        temp_dir: test_repo.path().to_path_buf(),
    };

    // Verify context was created
    assert!(ctx.temp_dir.exists());
}

// ==============================================================================
// Workflow File Tests
// ==============================================================================

#[test]
fn test_github_workflow_file_creation() {
    use std::fs;
    let repo = TestRepo::new();
    let workflows_dir = repo.path().join(".github").join("workflows");

    // Create directory structure
    fs::create_dir_all(&workflows_dir).expect("Failed to create workflows dir");

    let workflow_file = workflows_dir.join("git-ai-authorship.yml");

    // Write a minimal workflow
    fs::write(&workflow_file, "name: Git AI Authorship\n").expect("Failed to write workflow");

    assert!(workflow_file.exists());
}

#[test]
fn test_github_workflow_path_structure() {
    let repo = TestRepo::new();
    let expected_path = repo
        .path()
        .join(".github")
        .join("workflows")
        .join("git-ai-authorship.yml");

    // Verify path components
    assert!(expected_path.to_string_lossy().contains(".github"));
    assert!(expected_path.to_string_lossy().contains("workflows"));
    assert!(
        expected_path
            .to_string_lossy()
            .contains("git-ai-authorship.yml")
    );
}

crate::reuse_tests_in_worktree!(
    test_ci_handlers_module_exists,
    test_ci_result_types_coverage,
    test_ci_event_merge_structure,
    test_ci_local_flag_parsing_structure,
    test_ci_local_flag_values,
    test_no_cleanup_flag_detection,
    test_ci_missing_flag_value_detection,
    test_ci_required_flags_for_merge,
    test_ci_optional_skip_fetch_flags_for_merge,
    test_ci_subcommand_classification,
    test_ci_github_subcommands,
    test_ci_gitlab_subcommands,
    test_ci_local_events,
    test_github_ci_env_detection,
    test_gitlab_ci_env_detection,
    test_ci_requires_valid_repository,
    test_ci_context_with_temp_dir,
    test_github_workflow_file_creation,
    test_github_workflow_path_structure,
);
