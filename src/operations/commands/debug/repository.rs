use crate::operations::git::find_repository_in_path;
use crate::operations::git::repository::GitIdentityResolution;
use std::env;

pub(super) struct RepositoryInfo {
    pub(super) in_repository: bool,
    pub(super) error: Option<String>,
    pub(super) workdir: Option<String>,
    pub(super) git_dir: Option<String>,
    pub(super) common_dir: Option<String>,
    pub(super) branch: Option<String>,
    pub(super) head: Option<String>,
    pub(super) hooks_path: Option<String>,
    pub(super) remotes: Vec<(String, String)>,
    pub(super) committer_identity: Option<GitIdentityResolution>,
}

pub(super) fn collect_repository_info() -> RepositoryInfo {
    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| ".".to_string());

    let repo = match find_repository_in_path(&cwd) {
        Ok(repo) => repo,
        Err(e) => {
            return RepositoryInfo {
                in_repository: false,
                error: Some(e.to_string()),
                workdir: None,
                git_dir: None,
                common_dir: None,
                branch: None,
                head: None,
                hooks_path: None,
                remotes: Vec::new(),
                committer_identity: None,
            };
        }
    };

    let head = repo.head().ok();
    let committer_identity = repo.git_author_identity_resolution();

    RepositoryInfo {
        in_repository: true,
        error: None,
        workdir: repo.workdir().ok().map(|p| p.display().to_string()),
        git_dir: Some(repo.path().display().to_string()),
        common_dir: Some(repo.common_dir().display().to_string()),
        branch: head.as_ref().and_then(|h| h.shorthand().ok()),
        head: head.as_ref().and_then(|h| h.target().ok()),
        hooks_path: repo.config_get_str("core.hooksPath").ok().flatten(),
        remotes: repo.remotes_with_urls().unwrap_or_default(),
        committer_identity: Some(committer_identity),
    }
}
