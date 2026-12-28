//! A filter's stdin, shell code and current refs cannot prove a rewrite.
//! For an explicit single-branch message filter, its successful update-ref
//! children give the old and new tips, backup and optional mapping commit.
use crate::model::domain::FilterBranchRewrite;
use crate::model::git_oid::is_non_zero_oid;
use crate::operations::daemon::trace_helpers::trace_payload_argv;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub(super) struct Capture {
    branch: String,
    state: Option<String>,
    rewrite: Option<Child>,
    backup: Option<Child>,
    publication: Option<Child>,
    invalid: bool,
}

#[derive(Clone, Debug)]
struct Child {
    sid: String,
    value: String,
    old: Option<String>,
    worktree: Option<PathBuf>,
    named: bool,
    succeeded: bool,
}

impl Child {
    fn complete(&self, cwd: &Path) -> bool {
        self.named && self.succeeded && self.worktree.as_deref() == Some(cwd)
    }
}

impl Capture {
    pub(super) fn new(argv: &[String]) -> Option<Box<Self>> {
        let (command, args) = super::frame_helpers::canonical_invocation(argv, None);
        if command.as_deref() != Some("filter-branch") {
            return None;
        }
        let [options @ .., separator, branch] = args.as_slice() else {
            return None;
        };
        if separator != "--" || !branch.starts_with("refs/heads/") {
            return None;
        }
        let mut state = None;
        let mut message = false;
        let mut iter = options.iter().map(String::as_str);
        while let Some(arg) = iter.next() {
            match arg {
                "--msg-filter" if !message && !iter.next()?.is_empty() => message = true,
                "--state-branch" if state.is_none() => {
                    let name = iter.next()?;
                    if !name.starts_with("refs/heads/") || name == branch {
                        return None;
                    }
                    state = Some(name.to_owned());
                }
                _ => return None,
            }
        }
        message.then(|| {
            Box::new(Self {
                branch: branch.clone(),
                state,
                rewrite: None,
                backup: None,
                publication: None,
                invalid: false,
            })
        })
    }

    pub(super) fn observe(&mut self, event: &str, frame: &Value, sid: &str, root: &str) {
        if self.invalid || sid == root {
            return;
        }
        if event == "start" {
            let argv = trace_payload_argv(frame);
            let [_, command, args @ ..] = argv.as_slice() else {
                return;
            };
            if command != "update-ref" {
                return;
            }
            if !sid
                .strip_prefix(root)
                .is_some_and(|tail| tail.matches('/').count() == 1)
            {
                self.invalid = true;
                return;
            }
            let (slot, value, old) = match args {
                [flag, msg, name, new, old]
                    if flag == "-m" && msg == "filter-branch: rewrite" && name == &self.branch =>
                {
                    (&mut self.rewrite, new, Some(old.clone()))
                }
                [flag, msg, name, old]
                    if flag == "-m"
                        && msg == "filter-branch: backup"
                        && name.strip_prefix("refs/original/") == Some(self.branch.as_str()) =>
                {
                    (&mut self.backup, old, None)
                }
                [name, oid] if Some(name) == self.state.as_ref() => {
                    (&mut self.publication, oid, None)
                }
                _ => {
                    self.invalid = true;
                    return;
                }
            };
            if slot.is_some()
                || !is_non_zero_oid(value)
                || old.as_deref().is_some_and(|s| !is_non_zero_oid(s))
            {
                self.invalid = true;
                return;
            }
            *slot = Some(Child {
                sid: sid.to_owned(),
                value: value.clone(),
                old,
                worktree: None,
                named: false,
                succeeded: false,
            });
            return;
        }
        let child = [&mut self.rewrite, &mut self.backup, &mut self.publication]
            .into_iter()
            .flatten()
            .find(|child| child.sid == sid);
        let Some(child) = child else { return };
        match event {
            "def_repo" if frame["repo"].as_u64() == Some(1) => {
                self.invalid |= child.worktree.is_some();
                child.worktree = frame["worktree"].as_str().map(PathBuf::from);
            }
            "cmd_name" => {
                self.invalid |= child.named || frame["name"].as_str() != Some("update-ref");
                child.named = true;
            }
            "exit" => {
                self.invalid |= child.succeeded || frame["code"].as_i64() != Some(0);
                child.succeeded = true;
            }
            _ => {}
        }
    }

    pub(super) fn finish(self, root: &Path, status: i32) -> Option<FilterBranchRewrite> {
        if self.invalid || status != 0 || !root.is_absolute() {
            return None;
        }
        let cwd = root.join(".git-rewrite/t");
        let change = self.rewrite?;
        let backup = self.backup?;
        if !change.complete(&cwd)
            || !backup.complete(&cwd)
            || change.old.as_ref() != Some(&backup.value)
            || change.value == backup.value
        {
            return None;
        }
        let state = match (self.state, self.publication) {
            (Some(_), Some(state)) if state.complete(&cwd) => Some(state.value),
            (None, None) => None,
            _ => return None,
        };
        Some(FilterBranchRewrite {
            old: backup.value,
            new: change.value,
            state,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn empty_filter_cannot_hide_a_second_message_option() {
        let argv = [
            "git",
            "filter-branch",
            "--msg-filter",
            "",
            "--msg-filter",
            "cat",
            "--",
            "refs/heads/main",
        ]
        .map(String::from);
        assert!(Capture::new(&argv).is_none());
    }

    #[test]
    fn only_successful_sibling_publications_in_the_same_checkout_qualify() {
        let argv = [
            "git",
            "filter-branch",
            "--msg-filter",
            "cat",
            "--",
            "refs/heads/main",
        ]
        .map(String::from);
        let root = std::env::temp_dir();
        let cwd = root.join(".git-rewrite/t");
        let old = "a".repeat(40);
        let new = "b".repeat(40);
        let mut txn = Capture::new(&argv).unwrap();
        for (name, args) in [
            (
                "x/rewrite",
                json!([
                    "git",
                    "update-ref",
                    "-m",
                    "filter-branch: rewrite",
                    "refs/heads/main",
                    new,
                    old
                ]),
            ),
            (
                "x/backup",
                json!([
                    "git",
                    "update-ref",
                    "-m",
                    "filter-branch: backup",
                    "refs/original/refs/heads/main",
                    old
                ]),
            ),
        ] {
            txn.observe("start", &json!({"argv":args}), name, "x");
            txn.observe("def_repo", &json!({"repo":1, "worktree":cwd}), name, "x");
            txn.observe("cmd_name", &json!({"name":"update-ref"}), name, "x");
            assert!(txn.clone().finish(&root, 0).is_none());
            txn.observe("exit", &json!({"code":0}), name, "x");
        }
        assert!(txn.clone().finish(&root, 0).is_some());
        let mut awaiting_state = txn.clone();
        awaiting_state.state = Some("refs/heads/filter-state".into());
        assert!(awaiting_state.finish(&root, 0).is_none());
        assert!(txn.clone().finish(&root, 1).is_none());
        assert!(txn.clone().finish(&root.join("other"), 0).is_none());
        txn.observe(
            "start",
            &json!({"argv":["git","update-ref","refs/heads/other",old]}),
            "x/hook/nested",
            "x",
        );
        assert!(txn.finish(&root, 0).is_none());
    }
}
