//! Optional, local-only turn context for Codex authorship traces.
use crate::config::{Config, metrics_retention};
use crate::error::GitAiError;
use crate::model::authorship_log_serialization::generate_session_id;
use crate::model::checkpoint_request::{CheckpointRequest, PreparedPathRole, StreamFormat};
use crate::model::clock::now_secs;
use crate::model::codex_skills;
use crate::model::repository::metrics_db::MetricsDatabase;
use crate::model::repository::metrics_db::checkpoint_turns::{
    AppliedEdit, CompletedItem, ItemBatch, Scope, TurnContext,
};
pub use crate::model::repository::metrics_db::checkpoint_turns::{
    Resolution, SkillCoverage, TurnLink, TurnSkill,
};
use crate::model::repository::streams_db::StreamRecord;
use crate::operations::commit_links::native_id;
use crate::operations::git::repository::{
    discover_repository_policy_location_no_git_exec, load_repository_policy_context_no_git_exec,
};
use crate::operations::streams::agents::CodexAgent;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

pub(crate) const HOOK_TURN: &str = "codex_hook_turn";

fn authorized_scope(cwd: &Path, config: &Config) -> Option<Scope> {
    if !config.feature_flags().codex_checkpoint_turns {
        return None;
    }
    collection_scope(cwd, config)
}

/// Skills and checkpoints must agree on both paths even through a symlink.
/// Skill collection has its own consent and does not require the link flag.
pub(crate) fn collection_scope(cwd: &Path, config: &Config) -> Option<Scope> {
    if !config.has_allowed_repositories() || !cwd.is_absolute() {
        return None;
    }
    let repo = discover_repository_policy_location_no_git_exec(cwd).ok()?;
    let policy = load_repository_policy_context_no_git_exec(&repo).ok()?;
    if !policy.is_collection_allowed(config) {
        return None;
    }
    Some(Scope {
        workspace: repo.repository_root().to_str()?.to_owned(),
        project: repo.common_dir().canonicalize().ok()?.to_str()?.to_owned(),
    })
}

/// Resolve (Git AI session, checkpoint trace) pairs in input order, using
/// current permissions even when the writer is still running with old settings.
pub fn lookup(worktree: &Path, keys: &[(&str, &str)]) -> Result<Vec<Resolution>, GitAiError> {
    lookup_with(
        worktree,
        keys,
        &Config::fresh(),
        MetricsDatabase::checkpoint_reader,
    )
}

fn lookup_with(
    worktree: &Path,
    keys: &[(&str, &str)],
    config: &Config,
    open: impl FnOnce() -> Result<MetricsDatabase, GitAiError>,
) -> Result<Vec<Resolution>, GitAiError> {
    let Some(scope) = authorized_scope(worktree, config) else {
        return Ok(vec![Resolution::Unavailable; keys.len()]);
    };
    let Ok(days) = metrics_retention::from_disk() else {
        return Ok(vec![Resolution::Unavailable; keys.len()]);
    };
    let cutoff = now_secs().saturating_sub(u64::from(days) * 86_400);
    open()?.codex_checkpoint_turns(&scope, keys, cutoff)
}

fn call_id(id: &str) -> bool {
    native_id(id) && !id.eq_ignore_ascii_case("bash")
}

pub(crate) fn valid_trace(trace: &str) -> bool {
    trace
        .strip_prefix("t_")
        .is_some_and(|s| s.len() == 14 && native_id(s) && s.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// A post-acknowledgment message with only the identifiers already bound by
/// checkpoint_stream_authority. Never put a worktree or delivery ID on the wire.
pub(crate) struct PendingEdit {
    pub cwd: PathBuf,
    pub family: String,
    pub edit: AppliedEdit,
}

impl PendingEdit {
    pub(crate) fn from_applied(
        family: &str,
        mut request: CheckpointRequest,
        observed_ts: u64,
    ) -> Option<Self> {
        let agent = request.agent_id?;
        if agent.tool != "codex"
            || !request.checkpoint_kind.is_ai()
            || request.path_role != PreparedPathRole::Edited
        {
            return None;
        }
        let source = request.stream_source?;
        let conversation = source.external_session_id;
        let delivery = request.delivery_id?;
        let call = request.metadata.remove("tool_use_id")?;
        let kind = request.metadata.remove("edit_kind")?;
        let trace = request.trace_id;
        if source.format != StreamFormat::CodexJsonl
            || !native_id(&agent.id)
            || !native_id(&conversation)
            || !native_id(&delivery)
            || !call_id(&call)
            || !matches!(kind.as_str(), "file_edit" | "bash")
            || !valid_trace(&trace)
            || source.session_id != generate_session_id(&conversation, "codex")
            || (agent.id != conversation
                && source.external_parent_session_id.as_deref() != Some(&agent.id))
        {
            return None;
        }
        Some(Self {
            cwd: request.files.into_iter().next()?.repo_work_dir,
            family: family.to_owned(),
            edit: AppliedEdit {
                session: generate_session_id(&agent.id, "codex"),
                trace,
                delivery,
                conversation,
                hook_turn: request.metadata.remove(HOOK_TURN),
                call,
                kind,
                observed_ts,
            },
        })
    }
}

pub(crate) fn authorized_edits(
    batch: &[PendingEdit],
    config: &Config,
) -> Vec<(Scope, AppliedEdit)> {
    let mut scopes = std::collections::HashMap::new();
    batch
        .iter()
        .filter_map(|pending| {
            let scope = scopes
                .entry(&pending.cwd)
                .or_insert_with(|| authorized_scope(&pending.cwd, config))
                .as_ref()?;
            (scope.project == pending.family).then(|| (scope.clone(), pending.edit.clone()))
        })
        .collect()
}

/// The stream worker has already authorized this transcript and read a
/// byte/row-bounded batch. Require the actual rollout identity as well.
pub(crate) fn item_batch(stream: &StreamRecord, cwd: Option<&Path>) -> Option<ItemBatch> {
    if stream.tool != "codex"
        || stream.stream_kind != "transcript"
        || stream.stream_format != crate::model::stream_types::StreamFormat::CodexJsonl
    {
        return None;
    }
    let scope = authorized_scope(cwd?, &Config::fresh())?;
    let path = Path::new(&stream.stream_path);
    let conversation = &stream.external_session_id;
    if !native_id(conversation)
        || stream.session_id != generate_session_id(conversation, "codex")
        || CodexAgent::external_session_id_from_rollout_path(path).as_ref() != Some(conversation)
    {
        return None;
    }
    let meta = CodexAgent::rollout_metadata(path)?;
    if meta["id"] != *conversation
        || (stream.external_parent_session_id.is_some() || meta["thread_source"] == "subagent")
            && (meta["thread_source"] != "subagent"
                || meta["forked_from_id"].as_str()?
                    != stream.external_parent_session_id.as_deref()?
                || meta["forked_from_id"] == *conversation)
    {
        return None;
    }
    Some(ItemBatch {
        scope,
        conversation: conversation.clone(),
        items: vec![],
        contexts: vec![],
        catalog: vec![],
    })
}

fn path_hash(path: &str) -> String {
    use sha2::{Digest, Sha256};
    crate::hex::encode(&Sha256::digest(path.as_bytes()))
}

pub(crate) fn observe(batch: &mut ItemBatch, index: usize, raw: &Value) {
    let p = &raw["payload"];
    if raw["type"] == "response_item" {
        codex_skills::catalog(p, |path, name| {
            if name.len() <= 160
                && name
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"._-:".contains(&ch))
                && !crate::operations::authorship::secrets::text_contains_secrets(&name)
            {
                batch.catalog.push((index, path_hash(&path), name));
            }
        });
        return;
    }
    if raw["type"] == "turn_context" {
        if let Some(turn) = p["turn_id"].as_str().filter(|id| native_id(id)) {
            let same_worktree = p["cwd"].as_str().map(Path::new).is_some_and(|cwd| {
                cwd == Path::new(&batch.scope.workspace)
                    || (cwd.is_absolute()
                        && discover_repository_policy_location_no_git_exec(cwd).is_ok_and(|r| {
                            r.repository_root() == Path::new(&batch.scope.workspace)
                        }))
            });
            batch.contexts.push(TurnContext {
                index,
                turn: turn.to_owned(),
                same_worktree,
            });
        }
        return;
    }
    if raw["type"] != "event_msg"
        || p["type"] != "item_completed"
        || p["thread_id"] != batch.conversation
    {
        return;
    }
    let item = &p["item"];
    let Some(call) = item["id"].as_str().filter(|id| call_id(id)) else {
        return;
    };
    let mut read_paths = Vec::new();
    let kind = match (item["type"].as_str(), item["status"].as_str()) {
        (Some("UserMessage"), _) => Some("prompt"),
        (Some("FileChange"), Some("completed")) => Some("file_edit"),
        (Some("CommandExecution"), Some("completed")) if item["exit_code"].as_i64() == Some(0) => {
            codex_skills::command(p, |path| read_paths.push(path_hash(&path)));
            read_paths.sort_unstable();
            read_paths.dedup();
            Some("bash")
        }
        _ => None,
    };
    let interval = codex_skills::bounds(p["started_at_ms"].as_i64(), p["completed_at_ms"].as_i64());
    batch.items.push(CompletedItem {
        index,
        call: call.to_owned(),
        turn: p["turn_id"]
            .as_str()
            .filter(|id| native_id(id))
            .map(str::to_owned),
        kind,
        interval,
        read_paths,
    });
}
