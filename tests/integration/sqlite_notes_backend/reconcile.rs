use super::*;
use git_ai::model::authorship_log_serialization::AuthorshipLog;
use std::path::Path;

fn cli(repo: &TestRepo, path: &Path, args: &[&str]) -> Result<String, String> {
    repo.git_ai_with_env_without_pre_sync_for_test(
        args,
        &[("GIT_AI_TEST_NOTES_DB_PATH", path.to_str().unwrap())],
    )
    .map_err(|e| e.to_string())
}

fn has_ai(repo: &TestRepo, path: &Path) -> bool {
    cli(repo, path, &["blame", "example.txt"])
        .unwrap()
        .lines()
        .find(|line| line.contains("AI line"))
        .unwrap()
        .to_lowercase()
        .contains("mock")
}

fn install_ref(repo: &TestRepo, head: &str, content: &str) {
    let fixture = repo.test_home_path().join("note.txt");
    fs::write(&fixture, content).unwrap();
    repo.git(&[
        "notes",
        "--ref=ai",
        "add",
        "-f",
        "-F",
        fixture.to_str().unwrap(),
        head,
    ])
    .unwrap();
}

fn ref_fixture(repo: &TestRepo, source: &Path, cache: &Path) -> (String, AuthorshipLog) {
    let head = commit_with_ai_line(repo);
    let note = NotesDatabase::open_at_path(source)
        .unwrap()
        .get_note(&head)
        .unwrap()
        .unwrap();
    install_ref(repo, &head, &note);
    assert!(has_ai(repo, cache));
    let mut empty = AuthorshipLog::deserialize_from_string(&note).unwrap();
    assert_eq!(empty.metadata.base_commit_sha, head);
    empty.attestations.clear();
    (head, empty)
}

#[test]
fn native_edit_refreshes_only_the_explicit_refs_cache() {
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, empty) = ref_fixture(&repo, &primary, &cache);
    install_ref(&repo, &head, &empty.serialize_to_string().unwrap());
    assert!(
        has_ai(&repo, &cache),
        "a native change alone is not consent"
    );
    for _ in 0..2 {
        cli(&repo, &cache, &["notes", "reconcile", &head]).unwrap();
        assert!(!has_ai(&repo, &cache));
    }
    assert!(cli(&repo, &primary, &["notes", "reconcile", &head]).is_err());
    assert!(has_ai(&repo, &primary));
}

#[test]
fn mixed_case_native_note_paths_are_not_deletions_or_unique_when_duplicated() {
    use crate::repos::test_repo::run_raw_git_plumbing;
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, _) = ref_fixture(&repo, &primary, &cache);
    let git = |args: &[&str], input: Option<&str>| {
        run_raw_git_plumbing(repo.path(), args, input.map(str::as_bytes))
            .trim()
            .to_owned()
    };
    let blob = git(&["notes", "--ref=ai", "list", &head], None);
    let upper = format!("100644 blob {blob}\t{}\n", head.to_ascii_uppercase());
    let publish = |entries: &str| {
        let tree = git(&["mktree"], Some(entries));
        let tip = git(&["commit-tree", &tree, "-m", "native note layout"], None);
        git(&["update-ref", "refs/notes/ai", &tip], None);
    };

    publish(&upper);
    assert_eq!(git(&["notes", "--ref=ai", "list", &head], None), blob);
    cli(&repo, &cache, &["notes", "reconcile", &head]).unwrap();
    let db = NotesDatabase::open_at_path(&cache).unwrap();
    assert!(db.get_note(&head).unwrap().is_some());

    publish(&format!("{upper}100644 blob {blob}\t{head}\n"));
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    assert!(db.get_note(&head).unwrap().is_some());
}

#[test]
fn native_removal_evicts_a_warm_ref_hit_and_preserves_primary_attribution() {
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, _) = ref_fixture(&repo, &primary, &cache);
    repo.git(&["notes", "--ref=ai", "remove", &head]).unwrap();
    assert!(has_ai(&repo, &cache));
    cli(&repo, &cache, &["notes", "reconcile", &head]).unwrap();
    assert!(
        NotesDatabase::open_at_path(&cache)
            .unwrap()
            .get_note(&head)
            .unwrap()
            .is_none()
    );
    assert!(!has_ai(&repo, &cache));
    assert!(has_ai(&repo, &primary));
}

#[test]
fn unrelated_notes_malformed_text_and_copied_metadata_leave_the_cache_alone() {
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, mut empty) = ref_fixture(&repo, &primary, &cache);
    repo.git(&["notes", "--ref=other", "add", "-m", "unrelated", &head])
        .unwrap();
    cli(&repo, &cache, &["notes", "reconcile", &head]).unwrap();
    repo.git(&["notes", "--ref=ai", "append", "-m", "extra", &head])
        .unwrap();
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    empty.metadata.base_commit_sha = "0".repeat(head.len());
    install_ref(&repo, &head, &empty.serialize_to_string().unwrap());
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    assert!(has_ai(&repo, &cache));
}

#[test]
fn refresh_is_scoped_to_a_commit_on_the_authorized_sqlite_backend() {
    let (mut repo, dir, source) = sqlite_backend_repo();
    let (head, _) = ref_fixture(&repo, &source, &dir.path().join("seed"));
    let other = dir.path().join("unopened");
    let blob = repo.git(&["rev-parse", "HEAD:example.txt"]).unwrap();
    for input in ["HEAD", blob.trim(), &"0".repeat(head.len())] {
        assert!(cli(&repo, &other, &["notes", "reconcile", input]).is_err());
    }
    assert!(!other.exists());
    for kind in [
        NotesBackendKind::GitNotes,
        NotesBackendKind::Http,
        NotesBackendKind::Sqlite,
    ] {
        repo.patch_git_ai_config(|patch| {
            patch.notes_backend = Some(NotesBackendConfig {
                kind,
                backend_url: (kind == NotesBackendKind::Http)
                    .then(|| "http://127.0.0.1:1".to_owned()),
            });
            if kind == NotesBackendKind::Sqlite {
                patch.allowed_repositories = Some(vec![]);
            }
        });
        let error = cli(&repo, &other, &["notes", "reconcile", &head]).unwrap_err();
        let expected = if kind == NotesBackendKind::Sqlite {
            "collection policy"
        } else {
            "SQLite backend"
        };
        assert!(error.contains(expected), "{error}");
        assert!(!other.exists());
    }
}

#[test]
fn queue_and_remote_cache_supersede_a_warm_ref_hit() {
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, _) = ref_fixture(&repo, &primary, &cache);
    let mut db = NotesDatabase::open_at_path(&cache).unwrap();
    db.cache_synced_notes(&[(head.clone(), "remote".to_owned())])
        .unwrap();
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    assert_eq!(db.get_note(&head).unwrap().as_deref(), Some("remote"));
    db.upsert_note(&head, "pending").unwrap();
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    assert_eq!(db.get_note(&head).unwrap().as_deref(), Some("pending"));
    assert_eq!(db.count_pending_uploadable().unwrap(), 1);
}

#[test]
fn a_missing_ref_is_not_a_deletion_and_a_dropped_attestation_is_not_an_edit() {
    let (repo, dir, primary) = sqlite_backend_repo();
    let cache = dir.path().join("cache");
    let (head, empty) = ref_fixture(&repo, &primary, &cache);
    let second = dir.path().join("second");
    cli(&repo, &second, &["notes", "reconcile", &head]).unwrap();
    assert!(has_ai(&repo, &second));
    let malformed = format!("orphan.txt\n{}", empty.serialize_to_string().unwrap());
    install_ref(&repo, &head, &malformed);
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    repo.git(&["update-ref", "-d", "refs/notes/ai"]).unwrap();
    assert!(cli(&repo, &cache, &["notes", "reconcile", &head]).is_err());
    assert!(has_ai(&repo, &cache));
}
