//! Commands that `git submodule` runs inside a submodule.
//!
//! Git gives each process it spawns a session id under its parent's, so the
//! checkout of `git submodule update` or the commit of `git submodule foreach`
//! arrives under the superproject command's root sid. Grouped with that root,
//! it never reached the submodule's own family. A descendant of a
//! `git submodule` root whose argv names one of [`ROUTED_COMMANDS`] is
//! normalized as its own command instead, keyed by its own sid. Its
//! descendants stay with it, as a root's do, and none of its frames reach the
//! root, so it is processed once, by the family of the repository it reports.

use super::TraceNormalizer;
use crate::model::domain::NormalizedCommand;
use crate::operations::daemon::git_backend::GitBackend;
use crate::operations::daemon::trace_helpers::{
    trace_argv_primary_command, trace_payload_argv, trace_root_sid,
};
use serde_json::Value;

/// The commands `git submodule update` runs to move a submodule's HEAD, and
/// the commit a `foreach` command makes.
const ROUTED_COMMANDS: &[&str] = &["checkout", "commit", "merge", "rebase"];

/// Whether `cmd` was run by `git submodule` rather than invoked directly.
/// Such a command has no command-start reflog offsets: ingestion captures
/// them only for a root's own repository.
pub(crate) fn is_submodule_child(cmd: &NormalizedCommand) -> bool {
    trace_root_sid(&cmd.root_sid) != cmd.root_sid
}

impl<B: GitBackend> TraceNormalizer<B> {
    /// The sid that groups this frame: a routed submodule command, or the root.
    pub(super) fn command_sid<'a>(
        &mut self,
        payload: &Value,
        event: &str,
        sid: &'a str,
    ) -> &'a str {
        let root = trace_root_sid(sid);
        if sid == root {
            return root;
        }
        if let Some(routed) = sid_and_ancestors(sid)
            .find(|candidate| self.state.submodule_children.contains(*candidate))
        {
            return routed;
        }
        if event == "start" && self.routes_child(root, payload) {
            self.state.submodule_children.insert(sid.to_string());
            return sid;
        }
        root
    }

    fn routes_child(&self, root: &str, payload: &Value) -> bool {
        let child = trace_argv_primary_command(&trace_payload_argv(payload));
        child.is_some_and(|command| ROUTED_COMMANDS.contains(&command.as_str()))
            && self.state.pending.get(root).is_some_and(|pending| {
                trace_argv_primary_command(&pending.raw_argv).as_deref() == Some("submodule")
            })
    }

    /// Forgets the routed children of a finished root. A child whose frames
    /// did not complete by then is dropped: it fails closed.
    pub(super) fn forget_submodule_children(&mut self, root: &str) {
        if self.state.submodule_children.is_empty() {
            return;
        }
        let children = self
            .state
            .submodule_children
            .iter()
            .filter(|child| trace_root_sid(child) == root)
            .cloned()
            .collect::<Vec<_>>();
        for child in &children {
            self.state.submodule_children.remove(child);
        }
        self.sweep_orphans_for_roots(&children);
    }
}

/// `sid` and the sids of its ancestors, outermost first, excluding the root.
fn sid_and_ancestors(sid: &str) -> impl Iterator<Item = &str> {
    sid.match_indices('/')
        .skip(1)
        .map(|(index, _)| &sid[..index])
        .chain(std::iter::once(sid))
}
