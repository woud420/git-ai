//! Git commands that another Git command runs, and that ingestion processes as
//! commands of their own.
//!
//! Git gives a child process a session id under its parent's, so the
//! `checkout` of `git submodule update`, the `commit` that `git submodule
//! foreach` runs and the `reset --hard` that checks out a new worktree for
//! `git worktree add` share their parent's root sid. Each child writes its
//! frames on its own connection, and the daemon can read them after the parent
//! has finished. So, before any other bookkeeping, ingestion gives such a child
//! a root sid of its own, and every later stage treats it as a command of its
//! own: a command run in the submodule, or the new worktree's checkout.

use super::ActorDaemonCoordinator;
use super::completed_roots::CompletedRoots;
use super::trace_helpers::{trace_argv_primary_command, trace_payload_argv};
use crate::error::GitAiError;
use crate::model::domain::ROUTED_SID_SEPARATOR;
use crate::model::repository::error::PersistenceError;
use serde_json::Value;

const SUBMODULE_COMMANDS: &[&str] = &["checkout", "commit", "merge", "rebase"];
/// `worktree add` checks the new worktree out with `reset --hard`. No other
/// routed child is a `reset`, which is how analysis recognizes this checkout.
const WORKTREE_COMMANDS: &[&str] = &["reset"];

/// Whether ingestion gave this root sid to a command another command ran.
pub(crate) fn is_routed_child(root_sid: &str) -> bool {
    root_sid.contains(ROUTED_SID_SEPARATOR)
}

/// `git submodule` and `git worktree` roots and the children routed out of
/// them. All are bounded and outlive the root, because a child's frames can be
/// read after it.
#[derive(Debug, Default, Clone)]
pub(crate) struct RoutedChildren {
    submodule_roots: CompletedRoots,
    worktree_roots: CompletedRoots,
    children: CompletedRoots,
}

impl RoutedChildren {
    /// The root sid of a frame from a routed child or one of its descendants.
    /// `started` is the primary command of a `start` frame.
    pub(crate) fn route(&mut self, sid: &str, started: Option<&str>) -> Option<String> {
        let Some((root, _)) = sid.split_once('/') else {
            match started {
                Some("submodule") => self.submodule_roots.remember(sid),
                Some("worktree") => self.worktree_roots.remember(sid),
                _ => {}
            }
            return None;
        };
        let routed_commands = if self.submodule_roots.contains(root) {
            SUBMODULE_COMMANDS
        } else if self.worktree_roots.contains(root) {
            WORKTREE_COMMANDS
        } else {
            return None;
        };
        if let Some(child) = ancestors_and_self(sid).find(|sid| self.children.contains(sid)) {
            return Some(child.replace('/', ROUTED_SID_SEPARATOR) + &sid[child.len()..]);
        }
        if started.is_some_and(|command| routed_commands.contains(&command)) {
            self.children.remember(sid);
            return Some(sid.replace('/', ROUTED_SID_SEPARATOR));
        }
        None
    }
}

impl ActorDaemonCoordinator {
    /// Gives a frame from a routed child the root sid of that child. It reads
    /// no repository state.
    pub(crate) fn route_child(&self, payload: &mut Value) -> Result<(), GitAiError> {
        let Some(sid) = payload.get("sid").and_then(Value::as_str) else {
            return Ok(());
        };
        let started = (payload.get("event").and_then(Value::as_str) == Some("start"))
            .then(|| trace_argv_primary_command(&trace_payload_argv(payload)))
            .flatten();
        if !sid.contains('/') && !matches!(started.as_deref(), Some("submodule" | "worktree")) {
            return Ok(());
        }
        let routed = self
            .trace_ingress_state
            .lock()
            .map_err(|_| PersistenceError::LockPoisoned {
                what: "trace ingress state",
            })?
            .routed_children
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

    fn submodule_root() -> RoutedChildren {
        let mut routing = RoutedChildren::default();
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
        assert!(is_routed_child("R|H|C"));
        assert!(!is_routed_child("R"));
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
        let mut routing = RoutedChildren::default();
        assert_eq!(routing.route("P", Some("pull")), None);
        assert_eq!(routing.route("P/C", Some("commit")), None);
    }

    #[test]
    fn a_worktree_root_routes_only_its_checkout() {
        let mut routing = RoutedChildren::default();
        assert_eq!(routing.route("W", Some("worktree")), None);
        assert_eq!(routing.route("W/B", Some("branch")), None);
        assert_eq!(routing.route("W/S", Some("symbolic-ref")), None);
        assert_eq!(routing.route("W/C", Some("commit")), None);
        assert_eq!(routing.route("W/R", Some("reset")).as_deref(), Some("W|R"));
        assert_eq!(routing.route("W/R", None).as_deref(), Some("W|R"));
        // `git submodule foreach 'git reset --hard'` keeps its child.
        let mut routing = submodule_root();
        assert_eq!(routing.route("R/H/X", Some("reset")), None);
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

    // The daemon can read a routed child's whole connection, `atexit`
    // included, long before the ingest worker reaches those frames.
    #[tokio::test]
    async fn a_closed_routed_child_holds_the_checkpoint_fence_until_processed() {
        let coord = Arc::new(ActorDaemonCoordinator::new());
        let sid = "W|R";
        coord.trace_root_connection_opened(sid).unwrap();
        for mut frame in [
            json!({"event":"start", "sid":sid, "time_ns":1000, "argv":["git", "reset", "--hard"]}),
            json!({"event":"atexit", "sid":sid, "code":0, "time_ns":1100}),
        ] {
            assert!(coord.prepare_trace_payload_for_ingest(&mut frame));
        }

        let close_markers = coord
            .record_trace_connection_close(&[sid.to_string()])
            .unwrap();

        assert_eq!(close_markers, [sid.to_string()]);
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                coord.wait_for_trace_ingest_processed_through()
            )
            .await
            .is_err()
        );
    }
}
