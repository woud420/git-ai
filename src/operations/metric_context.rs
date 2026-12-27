use super::git::{remote_url::resolve_repo_url_from_repo, repository::Repository};
use crate::metrics::EventAttributes;

/// Enrich only the repository fields, at the producer's existing query point.
pub(super) fn with_repository(mut attrs: EventAttributes, repo: &Repository) -> EventAttributes {
    if let Some(url) = resolve_repo_url_from_repo(repo) {
        attrs = attrs.repo_url(url);
    }
    if let Ok(head) = repo.head()
        && let Ok(branch) = head.shorthand()
    {
        attrs = attrs.branch(branch);
    }
    attrs
}
