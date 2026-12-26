use super::*;
use tempfile::TempDir;

use crate::model::working_log::{AgentId, WorkingLogEntry};
use crate::operations::authorship::virtual_attribution::VirtualAttributions;
use crate::operations::git::test_utils::TmpRepo;

fn attr(author: &str) -> Vec<LineAttribution> {
    vec![LineAttribution::new(1, 1, author.to_string(), None)]
}

#[test]
fn merge_preserves_both_initial_claims_and_each_unique_file() {
    let (_tmp, storage, a, b) = logs();
    for (log, unique, n, author) in [
        (&a, "old.txt", 1, "h_first"),
        (&b, "new.txt", 2, "ai_second"),
    ] {
        let mut initial = InitialAttributions::default();
        initial.files.insert(
            "shared.txt".into(),
            vec![LineAttribution::new(n, n, author.into(), None)],
        );
        initial.files.insert(unique.into(), attr(author));
        initial.file_blobs.insert(
            "shared.txt".into(),
            log.persist_file_version("one\ntwo\n").unwrap(),
        );
        initial
            .file_blobs
            .insert(unique.into(), log.persist_file_version(unique).unwrap());
        log.write_initial(initial).unwrap();
    }
    storage.rename_working_log("a", "b").unwrap();
    let merged = b.read_initial_attributions();
    assert_eq!(
        merged.files["shared.txt"],
        [
            LineAttribution::new(1, 1, "h_first".into(), None),
            LineAttribution::new(2, 2, "ai_second".into(), None)
        ]
    );
    let seen = b.observed_file_snapshot().unwrap();
    assert_eq!(seen["shared.txt"], "one\ntwo\n");
    for (name, id) in [("old.txt", "h_first"), ("new.txt", "ai_second")] {
        assert_eq!(merged.files[name], attr(id));
        assert_eq!(seen[name], name);
    }
}

pub(super) fn snapshot(
    log: &PersistedWorkingLog,
    content: &str,
    claim: Option<(u32, &str)>,
) -> Checkpoint {
    let (kind, lines) = match claim {
        None => (CheckpointKind::Human, vec![]),
        Some((n, id)) => (
            CheckpointKind::AiAgent,
            vec![LineAttribution::new(n, n, id.into(), None)],
        ),
    };
    let entry = WorkingLogEntry::new(
        "shared.txt".into(),
        log.persist_file_version(content).unwrap(),
        vec![],
        lines,
    );
    let mut cp = Checkpoint::new(kind, String::new(), "test".into(), vec![entry]);
    cp.timestamp = 123; // chronology must come from observations
    if let Some((_, id)) = claim {
        cp.agent_id = Some(AgentId {
            tool: "mock_ai".into(),
            id: id.into(),
            model: "unknown".into(),
        });
        cp.delivery_id = Some(format!("delivery-{id}"));
        cp.line_stats.additions = 1;
    }
    cp
}

#[test]
fn merge_replays_disjoint_claims_in_either_order() {
    let before = "one\ntwo\nthree\nfour\nfive\nsix\n";
    let early = format!("{before}first\n");
    let middle = early.replace("three\n", "untracked\nthree\n");
    let last = format!("second\n{middle}");
    for identical in [true, false] {
        for reverse in [false, true] {
            let tmp = TmpRepo::new().unwrap();
            let repo = tmp.gitai_repo();
            let left = tmp.commit_all("left").unwrap();
            let right = tmp.commit_all("right").unwrap();
            let a = repo.storage.working_log_for_base_commit(&left).unwrap();
            let b = repo.storage.working_log_for_base_commit(&right).unwrap();
            let (content, line) = if identical { (&last, 9) } else { (&early, 7) };
            a.write_all_checkpoints(&[
                snapshot(&a, before, None),
                snapshot(&a, content, Some((line, "first"))),
            ])
            .unwrap();
            b.write_all_checkpoints(&[
                snapshot(&b, &middle, None),
                snapshot(&b, &last, Some((1, "second"))),
            ])
            .unwrap();
            let (from, to) = if reverse {
                (&right, &left)
            } else {
                (&left, &right)
            };
            repo.storage.rename_working_log(from, to).unwrap();
            repo.storage.rename_working_log(from, to).unwrap();
            let reopened = repo.storage.working_log_for_base_commit(to).unwrap();
            let checkpoints = reopened.read_all_checkpoints().unwrap();
            assert_eq!(checkpoints.len(), 4);
            assert_eq!(
                checkpoints
                    .iter()
                    .map(|c| c.line_stats.additions)
                    .sum::<u32>(),
                2
            );
            assert_eq!(
                reopened.observed_file_snapshot().unwrap()["shared.txt"],
                last
            );
            let replay =
                VirtualAttributions::from_persisted_working_log(repo.clone(), to.clone(), None)
                    .unwrap();
            let lines = &replay.attributions["shared.txt"].1;
            assert_eq!(
                lines,
                &[
                    LineAttribution::new(1, 1, "second".into(), None),
                    LineAttribution::new(9, 9, "first".into(), None)
                ]
            );
            let tip = checkpoints.last().unwrap().entries.last().unwrap();
            for author in ["first", "second"] {
                let span = tip
                    .attributions
                    .iter()
                    .find(|a| a.author_id == author)
                    .unwrap();
                assert_eq!(last[span.start..span.end].trim(), author);
                assert!(
                    checkpoints
                        .iter()
                        .any(|c| c.delivery_id == Some(format!("delivery-{author}")))
                );
            }
        }
    }
}

pub(super) fn logs() -> (
    TempDir,
    RepoStorage,
    PersistedWorkingLog,
    PersistedWorkingLog,
) {
    let tmp = TempDir::new().unwrap();
    let storage = RepoStorage::for_repo_path(tmp.path(), tmp.path()).unwrap();
    let a = storage.working_log_for_base_commit("a").unwrap();
    let b = storage.working_log_for_base_commit("b").unwrap();
    (tmp, storage, a, b)
}

#[test]
fn merge_refuses_missing_or_malformed_evidence_before_publication() {
    for case in [
        "bad-initial",
        "no-blob",
        "bad-journal",
        "corrupt-blob",
        "conflict",
    ] {
        let (_tmp, storage, a, b) = logs();
        let seed = |log: &PersistedWorkingLog, author: &str| {
            let mut initial = InitialAttributions::default();
            initial.files.insert("shared.txt".into(), attr(author));
            initial.file_blobs.insert(
                "shared.txt".into(),
                log.persist_file_version("one\n").unwrap(),
            );
            initial
        };
        b.write_initial(seed(&b, "h_b")).unwrap();
        let mut src = seed(&a, if case == "conflict" { "a" } else { "h_b" });
        if case == "no-blob" {
            src.file_blobs.clear();
        }
        if case == "corrupt-blob" {
            fs::write(
                a.dir.join("blobs").join(&src.file_blobs["shared.txt"]),
                b"other",
            )
            .unwrap();
        }
        a.write_initial(src).unwrap();
        if case == "bad-initial" {
            fs::write(&a.initial_file, b"{").unwrap();
        }
        if case == "bad-journal" {
            fs::write(a.checkpoints_file(), b"{").unwrap();
        }
        let original = fs::read(&b.initial_file).unwrap();
        assert!(storage.rename_working_log("a", "b").is_err(), "{case}");
        assert!(a.dir.exists());
        assert_eq!(fs::read(&b.initial_file).unwrap(), original);
        assert!(!b.checkpoints_file().exists());
    }
}

#[test]
fn merge_same_base_is_a_noop_and_delivery_replay_is_idempotent() {
    let (_tmp, storage, a, b) = logs();
    let cp = snapshot(&a, "credit\n", Some((1, "alice")));
    b.persist_file_version("credit\n").unwrap();
    for log in [&a, &b] {
        log.write_all_checkpoints(std::slice::from_ref(&cp))
            .unwrap();
    }
    storage.rename_working_log("a", "a").unwrap();
    assert_eq!(a.read_all_checkpoints().unwrap().len(), 1);
    let mut changed = cp.clone();
    changed.line_stats.additions = 20;
    b.write_all_checkpoints(&[changed]).unwrap();
    assert!(storage.rename_working_log("a", "b").is_err());
    b.write_all_checkpoints(&[cp]).unwrap();
    storage.rename_working_log("a", "b").unwrap();
    assert_eq!(b.read_all_checkpoints().unwrap().len(), 1);
}

#[test]
fn merge_carries_known_human_byte_spans_past_untracked_fill() {
    use crate::model::attribution::Attribution;
    let (_tmp, storage, a, b) = logs();
    let mut first = snapshot(&a, "éx\n", Some((1, "h_user")));
    first.kind = CheckpointKind::KnownHuman;
    first.entries[0].line_attributions[0].overrode = Some("prior".into());
    first.entries[0]
        .attributions
        .push(Attribution::new(0, 2, "h_user".into(), 777));
    let mut later = snapshot(&b, "agent\néx\n", Some((1, "s_agent::t_trace")));
    later.entries[0].attributions = vec![
        Attribution::new(0, 6, "s_agent::t_trace".into(), 901),
        Attribution::new(6, 10, "human".into(), 900),
    ];
    a.write_all_checkpoints(&[first]).unwrap();
    b.write_all_checkpoints(&[snapshot(&b, "éx\n", None), later])
        .unwrap();
    storage.rename_working_log("a", "b").unwrap();
    let cps = b.read_all_checkpoints().unwrap();
    let merged = cps.last().unwrap().entries.last().unwrap();
    assert_eq!(
        merged.attributions,
        [
            Attribution::new(0, 6, "s_agent::t_trace".into(), 901),
            Attribution::new(6, 8, "h_user".into(), 777),
        ]
    );
    assert_eq!(
        merged.line_attributions[1],
        LineAttribution::new(2, 2, "h_user".into(), Some("prior".into()))
    );
}

#[test]
fn merge_never_guesses_a_repeated_removed_or_disputed_line() {
    for (boundary, intermediate, last, n) in [
        ("one\none\n", "one\none\n", "one\none\ntwo\n", 3),
        ("one\n", "other\n", "one\ntwo\n", 2),
        ("one\n", "one\n", "one\n", 1),
        ("new\n", "new\n", "new\ntwo\n", 2),
    ] {
        let (_tmp, storage, a, b) = logs();
        a.write_all_checkpoints(&[snapshot(&a, "one\n", Some((1, "alice")))])
            .unwrap();
        b.write_all_checkpoints(&[
            snapshot(&b, boundary, None),
            snapshot(&b, intermediate, None),
            snapshot(&b, last, Some((n, "bob"))),
        ])
        .unwrap();
        let before = [a.checkpoints_file(), b.checkpoints_file()].map(|p| fs::read(p).unwrap());
        assert!(storage.rename_working_log("a", "b").is_err());
        assert_eq!(
            [a.checkpoints_file(), b.checkpoints_file()].map(|p| fs::read(p).unwrap()),
            before
        );
    }
}

#[test]
fn merge_keeps_survivors_when_an_observed_edit_replaced_one_line() {
    let (_tmp, storage, a, b) = logs();
    let mut original = snapshot(&a, "keep\nremove\n", Some((1, "alice")));
    original.entries[0].line_attributions[0].end_line = 2;
    a.write_all_checkpoints(&[original]).unwrap();
    b.write_all_checkpoints(&[
        snapshot(&b, "keep\nremove\n", None),
        snapshot(&b, "keep\nnew\n", Some((2, "bob"))),
    ])
    .unwrap();
    storage.rename_working_log("a", "b").unwrap();
    let checkpoints = b.read_all_checkpoints().unwrap();
    assert_eq!(
        checkpoints
            .last()
            .unwrap()
            .entries
            .last()
            .unwrap()
            .line_attributions,
        [
            LineAttribution::new(1, 1, "alice".into(), None),
            LineAttribution::new(2, 2, "bob".into(), None)
        ]
    );
}

#[test]
fn merging_a_third_copy_of_the_last_delivery_preserves_the_projection() {
    let (_tmp, storage, a, b) = logs();
    let c = storage.working_log_for_base_commit("c").unwrap();
    let content = "one\ntwo\n";
    a.write_all_checkpoints(&[snapshot(&a, content, Some((1, "alice")))])
        .unwrap();
    let delivery = snapshot(&b, content, Some((2, "bob")));
    c.persist_file_version(content).unwrap();
    b.write_all_checkpoints(std::slice::from_ref(&delivery))
        .unwrap();
    c.write_all_checkpoints(&[delivery]).unwrap();
    storage.rename_working_log("a", "b").unwrap();
    storage.rename_working_log("b", "c").unwrap();
    let checkpoints = c.read_all_checkpoints().unwrap();
    assert_eq!(checkpoints.len(), 2);
    assert_eq!(
        checkpoints
            .last()
            .unwrap()
            .entries
            .last()
            .unwrap()
            .line_attributions
            .len(),
        2
    );
}

#[test]
fn identical_tips_do_not_revive_a_removed_then_retyped_line() {
    let (_tmp, storage, a, b) = logs();
    a.write_all_checkpoints(&[snapshot(&a, "one\ntwo\n", Some((1, "alice")))])
        .unwrap();
    b.write_all_checkpoints(&[
        snapshot(&b, "one\n", None),
        snapshot(&b, "other\n", None),
        snapshot(&b, "one\ntwo\n", Some((2, "bob"))),
    ])
    .unwrap();
    assert!(storage.rename_working_log("a", "b").is_err());
    assert!(a.dir.exists() && b.dir.exists());
}
