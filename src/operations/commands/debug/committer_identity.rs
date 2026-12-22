use super::repository::RepositoryInfo;
use crate::config;
use crate::operations::git::repository::{
    GitAuthorIdentity, GitConfigIdentityResolution, GitIdentityResolution,
    global_git_config_identity_resolution,
};
use std::fmt::Write as _;

pub(super) struct GitCommitterIdentityInfo {
    pub(super) global_config: Result<GitConfigIdentityResolution, String>,
    pub(super) repository: RepositoryCommitterIdentity,
    pub(super) author_config: config::AuthorConfig,
}

pub(super) enum RepositoryCommitterIdentity {
    InRepository(GitIdentityResolution),
    NotInRepository(String),
}

pub(super) fn collect_git_committer_identity_info(
    repository_info: &RepositoryInfo,
) -> GitCommitterIdentityInfo {
    let global_config = global_git_config_identity_resolution().map_err(|e| e.to_string());
    let author_config = config::Config::fresh_author_cached();
    let repository = repository_info
        .committer_identity
        .clone()
        .map(RepositoryCommitterIdentity::InRepository)
        .unwrap_or_else(|| {
            RepositoryCommitterIdentity::NotInRepository(
                repository_info
                    .error
                    .clone()
                    .unwrap_or_else(|| "not in repository".to_string()),
            )
        });

    GitCommitterIdentityInfo {
        global_config,
        repository,
        author_config,
    }
}

pub(super) fn append_git_committer_identity(out: &mut String, identity: &GitCommitterIdentityInfo) {
    let _ = writeln!(out, "== Git Committer Identity ==");
    let _ = writeln!(out, "Global git config identity:");
    match &identity.global_config {
        Ok(global) => {
            append_raw_git_config_identity(out, global, "  ");
            append_git_author_identity(out, &global.identity, "  ");
        }
        Err(err) => {
            let _ = writeln!(out, "  <error: {}>", err);
        }
    }

    let _ = writeln!(out, "Repository effective committer identity:");
    match &identity.repository {
        RepositoryCommitterIdentity::InRepository(resolution) => {
            let raw = resolution
                .raw_git_var
                .as_deref()
                .unwrap_or("<unavailable; git-ai used config fallback>");
            let _ = writeln!(out, "  Raw GIT_COMMITTER_IDENT: {}", raw);
            append_git_author_identity(out, &resolution.identity, "  ");
        }
        RepositoryCommitterIdentity::NotInRepository(err) => {
            let _ = writeln!(out, "  <not in repository: {}>", err);
        }
    }

    let _ = writeln!(out, "Git AI author config override:");
    append_author_config(out, &identity.author_config, "  ");

    let _ = writeln!(out, "Git AI effective author identity:");
    match &identity.repository {
        RepositoryCommitterIdentity::InRepository(resolution) => {
            let effective_author = resolution
                .identity
                .with_author_config(&identity.author_config);
            append_git_author_identity(out, &effective_author, "  ");
        }
        RepositoryCommitterIdentity::NotInRepository(err) => {
            let _ = writeln!(out, "  <not in repository: {}>", err);
        }
    }
}

fn append_raw_git_config_identity(
    out: &mut String,
    identity: &GitConfigIdentityResolution,
    prefix: &str,
) {
    let raw_name = identity.raw_name.as_deref().unwrap_or("<unset>");
    let raw_email = identity.raw_email.as_deref().unwrap_or("<unset>");

    let _ = writeln!(out, "{}Raw user.name: {}", prefix, raw_name);
    let _ = writeln!(out, "{}Raw user.email: {}", prefix, raw_email);
}

fn append_git_author_identity(out: &mut String, identity: &GitAuthorIdentity, prefix: &str) {
    let formatted = identity
        .formatted()
        .unwrap_or_else(|| "<unavailable>".to_string());
    let name = identity.name.as_deref().unwrap_or("<unavailable>");
    let email = identity.email.as_deref().unwrap_or("<unavailable>");

    let _ = writeln!(out, "{}Formatted: {}", prefix, formatted);
    let _ = writeln!(out, "{}Parsed name: {}", prefix, name);
    let _ = writeln!(out, "{}Parsed email: {}", prefix, email);
}

fn append_author_config(out: &mut String, author: &config::AuthorConfig, prefix: &str) {
    let name = author.name.as_deref().unwrap_or("<unset>");
    let email = author.email.as_deref().unwrap_or("<unset>");

    let _ = writeln!(out, "{}author.name: {}", prefix, name);
    let _ = writeln!(out, "{}author.email: {}", prefix, email);
}
