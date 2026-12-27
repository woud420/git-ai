//! One set of remote and HEAD cases exercises all four metric producers.
use crate::bash_attribution::{
    claude_model_transcript, prepare_edge_recovery, wait_for_edge_recovery_metric,
};
use crate::commit_metric_metadata::{
    committed_metric_for_commit, isolated_metrics_db_path, sparse_str,
};
use crate::repos::test_repo::TestRepo;
use git_ai::metrics::{PosEncoded, attrs::attr_pos, events::checkpoint_pos, types::MetricEventId};
use git_ai::model::repository::metrics_db::MetricsDatabase;
use git_ai::model::working_log::AgentId;
use git_ai::operations::daemon::checkpoint::build_agent_usage_attrs;
use git_ai::operations::git::repository::find_repository_in_path;
use std::path::Path;

const URL: &str = "https://example.invalid/org/project";
const SESSION: &str = "repo-context-session";

fn agent() -> AgentId {
    AgentId {
        id: SESSION.into(),
        tool: "claude".into(),
        model: "claude-sonnet-4".into(),
    }
}

#[test]
fn agent_usage_without_repository_preserves_identity_and_omits_context() {
    let identity = agent();
    let attrs = build_agent_usage_attrs(None, &identity);
    assert_eq!(attrs.tool, Some(Some(identity.tool)));
    assert_eq!(attrs.model, Some(Some(identity.model)));
    assert_eq!(attrs.external_session_id, Some(Some(identity.id)));
    assert!(matches!(attrs.session_id, Some(Some(ref id)) if !id.is_empty()));
    assert!(attrs.prompt_id.is_none());
    assert!(attrs.repo_url.is_none());
    assert!(attrs.branch.is_none());
}

fn check_context(remote: Option<&str>, expected_url: Option<&str>, detached: bool) {
    let (_state, path) = isolated_metrics_db_path();
    let repo = TestRepo::new_with_daemon_env(&[("GIT_AI_TEST_METRICS_DB_PATH", &path)]);
    let file = "edge.txt";
    repo.commit_untracked_file(file, "base", "baseline");
    if detached {
        repo.git(&["checkout", "--detach"]).unwrap();
    }
    if let Some(url) = remote {
        repo.git_og(&["remote", "add", "origin", url]).unwrap();
    }
    let opened = find_repository_in_path(repo.path().to_str().unwrap()).unwrap();
    let usage = build_agent_usage_attrs(Some(&opened), &agent());
    let transcript = claude_model_transcript();
    prepare_edge_recovery(&repo, file, transcript.path(), SESSION);
    let commit = repo.stage_all_and_commit("recover edge").unwrap();
    let recovered = wait_for_edge_recovery_metric(&path, file);
    let committed = committed_metric_for_commit(&path, &commit.commit_sha);
    let checkpoint = MetricsDatabase::open_at_path(Path::new(&path))
        .unwrap()
        .get_metric_history(0, None, &[MetricEventId::Checkpoint as u16])
        .unwrap()
        .into_iter()
        .map(|row| row.event)
        .find(|event| {
            sparse_str(&event.attrs, attr_pos::EXTERNAL_SESSION_ID) == Some(SESSION)
                && sparse_str(&event.values, checkpoint_pos::CHECKPOINT_TYPE)
                    != Some("recovered_edge_extension")
        })
        .expect("ordinary checkpoint");

    let branch = if detached { "HEAD" } else { "main" };
    for (name, attrs) in [
        ("agent usage", usage.to_sparse()),
        ("checkpoint", checkpoint.attrs),
        ("committed", committed.attrs),
        ("recovered", recovered.attrs),
    ] {
        assert_eq!(sparse_str(&attrs, attr_pos::BRANCH), Some(branch), "{name}");
        assert_eq!(
            sparse_str(&attrs, attr_pos::REPO_URL),
            expected_url,
            "{name}"
        );
        assert_eq!(
            attrs.contains_key(&attr_pos::REPO_URL.to_string()),
            expected_url.is_some(),
            "{name}"
        );
        assert!(
            !serde_json::to_string(&attrs)
                .unwrap()
                .contains("fixture-password")
        );
    }
}

macro_rules! context_case {
    ($name:ident, $remote:expr, $expected:expr) => {
        #[test]
        fn $name() {
            for detached in [false, true] {
                check_context($remote, $expected, detached);
            }
        }
    };
}

context_case!(ssh, Some("git@example.invalid:org/project.git"), Some(URL));
context_case!(
    https,
    Some("https://example.invalid/org/project.git/"),
    Some(URL)
);
context_case!(
    credentials,
    Some("https://fixture:fixture-password@example.invalid/org/project.git"),
    Some(URL)
);
context_case!(missing, None, None);
context_case!(malformed, Some("https://"), None);
context_case!(local_path, Some("../local.git"), None);
