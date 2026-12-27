use super::*;

#[derive(Clone, Copy, PartialEq)]
enum Origin {
    Original,
    Replaced,
    Multiple,
}

fn source_with_note() -> TestRepo {
    let source = TestRepo::new_with_daemon_scope(DaemonTestScope::NoDaemon);
    source
        .git_og(&["commit", "--allow-empty", "-m", "seed"])
        .unwrap();
    source
        .git_og(&["notes", "--ref=ai", "add", "-m", "scalar fixture", "HEAD"])
        .unwrap();
    source
}

// Scalar records the enlistment path in argv. Its own def_repo, after
// git init, supplies the actual repository. The default suite uses a normal
// clone and replays the relevant events without registering an enlistment.
fn clone_with_receipt(
    layout: &str,
    allowed: bool,
    complete: bool,
    code: i32,
    state: Origin,
) -> Option<String> {
    let source = source_with_note();
    let parent = tempfile::tempdir().unwrap();
    let root = git_ai::operations::mdm::paths::clean_path(parent.path().canonicalize().unwrap());
    let enlistment = root.join("enlistment");
    let worktree = if layout == "--src" {
        enlistment.join("src")
    } else {
        enlistment.clone()
    };
    let origin = git_ai::operations::mdm::paths::clean_path(source.canonical_path());
    #[cfg(windows)]
    let origin = std::path::PathBuf::from(origin.to_str().unwrap().replace('\\', "/"));
    let origin = origin.to_str().unwrap();
    let target = worktree.to_str().unwrap();
    source
        .git_og_with_env(&["clone", origin, target], &[("GIT_TRACE2_EVENT", "0")])
        .unwrap();
    let mut repo = TestRepo::new_at_path_with_daemon_scope(&worktree, DaemonTestScope::Dedicated);
    if !allowed {
        repo.patch_git_ai_config(|config| config.allowed_repositories = Some(Vec::new()));
    }
    if state != Origin::Original {
        let replacement = root.join("replacement");
        source
            .git_og_with_env(
                &["clone", "--mirror", origin, replacement.to_str().unwrap()],
                &[("GIT_TRACE2_EVENT", "0")],
            )
            .unwrap();
        repo.git_og(&["remote", "set-url", "origin", replacement.to_str().unwrap()])
            .unwrap();
        if state == Origin::Multiple {
            // The last URL matches argv, but fetch uses the first.
            repo.git_og(&["config", "--add", "remote.origin.url", origin])
                .unwrap();
        }
    }
    let tip = repo
        .git_og(&["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    assert!(
        repo.git_og_with_env(
            &["notes", "--ref=ai", "show", &tip],
            &[("GIT_TRACE2_EVENT", "0")]
        )
        .is_err()
    );
    let sid = "scalar-clone";
    let mut frames = TraceCommandFrames::new(
        sid,
        &[
            "scalar",
            "clone",
            layout,
            "--no-maintenance",
            origin,
            enlistment.to_str().unwrap(),
        ],
        target,
        worktree.join(".git").to_str().unwrap(),
        100,
    )
    .with_exit_code(code)
    .into_frames();
    let mut receipts =
        vec![json!({"event":"cmd_name","sid":"scalar-clone/init","name":"init","time_ns":101})];
    receipts.push(frames.remove(1));
    for name in ["fetch", "checkout"] {
        if complete || name == "fetch" {
            receipts.push(
                json!({"event":"cmd_name","sid":format!("{sid}/{name}"),"name":name,"time_ns":111}),
            );
        }
    }
    frames.splice(1..1, receipts);
    // Counting resolves the harness family key once through a repository
    // handle. Set aside only that fixture metadata before replay.
    let baseline = repo.daemon_total_completion_count();
    let metadata = repo.path().join(".git").join("ai");
    if !allowed || state != Origin::Original {
        if metadata.exists() {
            std::fs::rename(&metadata, parent.path().join("fixture-metadata")).unwrap();
        }
        assert!(!metadata.exists(), "fixture metadata already exists");
    }
    send_trace_frames(&repo.daemon_trace_socket_path(), &frames);
    repo.wait_for_daemon_total_completion_count(baseline, baseline + 1);
    repo.sync_daemon_force();
    if !allowed || state != Origin::Original {
        assert!(!metadata.exists(), "created metadata for denied repository");
    }
    repo.read_authorship_note(&tip)
}

#[test]
fn clone_imports_notes_in_the_reported_checkout() {
    for layout in ["--src", "--no-src"] {
        let note = clone_with_receipt(layout, true, true, 0, Origin::Original)
            .expect("missing Scalar checkout note");
        assert_eq!(note.trim(), "scalar fixture");
    }
}

#[test]
fn denied_incomplete_failed_or_replaced_enlistments_are_not_hydrated() {
    for (allowed, complete, code, state) in [
        (false, true, 0, Origin::Original),
        (true, false, 0, Origin::Original),
        (true, true, 1, Origin::Original),
        (true, true, 0, Origin::Replaced),
        (true, true, 0, Origin::Multiple),
    ] {
        assert!(clone_with_receipt("--src", allowed, complete, code, state).is_none());
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires a local Scalar with clone --no-maintenance support"]
fn replay_native_scalar_clone() {
    let source = source_with_note();
    let scalar = std::env::var_os("GIT_AI_TEST_SCALAR").unwrap_or_else(|| "scalar".into());
    for layout in ["--src", "--no-src"] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let trace = home.join("clone.trace");
        let enlistment = home.join("enlistment");
        let output = Command::new(&scalar)
            .current_dir(&home)
            .env_clear()
            .env("HOME", &home)
            .env("TMPDIR", &home)
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", home.join("global"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.fsmonitor")
            .env("GIT_CONFIG_VALUE_0", "false")
            .env(
                "GIT_TEST_MAINT_SCHEDULER",
                "launchctl:true,crontab:true,systemctl:true,schtasks:true",
            )
            .env("GIT_TRACE2_EVENT", &trace)
            .args(["clone", layout, "--no-maintenance"])
            .arg(source.canonical_path())
            .arg(&enlistment)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let worktree = if layout == "--src" {
            enlistment.join("src")
        } else {
            enlistment
        };
        let repo = TestRepo::new_at_path_with_daemon_scope(&worktree, DaemonTestScope::Dedicated);
        let frames = fs::read_to_string(trace)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let before = repo.daemon_total_completion_count();
        send_trace_frames(&repo.daemon_trace_socket_path(), &frames);
        repo.wait_for_daemon_total_completion_count(before, before + 1);
        repo.sync_daemon_force();
        let tip = repo.git_og(&["rev-parse", "HEAD"]).unwrap();
        assert_eq!(
            repo.read_authorship_note(tip.trim()).unwrap().trim(),
            "scalar fixture"
        );
    }
}
