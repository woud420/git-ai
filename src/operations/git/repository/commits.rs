//! Commit-oriented git-object wrappers: a peelable [`Object`], a [`CommitRange`],
//! [`Commit`], and the [`Commits`] iterator over a range or a commit's parents.
//! Sibling wrappers for trees, blobs, and references live in `git_objects`.

use super::core::Repository;
use super::git_objects::Tree;
use crate::clients::git_cli::exec_git;
use crate::error::GitAiError;
use crate::operations::authorship::diff_base::is_empty_tree;

pub struct Object<'a> {
    pub(super) repo: &'a Repository,
    pub(super) oid: String,
}

impl<'a> Object<'a> {
    pub fn id(&self) -> String {
        self.oid.clone()
    }

    // Recursively peel an object until a commit is found.
    pub fn peel_to_commit(&self) -> Result<Commit<'a>, GitAiError> {
        let oid = self
            .repo
            .revparse_single(&format!("{}^{{commit}}", self.oid))?
            .oid;
        Ok(Commit {
            repo: self.repo,
            oid,
        })
    }
}

#[derive(Debug, Clone)]

pub struct CommitRange<'a> {
    repo: &'a Repository,
    pub start_oid: String,
    pub end_oid: String,
    pub refname: String,
}

impl<'a> CommitRange<'a> {
    /// Create a new CommitRange with automatic refname inference.
    /// If refname is None, tries to find a single ref pointing to end_oid.
    /// If exactly one ref is found, uses that. Otherwise falls back to current HEAD.
    pub fn new_infer_refname(
        repo: &'a Repository,
        start_oid: String,
        end_oid: String,
        refname: Option<String>,
    ) -> Result<Self, GitAiError> {
        // Resolve start_oid and end_oid to actual commit SHAs
        let resolved_start = repo.revparse_single(&start_oid)?.id();
        let resolved_end = repo.revparse_single(&end_oid)?.id();

        let inferred_refname = match refname {
            Some(name) => name,
            None => {
                // Try to find refs pointing to resolved end_oid
                let mut args = repo.global_args_for_exec();
                args.push("for-each-ref".to_string());
                args.push("--points-at".to_string());
                args.push(resolved_end.clone());
                args.push("--format=%(refname)".to_string());

                let refs = match exec_git(&args) {
                    Ok(output) => {
                        let stdout = String::from_utf8(output.stdout).unwrap_or_default();
                        let refs: Vec<String> = stdout
                            .lines()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .collect();
                        refs
                    }
                    Err(_) => Vec::new(),
                };

                // If exactly one ref found, use it
                if refs.len() == 1 {
                    refs[0].clone()
                } else {
                    // Fall back to current HEAD
                    match repo.head() {
                        Ok(head_ref) => head_ref.name().unwrap_or("HEAD").to_string(),
                        Err(_) => "HEAD".to_string(),
                    }
                }
            }
        };

        Ok(Self {
            repo,
            start_oid: resolved_start,
            end_oid: resolved_end,
            refname: inferred_refname,
        })
    }

    pub fn repo(&self) -> &'a Repository {
        self.repo
    }

    pub fn is_valid(&self) -> Result<(), GitAiError> {
        // Check that both commits exist
        // Skip validation for empty tree hash - it's a special git object that may not exist in the repo
        if !is_empty_tree(&self.start_oid) {
            self.repo.find_commit(self.start_oid.clone())?;
        }
        self.repo.find_commit(self.end_oid.clone())?;

        // Check that both commits exist on the refname
        // Use git merge-base --is-ancestor <commit> <refname>
        // Skip merge-base check for empty tree hash since it's not part of commit history
        if !is_empty_tree(&self.start_oid)
            && !self
                .repo
                .is_ancestor(&self.start_oid, &self.refname)
                .unwrap_or(false)
        {
            return Err(GitAiError::Generic(format!(
                "Commit {} is not reachable from refname {}",
                self.start_oid, self.refname
            )));
        }

        if !self
            .repo
            .is_ancestor(&self.end_oid, &self.refname)
            .unwrap_or(false)
        {
            return Err(GitAiError::Generic(format!(
                "Commit {} is not reachable from refname {}",
                self.end_oid, self.refname
            )));
        }

        // Check that start is an ancestor of end (direct path between them)
        // Skip for empty tree hash - it's not part of the commit DAG
        if !is_empty_tree(&self.start_oid)
            && !self
                .repo
                .is_ancestor(&self.start_oid, &self.end_oid)
                .unwrap_or(false)
        {
            return Err(GitAiError::Generic(format!(
                "Commit {} is not an ancestor of {}",
                self.start_oid, self.end_oid
            )));
        }

        Ok(())
    }

    pub fn all_commits(&self) -> Vec<String> {
        let mut commits = Vec::new();
        let itt = self.clone().into_iter();

        for commit in itt {
            commits.push(commit.id());
        }
        commits
    }
}

impl<'a> IntoIterator for CommitRange<'a> {
    type Item = Commit<'a>;
    type IntoIter = Commits<'a>;

    fn into_iter(self) -> Self::IntoIter {
        // Empty range - return empty iterator
        if self.start_oid.is_empty() && self.end_oid.is_empty() {
            return Commits::new(self.repo, Vec::new());
        }

        // ie for single commit branches
        if self.start_oid == self.end_oid {
            return Commits::new(self.repo, vec![self.end_oid.clone()]);
        }

        // Use git rev-list to get all commits between start and end
        // Format: start_oid..end_oid means commits reachable from end_oid but not from start_oid
        let mut args = self.repo.global_args_for_exec();
        args.push("rev-list".to_string());
        args.push(format!("{}..{}", self.start_oid, self.end_oid));

        let commit_oids: Vec<String> = match exec_git(&args) {
            Ok(output) => {
                let stdout = String::from_utf8(output.stdout).unwrap_or_default();
                stdout
                    .lines()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            Err(_) => Vec::new(), // If they don't share lineage or error occurs, return empty
        };

        Commits::new(self.repo, commit_oids)
    }
}

/// The commits with the given OIDs, in order: a [`CommitRange`]'s commits or a
/// commit's parents.
pub struct Commits<'a> {
    repo: &'a Repository,
    oids: std::vec::IntoIter<String>,
}

impl<'a> Commits<'a> {
    fn new(repo: &'a Repository, oids: Vec<String>) -> Self {
        Self {
            repo,
            oids: oids.into_iter(),
        }
    }
}

impl<'a> Iterator for Commits<'a> {
    type Item = Commit<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let oid = self.oids.next()?;
        Some(Commit {
            repo: self.repo,
            oid,
        })
    }
}

pub struct Commit<'a> {
    pub(super) repo: &'a Repository,
    pub(super) oid: String,
}

impl<'a> Commit<'a> {
    pub fn id(&self) -> String {
        self.oid.clone()
    }

    pub fn tree(&self) -> Result<Tree<'a>, GitAiError> {
        let reader =
            crate::operations::git::fast_reader::FastObjectReader::new(&self.repo.git_common_dir);
        if let Some(tree_oid) = reader.try_read_commit_tree_oid(&self.oid) {
            return Ok(super::git_objects::make_tree(self.repo, tree_oid));
        }

        let tree_oid = self
            .repo
            .revparse_single(&format!("{}^{{tree}}", self.oid))?
            .oid;
        Ok(super::git_objects::make_tree(self.repo, tree_oid))
    }

    pub fn parent(&self, i: usize) -> Result<Commit<'a>, GitAiError> {
        // libgit2 uses 0-based indexing; Git's rev syntax uses 1-based parent selectors.
        let oid = self
            .repo
            .revparse_single(&format!("{}^{}", self.oid, i + 1))?
            .oid;
        Ok(Commit {
            repo: self.repo,
            oid,
        })
    }

    // Return an iterator over the parents of this commit.
    pub fn parents(&self) -> Commits<'a> {
        let reader =
            crate::operations::git::fast_reader::FastObjectReader::new(&self.repo.git_common_dir);
        if let Some(parent_oids) = reader.try_read_commit_parents(&self.oid) {
            return Commits::new(self.repo, parent_oids);
        }

        // Use `git show -s --format=%P <oid>` to get whitespace-separated parent OIDs
        let mut args = self.repo.global_args_for_exec();
        args.push("show".to_string());
        args.push("-s".to_string());
        args.push("--format=%P".to_string());
        args.push(self.oid.clone());

        let parent_oids: Vec<String> = match exec_git(&args) {
            Ok(output) => {
                let stdout = String::from_utf8(output.stdout).unwrap_or_default();
                stdout.split_whitespace().map(|s| s.to_string()).collect()
            }
            Err(_) => Vec::new(),
        };

        Commits::new(self.repo, parent_oids)
    }

    // Get the number of parents of this commit.
    // Use the parents iterator to return an iterator over all parents.
    pub fn parent_count(&self) -> Result<usize, GitAiError> {
        Ok(self.parents().count())
    }
}
