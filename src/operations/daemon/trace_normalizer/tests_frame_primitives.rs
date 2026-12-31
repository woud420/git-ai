use crate::operations::daemon::trace_helpers::{
    trace_payload_time_ns, trace_token_is_git_executable,
    trace_token_is_git_executable_ascii_case_insensitive,
};

use super::TraceNormalizer;
use super::frame_helpers::{canonical_invocation, payload_timestamp_ns};
use super::tests_lifecycle::{MockBackend, atexit_payload, payload};
use crate::operations::daemon::TRACE_ROOT_REFLOG_START_OFFSETS_FIELD;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

#[test]
fn timestamp_aggregators_retain_distinct_precedence_and_fallback_semantics() {
    let conflicting = serde_json::json!({
        "time": "2026-06-09T22:47:40.822668Z",
        "ts": 7
    });
    assert_eq!(
        trace_payload_time_ns(&conflicting),
        Some(1_781_045_260_822_668_000)
    );
    assert_eq!(payload_timestamp_ns(&conflicting), 7);

    let negative_relative = serde_json::json!({"t_abs": -1.0});
    assert_eq!(trace_payload_time_ns(&negative_relative), None);
    assert_eq!(payload_timestamp_ns(&negative_relative), 0);

    assert_eq!(trace_payload_time_ns(&serde_json::json!({})), None);
    assert!(payload_timestamp_ns(&serde_json::json!({})) > 0);
}

#[test]
fn canonical_invocation_keeps_case_insensitive_executable_prefix_policy() {
    let executable = "C:/Program Files/Git/cmd/GIT.EXE";
    assert!(!trace_token_is_git_executable(executable));
    assert!(trace_token_is_git_executable_ascii_case_insensitive(
        executable
    ));

    let raw_argv = vec![
        executable.to_string(),
        "status".to_string(),
        "--short".to_string(),
    ];
    assert_eq!(
        canonical_invocation(&raw_argv, None),
        (Some("status".to_string()), vec!["--short".to_string()])
    );
}

/// `merge_reflog_start_offsets_from_payload` as it was when it copied a frame's
/// whole offset map before merging it.
fn reference_merge(merged: &mut HashMap<String, u64>, payload: &Value) {
    let copied: HashMap<String, u64> = payload
        .get(TRACE_ROOT_REFLOG_START_OFFSETS_FIELD)
        .and_then(Value::as_object)
        .map(|object| {
            object
                .iter()
                .filter_map(|(key, value)| value.as_u64().map(|offset| (key.clone(), offset)))
                .collect()
        })
        .unwrap_or_default();
    for (key, offset) in copied {
        merged.entry(key).or_insert(offset);
    }
}

#[test]
fn merging_reflog_start_offsets_matches_the_previous_implementation() {
    let offsets = [
        None,
        Some(json!(null)),
        Some(json!([1, 2])),
        Some(json!({})),
        Some(json!({"HEAD": 1, "common:refs/heads/main": 2})),
        Some(json!({"HEAD": 9, "common:refs/heads/topic": 3})),
        Some(json!({"HEAD": "9", "negative": -1, "fraction": 1.5, "text": "4"})),
        Some(json!({"negative": 5, "text": 6, "largest": u64::MAX})),
    ];
    for first in 0..offsets.len() {
        for step in [1, 3, 5, 7] {
            let mut frames = [
                payload("start", "root", 1),
                payload("def_repo", "root", 2),
                payload("def_repo", "root", 3),
                payload("cmd_name", "root", 4),
                payload("exit", "root", 5),
                atexit_payload("root", 6),
            ];
            frames[0]["argv"] = json!(["git", "commit"]);
            frames[1]["worktree"] = json!("/repo");
            frames[2]["repo"] = json!(2);
            frames[3]["name"] = json!("commit");

            let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));
            let mut expected = HashMap::new();
            let mut command = None;
            for (index, frame) in frames.iter_mut().enumerate() {
                if let Some(offsets) = &offsets[(first + index * step) % offsets.len()] {
                    frame[TRACE_ROOT_REFLOG_START_OFFSETS_FIELD] = offsets.clone();
                }
                reference_merge(&mut expected, frame);
                command = normalizer.ingest_payload(frame).unwrap();
            }
            assert_eq!(
                command.unwrap().reflog_start_offsets,
                expected,
                "first {first}, step {step}"
            );
        }
    }
}

fn stash_children(frames: &[Value]) -> Vec<String> {
    let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));
    for frame in [
        json!({"event":"start","sid":"root","argv":["git","stash","push"]}),
        json!({"event":"cmd_name","sid":"root","name":"stash"}),
    ]
    .iter()
    .chain(frames)
    {
        normalizer.ingest_payload(frame).unwrap();
    }
    normalizer
        .ingest_payload(&atexit_payload("root", 5))
        .unwrap()
        .unwrap()
        .observed_child_commands
}

#[test]
fn stash_cleanup_is_visible_once_with_or_without_the_child_connection() {
    for (argv, name) in [
        (
            json!([
                "git.exe",
                "reset",
                "--hard",
                "-q",
                "--no-recurse-submodules"
            ]),
            "reset",
        ),
        (json!(["git", "apply", "--index", "-R"]), "apply"),
        (json!(["git", "apply", "-R"]), "apply"),
    ] {
        let launch = json!({"event":"child_start","sid":"root","child_class":"?","use_shell":false,"argv":argv});
        let child = json!({"event":"cmd_name","sid":"root/cleanup","name":name});
        assert_eq!(stash_children(std::slice::from_ref(&launch)), [name]);
        assert_eq!(stash_children(&[launch.clone(), child.clone()]), [name]);
        assert_eq!(stash_children(&[child, launch]), [name]);
    }
}

#[test]
fn stash_cleanup_rejects_unrelated_launches() {
    assert!(stash_children(&[]).is_empty());
    for (key, value) in [
        ("sid", json!("root/nested")),
        ("use_shell", json!(true)),
        ("child_class", json!("hook")),
        ("cd", json!("elsewhere")),
        ("argv", json!(["git", "update-index", "--stdin"])),
        ("argv", json!(["git", "reset", "--soft", "HEAD"])),
        ("argv", json!(["git", "apply", "patch"])),
        ("argv", json!(["other", "apply", "-R"])),
    ] {
        let mut frame = json!({"event":"child_start","sid":"root","child_class":"?","use_shell":false,
                               "argv":["git","apply","-R"]});
        frame[key] = value;
        assert!(stash_children(&[frame]).is_empty());
    }
}
