use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::{RawGitCommand, TestRepo};
use git_ai::operations::daemon::DaemonConfig;
use std::fs;

fn projected() -> TestRepo {
    let repo = TestRepo::new();
    for dir in ["selected", "hidden"] {
        fs::create_dir_all(repo.path().join(dir)).unwrap();
        fs::write(repo.path().join(dir).join("code"), "base\n").unwrap();
    }
    repo.stage_all_and_commit("seed").unwrap();
    fs::write(repo.path().join("hidden/code"), "base\npending\n").unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "hidden/code"])
        .unwrap();
    repo.sync_daemon();
    repo
}

fn verify(repo: &TestRepo) {
    repo.filename("hidden/code")
        .assert_committed_lines(crate::lines!["base".unattributed_human(), "pending".ai()]);
}

#[test]
fn clean_sparse_projection_keeps_prior_note_and_rematerialized_credit() {
    let repo = projected();
    let commit = repo.stage_all_and_commit("first change").unwrap();
    let before = repo.read_authorship_note(&commit.commit_sha).unwrap();
    repo.git(&[
        "sparse-checkout",
        "set",
        "--cone",
        "--sparse-index",
        "selected",
    ])
    .unwrap();
    assert!(!repo.path().join("hidden/code").exists());
    fs::write(repo.path().join("selected/code"), "independent\n").unwrap();
    repo.stage_all_and_commit("during projection").unwrap();
    repo.git(&["sparse-checkout", "reapply"]).unwrap();
    repo.git(&["sparse-checkout", "add", "hidden"]).unwrap();
    assert_eq!(
        repo.read_authorship_note(&commit.commit_sha).unwrap(),
        before
    );
    verify(&repo);
}

#[test]
fn pending_out_of_cone_edit_survives_reapply_and_disable_after_an_unrelated_commit() {
    for cone in [true, false] {
        let repo = projected();
        if cone {
            repo.git(&[
                "sparse-checkout",
                "set",
                "--cone",
                "--sparse-index",
                "selected",
            ])
            .unwrap();
        } else {
            let target =
                DaemonConfig::trace2_event_target_for_path(&repo.daemon_trace_socket_path());
            let raw = RawGitCommand::with_git_c(
                repo.path(),
                &["sparse-checkout", "set", "--no-cone", "--stdin"],
            )
            .env("GIT_TRACE2_EVENT", target)
            .env("GIT_TRACE2_EVENT_NESTING", "0")
            .with_stdin(b"/selected/\n")
            .output()
            .unwrap();
            assert!(raw.status.success());
        }
        repo.git(&["sparse-checkout", "reapply"]).unwrap();
        assert_eq!(
            fs::read_to_string(repo.path().join("hidden/code")).unwrap(),
            "base\npending\n"
        );
        fs::write(repo.path().join("selected/code"), "independent\n").unwrap();
        repo.git(&["add", "selected/code"]).unwrap();
        repo.commit("unrelated update").unwrap();
        repo.git(&["sparse-checkout", "disable"]).unwrap();
        repo.stage_all_and_commit("still pending").unwrap();
        verify(&repo);
    }
}

#[test]
fn explicitly_staged_sparse_content_keeps_its_checkpoint_without_live_bytes() {
    let repo = projected();
    repo.git(&["add", "hidden/code"]).unwrap();
    repo.git(&[
        "sparse-checkout",
        "set",
        "--cone",
        "--sparse-index",
        "selected",
    ])
    .unwrap();
    assert!(!repo.path().join("hidden/code").exists());
    assert_eq!(
        crate::repos::test_repo::run_raw_git_plumbing(repo.path(), &["show", ":hidden/code"], None)
            .trim(),
        "base\npending"
    );
    repo.commit("published from the index").unwrap();
    repo.git(&["sparse-checkout", "disable"]).unwrap();
    verify(&repo);
}

#[test]
fn hidden_staged_edit_survives_a_path_limited_commit_and_later_materialization() {
    for materialize in [false, true] {
        let repo = projected();
        let file = repo.path().join("hidden/code");
        fs::write(&file, "base\npending\nknown edit\n").unwrap();
        repo.git_ai(&["checkpoint", "mock_known_human", "hidden/code"])
            .unwrap();
        repo.git(&["add", "hidden/code"]).unwrap();
        repo.git(&[
            "sparse-checkout",
            "set",
            "--cone",
            "--sparse-index",
            "selected",
        ])
        .unwrap();
        assert!(!file.exists());
        fs::write(repo.path().join("selected/code"), "unrelated\n").unwrap();
        repo.git(&["commit", "--only", "-m", "unrelated", "--", "selected/code"])
            .unwrap();
        repo.sync_daemon();
        if materialize {
            repo.git(&["sparse-checkout", "disable"]).unwrap();
            assert!(file.exists());
        } else {
            assert!(!file.exists());
        }
        repo.commit("hidden change").unwrap();
        if !materialize {
            repo.git(&["sparse-checkout", "disable"]).unwrap();
        }
        repo.filename("hidden/code")
            .assert_committed_lines(crate::lines![
                "base".unattributed_human(),
                "pending".ai(),
                "known edit".human()
            ]);
    }
}
