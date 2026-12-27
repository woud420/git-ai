use super::{allowed_repository, digest, endpoint, event, path, status};
use crate::clients::http::build_agent;
use crate::config::Config;
use crate::model::repository::commit_links::{Delivery, LinkStatus, Outbox, Pending};
use crate::operations::git::patch_id::{PatchDiffMode, stable_patch_ids_for_commits};
use crate::operations::git::repository::{
    Repository, discover_repository_in_path_no_git_exec,
    discover_repository_policy_location_no_git_exec, load_repository_policy_context_no_git_exec,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Semaphore;

static PERMIT: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

pub(crate) fn spawn() {
    if !super::enabled() {
        return;
    }
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if let Some(counts) = flush().await
                && counts.unavailable
            {
                tracing::warn!("commit-link outbox unavailable");
            }
        }
    });
}

pub(crate) async fn flush() -> Option<LinkStatus> {
    if !super::enabled() {
        return None;
    }
    let permit = PERMIT.clone().acquire_owned().await.ok()?;
    let result = tokio::task::spawn_blocking(move || {
        // A timed out await must not let a second worker send the same rows.
        let _permit = permit;
        let config = Config::fresh();
        let endpoint = endpoint(&config)?;
        let token = std::env::var("GIT_AI_COMMIT_LINKS_TOKEN").unwrap_or_default();
        let key = digest(&token);
        if let Some(file) = path()
            && file.is_file()
        {
            let result = Outbox::open(&file).and_then(|mut db| {
                // Bound a pass even when writers continuously add new records.
                for _ in 0..16 {
                    if !deliver_batch(&mut db, &endpoint, &token, &key)? {
                        break;
                    }
                }
                Ok(())
            });
            if result.is_err() {
                return Some(unavailable());
            }
        }
        status()
    })
    .await;
    result.unwrap_or_else(|_| Some(unavailable()))
}

fn unavailable() -> LinkStatus {
    LinkStatus {
        unavailable: true,
        ..LinkStatus::default()
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

// canonicalize() includes a verbatim prefix on Windows. Use a Git-compatible
// path for -C, but keep the exact canonical identity in the durable queue.
#[cfg(any(windows, test))]
fn windows_git_root(saved: &str) -> PathBuf {
    if let Some(share) = saved.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{share}"));
    }
    crate::operations::mdm::paths::clean_path(PathBuf::from(saved))
}

fn delivery_repository(saved: &str, config: &Config) -> Option<Repository> {
    #[cfg(windows)]
    let root = windows_git_root(saved);
    #[cfg(not(windows))]
    let root = PathBuf::from(saved);
    if !root.is_absolute() {
        return None;
    }
    // Opening a Repository initializes storage. Validate consent and reject
    // parent discovery or redirected checkouts before doing so.
    let location = discover_repository_policy_location_no_git_exec(&root).ok()?;
    if location.repository_root() != Path::new(saved)
        || !load_repository_policy_context_no_git_exec(&location)
            .ok()?
            .is_collection_allowed(config)
    {
        return None;
    }
    discover_repository_in_path_no_git_exec(&root).ok()
}

fn deliver_batch(db: &mut Outbox, target: &str, token: &str, key: &str) -> rusqlite::Result<bool> {
    let Some(mut batch) = db.next(target, key, now())? else {
        return Ok(false);
    };
    if token.trim().is_empty() {
        db.record(&batch.rows, Delivery::Blocked(key), now())?;
        return Ok(true);
    }
    let config = Config::fresh();
    if endpoint(&config).as_deref() != Some(target) {
        return Ok(false);
    }
    let Some(repo) = delivery_repository(&batch.worktree, &config) else {
        db.record(&batch.rows, Delivery::Retry, now())?;
        return Ok(true);
    };
    if repo.canonical_workdir().to_str() != Some(batch.worktree.as_str())
        || allowed_repository(&repo, &config).as_ref() != Some(&batch.repository)
    {
        // Keep the original target and identity. A future consent or repository
        // repair can resume this queue, never reassociate it.
        db.record(&batch.rows, Delivery::Retry, now())?;
        return Ok(true);
    }
    if batch.rows.iter().any(|r| r.payload.is_none()) {
        let commits: Vec<_> = batch.rows.iter().map(|row| row.link.sha.clone()).collect();
        let patches = stable_patch_ids_for_commits(&repo, &commits, PatchDiffMode::Canonical).ok();
        for (index, row) in batch.rows.iter_mut().enumerate() {
            if row.payload.is_none() {
                let patch = patches
                    .as_ref()
                    .and_then(|ids| ids.get(index))
                    .and_then(Option::as_deref);
                row.payload = Some(event::record(row, &batch.repository, patch));
            }
        }
        db.prepare(&batch.rows)?;
    }
    deliver(db, target, token, key, &batch.rows)
}

fn deliver(
    db: &mut Outbox,
    target: &str,
    token: &str,
    key: &str,
    rows: &[Pending],
) -> rusqlite::Result<bool> {
    let Some(body) = event::body(rows) else {
        db.record(rows, Delivery::Failed, now())?;
        return Ok(true);
    };
    // Never forward credentials or relationship data across an HTTP redirect.
    let agent = build_agent(Some(5));
    let response = agent
        .post(target)
        .config()
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .send(body.as_bytes());
    let result = match response {
        Ok(mut response) => match response.status().as_u16() {
            200..=299 => {
                let accepted = response
                    .body_mut()
                    .with_config()
                    .limit(65536)
                    .read_to_string()
                    .is_ok_and(|body| accepted(&body));
                if accepted {
                    Delivery::Sent
                } else {
                    Delivery::Failed
                }
            }
            401 => Delivery::Blocked(key),
            413 if rows.len() > 1 => {
                let (left, right) = rows.split_at(rows.len() / 2);
                if !deliver(db, target, token, key, left)? {
                    return Ok(false);
                }
                return deliver(db, target, token, key, right);
            }
            429 | 500..=599 => Delivery::Retry,
            _ => Delivery::Failed,
        },
        Err(_) => Delivery::Retry,
    };
    let resume = !matches!(result, Delivery::Blocked(_));
    db.record(rows, result, now())?;
    Ok(resume)
}

fn accepted(body: &str) -> bool {
    if body.trim().is_empty() {
        return true;
    }
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return false;
    };
    if !value.is_object() || value.get("error").is_some() {
        return false;
    }
    // Omitted counts mean zero. A malformed or rejected partial response
    // must never mark the queued records as delivered.
    for field in ["partialSuccess", "partial_success"] {
        let Some(partial) = value.get(field) else {
            continue;
        };
        if !partial.is_object() {
            return false;
        }
        for key in ["rejectedLogRecords", "rejected_log_records"] {
            if let Some(count) = partial.get(key)
                && count.as_str() != Some("0")
                && count.as_u64() != Some(0)
            {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests;
