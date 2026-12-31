use super::{GitBackend, TraceNormalizer};
use crate::operations::daemon::trace_helpers::trace_token_is_git_executable;
use crate::operations::daemon::trace_normalizer::PendingTraceCommand;
use serde_json::Value;

impl<B: GitBackend> TraceNormalizer<B> {
    pub(in crate::operations::daemon::trace_normalizer) fn observe_push_alias_name(
        &mut self,
        payload: &Value,
        sid: &str,
        root: &str,
    ) {
        let Some(child) = sid
            .strip_prefix(root)
            .and_then(|tail| tail.strip_prefix('/'))
        else {
            return;
        };
        if child.is_empty()
            || child.contains('/')
            || payload.get("name").and_then(Value::as_str) != Some("push")
        {
            return;
        }
        let Some(pending) = self.state.pending.get_mut(root) else {
            return;
        };
        if pending.root_cmd_name.as_deref() == Some("push")
            || crate::operations::daemon::trace_helpers::trace_argv_primary_command(
                &pending.raw_argv,
            )
            .as_deref()
                == Some("push")
        {
            return;
        }
        match pending.push_alias_sid.as_deref() {
            None => pending.push_alias_sid = Some(sid.to_owned()),
            Some(owner) if owner == sid => {}
            Some(_) => pending.push_alias_targets = None,
        }
    }
}

pub(super) fn capture_parent(
    pending: &mut PendingTraceCommand,
    payload: &Value,
    sid: &str,
    root: &str,
    class: &str,
) -> bool {
    if sid != root || class != "git_alias" {
        return false;
    }
    let duplicate = pending.push_alias.is_some();
    if duplicate {
        pending.push_alias_targets = None;
    }
    // Inspect the same root frame for either transport. Keep only the pull
    // arguments needed to match its reflog, including an empty argument list.
    let launch = payload["argv"]
        .as_array()
        .map(Vec::as_slice)
        .filter(|argv| {
            payload["use_shell"] == false
                && argv
                    .first()
                    .and_then(Value::as_str)
                    .is_some_and(trace_token_is_git_executable)
        });
    pending.push_alias = Some(matches!(launch, Some([_, command, ..]) if command == "push"));
    pending.pull_alias_args = match launch {
        Some([_, command, args @ ..]) if command == "pull" && !duplicate => args
            .iter()
            .map(|arg| arg.as_str().map(str::to_owned))
            .collect(),
        _ => None,
    };
    true
}

pub(in crate::operations::daemon::trace_normalizer) fn finish(
    pending: &mut PendingTraceCommand,
) -> Option<Vec<String>> {
    // Parent and child connections can be drained in either order. A child's
    // bounded candidate becomes a destination only after its parent authorizes
    // the plain push alias; nested, ambiguous and unsupported children stay out.
    if pending.push_alias == Some(true) {
        if pending
            .transport_targets
            .as_ref()
            .is_some_and(Vec::is_empty)
        {
            pending.push_alias_targets.take()
        } else {
            None
        }
    } else {
        pending.transport_targets.take()
    }
}
