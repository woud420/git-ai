use super::*;
use std::collections::BTreeMap;
use std::io::Cursor;

#[tokio::test]
async fn invalid_trace_bytes_stop_admission_and_release_unidentified_connection() {
    let coordinator = Arc::new(ActorDaemonCoordinator::new());
    coordinator.trace_unidentified_connection_opened().unwrap();
    let reader = TraceReader::new(Cursor::new([0xff, b'\n']));
    assert!(
        handle_trace_connection_actor_reader(reader, coordinator.clone(), BTreeMap::new()).is_err()
    );
    assert!(coordinator.is_shutting_down());
    assert!(
        !coordinator
            .accepting_checkpoints
            .load(std::sync::atomic::Ordering::Acquire)
    );
    assert_eq!(
        coordinator
            .trace_ingress_state
            .lock()
            .unwrap()
            .unidentified_open_connections,
        0
    );
}

#[tokio::test]
async fn worker_read_error_releases_its_existing_root_registration() {
    struct BrokenReader;
    impl Read for BrokenReader {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::ConnectionReset.into())
        }
    }
    let coordinator = Arc::new(ActorDaemonCoordinator::new());
    coordinator.trace_root_connection_opened("root").unwrap();
    let reader = TraceReader::new(BrokenReader);
    assert!(
        handle_trace_connection_actor_reader(
            reader,
            coordinator.clone(),
            BTreeMap::from([("root".to_string(), true)])
        )
        .is_err()
    );
    assert!(
        !coordinator
            .trace_ingress_state
            .lock()
            .unwrap()
            .root_open_connections
            .contains_key("root")
    );
    assert!(!coordinator.is_shutting_down());
    coordinator.request_shutdown();
}

#[tokio::test]
async fn non_object_json_lines_are_ignored_without_stopping_the_daemon() {
    let coordinator = Arc::new(ActorDaemonCoordinator::new());
    coordinator.start_trace_ingest_worker().unwrap();
    let mut roots = BTreeMap::new();
    for line in ["[]", "42", "\"x\"", "null", "true"] {
        assert!(
            process_trace_connection_line(line, coordinator.clone(), &mut roots)
                .unwrap()
                .is_none(),
            "{line} is not a trace frame"
        );
    }
    // A frame without an ingest sequence would stop the worker, so prove it
    // still drains a real frame queued behind the ignored lines.
    coordinator
        .enqueue_trace_payload(serde_json::json!({"event": "version", "sid": "root"}))
        .unwrap();
    coordinator.wait_for_trace_ingest_processed_through().await;
    assert!(!coordinator.is_shutting_down());
    assert!(roots.is_empty());
    coordinator.request_shutdown();
}

#[cfg(not(windows))]
#[tokio::test]
async fn dashed_helper_yields_the_listener_before_its_wait_status() {
    let coordinator = Arc::new(ActorDaemonCoordinator::new());
    coordinator.start_trace_ingest_worker().unwrap();
    coordinator.trace_unidentified_connection_opened().unwrap();
    // Dashed scripts have no root def_repo. Their Git writers use separate
    // connections that must be accepted while the helper is running.
    let frames = br#"{"event":"start","sid":"r","argv":["git","mergetool","--","f"]}
{"event":"cmd_name","sid":"r","name":"_run_dashed_"}
{"event":"child_start","sid":"r","child_class":"dashed","argv":["git-mergetool","--","f"]}
{"event":"child_exit","sid":"r","code":0}
"#;
    let mut reader = TraceReader::new(Cursor::new(frames));
    let mut roots = BTreeMap::new();
    let result =
        bootstrap_trace_connection_actor_reader(&mut reader, coordinator.clone(), &mut roots)
            .unwrap();
    assert!(matches!(result, TraceConnectionBootstrap::Continue));
    assert!(reader.read_line().unwrap().unwrap().contains("child_exit"));
    finalize_trace_connection_roots(coordinator.clone(), roots).unwrap();
    coordinator.request_shutdown();
}

#[tokio::test]
async fn late_writer_frames_reach_the_worker_without_reopening_the_helper() {
    for name in ["merge-index", "merge-one-file", "mergetool", "commit"] {
        let coordinator = ActorDaemonCoordinator::new();
        let root = "r";
        coordinator.trace_root_connection_opened(root).unwrap();
        for mut frame in [
            serde_json::json!({"event":"start","sid":root,"argv":["git",name]}),
            serde_json::json!({"event":"atexit","sid":root,"code":0}),
        ] {
            assert!(coordinator.prepare_trace_payload_for_ingest(&mut frame));
        }
        coordinator.clear_trace_root_tracking(root).unwrap();
        assert!(
            !coordinator
                .trace_connection_identified(root, false)
                .unwrap()
        );
        for event in [
            "start",
            "cmd_name",
            "def_repo",
            "region_enter",
            "exit",
            "atexit",
            "data",
        ] {
            let mut raw = serde_json::json!({"event":event,"sid":"r/w"});
            let before = raw.clone();
            assert_eq!(
                coordinator.prepare_trace_payload_for_ingest(&mut raw),
                name != "commit" && event != "data"
            );
            assert_eq!(raw, before);
        }
        assert!(!coordinator.has_open_trace_roots_that_may_mutate_refs());
        let ingress = coordinator.trace_ingress_state.lock().unwrap();
        assert!(!ingress.root_last_activity_ns.contains_key(root));
        assert!(!ingress.root_open_connections.contains_key(root));
    }
}
