//! Commands that `git submodule` runs inside a submodule.
//!
//! Git gives a child process a session id under its parent's, so the
//! `checkout` of `git submodule update` and the `commit` that `git submodule
//! foreach` runs share the superproject command's root sid. Each child writes
//! its frames on its own connection, and the daemon can read them after the
//! superproject command has finished. So, before any other bookkeeping,
//! ingestion gives such a child a root sid of its own, and every later stage
//! treats it as a command run in the submodule.

use super::ActorDaemonCoordinator;
use super::completed_roots::CompletedRoots;
use super::trace_helpers::{trace_argv_primary_command, trace_payload_argv};
use crate::error::GitAiError;
use crate::model::repository::error::PersistenceError;
use serde_json::Value;

const ROUTED_COMMANDS: &[&str] = &["checkout", "commit", "merge", "rebase"];
/// Joins the sids of a routed child in place of `/`, which makes it a root sid.
const ROUTED_SID_SEPARATOR: &str = "|";

/// Whether ingestion gave this root sid to a command `git submodule` ran.
pub(crate) fn is_submodule_child(root_sid: &str) -> bool {
    root_sid.contains(ROUTED_SID_SEPARATOR)
}

/// `git submodule` roots and the children routed out of them. Both are bounded
/// and outlive the root, because a child's frames can be read after it.
#[derive(Debug, Default, Clone)]
pub(crate) struct SubmoduleChildren {
    roots: CompletedRoots,
    children: CompletedRoots,
}

impl SubmoduleChildren {
    /// The root sid of a frame from a routed child or one of its descendants.
    /// `started` is the primary command of a `start` frame.
    pub(crate) fn route(&mut self, sid: &str, started: Option<&str>) -> Option<String> {
        let Some((root, _)) = sid.split_once('/') else {
            if started == Some("submodule") {
                self.roots.remember(sid);
            }
            return None;
        };
        if !self.roots.contains(root) {
            return None;
        }
        if let Some(child) = ancestors_and_self(sid).find(|sid| self.children.contains(sid)) {
            return Some(child.replace('/', ROUTED_SID_SEPARATOR) + &sid[child.len()..]);
        }
        if started.is_some_and(|command| ROUTED_COMMANDS.contains(&command)) {
            self.children.remember(sid);
            return Some(sid.replace('/', ROUTED_SID_SEPARATOR));
        }
        None
    }
}

impl ActorDaemonCoordinator {
    /// Gives a frame from a command `git submodule` ran the root sid of that
    /// command. It reads no repository state.
    pub(crate) fn route_submodule_child(&self, payload: &mut Value) -> Result<(), GitAiError> {
        let Some(sid) = payload.get("sid").and_then(Value::as_str) else {
            return Ok(());
        };
        let started = (payload.get("event").and_then(Value::as_str) == Some("start"))
            .then(|| trace_argv_primary_command(&trace_payload_argv(payload)))
            .flatten();
        if !sid.contains('/') && started.as_deref() != Some("submodule") {
            return Ok(());
        }
        let routed = self
            .trace_ingress_state
            .lock()
            .map_err(|_| PersistenceError::LockPoisoned {
                what: "trace ingress state",
            })?
            .submodule_children
            .route(sid, started.as_deref());
        if let Some(routed) = routed {
            payload["sid"] = Value::String(routed);
        }
        Ok(())
    }
}

/// The sids of `sid`'s ancestors below the root, outermost first, then `sid`.
fn ancestors_and_self(sid: &str) -> impl Iterator<Item = &str> {
    sid.match_indices('/')
        .skip(1)
        .map(|(index, _)| &sid[..index])
        .chain(std::iter::once(sid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::daemon::{
        finalize_trace_connection_roots, process_trace_connection_line,
    };
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    fn submodule_root() -> SubmoduleChildren {
        let mut routing = SubmoduleChildren::default();
        assert_eq!(routing.route("R", Some("submodule")), None);
        routing
    }

    #[test]
    fn a_routed_child_and_its_descendants_share_its_own_root_sid() {
        let mut routing = submodule_root();
        assert_eq!(routing.route("R/H", Some("submodule--helper")), None);
        assert_eq!(
            routing.route("R/H/C", Some("commit")).as_deref(),
            Some("R|H|C")
        );
        assert_eq!(routing.route("R/H/C", None).as_deref(), Some("R|H|C"));
        assert_eq!(
            routing.route("R/H/C/M", Some("maintenance")).as_deref(),
            Some("R|H|C/M")
        );
        assert_eq!(routing.route("R/H", None), None);
        assert_eq!(routing.route("R/Q", Some("rev-parse")), None);
        assert!(is_submodule_child("R|H|C"));
        assert!(!is_submodule_child("R"));
    }

    #[test]
    fn a_routed_child_claims_the_commands_it_runs() {
        let mut routing = submodule_root();
        assert_eq!(
            routing.route("R/H/B", Some("rebase")).as_deref(),
            Some("R|H|B")
        );
        assert_eq!(
            routing.route("R/H/B/C", Some("commit")).as_deref(),
            Some("R|H|B/C")
        );
    }

    #[test]
    fn children_of_other_roots_keep_their_root() {
        let mut routing = SubmoduleChildren::default();
        assert_eq!(routing.route("P", Some("pull")), None);
        assert_eq!(routing.route("P/C", Some("commit")), None);
    }

    fn read_connection(
        coord: &Arc<ActorDaemonCoordinator>,
        frames: &[Value],
    ) -> BTreeMap<String, bool> {
        let mut roots = BTreeMap::new();
        for frame in frames {
            process_trace_connection_line(&frame.to_string(), Arc::clone(coord), &mut roots)
                .unwrap();
        }
        roots
    }

    // On Linux, `git submodule` can finish before the daemon accepts the
    // connection of any command it ran.
    #[tokio::test]
    async fn a_child_read_after_its_submodule_root_finished_is_its_own_root() {
        let coord = Arc::new(ActorDaemonCoordinator::new());
        coord.start_trace_ingest_worker().unwrap();
        let root = read_connection(
            &coord,
            &[
                json!({"event":"start", "sid":"R", "time_ns":1000,
                    "argv":["git", "submodule", "foreach", "git commit -qam x"]}),
                json!({"event":"atexit", "sid":"R", "code":0, "time_ns":1100}),
            ],
        );
        finalize_trace_connection_roots(Arc::clone(&coord), root).unwrap();
        assert!(
            coord
                .trace_ingress_state
                .lock()
                .unwrap()
                .completed_roots
                .contains("R")
        );

        let child = read_connection(
            &coord,
            &[json!({"event":"start", "sid":"R/H/C", "time_ns":2000,
                "argv":["git", "commit", "-qam", "x"]})],
        );

        assert_eq!(child.get("R|H|C"), Some(&true));
        let ingress = coord.trace_ingress_state.lock().unwrap();
        assert!(ingress.root_argv.contains_key("R|H|C"));
        assert!(!ingress.root_last_activity_ns.contains_key("R"));
        drop(ingress);
        coord.request_shutdown();
    }
}
