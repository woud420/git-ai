use super::*;

impl StackedMerge {
    fn run_gitlab(&self, remote: &Path) -> Output {
        run_real_git(&[
            "-C",
            path_str(self.remote.path()),
            "update-ref",
            "refs/merge-requests/2/head",
            &self.head_sha,
        ]);
        let mut api = mockito::Server::new();
        let _list = api
            .mock("GET", "/projects/1/merge_requests")
            .match_query(mockito::Matcher::Any)
            .with_body(
                serde_json::json!([{
                    "iid": 2, "source_project_id": 1, "target_project_id": 1,
                    "source_branch": "upper", "target_branch": self.base_branch,
                    "sha": self.head_sha, "squash_commit_sha": self.merge_sha, "squash": true,
                }])
                .to_string(),
            )
            .create();
        let _detail = api
            .mock("GET", "/projects/1/merge_requests/2")
            .with_body(serde_json::json!({"diff_refs": {"start_sha": self.base_sha}}).to_string())
            .create();

        // Keep the API on loopback and route both authenticated Git URLs to
        // the local bare repository, including the actual notes push.
        let url = url::Url::from_directory_path(remote).unwrap();
        let local = format!("url.{url}.insteadOf");
        let host = api.url();
        let job = host.replace("http://", "http://gitlab-ci-token:job@");
        let push = host.replace("http://", "http://oauth2:project@");
        self.ci
            .git_ai_command_without_pre_sync_for_test(
                &["ci", "gitlab", "run", "--no-cleanup"],
                &[
                    ("CI_PROJECT_ID", "1"),
                    ("CI_COMMIT_SHA", &self.merge_sha),
                    ("CI_PROJECT_PATH", "sample"),
                    ("CI_API_V4_URL", &host),
                    ("CI_SERVER_URL", &host),
                    ("CI_JOB_TOKEN", "job"),
                    ("GITLAB_TOKEN", "project"),
                    ("GIT_CONFIG_COUNT", "2"),
                    ("GIT_CONFIG_KEY_0", &local),
                    ("GIT_CONFIG_VALUE_0", &format!("{job}/sample.git")),
                    ("GIT_CONFIG_KEY_1", &local),
                    ("GIT_CONFIG_VALUE_1", &format!("{push}/sample.git")),
                    ("GIT_AUTHOR_NAME", "Test User"),
                    ("GIT_AUTHOR_EMAIL", "test@example.com"),
                    ("GIT_COMMITTER_NAME", "Test User"),
                    ("GIT_COMMITTER_EMAIL", "test@example.com"),
                ],
            )
            .output()
            .expect("run GitLab CI")
    }

    fn assert_gitlab_rewrite(&self) {
        let output = self.run_gitlab(self.remote.path());
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout)
                    .contains("GitLab CI: authorship rewritten successfully"),
            "GitLab CI failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        self.assert_remote_attribution();
        assert!(self.clone_path().join("lower.txt").exists());
    }
}

#[test]
fn gitlab_rewrites_after_target_branch_deletion() {
    let mr = StackedMerge::new("lower");
    mr.delete_base_branch();
    mr.assert_gitlab_rewrite();
}

#[test]
fn gitlab_rewrites_with_existing_target() {
    StackedMerge::new("lower").assert_gitlab_rewrite();
}

#[test]
fn gitlab_treats_an_option_like_target_as_a_branch() {
    StackedMerge::new("--not-a-fetch-option").assert_gitlab_rewrite();
}

#[test]
fn gitlab_rejects_an_unreachable_remote() {
    let mr = StackedMerge::new("lower");
    let output = mr.run_gitlab(&mr.ci.path().join("missing.git"));
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Failed to get GitLab CI context"));
    for output in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(output);
        assert!(!text.contains("gitlab-ci-token:job@"));
        assert!(!text.contains("oauth2:project@"));
    }
    let notes = run_real_git(&[
        "-C",
        path_str(mr.remote.path()),
        "notes",
        "--ref=ai",
        "list",
    ]);
    assert!(!notes.contains(&mr.merge_sha));
}
