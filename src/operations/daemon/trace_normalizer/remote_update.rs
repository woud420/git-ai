use crate::operations::daemon::trace_helpers::trace_payload_argv;
use serde_json::Value;

/// Each recorded remote costs one notes fetch, so a larger update records none.
const MAX_REMOTES: usize = 8;

/// Records which remotes a `git remote update` fetched.
///
/// The command selects remotes through groups and configuration, which can
/// change before the daemon processes it. Its `git fetch --multiple` child
/// launches one `git fetch --append ... <remote>` per selected remote and
/// reports each exit status in its own Trace2 stream. A sole remote is fetched
/// in-process with no such child, so it is not recorded.
#[derive(Debug, Clone, Default)]
pub(super) struct RemoteUpdateCapture {
    enabled: bool,
    invalid: bool,
    fetch_sid: Option<String>,
    running: Vec<(u64, String)>,
    fetched: Vec<String>,
}

impl RemoteUpdateCapture {
    /// Built from the root's start frame: ingress drops a `remote` root's
    /// `cmd_name` frame, which carries no arguments, as read-only.
    pub(super) fn new(argv: &[String]) -> Self {
        // Skip parsing for the many roots that cannot be `remote update`.
        if !argv.iter().any(|arg| arg == "update") {
            return Self::default();
        }
        let (command, args) = super::frame_helpers::canonical_invocation(argv, None);
        let mut args = args
            .iter()
            .skip_while(|arg| matches!(arg.as_str(), "-v" | "--verbose"));
        Self {
            enabled: command.as_deref() == Some("remote")
                && args.next().is_some_and(|arg| arg == "update"),
            ..Self::default()
        }
    }

    pub(super) fn observe(&mut self, payload: &Value, sid: &str, root: &str) {
        if !self.enabled || self.invalid {
            return;
        }
        // Only the root's direct child, its `fetch --multiple`, starts the
        // per-remote fetches; deeper processes are transport and maintenance.
        let Some(child) = sid
            .strip_prefix(root)
            .and_then(|tail| tail.strip_prefix('/'))
        else {
            return;
        };
        if child.contains('/') {
            return;
        }
        match payload["event"].as_str() {
            Some("child_start") => {
                let argv = trace_payload_argv(payload);
                let Some(remote) = fetched_remote(&argv) else {
                    return;
                };
                let fetch_sid = self.fetch_sid.get_or_insert_with(|| sid.to_string());
                match payload["child_id"].as_u64() {
                    Some(id)
                        if fetch_sid == sid
                            && payload["use_shell"].as_bool() == Some(false)
                            && payload.get("cd").is_none()
                            && self.running.len() + self.fetched.len() < MAX_REMOTES =>
                    {
                        self.running.push((id, remote.to_string()));
                    }
                    _ => self.invalid = true,
                }
            }
            Some("child_exit") if self.fetch_sid.as_deref() == Some(sid) => {
                let id = payload["child_id"].as_u64();
                let Some(index) = self
                    .running
                    .iter()
                    .position(|(child, _)| Some(*child) == id)
                else {
                    return;
                };
                let (_, remote) = self.running.swap_remove(index);
                if payload["code"].as_i64() == Some(0) && !self.fetched.contains(&remote) {
                    self.fetched.push(remote);
                }
            }
            _ => {}
        }
    }

    /// Remotes whose fetch child exited zero. A remote that failed, or whose
    /// exit was not observed, is left out even when the others succeeded.
    pub(super) fn receipt(&self) -> Vec<String> {
        if self.invalid {
            Vec::new()
        } else {
            self.fetched.clone()
        }
    }
}

/// The remote of `git [-c fetch.bundleURI=] fetch --append <option>... <remote>`.
fn fetched_remote(argv: &[String]) -> Option<&str> {
    let args = match argv {
        [git, config, value, args @ ..]
            if git == "git" && config == "-c" && value == "fetch.bundleURI=" =>
        {
            args
        }
        [git, args @ ..] if git == "git" => args,
        _ => return None,
    };
    let [fetch, append, options @ .., remote] = args else {
        return None;
    };
    (fetch == "fetch"
        && append == "--append"
        && options.iter().all(|option| option.starts_with('-'))
        && !remote.is_empty()
        && !remote.starts_with('-'))
    .then_some(remote.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const FETCH: &str = "root/fetch";

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn start(sid: &str, id: u64, remote: &str) -> Value {
        json!({
            "event": "child_start", "sid": sid, "child_id": id, "child_class": "?",
            "use_shell": false,
            "argv": ["git", "-c", "fetch.bundleURI=", "fetch", "--append", "--no-auto-gc",
                "--no-write-commit-graph", "--prune", remote],
        })
    }

    fn exit(sid: &str, id: u64, code: i64) -> Value {
        json!({"event": "child_exit", "sid": sid, "child_id": id, "code": code})
    }

    fn receipt(argv: &[&str], frames: &[Value]) -> Vec<String> {
        let mut capture = RemoteUpdateCapture::new(&strings(argv));
        for frame in frames {
            capture.observe(frame, frame["sid"].as_str().unwrap(), "root");
        }
        capture.receipt()
    }

    #[test]
    fn records_each_remote_whose_fetch_child_succeeded() {
        let frames = [
            start(FETCH, 0, "a"),
            start(FETCH, 1, "broken"),
            start(FETCH, 2, "c"),
            json!({"event": "child_start", "sid": FETCH, "child_id": 3, "use_shell": false,
                "argv": ["git", "maintenance", "run", "--auto"]}),
            exit(FETCH, 2, 0),
            exit(FETCH, 1, 128),
            exit(FETCH, 0, 0),
            exit(FETCH, 3, 0),
        ];
        for argv in [
            vec!["git", "remote", "update"],
            vec!["git", "-C", "/repo", "remote", "-v", "update", "group"],
        ] {
            assert_eq!(receipt(&argv, &frames), ["c", "a"], "{argv:?}");
        }
        let plain = json!({"event": "child_start", "sid": FETCH, "child_id": 0,
            "use_shell": false, "argv": ["git", "fetch", "--append", "--end-of-options", "a"]});
        assert_eq!(
            receipt(&["git", "remote", "update"], &[plain, exit(FETCH, 0, 0)]),
            ["a"]
        );
    }

    #[test]
    fn records_nothing_without_an_unambiguous_receipt() {
        let complete = [start(FETCH, 0, "a"), exit(FETCH, 0, 0)];
        for argv in [
            vec!["git", "fetch", "--all"],
            vec!["git", "remote", "show", "update"],
            vec!["git", "ru"],
        ] {
            assert!(receipt(&argv, &complete).is_empty(), "{argv:?}");
        }
        let update = ["git", "remote", "update"];
        let mut shell = start(FETCH, 0, "a");
        shell["use_shell"] = json!(true);
        let mut cd = start(FETCH, 0, "a");
        cd["cd"] = json!("/elsewhere");
        let mut option_value = start(FETCH, 0, "a");
        option_value["argv"] = json!(["git", "fetch", "--append", "--depth", "1", "a"]);
        let too_many: Vec<_> = (0..=MAX_REMOTES as u64)
            .flat_map(|id| [start(FETCH, id, &format!("r{id}")), exit(FETCH, id, 0)])
            .collect();
        for frames in [
            vec![start(FETCH, 0, "a")],
            vec![start("root", 0, "a"), exit("root", 0, 0)],
            vec![start("root/fetch/a", 0, "a"), exit("root/fetch/a", 0, 0)],
            vec![start(FETCH, 0, "a"), exit("root/other", 0, 0)],
            vec![
                start(FETCH, 0, "a"),
                start("root/other", 1, "b"),
                exit(FETCH, 0, 0),
            ],
            vec![shell, exit(FETCH, 0, 0)],
            vec![cd, exit(FETCH, 0, 0)],
            vec![option_value, exit(FETCH, 0, 0)],
            too_many,
        ] {
            assert!(receipt(&update, &frames).is_empty(), "{frames:?}");
        }
    }

    #[test]
    fn normalized_command_carries_the_receipt_from_the_root_start_frame() {
        use super::super::TraceNormalizer;
        use super::super::tests_lifecycle::{MockBackend, atexit_payload};

        let mut normalizer = TraceNormalizer::new(std::sync::Arc::new(MockBackend::default()));
        for frame in [
            json!({"event": "start", "sid": "root", "ts": 1, "argv": ["git", "remote", "update"]}),
            start(FETCH, 0, "a"),
            exit(FETCH, 0, 0),
        ] {
            assert!(normalizer.ingest_payload(&frame).unwrap().is_none());
        }
        let command = normalizer
            .ingest_payload(&atexit_payload("root", 2))
            .unwrap()
            .expect("command should normalize");
        assert_eq!(command.fetched_remotes, ["a"]);
    }
}
