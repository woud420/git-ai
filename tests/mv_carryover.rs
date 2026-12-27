#[macro_use]
#[path = "integration/repos/mod.rs"]
mod repos;

use repos::test_file::{ExpectedLine, ExpectedLineExt};
use repos::test_repo::TestRepo;
use std::fs;
use std::process::Stdio;
use std::time::{Duration, Instant};

fn commit_all(repo: &TestRepo, message: &str) -> String {
    repo.git(&["add", "-A"]).unwrap();
    repo.git(&["commit", "-m", message]).unwrap();
    repo.sync_daemon_force();
    repo.git_og(&["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string()
}

fn prepare(repo: &TestRepo, source: &str, preset: &str) {
    let path = repo.path().join(source);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, "base\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", source])
        .unwrap();
    commit_all(repo, "base");
    repo.filename(source)
        .assert_committed_lines(lines!["base".human()]);
    fs::write(&path, "pending edit\n").unwrap();
    repo.git_ai(&["checkpoint", preset, source]).unwrap();
}

fn move_to_root(repo: &TestRepo, source: &str) {
    rooted_move(repo, &["--", source, "."], &[]).unwrap();
    repo.sync_daemon_force();
}

fn rooted_move(repo: &TestRepo, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let root = repo.git_og(&["rev-parse", "--show-toplevel"]).unwrap();
    let mut command = vec!["-C", root.trim(), "mv"];
    command.extend_from_slice(args);
    repo.git_without_test_sync_for_test(&command, env)
}

#[test]
fn mv_carryover_ai_edit_before_move() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    move_to_root(&repo, "nested/file.txt");
    repo.stage_all_and_commit("move pending AI edit").unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_keeps_committed_ai_beside_pending_ai() {
    let repo = TestRepo::new();
    fs::create_dir_all(repo.path().join("nested")).unwrap();
    let source = "nested/file.txt";
    fs::write(repo.path().join(source), "committed AI\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", source]).unwrap();
    commit_all(&repo, "committed AI");
    repo.filename(source)
        .assert_committed_lines(lines!["committed AI".ai()]);
    fs::write(repo.path().join(source), "committed AI\npending AI\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", source]).unwrap();
    move_to_root(&repo, source);
    repo.stage_all_and_commit("move committed and pending AI")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["committed AI".ai(), "pending AI".ai()]);
}

#[test]
fn mv_carryover_known_human_edit_before_move() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_known_human");
    move_to_root(&repo, "nested/file.txt");
    let commit = repo
        .stage_all_and_commit("move pending known-human edit")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".human()]);
    assert!(
        commit.authorship_log.attestations.iter().any(|file| {
            file.file_path == "file.txt"
                && file.entries.iter().any(|entry| {
                    entry.hash.starts_with("h_")
                        && commit
                            .authorship_log
                            .metadata
                            .humans
                            .contains_key(&entry.hash)
                })
        }),
        "known human input must retain its attestation, not merely a Git author"
    );
}

#[test]
fn mv_carryover_directory_preserves_pending_descendant() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/directory/file.txt", "mock_ai");
    move_to_root(&repo, "nested/directory");
    repo.stage_all_and_commit("move directory").unwrap();
    repo.filename("directory/file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_later_old_path_recreation_is_untracked() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    move_to_root(&repo, "nested/file.txt");
    fs::write(repo.path().join("nested/file.txt"), "pending edit\n").unwrap();
    repo.stage_all_and_commit("recreate old name after move")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    repo.filename("nested/file.txt")
        .assert_committed_lines(lines!["pending edit".unattributed_human()]);
}

#[test]
fn mv_carryover_checkpoint_after_move_keeps_prior_ai() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    move_to_root(&repo, "nested/file.txt");
    fs::write(repo.path().join("file.txt"), "pending edit\nhuman edit\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "file.txt"])
        .unwrap();
    repo.stage_all_and_commit("edit after move").unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai(), "human edit".human()]);
}

#[test]
fn mv_carryover_dry_run_preserves_source() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    rooted_move(&repo, &["--dry-run", "--", "nested/file.txt", "."], &[]).unwrap();
    repo.sync_daemon_force();
    repo.stage_all_and_commit("dry run does not move evidence")
        .unwrap();
    repo.filename("nested/file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    assert!(!repo.path().join("file.txt").exists());
}

#[test]
fn mv_carryover_failed_move_preserves_source() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    fs::write(repo.path().join("file.txt"), "existing destination\n").unwrap();
    assert!(rooted_move(&repo, &["--", "nested/file.txt", "."], &[]).is_err());
    repo.sync_daemon_force();
    repo.stage_all_and_commit("failed move keeps source evidence")
        .unwrap();
    repo.filename("nested/file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    repo.filename("file.txt")
        .assert_committed_lines(lines!["existing destination".unattributed_human()]);
}

#[test]
fn mv_carryover_unrelated_pending_file_is_preserved() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    fs::write(repo.path().join("other.txt"), "other AI\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "other.txt"])
        .unwrap();
    move_to_root(&repo, "nested/file.txt");
    repo.stage_all_and_commit("move one pending file").unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    repo.filename("other.txt")
        .assert_committed_lines(lines!["other AI".ai()]);
}

#[test]
fn mv_carryover_preserves_later_checkpoint_during_delayed_processing() {
    let temp = tempfile::tempdir().unwrap();
    let gate = temp.path().join("mv-gate");
    fs::write(&gate, "hold").unwrap();
    let spec = format!("mv={}", gate.display());
    let repo =
        TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_SIDE_EFFECT_GATE_FOR_COMMAND", &spec)]);
    prepare(&repo, "nested/file.txt", "mock_ai");
    rooted_move(&repo, &["--", "nested/file.txt", "."], &[]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !gate.with_extension("entered").exists() {
        assert!(
            Instant::now() < deadline,
            "move never reached its side-effect gate"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    fs::write(repo.path().join("file.txt"), "pending edit\nlater human\n").unwrap();
    let child = repo
        .git_ai_command_without_pre_sync_for_test(
            &["checkpoint", "mock_known_human", "file.txt"],
            &[],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    fs::remove_file(&gate).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    repo.stage_all_and_commit("later checkpoint keeps moved evidence")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai(), "later human".human()]);
}

#[test]
fn mv_carryover_alternate_index_keeps_default_staged_evidence() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    repo.git(&["add", "nested/file.txt"]).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let alternate = temp.path().join("index");
    let env = [("GIT_INDEX_FILE", alternate.to_str().unwrap())];
    repo.git_og_with_env(&["read-tree", "HEAD"], &env).unwrap();
    rooted_move(&repo, &["--", "nested/file.txt", "."], &env).unwrap();
    repo.sync_daemon_force();
    fs::write(repo.path().join("nested/file.txt"), "pending edit\n").unwrap();
    repo.commit("default staged path survives alternate-index move")
        .unwrap();
    repo.filename("nested/file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    assert!(repo.git_og(&["show", "HEAD:file.txt"]).is_err());
}

#[test]
fn mv_carryover_stale_destination_does_not_override_moved_ai() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    fs::write(repo.path().join("file.txt"), "pending edit\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_known_human", "file.txt"])
        .unwrap();
    fs::remove_file(repo.path().join("file.txt")).unwrap();
    move_to_root(&repo, "nested/file.txt");
    repo.stage_all_and_commit("replace stale destination evidence")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_untracked_copy_does_not_inherit_moved_attribution() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    fs::copy(
        repo.path().join("nested/file.txt"),
        repo.path().join("copy.txt"),
    )
    .unwrap();
    move_to_root(&repo, "nested/file.txt");
    repo.stage_all_and_commit("move with an equal-content copy")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    repo.filename("copy.txt")
        .assert_committed_lines(lines!["pending edit".unattributed_human()]);
}

#[test]
fn mv_carryover_linked_worktree() {
    let repo = TestRepo::new_worktree();
    prepare(&repo, "nested/file.txt", "mock_ai");
    move_to_root(&repo, "nested/file.txt");
    repo.stage_all_and_commit("move in linked worktree")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_special_literal_filename() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/bracket[1].txt", "mock_ai");
    let root = repo.git_og(&["rev-parse", "--show-toplevel"]).unwrap();
    repo.git_without_test_sync_for_test(
        &[
            "-C",
            root.trim(),
            "--literal-pathspecs",
            "mv",
            "--",
            "nested/bracket[1].txt",
            ".",
        ],
        &[],
    )
    .unwrap();
    repo.sync_daemon_force();
    repo.stage_all_and_commit("move literal filename").unwrap();
    repo.filename("bracket[1].txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_sparse_skipped_path_retains_evidence() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    repo.git_og(&["update-index", "--skip-worktree", "nested/file.txt"])
        .unwrap();
    fs::remove_file(repo.path().join("nested/file.txt")).unwrap();
    assert!(rooted_move(&repo, &["--", "nested/file.txt", "."], &[]).is_err());
    repo.sync_daemon_force();
    repo.git_og(&["update-index", "--no-skip-worktree", "nested/file.txt"])
        .unwrap();
    fs::write(repo.path().join("nested/file.txt"), "pending edit\n").unwrap();
    repo.stage_all_and_commit("skipped path keeps evidence")
        .unwrap();
    repo.filename("nested/file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
}

#[test]
fn mv_carryover_unsupported_forms_leave_working_log_unchanged() {
    for form in [
        "force",
        "skip-errors",
        "named-destination",
        "missing-separator",
        "multiple-sources",
    ] {
        let repo = TestRepo::new();
        prepare(&repo, "nested/file.txt", "mock_ai");
        fs::write(repo.path().join("nested/other.txt"), "other\n").unwrap();
        repo.git(&["add", "nested/other.txt"]).unwrap();
        let before =
            serde_json::to_value(repo.current_working_logs().read_all_checkpoints().unwrap())
                .unwrap();
        let args = match form {
            "force" => vec!["--force", "--", "nested/file.txt", "."],
            "skip-errors" => vec!["-k", "--", "nested/file.txt", "."],
            "named-destination" => vec!["--", "nested/file.txt", "file.txt"],
            "missing-separator" => vec!["nested/file.txt", "."],
            "multiple-sources" => vec!["--", "nested/file.txt", "nested/other.txt", "."],
            _ => unreachable!(),
        };
        rooted_move(&repo, &args, &[]).unwrap();
        repo.sync_daemon_force();
        assert_eq!(
            serde_json::to_value(repo.current_working_logs().read_all_checkpoints().unwrap())
                .unwrap(),
            before,
            "{form}"
        );
        repo.stage_all_and_commit("unchanged unsupported move profile")
            .unwrap();
        repo.filename("file.txt")
            .assert_committed_lines(lines!["pending edit".unattributed_human()]);
        repo.filename(if form == "multiple-sources" {
            "other.txt"
        } else {
            "nested/other.txt"
        })
        .assert_committed_lines(lines!["other".unattributed_human()]);
    }
}

#[test]
fn mv_carryover_git_process_count_is_constant_for_directory_size() {
    let temp = tempfile::tempdir().unwrap();
    let mut counts = Vec::new();
    for count in [1, 8] {
        let log = temp.path().join(format!("spawns-{count}.log"));
        let repo = TestRepo::new_with_daemon_env(&[("GIT_AI_SPAWN_LOG", log.to_str().unwrap())]);
        fs::create_dir_all(repo.path().join("nested/directory")).unwrap();
        let paths: Vec<_> = (0..count)
            .map(|i| format!("nested/directory/file-{i}.txt"))
            .collect();
        for path in &paths {
            fs::write(repo.path().join(path), "base\n").unwrap();
        }
        repo.git_ai(&["checkpoint", "mock_known_human"]).unwrap();
        commit_all(&repo, "base");
        for path in &paths {
            repo.filename(path)
                .assert_committed_lines(lines!["base".human()]);
        }
        for path in &paths {
            fs::write(repo.path().join(path), "pending edit\n").unwrap();
        }
        repo.git_ai(&["checkpoint", "mock_ai"]).unwrap();
        fs::write(&log, "").unwrap();
        move_to_root(&repo, "nested/directory");
        counts.push(fs::read_to_string(&log).unwrap().lines().count());
        repo.stage_all_and_commit("move all pending descendants")
            .unwrap();
        for i in 0..count {
            repo.filename(&format!("directory/file-{i}.txt"))
                .assert_committed_lines(lines!["pending edit".ai()]);
        }
    }
    assert_eq!(counts[0], counts[1]);
    println!("mv daemon Git process counts for 1 and 8 moved files: {counts:?}");
}

fn check_backend(kind: git_ai::config::NotesBackendKind) {
    use git_ai::config::NotesBackendConfig;
    use git_ai::model::authorship_log_serialization::AuthorshipLog;
    use git_ai::model::repository::notes_db::NotesDatabase;
    use git_ai::notes::reference_server::ReferenceServer;
    let server = ReferenceServer::start("127.0.0.1:0").unwrap();
    let repo =
        TestRepo::new_with_daemon_env_and_patch(&[("GIT_AI_API_KEY", "mv-fixture-key")], |patch| {
            patch.notes_backend = Some(NotesBackendConfig {
                kind,
                backend_url: Some(server.base_url()),
            })
        });
    prepare(&repo, "nested/file.txt", "mock_ai");
    move_to_root(&repo, "nested/file.txt");
    let head = commit_all(&repo, "move pending backend evidence");
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".ai()]);
    let db = NotesDatabase::open_at_path(&repo.test_home_path().join(".git-ai/internal/notes-db"))
        .unwrap();
    let note = db.get_note(&head).unwrap().unwrap();
    let log = AuthorshipLog::deserialize_from_string(&note).unwrap();
    assert!(
        log.attestations
            .iter()
            .any(|file| file.file_path == "file.txt" && !file.entries.is_empty())
    );
    assert!(repo.read_authorship_note(&head).is_none());
}

#[test]
fn mv_carryover_sqlite_backend() {
    check_backend(git_ai::config::NotesBackendKind::Sqlite);
}

#[test]
fn mv_carryover_http_backend() {
    check_backend(git_ai::config::NotesBackendKind::Http);
}

#[test]
fn mv_carryover_initial_state_keeps_existing_boundary() {
    let repo = TestRepo::new();
    prepare(&repo, "nested/file.txt", "mock_ai");
    let log = repo.current_working_logs();
    let checkpoints = log.read_all_checkpoints().unwrap();
    let entry = checkpoints
        .iter()
        .flat_map(|checkpoint| &checkpoint.entries)
        .find(|entry| entry.file == "nested/file.txt")
        .unwrap();
    let mut initial = git_ai::model::working_log::InitialAttributions::default();
    initial
        .files
        .insert(entry.file.clone(), entry.line_attributions.clone());
    initial
        .file_blobs
        .insert(entry.file.clone(), entry.blob_sha.clone());
    log.write_initial(initial).unwrap();
    let before = fs::read(log.checkpoints_file()).unwrap();
    let initial_before = fs::read(&log.initial_file).unwrap();
    move_to_root(&repo, "nested/file.txt");
    assert_eq!(fs::read(log.checkpoints_file()).unwrap(), before);
    assert_eq!(fs::read(&log.initial_file).unwrap(), initial_before);
    repo.stage_all_and_commit("unsupported INITIAL carryover")
        .unwrap();
    repo.filename("file.txt")
        .assert_committed_lines(lines!["pending edit".unattributed_human()]);
}

#[test]
fn mv_carryover_collection_opt_out_preserves_existing_journal() {
    let mut repo = TestRepo::new_dedicated_daemon();
    prepare(&repo, "nested/file.txt", "mock_ai");
    let log = repo.current_working_logs();
    let before = fs::read(log.checkpoints_file()).unwrap();
    repo.patch_git_ai_config(|patch| {
        patch.allowed_repositories = Some(Vec::new());
    });
    move_to_root(&repo, "nested/file.txt");
    assert_eq!(fs::read(log.checkpoints_file()).unwrap(), before);
    assert_eq!(
        fs::read_to_string(repo.path().join("file.txt")).unwrap(),
        "pending edit\n"
    );
}

// Renames that only Git's own rename detection can resolve, at commit time.

const TRACKED: &str = "one\ntwo\nthree\nfour\nfive\n";

fn write(repo: &TestRepo, path: &str, content: &str) {
    let path = repo.path().join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn filesystem_move(repo: &TestRepo, source: &str, destination: &str) {
    let destination = repo.path().join(destination);
    fs::create_dir_all(destination.parent().unwrap()).unwrap();
    fs::rename(repo.path().join(source), destination).unwrap();
}

/// Commits `TRACKED` at each path with no recorded author.
fn track(repo: &TestRepo, paths: &[&str]) {
    for path in paths {
        write(repo, path, TRACKED);
    }
    commit_all(repo, "track");
    for path in paths {
        repo.filename(path).assert_committed_lines(tracked_lines());
    }
}

fn tracked_lines() -> Vec<ExpectedLine> {
    lines!["one", "two", "three", "four", "five"]
        .into_iter()
        .map(|line| line.unattributed_human())
        .collect()
}

fn tracked_lines_and(extra: impl IntoIterator<Item = ExpectedLine>) -> Vec<ExpectedLine> {
    tracked_lines().into_iter().chain(extra).collect()
}

fn line_then_tracked(first: ExpectedLine) -> Vec<ExpectedLine> {
    std::iter::once(first).chain(tracked_lines()).collect()
}

/// A real agent edit: an untracked boundary, the edit, then its checkpoint.
fn ai_edit(repo: &TestRepo, path: &str, content: &str) {
    repo.git_ai(&["checkpoint", "human", path]).unwrap();
    write(repo, path, content);
    repo.git_ai(&["checkpoint", "mock_ai", path]).unwrap();
}

/// The `--name-status` letter Git gives `path` in HEAD, e.g. `R`, `A` or `M`.
fn head_status(repo: &TestRepo, path: &str) -> char {
    let diff = repo
        .git_og(&[
            "-c",
            "core.quotePath=false",
            "diff-tree",
            "--no-commit-id",
            "--name-status",
            "-r",
            "-M",
            "HEAD",
        ])
        .unwrap();
    diff.lines()
        .find(|line| line.ends_with(&format!("\t{path}")))
        .unwrap_or_else(|| panic!("{path} is not in HEAD's diff: {diff}"))
        .chars()
        .next()
        .unwrap()
}

fn move_with_checkpoints(extra: &str) -> TestRepo {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    write(&repo, "old.txt", &format!("{TRACKED}prior\n"));
    repo.git_ai(&["checkpoint", "human", "old.txt", "new.txt"])
        .unwrap();
    filesystem_move(&repo, "old.txt", "new.txt");
    if !extra.is_empty() {
        write(&repo, "new.txt", &format!("{TRACKED}prior\n{extra}\n"));
    }
    repo.git_ai(&["checkpoint", "mock_ai", "old.txt", "new.txt"])
        .unwrap();
    repo
}

fn checkpointed_move(extra: &str, expected: Vec<ExpectedLine>) {
    let repo = move_with_checkpoints(extra);
    commit_all(&repo, "move through agent checkpoints");
    assert_eq!(head_status(&repo, "new.txt"), 'R');
    repo.filename("new.txt")
        .assert_committed_lines(tracked_lines_and(expected));
}

#[test]
fn mv_carryover_second_edit_after_checkpointed_move_does_not_claim_the_prior_line() {
    let repo = move_with_checkpoints("");
    ai_edit(&repo, "new.txt", &format!("{TRACKED}prior\nnew\n"));
    commit_all(&repo, "move then edit the destination");
    assert_eq!(head_status(&repo, "new.txt"), 'R');
    repo.filename("new.txt")
        .assert_committed_lines(tracked_lines_and(lines![
            "prior".unattributed_human(),
            "new".ai()
        ]));
}

#[test]
fn mv_carryover_checkpointed_move_keeps_unclaimed_lines_unclaimed() {
    checkpointed_move("", lines!["prior".unattributed_human()]);
}

#[test]
fn mv_carryover_checkpointed_move_credits_only_new_lines() {
    checkpointed_move("new", lines!["prior".unattributed_human(), "new".ai()]);
}

#[test]
fn mv_carryover_checkpointed_move_keeps_existing_ai_and_known_human_lines() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    write(&repo, "old.txt", &format!("{TRACKED}human\n"));
    repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
        .unwrap();
    ai_edit(&repo, "old.txt", &format!("{TRACKED}human\nai\n"));
    repo.git_ai(&["checkpoint", "human", "old.txt", "new.txt"])
        .unwrap();
    filesystem_move(&repo, "old.txt", "new.txt");
    repo.git_ai(&["checkpoint", "mock_ai", "old.txt", "new.txt"])
        .unwrap();
    commit_all(&repo, "move with mixed evidence");
    assert_eq!(head_status(&repo, "new.txt"), 'R');
    repo.filename("new.txt")
        .assert_committed_lines(tracked_lines_and(["human".human(), "ai".ai()]));
}

#[test]
fn mv_carryover_filesystem_rename_follows_ai_edit() {
    let repo = TestRepo::new();
    track(&repo, &["live/design.txt"]);
    ai_edit(&repo, "live/design.txt", &format!("{TRACKED}by AI\n"));
    filesystem_move(&repo, "live/design.txt", "archive/plan.txt");
    commit_all(&repo, "move the edited file");
    assert_eq!(head_status(&repo, "archive/plan.txt"), 'R');
    repo.filename("archive/plan.txt")
        .assert_committed_lines(tracked_lines_and(["by AI".ai()]));
}

#[test]
fn mv_carryover_filesystem_rename_follows_known_human_edit() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    write(&repo, "old.txt", &format!("{TRACKED}by human\n"));
    repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
        .unwrap();
    filesystem_move(&repo, "old.txt", "new.txt");
    commit_all(&repo, "move the edited file");
    repo.filename("new.txt")
        .assert_committed_lines(tracked_lines_and(["by human".human()]));
}

/// The journal is rewritten only for the one supported `git mv` form. Every
/// other form leaves it alone and is resolved from the commit's own rename.
#[test]
fn mv_carryover_other_git_mv_forms_keep_ai_credit_at_commit() {
    for args in [
        vec!["nested/file.txt", "file.txt"],
        vec!["--", "nested/file.txt", "file.txt"],
        vec!["--force", "--", "nested/file.txt", "."],
        vec!["-k", "--", "nested/file.txt", "."],
        vec!["nested/file.txt", "."],
        vec!["--", "nested/file.txt", "nested/other.txt", "."],
    ] {
        let repo = TestRepo::new();
        track(&repo, &["nested/file.txt"]);
        write(&repo, "nested/other.txt", "unrelated\n");
        repo.git(&["add", "nested/other.txt"]).unwrap();
        ai_edit(&repo, "nested/file.txt", &format!("{TRACKED}by AI\n"));
        let journal =
            || fs::read_to_string(repo.current_working_logs().checkpoints_file()).unwrap();
        let before = journal();
        rooted_move(&repo, &args, &[]).unwrap();
        repo.sync_daemon_force();
        assert_eq!(journal(), before, "{args:?}");
        commit_all(&repo, "commit the moved file");
        repo.filename("file.txt")
            .assert_committed_lines(tracked_lines_and(["by AI".ai()]));
    }
}

#[test]
fn mv_carryover_staged_rename_carries_unstaged_ai_edit() {
    let added = (
        format!("{TRACKED}by AI\n"),
        tracked_lines_and(["by AI".ai()]),
    );
    let mut replaced_lines = tracked_lines();
    replaced_lines[2] = "by AI".ai();
    let replaced = (TRACKED.replace("three", "by AI"), replaced_lines);
    for (edited, expected) in [added, replaced] {
        let repo = TestRepo::new();
        track(&repo, &["old.txt"]);
        ai_edit(&repo, "old.txt", &edited);
        repo.git(&["mv", "old.txt", "new.txt"]).unwrap();
        let rename = repo.commit("commit only the rename").unwrap();
        assert_eq!(repo.git_og(&["show", "HEAD:new.txt"]).unwrap(), TRACKED);
        assert!(rename.authorship_log.attestations.is_empty());
        commit_all(&repo, "commit the AI edit");
        repo.filename("new.txt").assert_committed_lines(expected);
    }
}

#[test]
fn mv_carryover_decomposed_unicode_source_follows_rename() {
    // Git quotes a non-ASCII path in its output unless core.quotePath is off.
    for quote_path in ["true", "false"] {
        let repo = TestRepo::new();
        repo.git_og(&["config", "core.quotePath", quote_path])
            .unwrap();
        repo.git_og(&["config", "core.precomposeUnicode", "false"])
            .unwrap();
        let source = "cafe\u{0301}.txt";
        track(&repo, &[source]);
        ai_edit(&repo, source, &format!("{TRACKED}by AI\n"));
        filesystem_move(&repo, source, "renamed.txt");
        commit_all(&repo, "move the edited file");
        assert_eq!(head_status(&repo, "renamed.txt"), 'R');
        repo.filename("renamed.txt")
            .assert_committed_lines(tracked_lines_and(["by AI".ai()]));
    }
}

#[test]
fn mv_carryover_edits_before_and_after_rename_both_keep_credit() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    ai_edit(&repo, "old.txt", &format!("{TRACKED}by AI\n"));
    filesystem_move(&repo, "old.txt", "new.txt");
    write(&repo, "new.txt", &format!("untracked\n{TRACKED}by AI\n"));
    ai_edit(
        &repo,
        "new.txt",
        &format!("untracked\n{TRACKED}by AI\nalso AI\n"),
    );
    commit_all(&repo, "edit, move, edit");
    let mut expected = vec!["untracked".unattributed_human()];
    expected.extend(tracked_lines_and(["by AI".ai(), "also AI".ai()]));
    repo.filename("new.txt").assert_committed_lines(expected);
}

/// A person replaces the AI line without a checkpoint, then moves the file.
#[test]
fn mv_carryover_line_rewritten_after_ai_edit_is_not_credited_to_ai() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    ai_edit(&repo, "old.txt", &TRACKED.replace("three", "by AI"));
    filesystem_move(&repo, "old.txt", "new.txt");
    write(&repo, "new.txt", &TRACKED.replace("three", "by hand"));
    commit_all(&repo, "rewrite the AI line and move");
    assert_eq!(head_status(&repo, "new.txt"), 'R');
    let mut expected = tracked_lines();
    expected[2] = "by hand".unattributed_human();
    repo.filename("new.txt").assert_committed_lines(expected);
}

/// Git reports two swapped files as modified, not renamed, so nothing proves
/// which content the AI line belongs to.
#[test]
fn mv_carryover_swapped_files_fail_closed() {
    let repo = TestRepo::new();
    write(&repo, "a.txt", "a1\na2\na3\na4\n");
    // Not the size of `a.txt`: on Windows, Git can miss a swap of two files that
    // agree in size and modification time.
    write(&repo, "b.txt", "b1\nb2\nb3\nb4\nb5\n");
    commit_all(&repo, "track both");
    ai_edit(&repo, "a.txt", "a1\na2\na3\na4\nby AI\n");
    filesystem_move(&repo, "a.txt", "swap.tmp");
    filesystem_move(&repo, "b.txt", "a.txt");
    filesystem_move(&repo, "swap.tmp", "b.txt");
    commit_all(&repo, "swap the files");
    assert_eq!(head_status(&repo, "a.txt"), 'M');
    repo.filename("a.txt").assert_committed_lines(
        ["b1", "b2", "b3", "b4", "b5"]
            .map(|line| line.unattributed_human())
            .to_vec(),
    );
    repo.filename("b.txt").assert_committed_lines(
        ["a1", "a2", "a3", "a4", "by AI"]
            .map(|line| line.unattributed_human())
            .to_vec(),
    );
}

/// An AI draft was pending at the destination when the move replaced it. Its
/// claims must not land on the moved file's lines, even at the same position.
#[test]
fn mv_carryover_rename_over_pending_ai_draft_keeps_the_moved_files_authors() {
    let unrelated = "d1\nd2\nd3\nd4\nd5\nd6\n".to_string();
    let similar = format!("by AI\n{TRACKED}");
    for (draft, draft_is_newer) in [(&unrelated, false), (&unrelated, true), (&similar, false)] {
        let repo = TestRepo::new();
        track(&repo, &["old.txt"]);
        if !draft_is_newer {
            ai_edit(&repo, "new.txt", draft);
        }
        write(&repo, "old.txt", &format!("by human\n{TRACKED}"));
        repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
            .unwrap();
        if draft_is_newer {
            ai_edit(&repo, "new.txt", draft);
        }
        fs::remove_file(repo.path().join("new.txt")).unwrap();
        filesystem_move(&repo, "old.txt", "new.txt");
        commit_all(&repo, "replace the draft");
        assert_eq!(head_status(&repo, "new.txt"), 'R');
        repo.filename("new.txt")
            .assert_committed_lines(line_then_tracked("by human".human()));
    }
}

#[test]
fn mv_carryover_copy_is_not_credited_to_ai() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    let edited = format!("{TRACKED}by AI\n");
    ai_edit(&repo, "old.txt", &edited);
    write(&repo, "copy.txt", &edited);
    commit_all(&repo, "copy the edited file");
    assert_eq!(head_status(&repo, "copy.txt"), 'A');
    repo.filename("old.txt")
        .assert_committed_lines(tracked_lines_and(["by AI".ai()]));
    repo.filename("copy.txt")
        .assert_committed_lines(tracked_lines_and(["by AI".unattributed_human()]));
}

#[test]
fn mv_carryover_rename_below_similarity_threshold_fails_closed() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    ai_edit(
        &repo,
        "old.txt",
        "one\nrewritten by AI\nfrom top to bottom\n",
    );
    filesystem_move(&repo, "old.txt", "new.txt");
    commit_all(&repo, "rewrite and move");
    assert_eq!(head_status(&repo, "new.txt"), 'A');
    repo.filename("new.txt").assert_committed_lines(
        ["one", "rewritten by AI", "from top to bottom"]
            .map(|line| line.unattributed_human())
            .to_vec(),
    );
}

/// New AI content reuses the old name before the staged rename is committed.
#[test]
fn mv_carryover_reused_source_name_does_not_credit_the_renamed_file() {
    let repo = TestRepo::new();
    track(&repo, &["old.txt"]);
    write(&repo, "old.txt", &format!("by hand\n{TRACKED}"));
    repo.git(&["add", "old.txt"]).unwrap();
    repo.git(&["mv", "old.txt", "new.txt"]).unwrap();
    ai_edit(&repo, "old.txt", "n1\nn2\nn3\nn4\nn5\nn6\n");
    repo.commit("commit only the rename").unwrap();
    assert_eq!(head_status(&repo, "new.txt"), 'R');
    repo.filename("new.txt")
        .assert_committed_lines(line_then_tracked("by hand".unattributed_human()));
}

#[test]
fn mv_carryover_amend_follows_rename() {
    for committed_first in [false, true] {
        let repo = TestRepo::new();
        track(&repo, &["old.txt"]);
        if committed_first {
            ai_edit(&repo, "old.txt", &format!("{TRACKED}by AI\n"));
        } else {
            write(&repo, "other.txt", "other\n");
        }
        commit_all(&repo, "commit to amend");
        if !committed_first {
            ai_edit(&repo, "old.txt", &format!("{TRACKED}by AI\n"));
        }
        filesystem_move(&repo, "old.txt", "new.txt");
        repo.git(&["add", "-A"]).unwrap();
        repo.git(&["commit", "--amend", "--no-edit"]).unwrap();
        repo.sync_daemon_force();
        assert_eq!(head_status(&repo, "new.txt"), 'R');
        repo.filename("new.txt")
            .assert_committed_lines(tracked_lines_and(["by AI".ai()]));
    }
}

fn amend_all(repo: &TestRepo) {
    repo.git(&["add", "-A"]).unwrap();
    repo.git(&["commit", "--amend", "--no-edit"]).unwrap();
    repo.sync_daemon_force();
}

/// The amended commit created the file, so its parent has no old path at all.
/// Known human lines stand between the untracked lines and the AI line, because
/// attribution recovery may claim untracked lines right next to an AI edit.
#[test]
fn mv_carryover_amend_follows_rename_of_a_file_the_commit_created() {
    let original = format!("{TRACKED}h1\nh2\nh3\n");
    for edit_first in [true, false] {
        for pre_edit in [true, false] {
            let repo = TestRepo::new();
            repo.git(&["commit", "--allow-empty", "-m", "parent"])
                .unwrap();
            write(&repo, "old.txt", TRACKED);
            repo.git_ai(&["checkpoint", "human", "old.txt"]).unwrap();
            write(&repo, "old.txt", &original);
            repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
                .unwrap();
            commit_all(&repo, "create the file");
            let edited = if edit_first { "old.txt" } else { "new.txt" };
            if !edit_first {
                filesystem_move(&repo, "old.txt", "new.txt");
            }
            if pre_edit {
                repo.git_ai(&["checkpoint", "human", edited]).unwrap();
            }
            write(&repo, edited, &format!("{original}by AI\n"));
            repo.git_ai(&["checkpoint", "mock_ai", edited]).unwrap();
            if edit_first {
                filesystem_move(&repo, "old.txt", "new.txt");
            }
            amend_all(&repo);
            println!("edit_first={edit_first} pre_edit={pre_edit}");
            repo.filename("new.txt")
                .assert_committed_lines(tracked_lines_and([
                    "h1".human(),
                    "h2".human(),
                    "h3".human(),
                    "by AI".ai(),
                ]));
        }
    }
}

/// Lines the original commit already credited keep their authors, and a whole
/// file claim made at the new name adds only the line that changed.
#[test]
fn mv_carryover_amend_rename_keeps_authors_of_the_original_commit() {
    for (ai_edit_after, pre_edit) in [(false, false), (true, true), (true, false)] {
        let repo = TestRepo::new();
        repo.git(&["commit", "--allow-empty", "-m", "parent"])
            .unwrap();
        write(&repo, "old.txt", "by human\n");
        repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
            .unwrap();
        let original = "by human\nby AI\nalso AI\n";
        ai_edit(&repo, "old.txt", original);
        commit_all(&repo, "create");
        filesystem_move(&repo, "old.txt", "new.txt");
        let mut expected = lines!["by human".human(), "by AI".ai(), "also AI".ai()];
        if ai_edit_after {
            if pre_edit {
                repo.git_ai(&["checkpoint", "human", "new.txt"]).unwrap();
            }
            write(&repo, "new.txt", &format!("{original}later AI\n"));
            repo.git_ai(&["checkpoint", "mock_ai", "new.txt"]).unwrap();
            expected.push("later AI".ai());
        }
        amend_all(&repo);
        println!("ai_edit_after={ai_edit_after} pre_edit={pre_edit}");
        repo.filename("new.txt").assert_committed_lines(expected);
    }
}

/// The original commit renames a file of its parent. The amend edits it again,
/// either in place or after another rename.
#[test]
fn mv_carryover_amend_of_a_commit_that_renamed_the_file() {
    for last_name in ["middle.txt", "new.txt"] {
        let repo = TestRepo::new();
        track(&repo, &["old.txt"]);
        ai_edit(&repo, "old.txt", &format!("{TRACKED}by AI\n"));
        filesystem_move(&repo, "old.txt", "middle.txt");
        commit_all(&repo, "rename");
        ai_edit(
            &repo,
            "middle.txt",
            &format!("{TRACKED}by AI\namended AI\n"),
        );
        if last_name != "middle.txt" {
            filesystem_move(&repo, "middle.txt", last_name);
        }
        amend_all(&repo);
        println!("last_name={last_name}");
        assert_eq!(head_status(&repo, last_name), 'R');
        repo.filename(last_name)
            .assert_committed_lines(tracked_lines_and(["by AI".ai(), "amended AI".ai()]));
    }
}

/// One agent command moves and edits the file, so a single checkpoint sees the
/// old path deleted and the new path as a whole new file.
#[test]
fn mv_carryover_move_and_edit_in_one_checkpoint_credits_only_the_edit() {
    for amend in [false, true] {
        let repo = TestRepo::new();
        track(&repo, &["old.txt"]);
        if amend {
            write(&repo, "old.txt", &format!("{TRACKED}by human\n"));
            repo.git_ai(&["checkpoint", "mock_known_human", "old.txt"])
                .unwrap();
            commit_all(&repo, "commit to amend");
        }
        let content = fs::read_to_string(repo.path().join("old.txt")).unwrap();
        filesystem_move(&repo, "old.txt", "new.txt");
        write(&repo, "new.txt", &format!("{content}by AI\n"));
        repo.git_ai(&["checkpoint", "mock_ai", "old.txt", "new.txt"])
            .unwrap();
        let mut expected = tracked_lines();
        if amend {
            amend_all(&repo);
            expected.push("by human".human());
        } else {
            commit_all(&repo, "move and edit");
        }
        expected.push("by AI".ai());
        println!("amend={amend}");
        repo.filename("new.txt").assert_committed_lines(expected);
    }
}

#[test]
fn mv_carryover_commit_git_process_count_is_constant_for_renamed_files() {
    let temp = tempfile::tempdir().unwrap();
    let counts = [1, 8].map(|count| {
        let log = temp.path().join(format!("spawns-{count}.log"));
        let repo = TestRepo::new_with_daemon_env(&[("GIT_AI_SPAWN_LOG", log.to_str().unwrap())]);
        // Distinct contents, so each rename has exactly one possible source.
        let content = |i| format!("{i}a\n{i}b\n{i}c\n{i}d\n{i}e\n");
        for i in 0..count {
            write(&repo, &format!("old/{i}.txt"), &content(i));
        }
        commit_all(&repo, "track");
        repo.git_ai(&["checkpoint", "human"]).unwrap();
        for i in 0..count {
            write(
                &repo,
                &format!("old/{i}.txt"),
                &format!("{}by AI\n", content(i)),
            );
        }
        repo.git_ai(&["checkpoint", "mock_ai"]).unwrap();
        repo.sync_daemon_force();
        filesystem_move(&repo, "old", "new");
        repo.git(&["add", "-A"]).unwrap();
        repo.sync_daemon_force();
        fs::write(&log, "").unwrap();
        repo.git(&["commit", "-m", "move the directory"]).unwrap();
        repo.sync_daemon_force();
        let spawns = fs::read_to_string(&log).unwrap().lines().count();
        for i in 0..count {
            let expected = ["a", "b", "c", "d", "e"]
                .map(|suffix| format!("{i}{suffix}").unattributed_human())
                .into_iter()
                .chain(["by AI".ai()])
                .collect();
            repo.filename(&format!("new/{i}.txt"))
                .assert_committed_lines(expected);
        }
        spawns
    });
    assert_eq!(counts[0], counts[1]);
}
