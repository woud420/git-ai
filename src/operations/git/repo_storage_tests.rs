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
        "bad-range",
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
        let mut src = seed(&a, "h_b");
        if case == "bad-range" {
            src.files.get_mut("shared.txt").unwrap()[0].end_line = 2;
        }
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
        storage.rename_working_log("a", "b").unwrap();
        assert!(b.observed_file_snapshot().unwrap().is_empty());
        let archived = archives(&storage);
        assert_eq!(archived.len(), 1);
        for (side, expected) in [("source", 1), ("target", 3)] {
            let data = fs::read(archived[0].join(format!("{side}.json"))).unwrap();
            let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
            assert_eq!(json["checkpoints"].as_array().unwrap().len(), expected);
        }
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
    storage.rename_working_log("a", "b").unwrap();
    assert!(b.observed_file_snapshot().unwrap().is_empty());
    assert_eq!(archives(&storage).len(), 1);
}

#[test]
fn unclaimed_shared_changes_do_not_block_disjoint_pending_edits() {
    let (_tmp, storage, a, b) = logs();
    for (log, name, content) in [(&a, "alice", "before\n"), (&b, "bob", "after\n")] {
        let mut edit = snapshot(log, name, Some((1, name)));
        edit.entries[0].file = format!("{name}.txt");
        log.write_all_checkpoints(&[edit, snapshot(log, content, None)])
            .unwrap();
    }
    storage.rename_working_log("a", "b").unwrap();
    let entries = b.read_all_checkpoints().unwrap();
    assert_eq!(entries.len(), 4);
    let seen = b.observed_file_snapshot().unwrap();
    for id in ["alice", "bob"] {
        let file = format!("{id}.txt");
        assert_eq!(seen[&file], id);
        assert!(
            entries
                .iter()
                .flat_map(|c| &c.entries)
                .any(|e| e.file == file && e.line_attributions == attr(id))
        );
    }
    assert_eq!(seen["shared.txt"], "after\n");
    assert!(
        entries
            .iter()
            .flat_map(|c| &c.entries)
            .filter(|e| e.file == "shared.txt")
            .all(|e| e.line_attributions.is_empty())
    );
    assert!(archives(&storage).is_empty());
}

pub(super) fn archives(storage: &RepoStorage) -> Vec<PathBuf> {
    fs::read_dir(&storage.working_logs)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("old-merge-"))
        .map(|e| e.path())
        .collect()
}

#[test]
fn isolate_only_the_disputed_path_and_retain_both_histories() {
    let (_tmp, storage, a, b) = logs();
    for (log, id) in [(&a, "alice"), (&b, "bob")] {
        let mut edit = snapshot(log, id, Some((1, id)));
        let mut unique = edit.entries[0].clone();
        unique.file = format!("{id}.txt");
        edit.entries.push(unique);
        log.write_all_checkpoints(&[edit]).unwrap();
    }
    storage.rename_working_log("a", "b").unwrap();
    storage.rename_working_log("a", "b").unwrap();
    let entries = b.read_all_checkpoints().unwrap();
    assert_eq!(entries.len(), 2);
    let seen = b.observed_file_snapshot().unwrap();
    assert!(!seen.contains_key("shared.txt"));
    let archived = archives(&storage);
    assert_eq!(archived.len(), 1);
    for (cp, author) in entries.iter().zip(["alice", "bob"]) {
        assert_eq!(cp.delivery_id, Some(format!("delivery-{author}")));
        assert_eq!(cp.entries.len(), 1);
        assert_eq!(cp.entries[0].file, format!("{author}.txt"));
        assert_eq!(cp.entries[0].line_attributions, attr(author));
        assert_eq!(seen[&cp.entries[0].file], author);
        let bytes = fs::read(archived[0].join("blobs").join(&cp.entries[0].blob_sha)).unwrap();
        assert_eq!(bytes, author.as_bytes());
    }
    assert!(archived[0].join(".archived_at").is_file());
}

#[test]
fn conflicting_initial_claims_cannot_leave_the_prior_target_active() {
    let (_tmp, storage, a, b) = logs();
    for (log, author) in [(&a, "alice"), (&b, "bob")] {
        let mut initial = InitialAttributions::default();
        initial.files.insert("shared.txt".to_owned(), attr(author));
        initial.file_blobs.insert(
            "shared.txt".to_owned(),
            log.persist_file_version("same").unwrap(),
        );
        log.write_initial(initial).unwrap();
    }
    storage.rename_working_log("a", "b").unwrap();
    let active = b.read_initial_attributions();
    assert!(active.files.is_empty() && active.file_blobs.is_empty());
    let archive = &archives(&storage)[0];
    for (side, author) in [("source", "alice"), ("target", "bob")] {
        let data = fs::read(archive.join(format!("{side}.json"))).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&data).unwrap();
        assert_eq!(
            json["initial"]["files"]["shared.txt"][0]["author_id"],
            author
        );
    }
}

#[test]
fn disputed_delivery_replay_is_idempotent_in_both_directions() {
    for reverse in [false, true] {
        let (_tmp, storage, a, b) = logs();
        let c = storage.working_log_for_base_commit("c").unwrap();
        let mut delivery = snapshot(&a, "disputed\n", Some((1, "alice")));
        let mut kept = delivery.entries[0].clone();
        kept.file = "kept.txt".into();
        delivery.entries.push(kept);
        a.write_all_checkpoints(std::slice::from_ref(&delivery))
            .unwrap();
        b.write_all_checkpoints(&[snapshot(&b, "alternative\n", Some((1, "bob")))])
            .unwrap();
        storage.rename_working_log("a", "b").unwrap();
        c.persist_file_version("disputed\n").unwrap();
        let mut unrelated = snapshot(&c, "independent\n", Some((1, "charlie")));
        unrelated.entries[0].file = "new.txt".into();
        let (from, to) = if reverse { ("b", "c") } else { ("c", "b") };

        // A changed delivery still fails, even if it only changes an excluded claim.
        let mut altered = delivery.clone();
        altered.entries[0].line_attributions = attr("different");
        c.write_all_checkpoints(&[altered]).unwrap();
        assert!(storage.rename_working_log(from, to).is_err());
        assert!(c.dir.exists() && b.dir.exists());

        c.write_all_checkpoints(&[delivery, unrelated]).unwrap();
        storage.rename_working_log(from, to).unwrap();
        let active = storage.working_log_for_base_commit(to).unwrap();
        let seen = active.observed_file_snapshot().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen["kept.txt"], "disputed\n");
        assert_eq!(seen["new.txt"], "independent\n");
        assert_eq!(active.read_all_checkpoints().unwrap().len(), 3);
        assert_eq!(archives(&storage).len(), 1);
    }
}
