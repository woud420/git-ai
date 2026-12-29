use super::discovery_no_exec::{
    canonicalize_workdir, discover_repository_paths_no_git_exec, git_config_file_for_repo_paths,
    require_dir,
};
use crate::config;
use crate::error::GitAiError;
use std::path::{Path, PathBuf};

pub(crate) struct RepositoryPolicyContext {
    canonical_workdir: PathBuf,
    remotes: Vec<(String, String)>,
}

pub(crate) struct RepositoryPolicyLocation {
    canonical_workdir: PathBuf,
    git_dir: PathBuf,
    git_common_dir: PathBuf,
}

impl RepositoryPolicyLocation {
    pub(crate) fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    pub(crate) fn repository_root(&self) -> &Path {
        &self.canonical_workdir
    }

    pub(crate) fn common_dir(&self) -> &Path {
        &self.git_common_dir
    }

    pub(crate) fn working_logs_dir(&self) -> PathBuf {
        super::worktree_storage_ai_dir(&self.git_dir, &self.git_common_dir).join("working_logs")
    }
}

impl RepositoryPolicyContext {
    pub(crate) fn is_collection_allowed(&self, config: &config::Config) -> bool {
        config
            .is_allowed_repository_with_context(Some(&self.remotes), Some(&self.canonical_workdir))
    }
}

pub(crate) fn discover_repository_policy_location_no_git_exec(
    path: &Path,
) -> Result<RepositoryPolicyLocation, GitAiError> {
    let paths = discover_repository_paths_no_git_exec(path)?;
    require_dir("Git directory", &paths.git_dir)?;
    require_dir("Git common directory", &paths.git_common_dir)?;
    require_dir("Work directory", &paths.workdir)?;
    let canonical_workdir = canonicalize_workdir(&paths.workdir)?;
    Ok(RepositoryPolicyLocation {
        canonical_workdir,
        git_dir: paths.git_dir,
        git_common_dir: paths.git_common_dir,
    })
}

// Verify the clone source against the same config snapshot used for authorization.
impl RepositoryPolicyLocation {
    pub(crate) fn allows_clone_from(&self, config: &config::Config, source: &str) -> bool {
        let Ok(file) = git_config_file_for_repo_paths(&self.git_dir, &self.git_common_dir) else {
            return false;
        };
        // A section can contain several URLs. Checking the last value alone
        // could approve a different first URL, which is the one Git fetches.
        let Some(urls) = file.strings("remote.origin.url") else {
            return false;
        };
        matches!(urls.as_slice(), [url] if url.as_ref() == source.as_bytes())
            && config.is_allowed_repository_with_context(
                Some(&remotes_with_urls_from_config(&file)),
                Some(&self.canonical_workdir),
            )
    }
}

pub(crate) fn load_repository_policy_context_no_git_exec(
    location: &RepositoryPolicyLocation,
) -> Result<RepositoryPolicyContext, GitAiError> {
    load_repository_policy_context_for_paths(
        &location.canonical_workdir,
        &location.git_dir,
        &location.git_common_dir,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn canonicalize_repository_policy_path(path: &Path) -> Result<PathBuf, GitAiError> {
    canonicalize_workdir(path)
}

pub(crate) fn load_repository_policy_context_for_paths(
    canonical_workdir: &Path,
    git_dir: &Path,
    git_common_dir: &Path,
) -> Result<RepositoryPolicyContext, GitAiError> {
    let config = git_config_file_for_repo_paths(git_dir, git_common_dir)?;
    let remotes = remotes_with_urls_from_config(&config);
    Ok(RepositoryPolicyContext {
        canonical_workdir: canonical_workdir.to_owned(),
        remotes,
    })
}

pub(super) fn remotes_with_urls_from_config(
    config: &gix_config::File<'static>,
) -> Vec<(String, String)> {
    config
        .sections()
        .filter_map(|section| {
            if !section.header().name().eq_ignore_ascii_case(b"remote") {
                return None;
            }
            let name = section.header().subsection_name()?;
            let url = section.body().value("url")?;
            Some((name.to_string(), url.to_string()))
        })
        .collect()
}
