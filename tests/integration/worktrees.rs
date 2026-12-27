use crate::repos::test_file::ExpectedLineExt;

use crate::test_utils::{fixture_path, normalize_blame_snapshot, raw_git, run_git_stdout};
use git_ai::model::attribution_tracker::LineAttribution;
use git_ai::model::authorship_log::PromptRecord;
use git_ai::model::working_log::{AgentId, CheckpointKind};
use git_ai::operations::authorship::stats::CommitStats;
use git_ai::operations::git::repository as GitAiRepository;
use insta::assert_debug_snapshot;
use rand::RngExt;
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

fn stats_from_args(repo: &crate::repos::test_repo::TestRepo, args: &[&str]) -> CommitStats {
    let raw = repo.git_ai(args).expect("git-ai stats should succeed");
    let start = raw.find('{').unwrap_or(0);
    let end = raw.rfind('}').unwrap_or(raw.len().saturating_sub(1));
    serde_json::from_str(&raw[start..=end]).expect("valid stats json")
}

fn expected_worktree_storage_prefix(main_repo_root: &Path) -> PathBuf {
    let git_common_dir = PathBuf::from(run_git_stdout(
        main_repo_root,
        &["rev-parse", "--git-common-dir"],
    ));
    let git_common_dir = if git_common_dir.is_relative() {
        main_repo_root.join(git_common_dir)
    } else {
        git_common_dir
    };
    git_common_dir.join("ai").join("worktrees")
}

fn canonicalize_for_assert(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn normalize_blame_output(blame_output: &str) -> String {
    let result = normalize_blame_snapshot(blame_output);
    let re_author = Regex::new(r"\(([^)]+?)\s+TIMESTAMP").expect("valid author regex");
    re_author
        .replace_all(&result, "(AUTHOR TIMESTAMP")
        .to_string()
}

fn normalize_blame_for_format_parity(blame_output: &str) -> String {
    blame_output
        .lines()
        .map(|line| {
            if let Some(start_paren) = line.find('(')
                && let Some(end_paren) = line.rfind(')')
            {
                let prefix = &line[..start_paren];
                let suffix = &line[end_paren + 1..];
                return format!("{prefix}(META){suffix}");
            }
            line.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn unique_worktree_path() -> PathBuf {
    let mut rng = rand::rng();
    let n: u64 = rng.random_range(0..10_000_000_000);
    std::env::temp_dir().join(format!("git-ai-worktree-{}", n))
}

crate::worktree_test_wrappers! {
    fn repository_paths_and_storage_are_worktree_aware() {
        let repo = TestRepo::new();

        let common_dir = PathBuf::from(
            repo.git(&["rev-parse", "--git-common-dir"])
                .expect("resolve common dir")
                .trim(),
        );
        let git_dir = PathBuf::from(
            repo.git(&["rev-parse", "--git-dir"])
                .expect("resolve git dir")
                .trim(),
        );

        assert!(
            repo.path().join(".git").is_file(),
            "linked worktree should have a .git file"
        );

        let gitai_repo = GitAiRepository::find_repository_in_path(repo.path().to_str().unwrap())
            .expect("find git-ai repository");
        assert_eq!(
            gitai_repo.workdir().unwrap().canonicalize().unwrap(),
            repo.path().canonicalize().unwrap(),
            "workdir should match linked worktree root"
        );
        assert_eq!(
            gitai_repo.path().canonicalize().unwrap(),
            git_dir.canonicalize().unwrap(),
            "git dir should match rev-parse --git-dir for linked worktree"
        );

        let expected_prefix = common_dir.join("ai").join("worktrees");
        assert!(
            gitai_repo.storage.working_logs.starts_with(&expected_prefix),
            "working logs should live under common-dir isolated storage: {}",
            gitai_repo.storage.working_logs.display()
        );
    }
}

crate::worktree_test_wrappers! {
    fn checkpoint_and_blame_support_absolute_paths_in_worktree() {
        let repo = TestRepo::new();
        let mut file = repo.filename("src/lib.rs");
        file.set_contents(crate::lines!["fn a() {}".human(), "fn ai() {}".ai()]);
        repo.stage_all_and_commit("add file with ai lines").unwrap();

        let abs_path = repo.path().join("src/lib.rs");
        let output = repo
            .git_ai(&["blame", abs_path.to_str().unwrap()])
            .expect("blame should work for absolute path in worktree");
        assert!(output.contains("fn ai() {}"));
    }
}

crate::worktree_test_wrappers! {
    fn blame_boundary_and_abbrev_match_git_in_worktree() {
        let repo = TestRepo::new();
        let mut file = repo.filename("boundary.txt");
        file.set_contents(crate::lines!["root line".human(), "line to change".human()]);
        repo.stage_all_and_commit("root commit").unwrap();

        file.set_contents(crate::lines!["root line".human(), "updated line".human()]);
        repo.stage_all_and_commit("second commit").unwrap();

        let git_output = repo
            .git(&["blame", "--abbrev=12", "-b", "boundary.txt"])
            .expect("git blame with boundary flags should succeed");
        let git_ai_output = repo
            .git_ai(&["blame", "--abbrev", "12", "-b", "boundary.txt"])
            .expect("git-ai blame with boundary flags should succeed");

        assert_eq!(
            normalize_blame_for_format_parity(&git_ai_output),
            normalize_blame_for_format_parity(&git_output),
            "git-ai blame should match git formatting for boundary and abbrev in worktrees"
        );

        let git_root_output = repo
            .git(&["blame", "--abbrev=12", "--root", "boundary.txt"])
            .expect("git blame --root should succeed");
        let git_ai_root_output = repo
            .git_ai(&["blame", "--abbrev", "12", "--root", "boundary.txt"])
            .expect("git-ai blame --root should succeed");

        assert_eq!(
            normalize_blame_for_format_parity(&git_ai_root_output),
            normalize_blame_for_format_parity(&git_root_output),
            "git-ai blame should match git formatting for --root and abbrev in worktrees"
        );
    }
}

crate::worktree_test_wrappers! {
    fn diff_works_in_worktree_context() {
        let repo = TestRepo::new();
        let mut file = repo.filename("diff.txt");
        file.set_contents(crate::lines!["old".human()]);
        repo.stage_all_and_commit("initial").unwrap();

        file.set_contents(crate::lines!["new".ai()]);
        let commit = repo.stage_all_and_commit("ai update").unwrap();

        let output = repo
            .git_ai(&["diff", &commit.commit_sha])
            .expect("git-ai diff should succeed in worktree");

        assert!(output.contains("diff.txt"));
        assert!(output.contains("+new"));
    }
}

crate::worktree_test_wrappers! {
    fn stash_pop_preserves_ai_authorship() {
        let repo = TestRepo::new();
        repo.human_edit("stash.txt", "base\n");
        let mut file = repo.filename("stash.txt");
        repo.stage_all_and_commit("base").unwrap();

        file.set_contents(crate::lines!["base".human(), "ai stash line".ai()]);
        repo.git(&["stash", "push", "-u", "-m", "wip"]).unwrap();
        repo.git(&["stash", "pop"]).unwrap();
        repo.stage_all_and_commit("apply stash").unwrap();

        file.assert_lines_and_blame(crate::lines!["base".human(), "ai stash line".ai()]);
    }
}

crate::worktree_test_wrappers! {
    fn reset_mixed_reconstructs_working_log() {
        let repo = TestRepo::new();
        repo.human_edit("reset.txt", "base\n");
        let mut file = repo.filename("reset.txt");
        repo.stage_all_and_commit("base").unwrap();

        file.set_contents(crate::lines!["base".human(), "ai reset line".ai()]);
        repo.stage_all_and_commit("ai commit").unwrap();

        repo.git(&["reset", "--mixed", "HEAD~1"])
            .expect("mixed reset should succeed");
        repo.stage_all_and_commit("recommit after reset").unwrap();

        file.assert_lines_and_blame(crate::lines!["base".human(), "ai reset line".ai()]);
    }
}

crate::worktree_test_wrappers! {
    fn rebase_preserves_ai_authorship() {
        let repo = TestRepo::new();
        repo.human_edit("rebase.txt", "base\n");
        let mut file = repo.filename("rebase.txt");
        repo.stage_all_and_commit("base").unwrap();
        repo.git(&["checkout", "-b", "integration"]).unwrap();

        repo.git(&["checkout", "-b", "feature", "integration"]).unwrap();
        file.set_contents(crate::lines!["base".human(), "feature ai line".ai()]);
        repo.stage_all_and_commit("feature ai").unwrap();

        repo.git(&["checkout", "integration"]).unwrap();
        let mut main_only = repo.filename("main-only.txt");
        main_only.set_contents(crate::lines!["main human".human()]);
        repo.stage_all_and_commit("main human commit").unwrap();

        repo.git(&["checkout", "feature"]).unwrap();
        repo.git(&["rebase", "integration"]).unwrap();

        file.assert_lines_and_blame(crate::lines!["base".human(), "feature ai line".ai()]);
    }
}

crate::worktree_test_wrappers! {
    fn cherry_pick_preserves_ai_authorship() {
        let repo = TestRepo::new();
        repo.human_edit("cherry.txt", "base\n");
        let mut file = repo.filename("cherry.txt");
        repo.stage_all_and_commit("base").unwrap();
        repo.git(&["checkout", "-b", "integration"]).unwrap();

        repo.git(&["checkout", "-b", "feature", "integration"]).unwrap();
        file.set_contents(crate::lines!["base".human(), "feature ai".ai()]);
        let ai_commit = repo.stage_all_and_commit("feature ai").unwrap();

        repo.git(&["checkout", "integration"]).unwrap();
        repo.git(&["cherry-pick", &ai_commit.commit_sha]).unwrap();

        file.assert_lines_and_blame(crate::lines!["base".human(), "feature ai".ai()]);
    }
}

crate::worktree_test_wrappers! {
    fn multi_worktree_storage_isolation_prevents_cross_talk() {
        let repo = TestRepo::new();
        let common_dir = PathBuf::from(
            repo.git(&["rev-parse", "--git-common-dir"])
                .expect("resolve common dir")
                .trim(),
        );
        let main_repo_dir = common_dir.parent().expect("main repo dir");
        let second_worktree = unique_worktree_path();

        raw_git(
            main_repo_dir,
            &["worktree", "add", second_worktree.to_str().unwrap()],
        );

        let repo_one = GitAiRepository::find_repository_in_path(repo.path().to_str().unwrap())
            .expect("find first worktree repo");
        let repo_two =
            GitAiRepository::find_repository_in_path(second_worktree.to_str().unwrap())
                .expect("find second worktree repo");

        let expected_prefix = common_dir.join("ai").join("worktrees");
        assert!(repo_one.storage.working_logs.starts_with(&expected_prefix));
        assert!(repo_two.storage.working_logs.starts_with(&expected_prefix));
        assert_ne!(
            repo_one.storage.working_logs,
            repo_two.storage.working_logs,
            "distinct linked worktrees must not share the same working_logs path"
        );

        let wl_one = repo_one.storage.working_log_for_base_commit("initial").unwrap();
        let wl_two = repo_two.storage.working_log_for_base_commit("initial").unwrap();
        fs::write(wl_one.dir.join("sentinel"), "one").expect("write sentinel one");
        assert!(
            !wl_two.dir.join("sentinel").exists(),
            "worktree-local storage should remain isolated"
        );
    }
}

crate::worktree_test_wrappers! {
    fn worktree_initial_attributions_snapshot() {
        let repo = TestRepo::new();

        let mut readme = repo.filename("README.md");
        readme.set_contents(crate::lines!["# Test Repo"]);
        repo.stage_all_and_commit("initial commit").unwrap();

        let working_log = repo.current_working_logs();
        let mut initial_attributions = HashMap::new();
        initial_attributions.insert(
            "initial.txt".to_string(),
            vec![LineAttribution {
                start_line: 1,
                end_line: 2,
                author_id: "initial-ai-1".to_string(),
                overrode: None,
            }],
        );
        let mut prompts = HashMap::new();
        prompts.insert(
            "initial-ai-1".to_string(),
            PromptRecord {
                agent_id: AgentId {
                    tool: "test-tool".to_string(),
                    id: "session-1".to_string(),
                    model: "test-model".to_string(),
                },
                human_author: None,
                total_additions: 0,
                total_deletions: 0,
                accepted_lines: 0,
                overriden_lines: 0,
                custom_attributes: None,
            messages_url: None,
            },
        );
        let file_content = "a\nb\n";
        let mut initial_contents = HashMap::new();
        initial_contents.insert("initial.txt".to_string(), file_content.to_string());
        working_log
            .write_initial_attributions_with_contents(
                initial_attributions,
                prompts,
                BTreeMap::new(),
                initial_contents,
                BTreeMap::new(),
            )
            .expect("write initial attributions");

        fs::write(repo.path().join("initial.txt"), file_content).expect("write file");
        repo.git_ai(&["checkpoint"]).unwrap();
        repo.stage_all_and_commit("commit initial attribution")
            .unwrap();

        let blame_output = repo.git_ai(&["blame", "initial.txt"]).unwrap();
        let normalized = normalize_blame_output(&blame_output);
        assert_debug_snapshot!(normalized);
    }
}

crate::worktree_test_wrappers! {
    fn worktree_stats_snapshot() {
        let repo = TestRepo::new();
        let mut file = repo.filename("stats.txt");
        file.set_contents(crate::lines!["one".human(), "two".ai(), "three".ai()]);
        repo.stage_all_and_commit("stats seed").unwrap();

        let stats = repo.stats().expect("stats should succeed");
        assert_eq!(stats.unknown_additions, 0);
        assert_eq!(stats.human_additions + stats.ai_additions, 3);
        assert_eq!(stats.git_diff_added_lines, 3);
        assert_eq!(stats.git_diff_deleted_lines, 0);
    }
}

crate::worktree_test_wrappers! {
    fn stats_head_arg_uses_worktree_head() {
        // `git-ai stats head` in a worktree was
        // resolving HEAD to the *main* repository's HEAD instead of the worktree's
        // own HEAD, so it reported 100% human even for AI-heavy commits.
        let repo = TestRepo::new();

        // Make an AI-only commit in the worktree. At this point the worktree's
        // HEAD has diverged from the main repo's initial (empty) commit.
        let mut file = repo.filename("ai_work.txt");
        file.set_contents(crate::lines!["line_a".ai(), "line_b".ai()]);
        let commit = repo.stage_all_and_commit("ai commit in worktree").unwrap();

        // Sanity: the explicit-SHA path works correctly.
        let stats_by_sha = stats_from_args(
            &repo,
            &["stats", &commit.commit_sha, "--json"],
        );
        assert!(
            stats_by_sha.git_diff_added_lines > 0,
            "explicit SHA stats should see the 2 added lines"
        );

        // `stats HEAD` (uppercase) must resolve to the worktree's HEAD, not the
        // main repo's initial empty commit.
        let stats_head_upper = stats_from_args(&repo, &["stats", "HEAD", "--json"]);
        assert_eq!(
            stats_head_upper.git_diff_added_lines,
            stats_by_sha.git_diff_added_lines,
            "`stats HEAD` (uppercase) must match `stats <sha>`: got {} vs {}",
            stats_head_upper.git_diff_added_lines,
            stats_by_sha.git_diff_added_lines,
        );

        // `stats head` (lowercase) must behave identically to `stats HEAD` on
        // all platforms.  Before this fix, on case-insensitive filesystems
        // (macOS) 'head' could resolve to the *main* repo's HEAD instead of the
        // worktree's own HEAD; on case-sensitive Linux it was rejected outright.
        // The fix normalises 'head' → 'HEAD' before the git call.
        let stats_head_lower = stats_from_args(&repo, &["stats", "head", "--json"]);
        assert_eq!(
            stats_head_lower.git_diff_added_lines,
            stats_by_sha.git_diff_added_lines,
            "`stats head` (lowercase) must match `stats <sha>`: got {} vs {}",
            stats_head_lower.git_diff_added_lines,
            stats_by_sha.git_diff_added_lines,
        );
    }
}

// ── Branch moved by another worktree ────────────────────────────────────────
//
// `git update-ref` run in one worktree can move a branch that another worktree
// has checked out. Git then logs the move for the branch, but not in the HEAD
// log of the worktree that holds the uncommitted edits.

/// A repository whose `feature` branch is checked out in a linked worktree.
struct LinkedFeature {
    repo: crate::repos::test_repo::TestRepo,
    worktrees: tempfile::TempDir,
    feature: PathBuf,
}

impl LinkedFeature {
    fn new() -> Self {
        Self::with_repo(crate::repos::test_repo::TestRepo::new())
    }

    fn with_repo(repo: crate::repos::test_repo::TestRepo) -> Self {
        let fixture = Self::without_worktree(repo);
        fixture
            .worktree(&["add", "-b", "feature", path_arg(&fixture.feature)])
            .unwrap();
        fixture
    }

    /// The fixture before `feature`'s worktree is added.
    fn without_worktree(repo: crate::repos::test_repo::TestRepo) -> Self {
        repo.filename("seed.txt")
            .set_contents(crate::lines!["seed".human()]);
        repo.stage_all_and_commit("initial").unwrap();
        let worktrees = tempfile::tempdir().unwrap();
        let feature = worktrees.path().join("feature");
        Self {
            repo,
            worktrees,
            feature,
        }
    }

    fn ai_edit(&self, worktree: &Path, file: &str) {
        fs::write(worktree.join(file), "AI line\n").unwrap();
        self.repo
            .git_ai_from_working_dir(worktree, &["checkpoint", "mock_ai", file])
            .unwrap();
        self.repo.sync_daemon();
    }

    fn feature_tip(&self) -> String {
        let tip = self.repo.git(&["rev-parse", "refs/heads/feature"]).unwrap();
        tip.trim().to_string()
    }

    /// Creates a commit with the given parents and moves `feature` to it from
    /// the main worktree.
    fn move_feature_to_child_of(&self, parents: &[&str]) {
        let mut args = vec!["commit-tree", "refs/heads/feature^{tree}", "-m", "moved"];
        args.extend(parents.iter().flat_map(|parent| ["-p", *parent]));
        let destination = self.repo.git(&args).unwrap();
        self.repo
            .git(&["update-ref", "refs/heads/feature", destination.trim()])
            .unwrap();
        self.repo.sync_daemon();
    }

    fn fast_forward_feature(&self) {
        self.move_feature_to_child_of(&[&self.feature_tip()]);
    }

    fn commit_all(&self, worktree: &Path, extra_args: &[&str]) {
        self.repo
            .git_from_working_dir(worktree, &["add", "-A"])
            .unwrap();
        let mut args = vec!["commit", "-m", "result"];
        args.extend(extra_args);
        self.repo.git_from_working_dir(worktree, &args).unwrap();
    }

    /// Consumes `worktree`: dropping its `TestRepo` deletes the directory.
    fn assert_committed(&self, worktree: &Path, files: &[(&str, bool)]) {
        let worktree = crate::repos::test_repo::TestRepo::new_at_path(worktree);
        for (file, ai) in files {
            let expected = if *ai {
                "AI line".ai()
            } else {
                "AI line".unattributed_human()
            };
            worktree
                .filename(file)
                .assert_committed_lines(crate::lines![expected]);
        }
    }
}

#[test]
fn branch_fast_forwarded_by_other_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.fast_forward_feature();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

fn pending_after_branch_move(commands: &[&[&str]], fast_forward: bool) {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "pending.txt");
    if fast_forward {
        fixture.fast_forward_feature();
    } else {
        fixture.move_feature_to_child_of(&[]);
    }
    for args in commands {
        fixture
            .repo
            .git_from_working_dir(&fixture.feature, args)
            .unwrap();
        fixture.repo.sync_daemon();
    }
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("pending.txt", fast_forward)]);
}

fn replay_branch_move_command(args: &[&str], restart: bool) {
    use crate::repos::test_repo::TestRepo;
    use std::io::Write;

    let mut fixture = LinkedFeature::with_repo(TestRepo::new_dedicated_daemon());
    fixture.ai_edit(&fixture.feature, "pending.txt");
    fixture.fast_forward_feature();
    if restart {
        fixture.repo.restart_dedicated_daemon_for_test();
    }

    // Capture the real command, then let the daemon see it only after the
    // command's own same-tip row is already in the HEAD log.
    let trace = fixture.worktrees.path().join("operation.trace");
    fixture
        .repo
        .git_without_test_sync_from_working_dir_for_test(
            &fixture.feature,
            args,
            &[("GIT_TRACE2_EVENT", path_arg(&trace))],
        )
        .unwrap();
    let before = fixture.repo.daemon_total_completion_count();
    let mut socket = git_ai::operations::daemon::open_local_socket_stream_with_timeout(
        &fixture.repo.daemon_trace_socket_path(),
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    socket.write_all(&fs::read(&trace).unwrap()).unwrap();
    socket.flush().unwrap();
    drop(socket);
    fixture
        .repo
        .wait_for_daemon_total_completion_count(before, before + 1);
    fixture.repo.sync_daemon_force();

    fixture.commit_all(&fixture.feature, &[]);
    fixture.repo.sync_daemon_force();
    fixture.assert_committed(&fixture.feature, &[("pending.txt", true)]);
}

#[test]
fn late_unseen_branch_move_before_soft_reset() {
    replay_branch_move_command(&["reset", "--soft", "HEAD"], false);
}

#[test]
fn late_unseen_branch_move_before_switch() {
    replay_branch_move_command(&["switch", "-c", "topic"], false);
}

#[test]
fn late_unseen_branch_move_after_restart_before_soft_reset() {
    replay_branch_move_command(&["reset", "--soft", "HEAD"], true);
}

#[test]
fn late_unseen_branch_move_after_restart_before_switch() {
    replay_branch_move_command(&["switch", "-c", "topic"], true);
}

#[test]
fn unseen_branch_move_before_stash() {
    pending_after_branch_move(&[&["stash", "push", "-u"], &["stash", "pop"]], true);
}

#[test]
fn unseen_branch_move_before_switch_create() {
    pending_after_branch_move(&[&["switch", "-c", "topic"]], true);
}

#[test]
fn same_tip_reset_without_consent_does_not_create_working_log_storage() {
    use crate::repos::test_repo::{RawGitCommand, TestRepo};
    use git_ai::operations::daemon::DaemonConfig;

    let mut repo = TestRepo::new_dedicated_daemon();
    repo.git_og_with_env(
        &["commit", "--allow-empty", "-m", "base"],
        &[("GIT_TRACE2_EVENT", "0")],
    )
    .unwrap();
    repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(Vec::new()));
    let target = DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
    let before = repo.daemon_total_completion_count();
    let metadata = repo.path().join(".git/ai");
    if metadata.exists() {
        fs::rename(&metadata, repo.test_home_path().join("fixture-metadata")).unwrap();
    }
    let output = RawGitCommand::with_git_c(repo.path(), &["reset", "--soft", "HEAD"])
        .env("GIT_TRACE2_EVENT", target)
        .env("GIT_TRACE2_EVENT_NESTING", "0")
        .output()
        .unwrap();
    assert!(output.status.success());
    repo.wait_for_daemon_total_completion_count(before, before + 1);
    repo.sync_daemon_force();
    assert!(!metadata.exists(), "initialized storage before consent");
}

#[test]
fn unseen_branch_move_before_soft_reset() {
    pending_after_branch_move(&[&["reset", "--soft", "HEAD"]], true);
}

#[test]
fn unseen_branch_move_before_mixed_reset() {
    pending_after_branch_move(&[&["reset", "HEAD"]], true);
}

#[test]
fn unseen_branch_move_rejects_rewrites_even_after_same_head_commands() {
    pending_after_branch_move(&[&["stash", "push", "-u"], &["stash", "pop"]], false);
    pending_after_branch_move(&[&["switch", "-c", "topic"]], false);
    pending_after_branch_move(&[&["reset", "--soft", "HEAD"]], false);
    pending_after_branch_move(&[&["reset", "HEAD"]], false);
}

#[test]
fn unseen_branch_move_does_not_skip_a_prior_hard_reset() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "seed.txt");
    fixture.fast_forward_feature();
    for args in [
        &["reset", "--hard", "HEAD"][..],
        &["reset", "--soft", "HEAD"],
    ] {
        fixture
            .repo
            .git_from_working_dir(&fixture.feature, args)
            .unwrap();
        fixture.repo.sync_daemon();
    }
    fs::write(fixture.feature.join("seed.txt"), "AI line\n").unwrap();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("seed.txt", false)]);
}

#[test]
fn branch_fast_forwarded_by_other_worktree_keeps_pending_ai_for_amend() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.fast_forward_feature();
    fixture.commit_all(&fixture.feature, &["--amend"]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

#[test]
fn branch_fast_forwarded_by_other_worktree_keeps_pending_ai_after_next_checkpoint() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "before.txt");
    fixture.fast_forward_feature();
    fixture.ai_edit(&fixture.feature, "after.txt");
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(
        &fixture.feature,
        &[("before.txt", true), ("after.txt", true)],
    );
}

#[test]
fn branch_fast_forwarded_by_other_worktree_keeps_pending_ai_after_status() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.fast_forward_feature();
    // `status` creates an empty working log for the new tip.
    fixture
        .repo
        .git_ai_from_working_dir(&fixture.feature, &["status", "--json"])
        .unwrap();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

#[test]
fn branch_fast_forwarded_twice_by_other_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.fast_forward_feature();
    fixture.fast_forward_feature();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

#[test]
fn checkpoint_between_moves_by_other_worktree_keeps_all_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "before.txt");
    fixture.fast_forward_feature();
    fixture.ai_edit(&fixture.feature, "between.txt");
    fixture.fast_forward_feature();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(
        &fixture.feature,
        &[("before.txt", true), ("between.txt", true)],
    );
}

#[test]
fn main_worktree_branch_fast_forwarded_by_linked_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    let main = fixture.repo.path().to_path_buf();
    fixture.ai_edit(&main, "ai.txt");
    let branch = fixture.repo.git(&["symbolic-ref", "HEAD"]).unwrap();
    let destination = fixture
        .repo
        .git(&["commit-tree", "HEAD^{tree}", "-p", "HEAD", "-m", "moved"])
        .unwrap();
    fixture
        .repo
        .git_from_working_dir(
            &fixture.feature,
            &["update-ref", branch.trim(), destination.trim()],
        )
        .unwrap();
    fixture.commit_all(&main, &[]);
    fixture.assert_committed(&main, &[("ai.txt", true)]);
}

#[test]
fn branch_move_by_other_worktree_leaves_unmoved_worktrees_alone() {
    let fixture = LinkedFeature::new();
    let other = fixture.worktrees.path().join("other");
    let detached = fixture.worktrees.path().join("detached");
    fixture
        .repo
        .git(&["worktree", "add", "-b", "other", other.to_str().unwrap()])
        .unwrap();
    fixture
        .repo
        .git(&["worktree", "add", "--detach", detached.to_str().unwrap()])
        .unwrap();
    let worktrees = [
        (&fixture.feature, "feature.txt"),
        (&other, "other.txt"),
        (&detached, "detached.txt"),
    ];
    for (worktree, file) in worktrees {
        fixture.ai_edit(worktree, file);
    }

    fixture.fast_forward_feature();

    for (worktree, file) in worktrees {
        // The unattested file shows that no worktree receives another's log.
        fs::write(worktree.join("unknown.txt"), "AI line\n").unwrap();
        fixture.commit_all(worktree, &[]);
        fixture.assert_committed(worktree, &[(file, true), ("unknown.txt", false)]);
    }
}

#[test]
fn branch_moved_to_unrelated_commit_by_other_worktree_drops_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.move_feature_to_child_of(&[]);
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn branch_rewritten_then_fast_forwarded_by_other_worktree_drops_pending_ai() {
    let fixture = LinkedFeature::new();
    let original = fixture.feature_tip();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.move_feature_to_child_of(&[]);
    // The final tip descends from the original one, but the branch did not get
    // there by fast-forwards alone.
    fixture.move_feature_to_child_of(&[&fixture.feature_tip(), &original]);
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn branch_moves_by_other_worktree_beyond_recovery_limit_drop_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    for _ in 0..5 {
        fixture.fast_forward_feature();
    }
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

// ── Linked worktree lifecycle ───────────────────────────────────────────────
//
// Git names a linked worktree's administrative directory after the last
// component of its path, and gives the name to a new worktree once the old one
// is gone. Pending attribution is stored under that name.

impl LinkedFeature {
    fn worktree(&self, args: &[&str]) -> Result<String, String> {
        let mut command = vec!["worktree"];
        command.extend(args);
        self.repo.git(&command)
    }

    /// Writes the content of an AI edit with no checkpoint.
    fn uncheckpointed_copy(&self, worktree: &Path, file: &str) {
        fs::write(worktree.join(file), "AI line\n").unwrap();
    }
}

fn path_arg(path: &Path) -> &str {
    path.to_str().unwrap()
}

#[test]
fn worktree_removed_and_added_again_does_not_inherit_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.worktree(&["remove", "--force", feature]).unwrap();
    fixture.worktree(&["add", feature, "feature"]).unwrap();
    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn worktree_deleted_pruned_and_added_again_does_not_inherit_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fs::remove_dir_all(&fixture.feature).unwrap();
    fixture.worktree(&["prune"]).unwrap();
    fixture.worktree(&["add", "-b", "agent", feature]).unwrap();
    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn worktree_added_elsewhere_under_a_removed_name_does_not_inherit_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture
        .worktree(&["remove", "--force", path_arg(&fixture.feature)])
        .unwrap();
    let elsewhere = fixture.worktrees.path().join("elsewhere").join("feature");
    fixture
        .worktree(&["add", "--detach", path_arg(&elsewhere)])
        .unwrap();
    fixture.uncheckpointed_copy(&elsewhere, "ai.txt");
    fixture.commit_all(&elsewhere, &[]);
    fixture.assert_committed(&elsewhere, &[("ai.txt", false)]);
}

/// `git worktree add` checks the new worktree out in a child Git process, whose
/// Trace2 the daemon can read after the add has finished.
#[test]
fn worktree_checkout_read_after_its_add_finished_does_not_inherit_pending_ai() {
    late_checkout(false);
}

#[test]
fn worktree_checkout_without_index_write_does_not_inherit_pending_ai() {
    late_checkout(true);
}

fn late_checkout(drop_write: bool) {
    use std::io::Write;
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.worktree(&["remove", "--force", feature]).unwrap();
    let trace = fixture.worktrees.path().join("add.trace");
    fixture
        .repo
        .git_without_test_sync_for_test(
            &[
                "-c",
                "git-ai.testSyncSession=late-checkout",
                "worktree",
                "add",
                feature,
                "feature",
            ],
            &[("GIT_TRACE2_EVENT", path_arg(&trace))],
        )
        .unwrap();
    let frames = fs::read_to_string(&trace).unwrap();
    let checkout_sid = frames
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|frame| frame["event"] == "start" && frame["argv"][1] == "reset")
        .and_then(|frame| frame["sid"].as_str().map(str::to_string))
        .expect("the add's checkout wrote Trace2");
    let (mut checkout, add): (Vec<&str>, Vec<&str>) = frames
        .lines()
        .partition(|line| line.contains(&format!("\"sid\":\"{checkout_sid}")));
    let send = |lines: &[&str]| {
        let mut socket = git_ai::operations::daemon::open_local_socket_stream_with_timeout(
            &fixture.repo.daemon_trace_socket_path(),
            std::time::Duration::from_secs(5),
        )
        .unwrap();
        socket
            .write_all((lines.join("\n") + "\n").as_bytes())
            .unwrap();
        socket.flush().unwrap();
    };

    fixture.repo.sync_daemon();
    let before = fixture.repo.daemon_total_completion_count();
    send(&add);
    fixture
        .repo
        .wait_for_daemon_total_completion_count(before, before + 1);
    let session_complete = || {
        let entries = fixture.repo.daemon_completion_entries();
        let add = entries
            .iter()
            .find(|entry| entry.test_sync_session.as_deref() == Some("late-checkout"))
            .expect("the parent add has completed");
        add.completes_session(&entries)
    };
    assert!(
        !session_complete(),
        "a tracked add released the caller before checkout"
    );
    if drop_write {
        // Keep the real read path and the successful routed child. Discard
        // both write frames to simulate loss of just the lock receipt.
        let initial = checkout.len();
        checkout.retain(|line| !line.contains("do_write_index"));
        assert!(checkout.len() < initial);
        assert!(checkout.iter().any(|line| line.contains("do_read_index")));
    }
    send(&checkout);
    fixture
        .repo
        .wait_for_daemon_total_completion_count(before, before + 2);
    assert!(session_complete());

    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

/// Git keeps the new worktree when its `post-checkout` hook fails the add.
#[test]
fn worktree_add_failed_by_its_post_checkout_hook_does_not_inherit_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.worktree(&["remove", "--force", feature]).unwrap();
    let hooks = fixture.worktrees.path().join("hooks");
    fs::create_dir(&hooks).unwrap();
    fs::write(hooks.join("post-checkout"), "#!/bin/sh\nexit 1\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            hooks.join("post-checkout"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    let hooks_path = format!("core.hooksPath={}", path_arg(&hooks));
    assert!(
        fixture
            .repo
            .git(&["-c", &hooks_path, "worktree", "add", feature, "feature"])
            .is_err()
    );
    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn delayed_worktree_add_keeps_checkpoints_of_the_new_worktree() {
    let gates = tempfile::tempdir().unwrap();
    let gate = gates.path().join("gate");
    let entered = gate.with_extension("entered");
    // Only the add's checkout runs `reset`, so the unsynced `worktree remove`
    // cannot take the gate.
    let spec = format!("reset={}", gate.display());
    let fixture = LinkedFeature::with_repo(crate::repos::test_repo::TestRepo::new_with_daemon_env(
        &[("GIT_AI_TEST_SIDE_EFFECT_GATE_FOR_COMMAND", &spec)],
    ));
    let feature = path_arg(&fixture.feature);
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.worktree(&["remove", "--force", feature]).unwrap();

    // Hold the effect of the add's checkout until the new worktree has
    // checkpointed.
    fs::write(&gate, "hold").unwrap();
    let _ = fs::remove_file(&entered);
    fixture
        .repo
        .git_without_test_sync_for_test(&["worktree", "add", feature, "feature"], &[])
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !entered.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the add's checkout never reached its side-effect gate"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fs::write(fixture.feature.join("later.txt"), "AI line\n").unwrap();
    let checkpoint = fixture
        .repo
        .git_ai_command_without_pre_sync_for_test(&["checkpoint", "mock_ai", "later.txt"], &[])
        .current_dir(&fixture.feature)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    fs::remove_file(&gate).unwrap();
    let output = checkpoint.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    fixture.commit_all(&fixture.feature, &[]);
    // `assert_committed` would use the shared daemon, not this test's daemon.
    fixture.repo.sync_daemon();
    let head = fixture.feature_tip();
    let log = fixture.repo.require_authorship_log(&head);
    let attested: Vec<_> = log
        .attestations
        .iter()
        .map(|file| file.file_path.as_str())
        .collect();
    assert_eq!(attested, ["later.txt"]);
}

/// The daemon cannot order a checkpoint after a `git worktree add` whose
/// Trace2 it has not read yet. When it reads the add later, the effect of the
/// add's checkout archives the new worktree's checkpoint with any stale ones,
/// so the AI line commits unattested.
#[test]
fn worktree_add_read_after_a_checkpoint_in_the_new_worktree_drops_its_pending_ai() {
    use std::io::Write;
    let fixture = LinkedFeature::without_worktree(crate::repos::test_repo::TestRepo::new());
    let feature = path_arg(&fixture.feature);
    let trace = fixture.worktrees.path().join("add.trace");
    fixture
        .repo
        .git_without_test_sync_for_test(
            &["worktree", "add", "-b", "feature", feature],
            &[("GIT_TRACE2_EVENT", path_arg(&trace))],
        )
        .unwrap();
    fixture.ai_edit(&fixture.feature, "ai.txt");

    let before = fixture.repo.daemon_total_completion_count();
    let mut socket = git_ai::operations::daemon::open_local_socket_stream_with_timeout(
        &fixture.repo.daemon_trace_socket_path(),
        std::time::Duration::from_secs(5),
    )
    .unwrap();
    socket.write_all(&fs::read(&trace).unwrap()).unwrap();
    socket.flush().unwrap();
    drop(socket);
    fixture
        .repo
        .wait_for_daemon_total_completion_count(before, before + 1);

    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn worktree_without_checkout_does_not_wait_for_a_reset() {
    let fixture = LinkedFeature::without_worktree(crate::repos::test_repo::TestRepo::new());
    fixture
        .worktree(&[
            "add",
            "--no-checkout",
            "-b",
            "feature",
            path_arg(&fixture.feature),
        ])
        .unwrap();
    assert!(fixture.feature.join(".git").is_file());
    assert!(!fixture.feature.join("seed.txt").exists());
}

#[test]
fn moved_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    let moved = fixture.worktrees.path().join("moved");
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture
        .worktree(&["move", path_arg(&fixture.feature), path_arg(&moved)])
        .unwrap();
    fixture.commit_all(&moved, &[]);
    fixture.assert_committed(&moved, &[("ai.txt", true)]);
}

#[test]
fn repaired_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    let moved = fixture.worktrees.path().join("moved");
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fs::rename(&fixture.feature, &moved).unwrap();
    fixture.worktree(&["repair", path_arg(&moved)]).unwrap();
    fixture.commit_all(&moved, &[]);
    fixture.assert_committed(&moved, &[("ai.txt", true)]);
}

#[test]
fn failed_move_of_locked_worktree_keeps_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    let moved = fixture.worktrees.path().join("moved");
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.worktree(&["lock", feature]).unwrap();
    assert!(
        fixture
            .worktree(&["move", feature, path_arg(&moved)])
            .is_err()
    );
    fixture.worktree(&["unlock", feature]).unwrap();
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

#[test]
fn failed_worktree_add_at_a_live_worktree_keeps_its_pending_ai() {
    let fixture = LinkedFeature::new();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    assert!(
        fixture
            .worktree(&["add", "--detach", path_arg(&fixture.feature)])
            .is_err()
    );
    fixture.commit_all(&fixture.feature, &[]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", true)]);
}

#[test]
fn worktree_added_at_a_moved_worktrees_old_path_leaves_its_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    let moved = fixture.worktrees.path().join("moved");
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture
        .worktree(&["move", feature, path_arg(&moved)])
        .unwrap();
    // The moved worktree keeps its name, so this one gets a new name.
    fixture.worktree(&["add", "--detach", feature]).unwrap();
    fixture.uncheckpointed_copy(&fixture.feature, "ai.txt");
    fixture.commit_all(&moved, &[]);
    // Without a different message both commits would be the same object.
    fixture.commit_all(&fixture.feature, &["-m", "new worktree"]);
    fixture.assert_committed(&moved, &[("ai.txt", true)]);
    fixture.assert_committed(&fixture.feature, &[("ai.txt", false)]);
}

#[test]
fn recreating_a_worktree_leaves_other_worktrees_pending_ai() {
    let fixture = LinkedFeature::new();
    let feature = path_arg(&fixture.feature);
    let other = fixture.worktrees.path().join("other");
    fixture
        .worktree(&["add", "-b", "other", path_arg(&other)])
        .unwrap();
    fixture.ai_edit(&fixture.feature, "ai.txt");
    fixture.ai_edit(&other, "other.txt");
    fixture.worktree(&["remove", "--force", feature]).unwrap();
    fixture.worktree(&["add", feature, "feature"]).unwrap();
    fixture.commit_all(&other, &[]);
    fixture.assert_committed(&other, &[("other.txt", true)]);
}

// ── Linked-worktree checkpoint routing ──────────────────────────────────────
//
// These tests reproduce the bug where an agent whose CWD is the *main* repo
// writes a file into a *linked* worktree (created with `git worktree add`).
// Before the fix, git-ai would fail to store any checkpoint because:
//   1. It opened the main repo (via CWD), and
//   2. `git status <file>` from the main repo returns nothing for files that
//      live inside a linked worktree's working tree.
// After the fix, git-ai detects that the edited file is outside the main
// repo's boundary and falls back to per-file repository discovery, routing
// the checkpoint to the linked worktree's isolated storage.

/// Helper: simulate a PostToolUse (AiAgent) Claude Code hook call where the
/// session CWD is `session_cwd` but the file being written lives in a
/// *different* directory (`file_path`).  Returns the git-ai stdout+stderr.
fn simulate_claude_post_tool_use(
    repo: &crate::repos::test_repo::TestRepo,
    session_cwd: &Path,
    file_path: &Path,
) -> Result<String, String> {
    let transcript = fixture_path("example-claude-code.jsonl");
    let hook_input = json!({
        "cwd": session_cwd.to_string_lossy().to_string(),
        "hook_event_name": "PostToolUse",
        "tool_name": "Write",
        "tool_input": {
            "file_path": file_path.to_string_lossy().to_string()
        },
        "transcript_path": transcript.to_string_lossy().to_string()
    })
    .to_string();

    repo.git_ai_with_stdin(
        &["checkpoint", "claude", "--hook-input", "stdin"],
        hook_input.as_bytes(),
    )
}

/// Helper: simulate a PreToolUse (Human) Claude Code hook call.
fn simulate_claude_pre_tool_use(
    repo: &crate::repos::test_repo::TestRepo,
    session_cwd: &Path,
    file_path: &Path,
) -> Result<String, String> {
    let transcript = fixture_path("example-claude-code.jsonl");
    let hook_input = json!({
        "cwd": session_cwd.to_string_lossy().to_string(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Write",
        "tool_input": {
            "file_path": file_path.to_string_lossy().to_string()
        },
        "transcript_path": transcript.to_string_lossy().to_string()
    })
    .to_string();

    repo.git_ai_with_stdin(
        &["checkpoint", "claude", "--hook-input", "stdin"],
        hook_input.as_bytes(),
    )
}

#[test]
fn checkpoint_routes_to_linked_worktree_when_cwd_is_main_repo() {
    // Setup: main repo with an initial commit so we have a HEAD SHA.
    let repo = crate::repos::test_repo::TestRepo::new();
    let mut seed = repo.filename("seed.txt");
    seed.set_contents(crate::lines!["seed".human()]);
    repo.stage_all_and_commit("initial").unwrap();

    // Resolve the main repo's root (the TestRepo is already a linked worktree
    // in worktree_test_wrappers!, but here we use the plain TestRepo whose CWD
    // is the repo root itself).
    let main_repo_root = repo.path().to_path_buf();

    // Create a second linked worktree alongside the main working tree.
    let linked_wt = unique_worktree_path();
    raw_git(
        &main_repo_root,
        &["worktree", "add", linked_wt.to_str().unwrap()],
    );

    // Write a file inside the linked worktree.
    let wt_file = linked_wt.join("feature.rs");
    fs::write(
        &wt_file,
        "fn feature() {}\nfn feature2() {}\nfn feature3() {}\n",
    )
    .expect("write wt file");

    // Simulate PostToolUse hook: CWD = main repo, file = linked worktree.
    // This is the exact scenario that caused BUG-A.
    simulate_claude_post_tool_use(&repo, &main_repo_root, &wt_file)
        .expect("checkpoint should succeed");

    // The checkpoint must land in the *linked worktree's* isolated storage,
    // not in the main repo's plain working_logs.
    let wt_repo = GitAiRepository::find_repository_in_path(linked_wt.to_str().unwrap())
        .expect("find linked worktree repo");

    // Storage must be rooted under the repository's shared git-common-dir.
    // We ask git for that path directly instead of canonicalizing the repo
    // root, because Windows canonicalize() uses extended-length path syntax.
    let expected_storage_prefix =
        canonicalize_for_assert(&expected_worktree_storage_prefix(&main_repo_root));
    let actual_storage = canonicalize_for_assert(&wt_repo.storage.working_logs);
    assert!(
        actual_storage.starts_with(&expected_storage_prefix),
        "linked worktree storage should be under git-common-dir/ai/worktrees:\nexpected prefix: {}\nactual: {}",
        expected_storage_prefix.display(),
        actual_storage.display()
    );

    let commit_sha = wt_repo
        .head()
        .expect("wt repo should have a HEAD")
        .target()
        .expect("HEAD should resolve");
    let wt_working_log = wt_repo
        .storage
        .working_log_for_base_commit(&commit_sha)
        .expect("open worktree working log");

    let checkpoints = wt_working_log
        .read_all_checkpoints()
        .expect("read checkpoints");

    assert!(
        !checkpoints.is_empty(),
        "expected at least one checkpoint in the linked worktree's working log"
    );

    let ai_checkpoint = checkpoints
        .iter()
        .find(|cp| cp.kind == CheckpointKind::AiAgent)
        .expect("expected an AiAgent checkpoint for the Write");

    assert_eq!(
        ai_checkpoint.entries.len(),
        1,
        "checkpoint should cover exactly the written file"
    );
    assert_eq!(
        ai_checkpoint.entries[0].file, "feature.rs",
        "checkpoint entry should use the worktree-relative path"
    );

    // Cleanup the temporary worktree.
    raw_git(
        &main_repo_root,
        &["worktree", "remove", "--force", linked_wt.to_str().unwrap()],
    );
}

/// Same as `checkpoint_routes_to_linked_worktree_when_cwd_is_main_repo` but the linked
/// worktree lives *inside* the main repo's working tree (e.g. `.worktrees/feature`).
///
/// This is the exact structure that caused Bug-A / Bug-B: `path_is_in_workdir` returned
/// `true` because the file's path starts with the main repo's workdir, and only the
/// `.git` FILE detection (is_linked_worktree_git_file) distinguishes it from a regular
/// subdirectory.  Without the fix this test fails silently — the checkpoint is skipped
/// and `checkpoints.jsonl` remains empty.
#[test]
fn checkpoint_routes_to_nested_linked_worktree_when_cwd_is_main_repo() {
    let repo = crate::repos::test_repo::TestRepo::new();
    let mut seed = repo.filename("seed.txt");
    seed.set_contents(crate::lines!["seed".human()]);
    repo.stage_all_and_commit("initial").unwrap();

    let main_repo_root = repo.path().to_path_buf();

    // Worktree lives INSIDE the main repo's working tree.
    let linked_wt = main_repo_root.join(".worktrees").join("feature");
    raw_git(
        &main_repo_root,
        &["worktree", "add", "--detach", linked_wt.to_str().unwrap()],
    );

    // Sanity: the .git file inside the nested worktree must point to /worktrees/
    let dot_git_content =
        fs::read_to_string(linked_wt.join(".git")).expect("read nested worktree .git file");
    assert!(
        dot_git_content.contains("/worktrees/"),
        "nested worktree .git file should contain /worktrees/: {}",
        dot_git_content.trim()
    );

    let wt_file = linked_wt.join("feature.rs");
    fs::write(
        &wt_file,
        "fn feature() {}\nfn feature2() {}\nfn feature3() {}\n",
    )
    .expect("write wt file");

    // PostToolUse: CWD = main repo, file = *nested* linked worktree.
    // Before the fix, path_is_in_workdir wrongly returned true here
    // (the file path starts_with the main workdir), so git status found
    // nothing and the checkpoint was silently dropped.
    simulate_claude_post_tool_use(&repo, &main_repo_root, &wt_file)
        .expect("checkpoint should succeed");

    let wt_repo = GitAiRepository::find_repository_in_path(linked_wt.to_str().unwrap())
        .expect("find nested worktree repo");

    // Storage must be rooted under the repository's shared git-common-dir.
    // We ask git for that path directly instead of canonicalizing the repo
    // root, because Windows canonicalize() uses extended-length path syntax.
    let expected_storage_prefix =
        canonicalize_for_assert(&expected_worktree_storage_prefix(&main_repo_root));
    let actual_storage = canonicalize_for_assert(&wt_repo.storage.working_logs);
    assert!(
        actual_storage.starts_with(&expected_storage_prefix),
        "nested worktree storage should be under git-common-dir/ai/worktrees:\nexpected prefix: {}\nactual: {}",
        expected_storage_prefix.display(),
        actual_storage.display()
    );

    let commit_sha = wt_repo
        .head()
        .expect("wt repo should have a HEAD")
        .target()
        .expect("HEAD should resolve");
    let wt_working_log = wt_repo
        .storage
        .working_log_for_base_commit(&commit_sha)
        .expect("open worktree working log");

    let checkpoints = wt_working_log
        .read_all_checkpoints()
        .expect("read checkpoints");

    assert!(
        !checkpoints.is_empty(),
        "expected a checkpoint in the nested worktree's working log — \
         if this fails the .git FILE boundary detection is broken"
    );

    let ai_checkpoint = checkpoints
        .iter()
        .find(|cp| cp.kind == CheckpointKind::AiAgent)
        .expect("expected an AiAgent checkpoint for the Write");

    assert_eq!(
        ai_checkpoint.entries.len(),
        1,
        "checkpoint should cover exactly the written file"
    );
    assert_eq!(
        ai_checkpoint.entries[0].file, "feature.rs",
        "checkpoint entry should use the worktree-relative path"
    );

    raw_git(
        &main_repo_root,
        &["worktree", "remove", "--force", linked_wt.to_str().unwrap()],
    );
}

#[test]
fn human_checkpoint_routes_to_linked_worktree_when_cwd_is_main_repo() {
    // Same scenario as above, but for the PreToolUse (Human) hook.
    let repo = crate::repos::test_repo::TestRepo::new();
    let mut seed = repo.filename("seed.txt");
    seed.set_contents(crate::lines!["seed".human()]);
    repo.stage_all_and_commit("initial").unwrap();

    let main_repo_root = repo.path().to_path_buf();

    let linked_wt = unique_worktree_path();
    raw_git(
        &main_repo_root,
        &["worktree", "add", linked_wt.to_str().unwrap()],
    );

    // Write a file in the worktree before the hook so there's an "uncaptured zone".
    let wt_file = linked_wt.join("preexisting.rs");
    fs::write(&wt_file, "fn old() {}\n").expect("write wt file");

    // PreToolUse: informs git-ai that this file is *about to* be edited.
    simulate_claude_pre_tool_use(&repo, &main_repo_root, &wt_file)
        .expect("pre-tool-use checkpoint should succeed");

    // The PreToolUse (Human) checkpoint should land in the worktree log.
    let wt_repo = GitAiRepository::find_repository_in_path(linked_wt.to_str().unwrap())
        .expect("find linked worktree repo");

    let commit_sha = wt_repo
        .head()
        .expect("wt repo should have a HEAD")
        .target()
        .expect("HEAD should resolve");
    let wt_working_log = wt_repo
        .storage
        .working_log_for_base_commit(&commit_sha)
        .expect("open worktree working log");

    let checkpoints = wt_working_log
        .read_all_checkpoints()
        .expect("read checkpoints");

    // A Human checkpoint is only stored when there is an uncaptured zone
    // (i.e., content not yet attributed).  With the pre-existing file content
    // and no prior AI checkpoint, a Human entry should be recorded.
    let has_human = checkpoints
        .iter()
        .any(|cp| cp.kind == CheckpointKind::Human);
    assert!(
        has_human,
        "expected a Human checkpoint in the linked worktree's working log"
    );

    raw_git(
        &main_repo_root,
        &["worktree", "remove", "--force", linked_wt.to_str().unwrap()],
    );
}

/// Same as `human_checkpoint_routes_to_linked_worktree_when_cwd_is_main_repo` but
/// the worktree lives *inside* the main repo's working tree.  Without the
/// is_linked_worktree_git_file fix, path_is_in_workdir returns true, the Human
/// checkpoint is processed against the wrong repo, and this test fails.
#[test]
fn human_checkpoint_routes_to_nested_linked_worktree_when_cwd_is_main_repo() {
    let repo = crate::repos::test_repo::TestRepo::new();
    let mut seed = repo.filename("seed.txt");
    seed.set_contents(crate::lines!["seed".human()]);
    repo.stage_all_and_commit("initial").unwrap();

    let main_repo_root = repo.path().to_path_buf();

    // Worktree is INSIDE the main repo's working tree.
    let linked_wt = main_repo_root.join(".worktrees").join("pre-feature");
    raw_git(
        &main_repo_root,
        &["worktree", "add", "--detach", linked_wt.to_str().unwrap()],
    );

    let wt_file = linked_wt.join("preexisting.rs");
    fs::write(&wt_file, "fn old() {}\n").expect("write wt file");

    simulate_claude_pre_tool_use(&repo, &main_repo_root, &wt_file)
        .expect("pre-tool-use checkpoint should succeed");

    let wt_repo = GitAiRepository::find_repository_in_path(linked_wt.to_str().unwrap())
        .expect("find nested worktree repo");

    let commit_sha = wt_repo
        .head()
        .expect("wt repo should have a HEAD")
        .target()
        .expect("HEAD should resolve");
    let wt_working_log = wt_repo
        .storage
        .working_log_for_base_commit(&commit_sha)
        .expect("open worktree working log");

    let checkpoints = wt_working_log
        .read_all_checkpoints()
        .expect("read checkpoints");

    let has_human = checkpoints
        .iter()
        .any(|cp| cp.kind == CheckpointKind::Human);
    assert!(
        has_human,
        "expected a Human checkpoint in the nested worktree's working log — \
         if this fails the .git FILE boundary detection is broken for PreToolUse"
    );

    raw_git(
        &main_repo_root,
        &["worktree", "remove", "--force", linked_wt.to_str().unwrap()],
    );
}
