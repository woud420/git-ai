use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use crate::test_utils::{CodexHookInput, checkpoint_codex};
use git_ai::config::{NotesBackendConfig, NotesBackendKind};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

const SESSION: &str = "01911234-1234-789a-b123-456789abcdef";

fn repository(
    endpoint: &str,
    opt_in: bool,
    telemetry: bool,
    backend: NotesBackendKind,
) -> TestRepo {
    TestRepo::new_with_daemon_env_and_patch(
        &[
            ("GIT_AI_COMMIT_LINKS", if opt_in { "1" } else { "0" }),
            ("GIT_AI_COMMIT_LINKS_ENDPOINT", endpoint),
            ("GIT_AI_COMMIT_LINKS_TOKEN", "fixture-only"),
            ("GIT_AI_API_BASE_URL", "http://127.0.0.1:1"),
        ],
        |patch| {
            patch.telemetry = Some(if telemetry { "on" } else { "off" }.to_owned());
            patch.notes_backend = Some(NotesBackendConfig {
                kind: backend,
                backend_url: None,
            });
        },
    )
}

fn outbox(repo: &TestRepo) -> PathBuf {
    repo.test_home_path()
        .join(".git-ai/internal/commit-links.db")
}

fn codex_commit(repo: &TestRepo) -> String {
    let file = repo.path().join("code.txt");
    fs::write(&file, "base\n").unwrap();
    repo.git(&["add", "code.txt"]).unwrap();
    repo.git(&["commit", "-m", "initial"]).unwrap();
    repo.sync_daemon();
    checkpoint_codex(
        repo,
        CodexHookInput::pre_file_edit(SESSION, repo.canonical_path(), "tool-1", &file)
            .with_model("private-model"),
    );
    fs::write(&file, "base\nsensitive content\n").unwrap();
    checkpoint_codex(
        repo,
        CodexHookInput::post_file_edit(SESSION, repo.canonical_path(), "tool-1", &file)
            .with_model("private-model"),
    );
    repo.git(&["add", "code.txt"]).unwrap();
    repo.git(&["commit", "-m", "private subject"]).unwrap();
    repo.sync_daemon();
    repo.filename("code.txt")
        .assert_committed_lines(crate::lines![
            "base".unattributed_human(),
            "sensitive content".ai()
        ]);
    repo.git(&["rev-parse", "HEAD"]).unwrap().trim().to_owned()
}

#[test]
fn successful_note_writes_queue_native_sessions_for_the_exact_commit() {
    for kind in [
        NotesBackendKind::GitNotes,
        NotesBackendKind::Sqlite,
        NotesBackendKind::Http,
    ] {
        let mut collector = mockito::Server::new();
        let endpoint = format!("{}/v1/logs", collector.url());
        let logs = collector
            .mock("POST", "/v1/logs")
            .match_header("authorization", "Bearer fixture-only")
            .with_status(200)
            .create();
        let repo = repository(&endpoint, true, true, kind);
        let sha = codex_commit(&repo);
        assert!(
            outbox(&repo).is_file(),
            "missing durable outbox for {kind:?}"
        );
        repo.git_ai(&["await", "--timeout", "15"]).unwrap();
        logs.assert();
        let conn =
            git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
        let (id, commit, payload, state): (String, String, String, String) = conn
            .query_row("SELECT session, sha, payload, state FROM links", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!(id, SESSION);
        assert_eq!(commit, sha);
        assert_eq!(state, "sent");
        let record: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(record["eventName"], "git_ai.session.linked_commit");
        let attributes: std::collections::BTreeMap<_, _> = record["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|attr| {
                (
                    attr["key"].as_str().unwrap(),
                    attr["value"]["stringValue"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(attributes["event.name"], "git_ai.session.linked_commit");
        assert_eq!(attributes["git_ai.commit.sha"], sha);
        assert_eq!(attributes["git_ai.schema_version"], "1");
        assert_eq!(attributes["git_ai.agent"], "codex");
        assert_eq!(attributes["session.id"], SESSION);
        assert!(!attributes["git_ai.commit.patch_id"].is_empty());
        assert_eq!(attributes.len(), 6);
        assert!(
            record["timeUnixNano"]
                .as_str()
                .unwrap()
                .parse::<u64>()
                .unwrap()
                > 0
        );
        for forbidden in [
            "sensitive content",
            "private subject",
            "private-model",
            "fixture-only",
            "code.txt",
        ] {
            assert!(!payload.contains(forbidden));
        }
    }
}

#[test]
fn a_credential_alone_or_master_opt_out_never_creates_an_outbox() {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let logs = collector.mock("POST", "/v1/logs").expect(0).create();
    for (enabled, telemetry) in [(false, true), (true, false)] {
        let repo = repository(&endpoint, enabled, telemetry, NotesBackendKind::GitNotes);
        codex_commit(&repo);
        assert!(!outbox(&repo).exists());
    }
    logs.assert();
}

fn restart(repo: &mut TestRepo, endpoint: &str, token: &str) {
    repo.restart_dedicated_daemon_with_env_for_test(&[
        ("GIT_AI_COMMIT_LINKS", "1"),
        ("GIT_AI_COMMIT_LINKS_ENDPOINT", endpoint),
        ("GIT_AI_COMMIT_LINKS_TOKEN", token),
        ("GIT_AI_API_BASE_URL", "http://127.0.0.1:1"),
    ]);
}

#[test]
fn delayed_delivery_uses_the_written_commit_even_under_a_replacement() {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let logs = collector.mock("POST", "/v1/logs").with_status(200).create();
    let mut repo = repository(&endpoint, true, true, NotesBackendKind::Sqlite);
    restart(&mut repo, &endpoint, "");
    let sha = codex_commit(&repo);
    assert!(
        repo.git_ai(&["await", "--timeout", "15"])
            .unwrap_err()
            .contains("1 credential-blocked")
    );

    // An ordinary Git view now has an empty patch. The queued commit does not.
    let empty = repo
        .git(&[
            "commit-tree",
            "HEAD^1^{tree}",
            "-p",
            "HEAD^1",
            "-m",
            "empty",
        ])
        .unwrap();
    repo.git(&["replace", &sha, empty.trim()]).unwrap();
    assert!(repo.git(&["diff", "HEAD^1", "HEAD"]).unwrap().is_empty());
    restart(&mut repo, &endpoint, "ready");
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    logs.assert();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
    let payload: String = conn
        .query_row(
            "SELECT payload FROM links WHERE sha=?1 AND state='sent'",
            [&sha],
            |row| row.get(0),
        )
        .unwrap();
    let record: Value = serde_json::from_str(&payload).unwrap();
    assert!(
        record["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|attribute| {
                attribute["key"] == "git_ai.commit.patch_id"
                    && attribute["value"]["stringValue"]
                        .as_str()
                        .is_some_and(|id| !id.is_empty())
            }),
        "the canonical patch ID is missing"
    );
    assert!(repo.git(&["diff", "HEAD^1", "HEAD"]).unwrap().is_empty());
}

#[test]
fn a_credential_block_survives_restart_and_a_new_target_cannot_receive_old_links() {
    let mut first = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", first.url());
    let reject = first
        .mock("POST", "/v1/logs")
        .match_header("authorization", "Bearer fixture-only")
        .with_status(401)
        .expect(1)
        .create();
    let mut repo = repository(&endpoint, true, true, NotesBackendKind::GitNotes);
    let sha = codex_commit(&repo);
    let pending = repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    assert!(pending.contains("1 credential-blocked"), "{pending}");
    let snapshot = {
        let conn =
            git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
        conn.query_row("SELECT payload FROM links", [], |r| r.get::<_, String>(0))
            .unwrap()
    };
    assert!(snapshot.contains(&sha));
    let _ = repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    reject.assert();
    let mut other = mockito::Server::new();
    let other_endpoint = format!("{}/v1/logs", other.url());
    let no_forward = other.mock("POST", "/v1/logs").expect(0).create();
    restart(&mut repo, &other_endpoint, "fresh");
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    no_forward.assert();
    let accept = first
        .mock("POST", "/v1/logs")
        .match_header("authorization", "Bearer replacement")
        .with_status(200)
        .create();
    restart(&mut repo, &endpoint, "replacement");
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    accept.assert();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
    assert_eq!(
        conn.query_row("SELECT payload FROM links WHERE state='sent'", [], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        snapshot
    );
}

#[test]
fn a_capture_failure_is_visible_without_rolling_back_line_credit() {
    let collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let repo = repository(&endpoint, true, true, NotesBackendKind::GitNotes);
    fs::create_dir_all(outbox(&repo)).unwrap();
    let sha = codex_commit(&repo);
    assert!(repo.read_authorship_note(&sha).is_some());
    let pending = repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    assert!(pending.contains("1 capture failures"), "{pending}");
    let status: Value = serde_json::from_str(&repo.git_ai(&["status", "--json"]).unwrap()).unwrap();
    assert_eq!(status["commit_links"]["capture_failures"], 1);
    assert_eq!(status["commit_links"]["unavailable"], true);
}

#[test]
fn amended_shas_make_distinct_links_even_when_patch_ids_match() {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let accept = collector
        .mock("POST", "/v1/logs")
        .with_status(200)
        .expect(2)
        .create();
    let repo = repository(&endpoint, true, true, NotesBackendKind::GitNotes);
    let original = codex_commit(&repo);
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    repo.git(&["commit", "--amend", "-m", "different subject"])
        .unwrap();
    repo.sync_daemon();
    let amended = repo.git(&["rev-parse", "HEAD"]).unwrap();
    assert_ne!(original, amended.trim());
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    accept.assert();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
    let mut query = conn
        .prepare("SELECT sha,payload FROM links WHERE state='sent' ORDER BY id")
        .unwrap();
    let records: Vec<_> = query
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].0, original);
    assert_eq!(records[1].0, amended.trim());
    let patches: Vec<_> = records
        .iter()
        .map(|(_, payload)| {
            let record: Value = serde_json::from_str(payload).unwrap();
            record["attributes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["key"] == "git_ai.commit.patch_id")
                .unwrap()["value"]["stringValue"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(patches[0], patches[1]);
}

// Exercise note migration rather than inferring a session from the current branch.
fn rewritten_links(kind: NotesBackendKind, operation: &str) {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let _logs = collector.mock("POST", "/v1/logs").with_status(200).create();
    let repo = repository(&endpoint, true, true, kind);
    let original = codex_commit(&repo);
    let second = if operation == "rebase" {
        let file = repo.path().join("extra.txt");
        checkpoint_codex(
            &repo,
            CodexHookInput::pre_file_edit(SESSION, repo.canonical_path(), "tool-2", &file),
        );
        fs::write(&file, "second change\n").unwrap();
        checkpoint_codex(
            &repo,
            CodexHookInput::post_file_edit(SESSION, repo.canonical_path(), "tool-2", &file),
        );
        repo.git(&["add", "extra.txt"]).unwrap();
        repo.git(&["commit", "-m", "second"]).unwrap();
        repo.sync_daemon();
        Some(repo.git(&["rev-parse", "HEAD"]).unwrap().trim().to_owned())
    } else {
        None
    };
    repo.git(&["branch", "topic"]).unwrap();
    repo.git(&["checkout", "-b", "other", &format!("{original}^")])
        .unwrap();
    fs::write(repo.path().join("other.txt"), "separate\n").unwrap();
    repo.git(&["add", "other.txt"]).unwrap();
    repo.git(&["commit", "-m", "independent base"]).unwrap();
    let unrelated = repo.git(&["rev-parse", "HEAD"]).unwrap().trim().to_owned();
    match operation {
        "rebase" => {
            repo.git(&["checkout", "topic"]).unwrap();
            repo.git(&["rebase", "other"]).unwrap();
        }
        "cherry-pick" => {
            repo.git(&["cherry-pick", &original]).unwrap();
        }
        "squash" => {
            repo.git(&["merge", "--squash", "topic"]).unwrap();
            repo.git(&["commit", "-m", "squashed"]).unwrap();
        }
        _ => unreachable!(),
    }
    repo.sync_daemon();
    let new_sha = repo.git(&["rev-parse", "HEAD"]).unwrap().trim().to_owned();
    assert_ne!(new_sha, original);
    repo.git_ai(&["await", "--timeout", "15"]).unwrap();
    let conn = git_ai::model::repository::sqlite::open_with_memory_limits(outbox(&repo)).unwrap();
    let mut stmt = conn
        .prepare("SELECT sha FROM links WHERE state='sent' AND session=?1 ORDER BY id")
        .unwrap();
    let shas: Vec<_> = stmt
        .query_map([SESSION], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(!shas.contains(&unrelated));
    if let Some(second) = second {
        let first = repo.git(&["rev-parse", "HEAD^"]).unwrap().trim().to_owned();
        assert_ne!(first, original);
        assert_ne!(second, new_sha);
        let mut expected = vec![original, second, first, new_sha];
        let mut actual = shas;
        actual.sort();
        expected.sort();
        assert_eq!(actual, expected, "{operation} {kind:?}");
    } else {
        assert_eq!(shas, [original, new_sha], "{operation} {kind:?}");
    }
    repo.filename("code.txt")
        .assert_committed_lines(crate::lines![
            "base".unattributed_human(),
            "sensitive content".ai()
        ]);
}

#[test]
fn rebased_session_links_follow_written_batches_for_each_backend() {
    for kind in [
        NotesBackendKind::GitNotes,
        NotesBackendKind::Sqlite,
        NotesBackendKind::Http,
    ] {
        rewritten_links(kind, "rebase");
    }
}

#[test]
fn cherry_pick_emits_only_the_replacement_association() {
    rewritten_links(NotesBackendKind::GitNotes, "cherry-pick");
}

#[test]
fn squash_emits_only_the_replacement_association() {
    rewritten_links(NotesBackendKind::GitNotes, "squash");
}

#[test]
fn a_revoked_repository_stays_queued_after_credential_repair() {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let reject = collector
        .mock("POST", "/v1/logs")
        .match_header("authorization", "Bearer fixture-only")
        .with_status(401)
        .create();
    let mut repo = repository(&endpoint, true, true, NotesBackendKind::GitNotes);
    codex_commit(&repo);
    repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    reject.assert();
    repo.patch_git_ai_config(|patch| patch.allowed_repositories = Some(vec![]));
    let denied = collector
        .mock("POST", "/v1/logs")
        .match_header("authorization", "Bearer replacement")
        .expect(0)
        .create();
    restart(&mut repo, &endpoint, "replacement");
    let metadata = repo.path().join(".git/ai");
    fs::rename(&metadata, repo.test_home_path().join("previous-metadata")).unwrap();
    let err = repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    assert!(err.contains("1 remaining"), "{err}");
    denied.assert();
    assert!(!metadata.exists(), "delivery initialized denied storage");
}

#[test]
fn local_status_reports_terminal_delivery_failures() {
    assert_failed_delivery(400, "");
}

#[test]
fn invalid_acknowledgement_keeps_commit_link_visible_as_failed() {
    assert_failed_delivery(200, r#"{"partialSuccess":"invalid"}"#);
}

fn assert_failed_delivery(status: usize, body: &'static str) {
    let mut collector = mockito::Server::new();
    let endpoint = format!("{}/v1/logs", collector.url());
    let reject = collector
        .mock("POST", "/v1/logs")
        .with_status(status)
        .with_body(body)
        .create();
    let repo = repository(&endpoint, true, true, NotesBackendKind::GitNotes);
    codex_commit(&repo);
    let err = repo.git_ai(&["await", "--timeout", "15"]).unwrap_err();
    assert!(err.contains("1 failed"), "{err}");
    reject.assert();
    let output = repo.git_ai(&["status", "--json"]).unwrap();
    let status: Value = serde_json::from_str(&output).unwrap();
    assert_eq!(status["commit_links"]["remaining"], 1);
    assert_eq!(status["commit_links"]["failed"], 1);
}
