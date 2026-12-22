use super::*;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

mod reference;

const TIME: &str = "2026-06-09T22:47:40.822668Z";
const COMMANDS: &[&[&str]] = &[
    &["git", "commit", "-m", "two words"],
    &["/usr/bin/git", "-c", "user.name=a", "commit", "--amend"],
    &["git", "-C", "/", "commit", "--dry-run"],
    &["git", "status", "--porcelain=v2"],
    &["git", "stash"],
    &["git", "stash", "list"],
    &["git", "branch"],
    &["git", "branch", "topic"],
    &["git", "tag", "-l"],
    &["git", "worktree", "add", "../linked"],
    &["git", "rebase", "--onto", "main", "topic~2", "topic"],
    &["git", "push", "origin", "main"],
    &["git", "fetch-pack", "--all", "."],
    &["git", "send-pack", "."],
    &["git", "restore", "file.txt"],
    &["git", "mv", "--", "nested/file.txt", "."],
    &["git", "bisect", "start"],
    &["git", "clone", "source", "target"],
    &["git", "init"],
    &["git", "up"],
    &["git", "--version"],
    &["git"],
    &[],
];

fn seed_repository(worktree: &Path, branches: usize) {
    let git_dir = worktree.join(".git");
    crate::operations::git::test_utils::seed_valid_git_dir(&git_dir);
    std::fs::create_dir_all(git_dir.join("logs/refs/heads")).unwrap();
    std::fs::write(git_dir.join("logs/HEAD"), "existing reflog entry\n").unwrap();
    for branch in 0..branches {
        std::fs::write(
            git_dir.join(format!("logs/refs/heads/topic-{branch}")),
            "entry\n".repeat(branch + 1),
        )
        .unwrap();
    }
}

/// The frames of one command and of a child that works in another repository.
/// Every root `start` carries a time, because the fallback is the wall clock.
fn command_frames(sid: &str, argv: &[&str], worktree: &Path, other: &Path) -> Vec<Value> {
    let child = format!("{sid}/child");
    let argv = argv.iter().map(ToString::to_string).collect::<Vec<_>>();
    let name = trace_argv_primary_command(&argv).unwrap_or("_run_dashed_".to_string());
    vec![
        json!({"event": "version", "sid": sid, "time": TIME, "evt": "4"}),
        json!({"event": "start", "sid": sid, "time": TIME, "argv": argv}),
        json!({"event": "def_repo", "sid": sid, "time": TIME, "repo": 2, "worktree": other}),
        json!({"event": "def_repo", "sid": sid, "time": TIME, "repo": 1, "worktree": worktree}),
        json!({"event": "cmd_name", "sid": sid, "time": TIME, "name": name}),
        json!({"event": "region_enter", "sid": sid, "time": TIME, "repo": 1, "category": "index",
            "label": "do_read_index"}),
        json!({"event": "child_start", "sid": sid, "time": TIME, "child_id": 0,
            "argv": ["git", "rev-parse", "HEAD"]}),
        json!({"event": "child_start", "sid": sid, "time": TIME, "child_id": 1,
            "argv": ["git", "maintenance", "run"]}),
        json!({"event": "start", "sid": child, "time": TIME, "argv": ["git", "gc", 7, "--auto"]}),
        json!({"event": "def_repo", "sid": child, "time": TIME, "repo": 1, "worktree": other}),
        json!({"event": "cmd_name", "sid": child, "time": TIME, "name": "gc"}),
        json!({"event": "cmd_name", "sid": child, "time": TIME, "name": "rev-parse"}),
        json!({"event": "atexit", "sid": child, "time": TIME, "code": 0}),
        json!({"event": "data", "sid": sid, "time": TIME, "key": "read/version", "value": "2"}),
        json!({"event": "exit", "sid": sid, "time": TIME, "code": 0}),
        json!({"event": "atexit", "sid": sid, "time": TIME, "code": 0}),
    ]
}

/// Frames Git does not write, and frames that already carry injected context.
fn unusual_frames(sid: &str, worktree: &Path) -> Vec<Value> {
    vec![
        json!({"event": "version"}),
        json!({"event": "start", "sid": 7, "argv": ["git", "commit"]}),
        json!({"sid": sid, "worktree": worktree}),
        json!({"event": "data", "sid": sid, "cwd": worktree}),
        json!({"event": "data", "sid": sid, "repo_working_dir": worktree}),
        json!({"event": "data", "sid": sid, "argv": []}),
        json!({"event": "data", "sid": sid, "argv": [null, 7]}),
        json!({
            "event": "data", "sid": sid,
            (TRACE_ROOT_STARTED_AT_NS_FIELD): 1,
            (TRACE_ROOT_REFLOG_START_OFFSETS_FIELD): {"claimed": 2},
            (TRACE_ROOT_WORKTREE_FIELD): worktree,
        }),
    ]
}

fn shuffle<T>(items: &mut [T], mut seed: u64) {
    for index in (1..items.len()).rev() {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        items.swap(index, (seed >> 33) as usize % (index + 1));
    }
}

/// Ingests each frame with the previous code and with the current code, and
/// requires the same decision, the same payload and the same ingress state.
#[derive(Default)]
struct Comparison {
    queued: usize,
    dropped: usize,
    with_offsets: usize,
}

impl Comparison {
    fn run(&mut self, frames: &[Value], finished_root_every: usize) {
        let reference = ActorDaemonCoordinator::new();
        let current = ActorDaemonCoordinator::new();
        for (index, frame) in frames.iter().enumerate() {
            let mut expected = frame.clone();
            let mut actual = frame.clone();
            let enqueue = reference.reference_prepare_trace_payload(&mut expected);
            assert_eq!(
                current.prepare_trace_payload_for_ingest(&mut actual),
                enqueue,
                "frame {index}: {frame}"
            );
            assert_eq!(actual, expected, "frame {index}: {frame}");
            assert_same_ingress(&reference, &current, index);
            self.queued += usize::from(enqueue);
            self.dropped += usize::from(!enqueue);
            self.with_offsets += usize::from(
                actual[TRACE_ROOT_REFLOG_START_OFFSETS_FIELD]
                    .as_object()
                    .is_some_and(|offsets| offsets.len() > 1),
            );
            // The ingest worker clears a finished root between two frames.
            if index % finished_root_every == finished_root_every - 1
                && let Some(sid) = frame["sid"].as_str()
            {
                for coordinator in [&reference, &current] {
                    coordinator
                        .clear_trace_root_tracking(trace_root_sid(sid))
                        .unwrap();
                }
            }
        }
    }
}

fn assert_same_ingress(
    reference: &ActorDaemonCoordinator,
    current: &ActorDaemonCoordinator,
    index: usize,
) {
    let expected = reference.trace_ingress_state.lock().unwrap();
    let actual = current.trace_ingress_state.lock().unwrap();
    macro_rules! assert_same {
        ($($field:ident),+ $(,)?) => {
            $(assert_eq!(
                actual.$field, expected.$field,
                "{} after frame {index}", stringify!($field)
            );)+
        };
    }
    assert_same!(
        roots_seen_own_start,
        root_worktrees,
        root_families,
        root_argv,
        root_started_at_ns,
        root_reflog_start_offsets,
        root_mutating,
        root_target_repo_only,
        root_definitely_read_only,
    );
    // The activity times are wall-clock readings.
    assert_eq!(
        actual.root_last_activity_ns.keys().collect::<BTreeSet<_>>(),
        expected
            .root_last_activity_ns
            .keys()
            .collect::<BTreeSet<_>>(),
        "root_last_activity_ns after frame {index}"
    );
}

fn corpus(worktree: &Path, other: &Path) -> Vec<Vec<Value>> {
    COMMANDS
        .iter()
        .enumerate()
        .flat_map(|(index, argv)| {
            // The second sid is one that ingestion gives to a routed child.
            [format!("R{index}"), format!("P{index}|C")].map(|sid| {
                let mut frames = command_frames(&sid, argv, worktree, other);
                frames.splice(5..5, unusual_frames(&sid, worktree));
                frames
            })
        })
        .collect()
}

fn repositories(temp: &Path) -> (PathBuf, PathBuf) {
    let worktree = temp.join("worktree");
    let other = temp.join("other");
    seed_repository(&worktree, 5);
    seed_repository(&other, 2);
    (worktree, other)
}

#[tokio::test]
async fn preparing_a_frame_matches_the_previous_implementation() {
    let temp = tempfile::tempdir().unwrap();
    let (worktree, other) = repositories(temp.path());
    let commands = corpus(&worktree, &other);
    let mut comparison = Comparison::default();

    for frames in &commands {
        comparison.run(frames, usize::MAX);
        let mut reversed = frames.clone();
        reversed.reverse();
        comparison.run(&reversed, usize::MAX);
    }
    // Connections are read concurrently, so frames of different roots
    // interleave and a child's can arrive before or after its root's.
    for seed in 0..8 {
        let mut frames = commands.concat();
        shuffle(&mut frames, seed);
        comparison.run(&frames, if seed % 2 == 0 { usize::MAX } else { 5 });
    }

    assert!(comparison.queued > 1000, "{}", comparison.queued);
    assert!(comparison.dropped > 1000, "{}", comparison.dropped);
    assert!(comparison.with_offsets > 100, "{}", comparison.with_offsets);
}
