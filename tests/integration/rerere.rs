use crate::repos::test_repo::TestRepo;
use git_ai::model::authorship_log_serialization::AuthorshipLog;
use std::fs;

const PATH: &str = "choice";
const SOLVED: &str = "base\nagreed\n";

fn conflict(repo: &TestRepo, autoupdate: bool) {
    let flag = if autoupdate {
        "--rerere-autoupdate"
    } else {
        "--no-rerere-autoupdate"
    };
    assert!(repo.git(&["merge", flag, "incoming"]).is_err());
    repo.sync_daemon();
}

fn record() -> TestRepo {
    record_in(TestRepo::new())
}

fn record_in(repo: TestRepo) -> TestRepo {
    repo.git(&["config", "rerere.enabled", "true"]).unwrap();
    repo.git(&["config", "merge.conflictstyle", "merge"])
        .unwrap();
    fs::write(repo.path().join(PATH), "base\ninitial\n").unwrap();
    repo.stage_all_and_commit("base").unwrap();
    let original = repo.current_branch();
    repo.git(&["checkout", "-b", "incoming"]).unwrap();
    fs::write(repo.path().join(PATH), "base\ntheirs\n").unwrap();
    repo.stage_all_and_commit("incoming").unwrap();
    repo.git(&["checkout", &original]).unwrap();
    fs::write(repo.path().join(PATH), "base\nours\n").unwrap();
    repo.stage_all_and_commit("local").unwrap();
    let ours = repo.git(&["rev-parse", "HEAD"]).unwrap();
    conflict(&repo, false);
    let unresolved = fs::read_to_string(repo.path().join(PATH)).unwrap();
    assert!(unresolved.contains("<<<<<<<"));
    repo.ai_edit(PATH, &unresolved, SOLVED);
    repo.git(&["rerere"]).unwrap();
    publish(&repo, "recorded resolution", &[2]);
    repo.git(&["branch", "recorded"]).unwrap();
    repo.git(&["reset", "--hard", ours.trim()]).unwrap();
    repo.sync_daemon();
    repo
}

fn check(repo: &TestRepo, lines: &[u32]) {
    publish(repo, "subsequent resolution", lines)
}

fn publish(repo: &TestRepo, message: &str, lines: &[u32]) {
    let commit = repo.stage_all_and_commit(message).unwrap();
    assert_eq!(claimed_lines(&commit.authorship_log, PATH), lines);
}

fn claimed_lines(log: &AuthorshipLog, path: &str) -> Vec<u32> {
    let mut found: Vec<_> = log
        .attestations
        .iter()
        .filter(|file| file.file_path == path)
        .flat_map(|file| &file.entries)
        .flat_map(|entry| &entry.line_ranges)
        .flat_map(|range| range.expand())
        .collect();
    found.sort_unstable();
    found
}

#[test]
fn exact_bytes_and_index_state_alone_cannot_prove_a_resolution_replay() {
    for autoupdate in [true, false] {
        let repo = record();
        conflict(&repo, autoupdate);
        assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
        let unmerged = repo.git(&["ls-files", "-u", PATH]).unwrap();
        assert_eq!(unmerged.lines().count(), if autoupdate { 0 } else { 3 });
        // We have no operation-bound identity for the preimage and postimage.
        // The recorded merge is still independently attributable.
        check(&repo, &[]);
        assert_original(&repo);
    }
}

#[test]
fn manual_resolution_must_not_inherit_an_earlier_claim() {
    let repo = record();
    conflict(&repo, false);
    assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
    fs::write(repo.path().join(PATH), "base\ndifferent\n").unwrap();
    check(&repo, &[]);
}

fn assert_original(repo: &TestRepo) {
    let original = repo.git(&["rev-parse", "recorded"]).unwrap();
    assert_ne!(
        original.trim(),
        repo.git(&["rev-parse", "HEAD"]).unwrap().trim()
    );
    let log = repo.require_authorship_log(original.trim());
    assert_eq!(claimed_lines(&log, PATH), [2]);
}

#[test]
fn direct_rerere_autoupdate_can_resolve_but_does_not_identify_a_writer() {
    let repo = record();
    repo.git(&["config", "rerere.enabled", "false"]).unwrap();
    conflict(&repo, false);
    repo.git(&["config", "rerere.enabled", "true"]).unwrap();
    assert!(
        fs::read_to_string(repo.path().join(PATH))
            .unwrap()
            .contains("<<<<<<<")
    );
    repo.git(&["rerere", "--rerere-autoupdate"]).unwrap();
    assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
    assert!(
        repo.git(&["ls-files", "-u", PATH])
            .unwrap()
            .trim()
            .is_empty()
    );
    check(&repo, &[]);
    assert_original(&repo);
}

#[test]
fn a_new_context_and_an_independent_checkpoint_are_kept_separate() {
    let repo = record();
    fs::write(repo.path().join(PATH), "new context\nbase\nours\n").unwrap();
    repo.stage_all_and_commit("surrounding edit").unwrap();
    conflict(&repo, false);
    assert_eq!(
        fs::read_to_string(repo.path().join(PATH)).unwrap(),
        "new context\nbase\nagreed\n"
    );
    repo.ai_edit("other", "", "separate AI\n");
    check(&repo, &[]);
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    let log = repo.require_authorship_log(head.trim());
    assert_eq!(claimed_lines(&log, "other"), [1]);
    assert_original(&repo);
}

#[test]
fn a_fresh_checkpoint_can_claim_a_new_edit_after_reuse() {
    for autoupdate in [true, false] {
        let repo = record();
        conflict(&repo, autoupdate);
        assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
        repo.git_ai(&["checkpoint", "human", PATH]).unwrap();
        fs::write(repo.path().join(PATH), "base\nagreed\nnew AI\n").unwrap();
        repo.git_ai(&["checkpoint", "mock_ai", PATH]).unwrap();
        check(&repo, &[3]);
        assert_original(&repo);
    }
}

#[test]
fn forgotten_resolution_and_manual_recreation_do_not_revive_a_claim() {
    let repo = record();
    conflict(&repo, false);
    assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
    repo.git(&["rerere", "forget", PATH]).unwrap();
    repo.git(&["rerere", "clear"]).unwrap();
    repo.git(&["rerere", "gc"]).unwrap();
    repo.git(&["merge", "--abort"]).unwrap();
    conflict(&repo, false);
    assert!(
        fs::read_to_string(repo.path().join(PATH))
            .unwrap()
            .contains("<<<<<<<")
    );
    // Even the exact same tree is possible with no surviving recorded solution.
    fs::write(repo.path().join(PATH), SOLVED).unwrap();
    check(&repo, &[]);
    assert_eq!(
        repo.git(&["rev-parse", "HEAD^{tree}"]).unwrap(),
        repo.git(&["rev-parse", "recorded^{tree}"]).unwrap()
    );
    assert_original(&repo);
}

#[test]
fn a_separate_unresolved_path_needs_its_own_resolution() {
    let repo = record();
    let main = repo.current_branch();
    repo.git(&["checkout", "incoming"]).unwrap();
    fs::write(repo.path().join("second"), "from incoming\n").unwrap();
    repo.stage_all_and_commit("their second file").unwrap();
    repo.git(&["checkout", &main]).unwrap();
    fs::write(repo.path().join("second"), "from main\n").unwrap();
    repo.stage_all_and_commit("our second file").unwrap();
    conflict(&repo, true);
    assert_eq!(fs::read_to_string(repo.path().join(PATH)).unwrap(), SOLVED);
    assert!(
        repo.git(&["ls-files", "-u", PATH])
            .unwrap()
            .trim()
            .is_empty()
    );
    assert_eq!(
        repo.git(&["ls-files", "-u", "second"])
            .unwrap()
            .lines()
            .count(),
        2
    );
    let conflict = fs::read_to_string(repo.path().join("second")).unwrap();
    assert!(conflict.contains("<<<<<<<"));
    repo.ai_edit("second", &conflict, "independent choice\n");
    check(&repo, &[]);
    let head = repo.git(&["rev-parse", "HEAD"]).unwrap();
    let log = repo.require_authorship_log(head.trim());
    assert_eq!(claimed_lines(&log, "second"), [1]);
    assert_original(&repo);
}

#[test]
fn a_changed_cached_postimage_cannot_supply_authorship() {
    let repo = record();
    // This fixture has one recorded conflict. Replace its postimage before reuse.
    let entries = fs::read_dir(repo.path().join(".git/rr-cache"))
        .unwrap()
        .map(|e| e.unwrap().path().join("postimage"))
        .filter(|p| p.is_file())
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    fs::write(&entries[0], "base\nchanged cached choice\n").unwrap();
    conflict(&repo, true);
    assert_eq!(
        fs::read_to_string(repo.path().join(PATH)).unwrap(),
        "base\nchanged cached choice\n"
    );
    repo.git_ai(&["checkpoint", "human", PATH]).unwrap();
    fs::write(
        repo.path().join(PATH),
        "base\nchanged cached choice\nnew AI\n",
    )
    .unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", PATH]).unwrap();
    check(&repo, &[3]);
    assert_original(&repo);
}

#[test]
#[ignore = "counts daemon Git processes in two dedicated repositories"]
fn merge_recovery_git_work_is_independent_of_file_count() {
    let temp = tempfile::tempdir().unwrap();
    let mut counts = Vec::new();
    for count in [1, 8] {
        let log = temp.path().join(format!("probe-{count}"));
        let repo = record_in(TestRepo::new_with_daemon_env(&[
            ("GIT_AI_SPAWN_LOG", log.to_str().unwrap()),
            ("GIT_AI_REWRITE_METRICS_EVENTS", "false"),
        ]));
        conflict(&repo, true);
        let paths: Vec<_> = std::iter::once(PATH.to_owned())
            .chain((1..count).map(|i| format!("extra-{i}")))
            .collect();
        for path in paths.iter().skip(1) {
            fs::write(repo.path().join(path), SOLVED).unwrap();
        }
        // An auto-staged result needs the explicit pre-edit hook scope.
        let mut args = vec!["checkpoint", "human"];
        args.extend(paths.iter().map(String::as_str));
        repo.git_ai(&args).unwrap();
        for path in &paths {
            fs::write(repo.path().join(path), format!("{SOLVED}new AI\n")).unwrap();
        }
        args[1] = "mock_ai";
        repo.git_ai(&args).unwrap();
        repo.git(&["add", "-A"]).unwrap();
        repo.sync_daemon_force();
        fs::write(&log, "").unwrap();
        let commit = repo.commit("multiple paths").unwrap();
        repo.sync_daemon_force();
        counts.push(fs::read_to_string(&log).unwrap().lines().count());
        assert_eq!(commit.authorship_log.attestations.len(), count);
        for file in &commit.authorship_log.attestations {
            assert_eq!(
                claimed_lines(&commit.authorship_log, &file.file_path),
                [3],
                "path {} of {count}",
                file.file_path
            );
        }
    }
    eprintln!("Git process counts for 1 and 8 paths: {counts:?}");
    assert!(counts[0] > 0);
    assert_eq!(counts[0], counts[1]);
}
