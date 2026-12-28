//! Only a successful direct child publishing a named result to an identified
//! index can tighten attribution. A stage OID or a tool name confers no credit.
use super::frame_helpers::canonical_invocation;
use crate::model::domain::{IndexWriteEvidence, MergedPaths};
use crate::model::git_oid::is_non_zero_oid;
use crate::operations::daemon::trace_helpers::{
    trace_payload_argv, trace_payload_time_ns, trace_token_is_git_executable,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub(super) mod late;

const MAX_OUTPUTS: usize = 128;

#[derive(Clone, Debug)]
pub(super) struct Capture {
    kind: Kind,
    target: Option<Target>,
    child_id: Option<u64>,
    helper_ok: Option<bool>,
    launched: Option<u128>,
    waited: Option<u128>,
    current: Option<Writer>,
    writes: Option<MergedPaths>,
    rejected: bool,
}

#[derive(Clone, Debug)]
enum Kind {
    Index { program: String, keep_going: bool },
    One,
    Tool,
}

#[derive(Clone, Debug)]
struct Target {
    path: String,
    command: &'static str,
    absolute: bool,
}

#[derive(Clone, Debug)]
struct Writer {
    sid: String,
    started_at_ns: Option<u128>,
    argv: Vec<String>,
    path: PathBuf,
    named: bool,
    succeeded: Option<bool>,
    root: Option<PathBuf>,
    lock: Option<PathBuf>,
}

impl Capture {
    pub(super) fn new(name: &str, argv: &[String]) -> Option<Box<Self>> {
        if !matches!(name, "merge-index" | "_run_dashed_") {
            return None;
        }
        let (invoked, args) = canonical_invocation(argv, None);
        let kind = match (name, invoked.as_deref()?) {
            ("merge-index", "merge-index") => {
                let mut iter = args.iter().map(String::as_str).peekable();
                let keep_going = iter.next_if_eq(&"-o").is_some();
                let _ = iter.next_if_eq(&"-q");
                let program = iter.next()?;
                if program.len() > 4096 || program.starts_with('-') {
                    return None;
                }
                Kind::Index {
                    program: program.to_owned(),
                    keep_going,
                }
            }
            ("_run_dashed_", "merge-one-file") => Kind::One,
            ("_run_dashed_", "mergetool") => Kind::Tool,
            _ => return None,
        };
        Some(Box::new(Self {
            kind,
            target: None,
            child_id: None,
            helper_ok: None,
            launched: None,
            waited: None,
            current: None,
            writes: None,
            rejected: false,
        }))
    }

    fn target(&self, argv: &[String]) -> Option<Target> {
        let (program, args) = argv.split_first()?;
        let custom = match &self.kind {
            Kind::Tool if program == "git-mergetool" => {
                let [options @ .., separator, path] = args else {
                    return None;
                };
                if separator != "--"
                    || !options.iter().all(|arg| {
                        matches!(arg.as_str(), "--no-prompt" | "-y") || arg.starts_with("--tool=")
                    })
                {
                    return None;
                }
                return Some(Target {
                    path: path.clone(),
                    command: "add",
                    absolute: false,
                });
            }
            Kind::Index {
                program: expected, ..
            } if expected == program => program != "git-merge-one-file",
            Kind::One if program == "git-merge-one-file" => false,
            _ => return None,
        };
        let [base, ours, theirs, path, base_mode, ours_mode, theirs_mode] = args else {
            return None;
        };
        if ![base, ours, theirs]
            .iter()
            .all(|id| is_non_zero_oid(id) && id.len() == base.len())
            || ![base_mode, ours_mode, theirs_mode]
                .iter()
                .all(|mode| mode.as_str() == "100644")
        {
            return None;
        }
        Some(Target {
            path: path.clone(),
            command: if custom { "add" } else { "update-index" },
            absolute: custom,
        })
    }

    pub(super) fn observe(&mut self, event: &str, payload: &Value, sid: &str, root: &str) {
        if self.rejected {
            return;
        }
        if sid == root {
            if event == "child_start" {
                self.collect();
                self.child_id = payload["child_id"].as_u64();
                self.helper_ok = None;
                self.launched = trace_payload_time_ns(payload);
                self.waited = None;
                self.target = if self.child_id.is_some()
                    && payload["use_shell"] == false
                    && payload.get("cd").is_none()
                {
                    self.target(&trace_payload_argv(payload))
                } else {
                    None
                };
            } else if event == "child_exit"
                && self.target.is_some()
                && payload["child_id"].as_u64() == self.child_id
            {
                self.waited = trace_payload_time_ns(payload);
                let ok = payload["code"] == 0;
                if self.helper_ok.replace(ok).is_some_and(|prev| prev != ok) {
                    self.rejected = true;
                }
            }
            return;
        }
        let Some(target) = &self.target else { return };
        if event == "start" {
            if !sid
                .strip_prefix(root)
                .and_then(|s| s.strip_prefix('/'))
                .is_some_and(|s| !s.contains('/'))
            {
                return;
            }
            let args = trace_payload_argv(payload);
            if let [git, cmd, sep, path] = args.as_slice()
                && trace_token_is_git_executable(git)
                && git.len() <= 4096
                && sid.len() <= 2048
                && path.len() <= 8192
                && cmd == target.command
                && sep == "--"
            {
                // More than one candidate writer is ambiguous.
                if self.current.is_some() {
                    self.rejected = true;
                    return;
                }
                self.current = Some(Writer {
                    sid: sid.to_string(),
                    path: path.into(),
                    argv: args,
                    started_at_ns: trace_payload_time_ns(payload),
                    named: false,
                    succeeded: None,
                    root: None,
                    lock: None,
                });
            }
            return;
        }
        let Some(writer) = self.current.as_mut().filter(|writer| writer.sid == sid) else {
            return;
        };
        match event {
            "cmd_name" => {
                writer.named = payload["name"].as_str() == Some(target.command);
                self.rejected |= !writer.named;
            }
            "def_repo" if payload["repo"] == 1 => {
                let Some(root) = payload["worktree"]
                    .as_str()
                    .filter(|root| root.len() <= 4096 && Path::new(root).is_absolute())
                else {
                    self.rejected = true;
                    return;
                };
                self.rejected |= writer
                    .root
                    .as_deref()
                    .is_some_and(|prior| prior != Path::new(root));
                writer.root = Some(root.into());
            }
            "region_enter"
                if payload["repo"] == 1
                    && payload["category"] == "index"
                    && payload["label"] == "do_write_index" =>
            {
                let Some(lock) = payload["msg"]
                    .as_str()
                    .filter(|p| p.len() <= 4096 && Path::new(p).is_absolute())
                else {
                    self.rejected = true;
                    return;
                };
                if writer
                    .lock
                    .as_deref()
                    .is_some_and(|old| old != Path::new(lock))
                {
                    self.rejected = true;
                }
                writer.lock = Some(lock.into());
            }
            "exit" | "atexit" => {
                writer.succeeded = Some(writer.succeeded != Some(false) && payload["code"] == 0);
            }
            _ => {}
        }
    }

    fn collect(&mut self) {
        let (Some(target), Some(writer)) = (&self.target, self.current.take()) else {
            return;
        };
        // Git sends the helper's wait status on the root socket. That ordered
        // record can precede the writer's final frame on a separate socket.
        // An observed failure always wins. A helper exit alone is insufficient.
        if !writer.named
            || self.helper_ok == Some(false)
            || !writer.succeeded.or(self.helper_ok).unwrap_or(false)
        {
            return;
        }
        let (Some(worktree), Some(lock)) = (writer.root, writer.lock) else {
            return;
        };
        let path = Path::new(&target.path);
        if !worktree.is_absolute()
            || path.is_absolute()
            || target.path.is_empty()
            || target.path.len() > 4096
            || target
                .path
                .contains(['*', '?', '[', ']', ':', '\\', '\0', '\n', '\r', '\u{fffd}'])
            || target
                .path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            return;
        }
        // A custom program may change directory before calling Git.
        if target.absolute {
            if writer.path != worktree.join(path) {
                return;
            }
        } else if writer.path != path {
            return;
        }
        let writes = self.writes.get_or_insert_with(|| MergedPaths {
            worktree: worktree.clone(),
            lock: lock.clone(),
            paths: Default::default(),
        });
        if writes.worktree != worktree || writes.lock != lock || writes.paths.len() >= MAX_OUTPUTS {
            self.rejected = true;
            return;
        }
        writes.paths.insert(target.path.clone());
    }

    fn can_finish_late(&self, code: i32) -> bool {
        !self.rejected
            && self.writes.is_none()
            && self.helper_ok == Some(true)
            && self.target.as_ref().is_some_and(|t| t.path.len() <= 4096)
            && self
                .current
                .as_ref()
                .is_none_or(|w| w.succeeded.is_none() && w.lock.is_none())
            && (code == 0
                || matches!(
                    self.kind,
                    Kind::Index {
                        keep_going: true,
                        ..
                    }
                ))
    }

    pub(super) fn finish(mut self, code: i32) -> Option<IndexWriteEvidence> {
        self.collect();
        if self.rejected
            || (code != 0
                && !matches!(
                    self.kind,
                    Kind::Index {
                        keep_going: true,
                        ..
                    }
                ))
        {
            return None;
        }
        self.writes
            .map(|paths| IndexWriteEvidence::Merge(Box::new(paths)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn started() -> Box<Capture> {
        let args = ["git", "merge-index", "git-merge-one-file", "-a"].map(String::from);
        let mut capture = Capture::new("merge-index", &args).unwrap();
        let oid = "1".repeat(40);
        let start = json!({"child_id":3, "use_shell":false,
            "argv":["git-merge-one-file",oid,oid,oid,"f","100644","100644","100644"]});
        capture.observe("child_start", &start, "r", "r");
        capture
    }
    fn write(capture: &mut Capture, sid: &str, output: &str) {
        let root = std::env::temp_dir().join("merge-helper");
        capture.observe(
            "start",
            &json!({"argv":["git","update-index","--",output]}),
            sid,
            "r",
        );
        capture.observe("cmd_name", &json!({"name":"update-index"}), sid, "r");
        capture.observe("def_repo", &json!({"repo":1,"worktree":root}), sid, "r");
        capture.observe("region_enter",&json!({"repo":1,"category":"index","label":"do_write_index","msg":root.join(".git/index.lock")}),sid,"r");
    }

    #[test]
    fn ordered_wait_can_arrive_before_the_writer_exit() {
        let mut capture = started();
        write(&mut capture, "r/w", "f");
        assert!(capture.clone().finish(0).is_none());
        capture.observe("child_exit", &json!({"child_id":4,"code":0}), "r", "r");
        assert!(capture.clone().finish(0).is_none());
        capture.observe("child_exit", &json!({"child_id":3,"code":0}), "r", "r");
        let Some(IndexWriteEvidence::Merge(paths)) = capture.clone().finish(0) else {
            panic!("missing output");
        };
        assert_eq!(paths.paths, ["f".to_string()].into());
        capture.observe("exit", &json!({"code":1}), "r/w", "r");
        assert!(capture.finish(0).is_none());
    }

    #[test]
    fn incomplete_or_conflicting_writers_never_identify_an_output() {
        for (sid, output) in [("r/w", "other"), ("r/nested/w", "f")] {
            let mut capture = started();
            write(&mut capture, sid, output);
            capture.observe("child_exit", &json!({"child_id":3,"code":0}), "r", "r");
            assert!(capture.finish(0).is_none());
        }
        let mut capture = started();
        write(&mut capture, "r/w", "f");
        capture.observe("exit", &json!({"code":0}), "r/w", "r");
        assert!(capture.clone().finish(1).is_none());
        let mut multiple = capture.clone();
        write(&mut multiple, "r/other", "f");
        multiple.observe("child_exit", &json!({"child_id":3,"code":0}), "r", "r");
        assert!(multiple.finish(0).is_none());
        capture.observe("child_exit", &json!({"child_id":3,"code":1}), "r", "r");
        assert!(capture.finish(0).is_none());
    }

    #[test]
    fn contradictory_writer_identity_cannot_be_replaced_by_a_later_match() {
        let root = std::env::temp_dir().join("merge-helper");
        for (event, wrong, right) in [
            (
                "cmd_name",
                json!({"name":"add"}),
                json!({"name":"update-index"}),
            ),
            (
                "def_repo",
                json!({"repo":1,"worktree":root.join("other")}),
                json!({"repo":1,"worktree":root}),
            ),
        ] {
            let mut capture = started();
            write(&mut capture, "r/w", "f");
            capture.observe(event, &wrong, "r/w", "r");
            capture.observe(event, &right, "r/w", "r");
            capture.observe("exit", &json!({"code":0}), "r/w", "r");
            assert!(capture.finish(0).is_none(), "{event}");
        }
    }

    #[test]
    fn missing_stages_or_changed_modes_do_not_establish_a_regular_three_way_input() {
        let capture = started();
        let id = "1".repeat(40);
        let args = [
            "git-merge-one-file",
            &id,
            &id,
            &id,
            "f",
            "100644",
            "100644",
            "100644",
        ]
        .map(String::from);
        for (index, replace) in [
            (1, ""),
            (2, ""),
            (3, "invalid"),
            (5, "100755"),
            (6, "120000"),
            (7, "160000"),
        ] {
            let mut altered = args.clone();
            altered[index] = replace.into();
            assert!(capture.target(&altered).is_none());
        }
    }
}
