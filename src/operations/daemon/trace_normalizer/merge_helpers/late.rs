//! A helper and its writer use separate trace sockets. Keep only an
//! unfinished last target after a successful wait. Its own receipt can
//! arrive later, without reopening the parent or running it a second time.
use super::{Capture, IndexWriteEvidence};
use crate::model::domain::{FamilyKey, ROUTED_SID_SEPARATOR};
use crate::operations::daemon::trace_helpers::trace_payload_time_ns;
use crate::operations::daemon::trace_normalizer::PendingTraceCommand;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::PathBuf;

const MAX_PENDING: usize = 64;

#[derive(Debug, Clone, Default)]
pub(crate) struct LateWriters(VecDeque<Pending>);

#[derive(Debug, Clone)]
struct Pending {
    sid: String,
    family: FamilyKey,
    worktree: PathBuf,
    started: u128,
    finished: u128,
    helper: Box<Capture>,
}

impl LateWriters {
    pub(crate) fn defer(&mut self, cmd: &mut PendingTraceCommand, primary: Option<&str>) {
        if !self.0.is_empty() && primary == Some("commit") {
            // Never attach a late observation to the following generation.
            self.0
                .retain(|pending| Some(&pending.family) != cmd.family_key.as_ref());
        }
        let (Some(helper), Some(code), Some(end)) =
            (cmd.merge_helper.as_ref(), cmd.exit_code, cmd.finished_at_ns)
        else {
            return;
        };
        if let (Some(family), Some(worktree)) = (&cmd.family_key, &cmd.worktree)
            && helper.can_finish_late(code)
            && let (Some(started), Some(finished)) = (helper.launched, helper.waited)
            && cmd.started_at_ns <= started
            && started <= finished
            && finished <= end
            && cmd.root_sid.len() <= 1024
            && worktree.as_os_str().len() <= 4096
            && let Some(helper) = cmd.merge_helper.take()
        {
            if self.0.len() == MAX_PENDING {
                self.0.pop_front();
            }
            self.0.push_back(Pending {
                sid: cmd.root_sid.clone(),
                family: family.clone(),
                worktree: worktree.clone(),
                started,
                finished,
                helper,
            });
        }
    }

    pub(crate) fn observe(
        &mut self,
        event: &str,
        payload: &Value,
        sid: &str,
        root: &str,
    ) -> Option<(PendingTraceCommand, u128)> {
        if sid == root || self.0.is_empty() {
            return None;
        }
        let index = self.0.iter().position(|p| p.sid == root)?;
        let pending = &mut self.0[index];
        let Some(time) = trace_payload_time_ns(payload)
            .filter(|t| (pending.started..=pending.finished).contains(t))
        else {
            // A damaged or contradictory writer frame cannot be ignored
            // in favor of a later successful exit.
            if pending
                .helper
                .current
                .as_ref()
                .is_some_and(|w| w.sid == sid)
            {
                self.0.remove(index);
            }
            return None;
        };
        pending.helper.observe(event, payload, sid, root);
        if event != "atexit" || pending.helper.current.as_ref().is_none_or(|w| w.sid != sid) {
            return None;
        }
        let pending = self.0.remove(index)?;
        let writer = pending.helper.current.as_ref()?;
        if writer.succeeded != Some(true) || writer.root.as_ref() != Some(&pending.worktree) {
            return None;
        }
        let raw_argv = writer.argv.clone();
        let started_at_ns = writer.started_at_ns?;
        if !(pending.started..=time).contains(&started_at_ns) {
            return None;
        }
        let index_write @ IndexWriteEvidence::Merge(_) = pending.helper.finish(0)? else {
            return None;
        };
        // Route only the actual direct writer. Its SID, argv, times and
        // repository are observed independently of the parent's arguments.
        Some((
            PendingTraceCommand {
                family_key: Some(pending.family),
                worktree: Some(pending.worktree),
                root_sid: sid.replace('/', ROUTED_SID_SEPARATOR),
                root_cmd_name: raw_argv.get(1).cloned(),
                raw_argv,
                index_write,
                started_at_ns,
                saw_def_repo: true,
                root_owns_repo: true,
                ..Default::default()
            },
            time,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::daemon::trace_normalizer::{
        TraceNormalizer, tests_lifecycle::MockBackend,
    };
    use serde_json::json;
    use std::path::Path;
    use std::sync::Arc;

    fn writer(root: &Path) -> [Value; 6] {
        [
            json!({"event":"start","sid":"r/w","argv":["git","update-index","--","f"],"time_ns":4}),
            json!({"event":"def_repo","sid":"r/w","repo":1,"worktree":root,"time_ns":5}),
            json!({"event":"cmd_name","sid":"r/w","name":"update-index","time_ns":6}),
            json!({"event":"region_enter","sid":"r/w","repo":1,"category":"index",
                "label":"do_write_index","msg":root.join(".git/index.lock"),"time_ns":7}),
            json!({"event":"exit","sid":"r/w","code":0,"time_ns":7}),
            json!({"event":"atexit","sid":"r/w","code":0,"time_ns":8}),
        ]
    }

    fn finished_parent(root: &Path, early: &[Value], status: i32) -> TraceNormalizer<MockBackend> {
        let mut normalizer = TraceNormalizer::new(Arc::new(MockBackend::default()));
        let oid = "1".repeat(40);
        let launch = [
            json!({"event":"start","sid":"r","argv":["git","-C",root,"merge-index","git-merge-one-file","-a"],"time_ns":1}),
            json!({"event":"def_repo","sid":"r","repo":1,"worktree":root,"time_ns":2}),
            json!({"event":"cmd_name","sid":"r","name":"merge-index","time_ns":2}),
            json!({"event":"child_start","sid":"r","child_id":3,"use_shell":false,"argv":["git-merge-one-file",oid,oid,oid,"f","100644","100644","100644"],"time_ns":3}),
        ];
        let wait = json!({"event":"child_exit","sid":"r","child_id":3,"code":status,"time_ns":9});
        for event in launch.iter().chain(early).chain([&wait]) {
            assert!(normalizer.ingest_payload(event).unwrap().is_none());
        }
        let parent = normalizer
            .ingest_payload(&json!({"event":"atexit","sid":"r","code":0,"time_ns":10}))
            .unwrap()
            .unwrap();
        assert!(parent.index_write.is_missing());
        normalizer
    }

    #[test]
    fn late_index_writer_finishes_once_after_its_helper() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        crate::operations::git::test_utils::seed_valid_git_dir(&root.join(".git"));
        let frames = writer(&root);
        for split in 0..=3 {
            let mut normalizer = finished_parent(&root, &frames[..split], 0);
            let commands: Vec<_> = frames[split..]
                .iter()
                .chain(&frames)
                .filter_map(|event| normalizer.ingest_payload(event).unwrap())
                .collect();
            assert_eq!(commands.len(), 1, "split={split}");
            assert_eq!(commands[0].primary_command.as_deref(), Some("update-index"));
            assert_eq!(commands[0].root_sid, "r|w");
            let IndexWriteEvidence::Merge(paths) = &commands[0].index_write else {
                panic!("receipt")
            };
            assert_eq!(paths.paths, ["f".to_owned()].into());
        }
    }

    #[test]
    fn late_writer_requires_the_same_successful_launch_and_generation() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        crate::operations::git::test_utils::seed_valid_git_dir(&root.join(".git"));
        for (i, key, value) in [
            (0, "time_ns", json!(2)),
            (5, "time_ns", json!(10)),
            (4, "code", json!(1)),
            (5, "code", json!(1)),
            (1, "worktree", json!(root.join("other"))),
            (0, "argv", json!(["git", "update-index", "--", "other"])),
            (3, "msg", Value::Null),
        ] {
            let mut normalizer = finished_parent(&root, &[], 0);
            let mut frames = writer(&root);
            frames[i][key] = value;
            for event in &frames {
                assert!(
                    normalizer.ingest_payload(event).unwrap().is_none(),
                    "{i} {key}"
                );
            }
        }

        let mut failed = finished_parent(&root, &[], 1);
        let mut ambiguous = finished_parent(&root, &[], 0);
        let mut second = writer(&root)[0].clone();
        second["sid"] = json!("r/another");
        ambiguous.ingest_payload(&second).unwrap();
        let mut next = finished_parent(&root, &[], 0);
        for event in [
            json!({"event":"start","sid":"c","argv":["git","-C",root,"commit"],"time_ns":11}),
            json!({"event":"def_repo","sid":"c","repo":1,"worktree":root,"time_ns":12}),
            json!({"event":"cmd_name","sid":"c","name":"commit","time_ns":13}),
            json!({"event":"atexit","sid":"c","code":0,"time_ns":14}),
        ] {
            next.ingest_payload(&event).unwrap();
        }
        for event in writer(&root) {
            for normalizer in [&mut failed, &mut ambiguous, &mut next] {
                assert!(normalizer.ingest_payload(&event).unwrap().is_none());
            }
        }
    }
}
