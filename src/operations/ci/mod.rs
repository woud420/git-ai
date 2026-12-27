use crate::clients::git_cli::exec_git;
use crate::error::GitAiError;
use crate::operations::git::refs::ref_exists;
use crate::operations::git::repository::{Repository, find_repository_in_path};

pub mod ci_context;
pub mod github;
pub mod gitlab;

/// Fetch a review head even when the original source branch has gone away.
/// The target may also have been deleted, so clone without selecting it.
fn clone_with_head(
    url: &str,
    clone_dir: &str,
    head_refspec: String,
) -> Result<Repository, GitAiError> {
    exec_git(&[
        "clone".to_string(),
        "--no-checkout".to_string(),
        "--".to_string(),
        url.to_string(),
        clone_dir.to_string(),
    ])?;
    exec_git(&[
        "-C".to_string(),
        clone_dir.to_string(),
        "fetch".to_string(),
        "--".to_string(),
        url.to_string(),
        head_refspec,
    ])?;
    find_repository_in_path(clone_dir)
}

/// A squash or rebase result is on neither the review head nor, once the base
/// branch is deleted, necessarily on any other branch.
fn fetch_merge_commit_if_missing(
    repo: &Repository,
    merge_commit_sha: &str,
    local_ref: &str,
) -> Result<(), GitAiError> {
    if repo
        .revparse_single(&format!("{merge_commit_sha}^{{commit}}"))
        .is_ok()
    {
        return Ok(());
    }
    let mut args = repo.global_args_for_exec();
    args.extend([
        "fetch".to_string(),
        "--no-tags".to_string(),
        "--".to_string(),
        "origin".to_string(),
        format!("{merge_commit_sha}:{local_ref}"),
    ]);
    exec_git(&args)?;
    Ok(())
}

/// Check out the cloned base branch, or `fallback_sha` if the branch is deleted,
/// and return the revision used. The rewrite needs a working tree because Git
/// reads `.gitattributes` from it when diffing commits.
fn checkout_base(
    repo: &Repository,
    base_ref: &str,
    fallback_sha: &str,
) -> Result<String, GitAiError> {
    let remote_base_ref = format!("refs/remotes/origin/{base_ref}");
    let base = if ref_exists(repo, &remote_base_ref) {
        remote_base_ref
    } else {
        println!("Base branch {base_ref} is not on the remote; using commit {fallback_sha}");
        repo.revparse_single(&format!("{fallback_sha}^{{commit}}"))?
            .id()
    };
    let mut args = repo.global_args_for_exec();
    args.extend(["checkout".to_string(), "--detach".to_string(), base.clone()]);
    exec_git(&args)?;
    Ok(base)
}
