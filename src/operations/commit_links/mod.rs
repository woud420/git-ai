//! Optional session-to-commit export. Only successful canonical writes supply
//! content. No checkpoint, prompt, code or transcript is stored in the outbox.
mod delivery;
mod event;

use crate::config::{Config, internal_dir_path};
use crate::model::authorship_log_serialization::AuthorshipLog;
use crate::model::git_oid::is_non_zero_oid;
use crate::model::repository::commit_links::{Link, LinkStatus, Outbox};
use crate::model::working_log::AgentId;
use crate::operations::git::remote_url::normalize_repo_url;
use crate::operations::git::repository::Repository;
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

pub(crate) use delivery::{flush, spawn};

tokio::task_local! {
    pub(crate) static OPERATION_TIME: u128;
}

static CAPTURE_FAILURES: AtomicUsize = AtomicUsize::new(0);

fn digest(value: &str) -> String {
    crate::hex::encode(&Sha256::digest(value.as_bytes()))
}

pub(crate) fn enabled() -> bool {
    std::env::var("GIT_AI_COMMIT_LINKS").as_deref() == Ok("1")
}

fn endpoint(config: &Config) -> Option<String> {
    if !enabled() || !config.telemetry_enabled() {
        return None;
    }
    collector(&std::env::var("GIT_AI_COMMIT_LINKS_ENDPOINT").ok()?)
}

fn collector(raw: &str) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    let local = match url.host()? {
        url::Host::Ipv4(addr) => addr.is_loopback(),
        url::Host::Ipv6(addr) => addr.is_loopback(),
        url::Host::Domain(_) => false,
    };
    if !(url.scheme() == "https" || (url.scheme() == "http" && local))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with("/v1/logs")
    {
        return None;
    }
    Some(url.into())
}

fn path() -> Option<PathBuf> {
    Some(internal_dir_path()?.join("commit-links.db"))
}

// Use the same repository rules at capture and before delivery. Never send a
// raw remote or a filesystem path, even when only a local identity is possible.
fn allowed_repository(repo: &Repository, config: &Config) -> Option<String> {
    let remotes = repo.remotes_with_urls().ok()?;
    if !config.has_allowed_repositories()
        || !config
            .is_allowed_repository_with_context(Some(&remotes), Some(repo.canonical_workdir()))
        || remotes
            .iter()
            .any(|(_, url)| crate::diagnostic_sentinels::is_debug_self_check_remote_url(url))
    {
        return None;
    }
    let remote = remotes
        .iter()
        .find(|(name, _)| name == "origin")
        .or_else(|| remotes.first());
    if let Some(canonical) = remote.and_then(|(_, url)| normalize_repo_url(url).ok()) {
        return Some(format!("remote:{}", digest(&canonical)));
    }
    // Git and filesystem discovery can spell the same directory differently
    // (notably drive separators and extended-length prefixes on Windows).
    let common = repo.common_dir().canonicalize().ok()?;
    Some(format!("local:{}", digest(common.to_str()?)))
}

pub(crate) fn native_id(id: &str) -> bool {
    (1..=160).contains(&id.len())
        && !id.to_ascii_uppercase().starts_with("DEVIN_SESSION")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        && !matches!(
            id.to_ascii_lowercase().as_str(),
            "unknown"
                | "unknown_session"
                | "unknown-session"
                | "default"
                | "null"
                | "none"
                | "undefined"
                | "no-session"
                | "placeholder"
                | "n_a"
                | "mock_ai_session"
        )
        && id.bytes().any(|b| b.is_ascii_alphanumeric() && b != b'0')
}

fn session_link(sha: &str, agent: &AgentId) -> Option<Link> {
    let tool = match agent.tool.as_str() {
        "claude" | "claude-code" => "claude-code",
        "codex" | "devin" => agent.tool.as_str(),
        _ => return None,
    };
    native_id(&agent.id).then(|| Link {
        sha: sha.to_ascii_lowercase(),
        agent: tool.to_owned(),
        session: agent.id.clone(),
        parent: None,
    })
}

fn extract(sha: &str, content: &str) -> Vec<Link> {
    if !is_non_zero_oid(sha) {
        return vec![];
    }
    let Ok(log) = AuthorshipLog::deserialize_from_string(content) else {
        return vec![];
    };
    log.metadata
        .sessions
        .values()
        .map(|s| &s.agent_id)
        .chain(log.metadata.prompts.values().map(|p| &p.agent_id))
        .filter_map(|agent| session_link(sha, agent))
        .collect()
}

pub(crate) fn capture<'a>(
    config: &Config,
    repo: &Repository,
    notes: impl Iterator<Item = (&'a str, &'a str)>,
) {
    let Some(endpoint) = endpoint(config) else {
        return;
    };
    let Some(repository) = allowed_repository(repo, config) else {
        return;
    };
    let time = OPERATION_TIME
        .try_with(|time| *time)
        .ok()
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        });
    let mut links: Vec<_> = notes
        .flat_map(|(sha, content)| extract(sha, content))
        .collect();
    if links.is_empty() {
        return;
    }
    let mut persist = || -> Option<()> {
        let worktree = repo.canonical_workdir().to_str()?;
        let path = path()?;
        std::fs::create_dir_all(path.parent()?).ok()?;
        event::attach_parents(&path.with_file_name("transcripts-db"), worktree, &mut links);
        Outbox::open(&path)
            .ok()?
            .capture(&endpoint, &repository, worktree, &time.to_string(), &links)
            .ok()
    };
    if persist().is_none() {
        CAPTURE_FAILURES.fetch_add(1, Ordering::Relaxed);
        tracing::warn!("commit-link capture failed after successful authorship write");
    }
}

pub(crate) fn status() -> Option<LinkStatus> {
    if !enabled() {
        return None;
    }
    let endpoint = endpoint(&Config::fresh())?;
    let mut counts = match path() {
        Some(file) if !file.exists() => LinkStatus::default(),
        Some(file) => Outbox::inspect(&file, &endpoint).unwrap_or_else(|_| LinkStatus {
            unavailable: true,
            ..LinkStatus::default()
        }),
        None => LinkStatus {
            unavailable: true,
            ..LinkStatus::default()
        },
    };
    counts.capture_failures = CAPTURE_FAILURES.load(Ordering::Relaxed);
    Some(counts)
}

#[cfg(test)]
mod tests;
