use super::*;

struct Source {
    repo: TestRepo,
    oid: String,
    note: String,
}

fn sources(count: usize) -> Vec<Source> {
    (0..count)
        .map(|index| {
            let (repo, oid, note) = attributed_source_with_message(&format!("source {index}"));
            Source { repo, oid, note }
        })
        .collect()
}

fn local_with_remotes(local: TestRepo, remotes: &[(&str, &Source)]) -> TestRepo {
    for (name, source) in remotes {
        add_remote(&local, name, &source.repo);
    }
    local
}

fn remote_command(repo: &TestRepo, args: &[&str]) -> Result<String, String> {
    run_fetch(repo, &[&["remote"], args].concat())
}

fn assert_imported(local: &TestRepo, source: &Source) {
    assert_eq!(
        local.read_authorship_note(&source.oid),
        Some(source.note.clone())
    );
    local.git(&["checkout", "--detach", &source.oid]).unwrap();
    local
        .filename("source.txt")
        .assert_committed_lines(lines!["human".human(), "remote ai".ai()]);
}

fn tracking_ref_exists(local: &TestRepo, remote: &str) -> bool {
    let prefix = format!("refs/remotes/{remote}/");
    !local
        .git_og(&["for-each-ref", "--format=%(refname)", &prefix])
        .unwrap()
        .trim()
        .is_empty()
}

#[test]
fn remote_update_imports_notes_from_each_fetched_remote() {
    let sources = sources(2);
    let local = TestRepo::new();
    fs::write(local.path().join("local.txt"), "local human\n").unwrap();
    local
        .git_ai(&["checkpoint", "mock_known_human", "local.txt"])
        .unwrap();
    let local_oid = local.stage_all_and_commit("local").unwrap().commit_sha;
    let local_note = local.read_authorship_note(&local_oid).unwrap();
    let local = local_with_remotes(local, &[("upstream", &sources[0]), ("other", &sources[1])]);

    remote_command(&local, &["update"]).unwrap();
    for source in &sources {
        assert_eq!(
            local.read_authorship_note(&source.oid),
            Some(source.note.clone())
        );
    }
    assert_eq!(
        local.read_authorship_note(&local_oid),
        Some(local_note.clone())
    );
    assert_eq!(
        local.git_og(&["rev-parse", "HEAD"]).unwrap().trim(),
        local_oid
    );
    assert!(
        local
            .git_og(&["status", "--porcelain"])
            .unwrap()
            .trim()
            .is_empty()
    );

    remote_command(&local, &["-v", "update", "--prune"]).unwrap();
    assert_eq!(local.read_authorship_note(&local_oid), Some(local_note));
    for source in &sources {
        assert_imported(&local, source);
    }
}

#[test]
fn remote_update_follows_git_remote_selection() {
    let sources = sources(3);
    for (config, args, expected) in [
        (
            Some(("remotes.pair", "a c")),
            vec!["update", "pair"],
            [true, false, true],
        ),
        (
            Some(("remotes.default", "b c")),
            vec!["update"],
            [false, true, true],
        ),
        (
            Some(("remote.b.skipDefaultUpdate", "true")),
            vec!["update"],
            [true, false, true],
        ),
        (None, vec!["update", "b"], [false, true, false]),
    ] {
        let local = local_with_remotes(
            TestRepo::new(),
            &[("a", &sources[0]), ("b", &sources[1]), ("c", &sources[2])],
        );
        if let Some((key, value)) = config {
            local.git_og(&["config", key, value]).unwrap();
        }
        remote_command(&local, &args).unwrap();
        for ((name, source), imported) in ["a", "b", "c"].iter().zip(&sources).zip(expected) {
            // Git's own selection decides which remotes were fetched.
            assert_eq!(
                tracking_ref_exists(&local, name),
                imported,
                "{args:?} {name}"
            );
            assert_eq!(
                local.read_authorship_note(&source.oid).is_some(),
                imported,
                "{args:?} {name}"
            );
        }
        for (source, imported) in sources.iter().zip(expected) {
            if imported {
                assert_imported(&local, source);
            }
        }
    }
}

#[test]
fn remote_update_syncs_completed_remotes_when_another_fails() {
    let sources = sources(2);
    let local = local_with_remotes(TestRepo::new(), &[("a", &sources[0])]);
    let missing = sources[0].repo.path().join("missing-repository");
    local
        .git_og(&["remote", "add", "broken", missing.to_str().unwrap()])
        .unwrap();
    add_remote(&local, "c", &sources[1].repo);

    let error = remote_command(&local, &["update"]).unwrap_err();
    assert!(error.contains("broken"), "{error}");
    assert!(tracking_ref_exists(&local, "a") && tracking_ref_exists(&local, "c"));
    for source in &sources {
        assert_imported(&local, source);
    }
}

#[test]
fn remote_update_leaves_notes_for_read_only_and_unproven_forms() {
    let sources = sources(2);
    let local = local_with_remotes(TestRepo::new(), &[("origin", &sources[0])]);
    for args in [
        vec![],
        vec!["-v"],
        vec!["show", "origin"],
        vec!["get-url", "origin"],
        // Git fetches a sole remote in-process and records no per-remote child.
        vec!["update"],
    ] {
        remote_command(&local, &args).unwrap();
        assert!(
            local.read_authorship_note(&sources[0].oid).is_none(),
            "unexpected sync for {args:?}"
        );
    }
    assert!(tracking_ref_exists(&local, "origin"));

    // A command-scoped URL rewrite redirects the children; a separate notes
    // fetch by remote name would contact a different repository.
    let local = local_with_remotes(TestRepo::new(), &[("a", &sources[0]), ("b", &sources[1])]);
    let rewrite = format!(
        "url.{}.insteadOf={}",
        sources[1].repo.path().display(),
        sources[0].repo.path().display()
    );
    run_fetch(&local, &["-c", &rewrite, "remote", "update"]).unwrap();
    let branch = format!("refs/remotes/a/{}", repos::test_repo::default_branchname());
    assert_eq!(
        local.git_og(&["rev-parse", &branch]).unwrap().trim(),
        sources[1].oid
    );
    for source in &sources {
        assert!(local.read_authorship_note(&source.oid).is_none());
    }
}

#[test]
fn remote_update_follows_renamed_removed_and_repointed_remotes() {
    let sources = sources(4);
    let local = local_with_remotes(
        TestRepo::new(),
        &[
            ("a", &sources[0]),
            ("b", &sources[1]),
            ("gone", &sources[2]),
        ],
    );
    local.git(&["remote", "rename", "a", "renamed"]).unwrap();
    local.git(&["remote", "remove", "gone"]).unwrap();
    let new_url = sources[3].repo.path().to_str().unwrap();
    local.git(&["remote", "set-url", "b", new_url]).unwrap();

    remote_command(&local, &["update"]).unwrap();
    assert!(tracking_ref_exists(&local, "renamed"));
    assert!(!tracking_ref_exists(&local, "a") && !tracking_ref_exists(&local, "gone"));
    assert_imported(&local, &sources[0]);
    assert_imported(&local, &sources[3]);
    // Neither the old URL of `b` nor the removed remote is contacted.
    assert!(local.read_authorship_note(&sources[1].oid).is_none());
    assert!(local.read_authorship_note(&sources[2].oid).is_none());
    let (_, log) = local.daemon_diagnostics();
    assert!(
        !log.contains("best-effort remote update notes sync failed"),
        "{log}"
    );
}

#[test]
fn remote_update_sqlite_backend_reads_imported_git_notes() {
    let sources = sources(2);
    let local = TestRepo::new_with_daemon_env_and_patch(&[], |patch| {
        patch.notes_backend = Some(NotesBackendConfig {
            kind: NotesBackendKind::Sqlite,
            backend_url: None,
        });
    });
    let local = local_with_remotes(local, &[("a", &sources[0]), ("b", &sources[1])]);

    remote_command(&local, &["update"]).unwrap();
    let db_path = local.test_home_path().join(".git-ai/internal/notes-db");
    for source in &sources {
        assert_imported(&local, source);
        assert_eq!(
            NotesDatabase::open_at_path(&db_path)
                .unwrap()
                .get_note(&source.oid)
                .unwrap()
                .map(|note| note.trim().to_owned()),
            Some(source.note.trim().to_owned())
        );
    }
}

#[test]
fn remote_update_respects_collection_policy_and_http_authority() {
    let sources = sources(2);
    let server = ReferenceServer::start("127.0.0.1:0").unwrap();
    let backend_url = server.base_url();
    for local in [
        TestRepo::new_with_daemon_env_and_patch(&[], |patch| {
            patch.allowed_repositories = Some(Vec::new());
        }),
        TestRepo::new_with_daemon_env(&[
            ("GIT_AI_NOTES_BACKEND_KIND", "http"),
            ("GIT_AI_NOTES_BACKEND_URL", &backend_url),
            ("GIT_AI_API_KEY", "remote-update-test-key"),
        ]),
    ] {
        let local = local_with_remotes(local, &[("a", &sources[0]), ("b", &sources[1])]);
        remote_command(&local, &["update"]).unwrap();
        assert!(tracking_ref_exists(&local, "a") && tracking_ref_exists(&local, "b"));
        let db_path = local.test_home_path().join(".git-ai/internal/notes-db");
        for source in &sources {
            assert!(local.read_authorship_note(&source.oid).is_none());
            assert!(
                NotesDatabase::open_at_path(&db_path)
                    .unwrap()
                    .get_note(&source.oid)
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn remote_update_process_count_is_one_notes_fetch_per_remote() {
    let mut counts = Vec::new();
    for commits in [1, 4] {
        let sources = sources(2);
        for source in &sources {
            for number in 2..=commits {
                let line = format!("remote ai {number}");
                fs::write(
                    source.repo.path().join("source.txt"),
                    format!("human\n{line}\n"),
                )
                .unwrap();
                source
                    .repo
                    .git_ai(&["checkpoint", "mock_ai", "source.txt"])
                    .unwrap();
                source
                    .repo
                    .stage_all_and_commit(&format!("source {number}"))
                    .unwrap();
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let log = directory.path().join("spawns.log");
        let local = local_with_remotes(
            TestRepo::new_with_daemon_env(&[("GIT_AI_SPAWN_LOG", log.to_str().unwrap())]),
            &[("a", &sources[0]), ("b", &sources[1])],
        );
        fs::write(&log, "").unwrap();
        remote_command(&local, &["update"]).unwrap();
        let spawns = fs::read_to_string(&log).unwrap();
        let commands: Vec<_> = spawns.lines().collect();
        println!("remote update sync Git processes for {commits} commits: {commands:?}");
        assert_eq!(
            commands
                .iter()
                .filter(|command| **command == "fetch")
                .count(),
            2,
            "{spawns}"
        );
        counts.push(commands.len());
        for source in &sources {
            let oid = source.repo.git_og(&["rev-parse", "HEAD"]).unwrap();
            assert_eq!(
                local.read_authorship_note(oid.trim()),
                source.repo.read_authorship_note(oid.trim())
            );
        }
    }
    println!("remote update sync Git process counts for 1/4 commits: {counts:?}");
    assert_eq!(counts[0], counts[1]);
}

reuse_tests_in_worktree!(remote_update_imports_notes_from_each_fetched_remote);
