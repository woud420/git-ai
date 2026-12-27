//! `prepare_trace_payload_for_ingest` as it was before it stopped copying a
//! root's context twice and reclassifying the root on every frame. The only adaptation is
//! the ordinary-root tag required by the shared ingress state.

use crate::operations::daemon::routed_children::is_routed_child;
use crate::operations::daemon::*;
use crate::operations::git::repo_state::common_dir_for_worktree;
use serde_json::{Value, json};

impl ActorDaemonCoordinator {
    pub(super) fn reference_prepare_trace_payload(&self, payload: &mut Value) -> bool {
        let event = payload
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let sid = payload
            .get("sid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if sid.is_empty() {
            return true;
        }

        let root = trace_root_sid(&sid).to_string();
        let argv = trace_payload_argv(payload);
        let has_own_argv = !argv.is_empty();
        let early_primary =
            trace_payload_cmd_name(payload).or_else(|| trace_argv_primary_command(&argv));
        let event_is_read_only =
            trace_invocation_is_definitely_read_only(early_primary.as_deref(), &argv);
        let root_start = event == "start" && sid == root;
        // Only a root's own start frame records when the root began.
        let started_at_ns = if root_start {
            trace_payload_time_ns(payload)
        } else {
            None
        };
        // Nothing reads the repository of a read-only root: its frames are
        // never queued and the family fences skip it. The root's own start
        // frame settles that here; later frames learn it under the lock.
        let worktree_hint = if root_start && has_own_argv && event_is_read_only {
            None
        } else {
            trace_payload_worktree_hint(payload)
        };

        let mut ingress = match self.trace_ingress_state.lock() {
            Ok(guard) => guard,
            Err(_) => return true,
        };
        if sid != root && ingress.completed_roots.contains(&root) {
            return false;
        }
        let known_read_only_root = ingress.root_definitely_read_only.contains(&root);
        ingress
            .root_last_activity_ns
            .insert(root.clone(), now_unix_nanos() as u64);

        if root_start {
            ingress
                .roots_seen_own_start
                .insert(root.clone(), TraceRootKind::Ordinary);
            let started_at_ns = started_at_ns.unwrap_or_else(now_unix_nanos);
            ingress
                .root_started_at_ns
                .entry(root.clone())
                .or_insert(started_at_ns);
        }

        if !known_read_only_root && let Some(worktree) = worktree_hint.clone() {
            if let Some(common_dir) = common_dir_for_worktree(&worktree) {
                let family = git_backend::family_key_for_common_dir(&common_dir).0;
                ingress.root_families.insert(root.clone(), family);
            }
            ingress.root_worktrees.insert(root.clone(), worktree);
        }

        let effective_argv = if has_own_argv {
            argv.as_slice()
        } else {
            ingress
                .root_argv
                .get(&root)
                .map(Vec::as_slice)
                .unwrap_or_default()
        };
        let effective_primary =
            early_primary.or_else(|| trace_argv_primary_command(effective_argv));
        let command_mutates_refs =
            trace_invocation_may_mutate_refs(effective_primary.as_deref(), effective_argv);
        if root_start && has_own_argv {
            if event_is_read_only {
                ingress.root_definitely_read_only.insert(root.clone());
            }
            ingress.root_argv.insert(root.clone(), argv);
        }
        if let Some(primary) = effective_primary.as_deref() {
            ingress
                .root_mutating
                .entry(root.clone())
                .or_insert(command_mutates_refs);
            let target_repo_only = trace_command_uses_target_repo_context_only(Some(primary));
            ingress
                .root_target_repo_only
                .entry(root.clone())
                .or_insert(target_repo_only);
        }

        let terminal = is_terminal_root_trace_event(&event, &sid, &root);
        // Only the root's primary def_repo identifies its repository with
        // authority: -C can conflict with GIT_DIR, and children can use other repos.
        if sid == root
            && event == "def_repo"
            && command_mutates_refs
            // Order optional notes export without reading unrelated local reflogs.
            && effective_primary.as_deref() != Some("send-pack")
            // Its notes sync needs ordering, but fetch-pack has no native ref
            // publication to capture on this latency-sensitive path.
            && effective_primary.as_deref() != Some("fetch-pack")
            // Restore joins mutation fences, but cannot move refs. Do not add
            // reflog reads to ingestion merely to order its workspace effect.
            && effective_primary.as_deref() != Some("restore")
            // Moving paths joins mutation fences, but cannot move refs either.
            && effective_primary.as_deref() != Some("mv")
            // Bisect uses its child receipt in the worker; ordering it must not
            // add reflog reads to the critical ingestion path.
            && effective_primary.as_deref() != Some("bisect")
            // A routed child adds no reflog reads to ingestion.
            && !is_routed_child(&root)
            && !ingress.root_reflog_start_offsets.contains_key(&root)
            && let Some(worktree) = worktree_hint
        {
            let offsets =
                crate::operations::daemon::ref_cursor::capture_reflog_start_offsets_for_worktree(
                    &worktree,
                );
            ingress
                .root_reflog_start_offsets
                .insert(root.clone(), offsets);
        }

        let read_only_root = event_is_read_only || known_read_only_root;
        // The caller drops read-only frames, so only a frame that will be
        // queued inherits its root's context, and one that carries its own
        // argv never takes the root's.
        let inherited = (!read_only_root).then(|| {
            (
                ingress
                    .root_argv
                    .get(&root)
                    .filter(|_| !has_own_argv)
                    .cloned(),
                ingress.root_started_at_ns.get(&root).copied(),
                ingress.root_reflog_start_offsets.get(&root).cloned(),
                ingress.root_worktrees.get(&root).cloned(),
            )
        });
        if terminal {
            ingress.root_worktrees.remove(&root);
            ingress.root_families.remove(&root);
            ingress.root_argv.remove(&root);
            ingress.root_started_at_ns.remove(&root);
            ingress.root_reflog_start_offsets.remove(&root);
            ingress.root_mutating.remove(&root);
            ingress.root_target_repo_only.remove(&root);
            ingress.root_last_activity_ns.remove(&root);
            ingress.root_definitely_read_only.remove(&root);
        }

        drop(ingress);

        if let Some(inherited) = inherited
            && let Some(object) = payload.as_object_mut()
        {
            if object.get("argv").is_none()
                && let Some(root_argv) = inherited.0
            {
                object.insert(TRACE_ROOT_ARGV_FIELD.to_string(), json!(root_argv));
            }
            if object.get(TRACE_ROOT_STARTED_AT_NS_FIELD).is_none()
                && let Some(started_at_ns) = inherited.1
            {
                let started_at_ns = u64::try_from(started_at_ns).unwrap_or(u64::MAX);
                object.insert(
                    TRACE_ROOT_STARTED_AT_NS_FIELD.to_string(),
                    json!(started_at_ns),
                );
            }
            if object.get(TRACE_ROOT_REFLOG_START_OFFSETS_FIELD).is_none()
                && let Some(offsets) = inherited.2
            {
                object.insert(
                    TRACE_ROOT_REFLOG_START_OFFSETS_FIELD.to_string(),
                    json!(offsets),
                );
            }
            if object.get(TRACE_ROOT_WORKTREE_FIELD).is_none()
                && object.get("worktree").is_none()
                && object.get("repo_working_dir").is_none()
                && let Some(worktree) = inherited.3
            {
                object.insert(
                    TRACE_ROOT_WORKTREE_FIELD.to_string(),
                    json!(worktree.to_string_lossy().to_string()),
                );
            }
        }

        !read_only_root
    }
}
