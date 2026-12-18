use std::collections::HashMap;

use crate::clients::git_cli::exec_git_stdin;
use crate::error::GitAiError;
use crate::operations::git::repository::Repository;

struct CommitShape {
    sha: String,
    tree: String,
    parents: Vec<String>,
}

/// Pairs each commit `git history reword` replaced with its replacement.
///
/// A reword changes one commit message and replays the descendants without
/// touching any tree. So a replacement has the replaced commit's tree and its
/// parents, once those parents are replaced in turn. A commit without exactly
/// one such replacement stays unpaired and keeps no migrated note.
pub(super) fn reword_mappings(
    repo: &Repository,
    ref_moves: &[(String, String)],
) -> Result<Vec<(String, String)>, GitAiError> {
    let (old_tips, new_tips): (Vec<String>, Vec<String>) = ref_moves.iter().cloned().unzip();
    let replaced = commits_only_in(repo, &old_tips, &new_tips)?;
    let replacements = commits_only_in(repo, &new_tips, &old_tips)?;
    Ok(pair_same_shapes(&replaced, &replacements))
}

/// `replaced` must list parents before children.
fn pair_same_shapes(
    replaced: &[CommitShape],
    replacements: &[CommitShape],
) -> Vec<(String, String)> {
    let mut replacements_by_shape: HashMap<(&str, Vec<&str>), Vec<&str>> = HashMap::new();
    for commit in replacements {
        let parents = commit.parents.iter().map(String::as_str).collect();
        replacements_by_shape
            .entry((commit.tree.as_str(), parents))
            .or_default()
            .push(commit.sha.as_str());
    }

    let mut replacement_of: HashMap<&str, &str> = HashMap::new();
    let mut mappings = Vec::new();
    for commit in replaced {
        let parents = commit
            .parents
            .iter()
            .map(|parent| {
                let parent = parent.as_str();
                replacement_of.get(parent).copied().unwrap_or(parent)
            })
            .collect();
        if let Some([replacement]) = replacements_by_shape
            .get(&(commit.tree.as_str(), parents))
            .map(Vec::as_slice)
        {
            replacement_of.insert(commit.sha.as_str(), *replacement);
            mappings.push((commit.sha.clone(), replacement.to_string()));
        }
    }
    mappings
}

/// Commits reachable from `tips` but not from `excluded`, parents first.
fn commits_only_in(
    repo: &Repository,
    tips: &[String],
    excluded: &[String],
) -> Result<Vec<CommitShape>, GitAiError> {
    let mut args = repo.global_args_for_exec();
    args.extend(
        [
            "rev-list",
            "--topo-order",
            "--reverse",
            "--format=%T %P",
            "--stdin",
        ]
        .map(String::from),
    );
    let mut input = String::new();
    for tip in tips {
        input.push_str(&format!("{tip}\n"));
    }
    for tip in excluded {
        input.push_str(&format!("^{tip}\n"));
    }
    let output = exec_git_stdin(&args, input.as_bytes())?;
    Ok(parse_rev_list_shapes(&String::from_utf8_lossy(
        &output.stdout,
    )))
}

/// Parses `rev-list --format=%T %P`: a `commit <sha>` line, then the tree and
/// parents.
fn parse_rev_list_shapes(output: &str) -> Vec<CommitShape> {
    let mut commits = Vec::new();
    let mut lines = output.lines();
    while let Some(header) = lines.next() {
        let Some(sha) = header.strip_prefix("commit ") else {
            continue;
        };
        let mut fields = lines.next().unwrap_or_default().split_whitespace();
        let Some(tree) = fields.next() else {
            continue;
        };
        commits.push(CommitShape {
            sha: sha.trim().to_string(),
            tree: tree.to_string(),
            parents: fields.map(String::from).collect(),
        });
    }
    commits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shapes(output: &str) -> Vec<CommitShape> {
        parse_rev_list_shapes(output)
    }

    #[test]
    fn parses_commit_headers_trees_and_parents() {
        let parsed = shapes("commit r\ntr \ncommit c\ntc r\n");
        let summary: Vec<_> = parsed
            .iter()
            .map(|shape| {
                (
                    shape.sha.as_str(),
                    shape.tree.as_str(),
                    shape.parents.clone(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![("r", "tr", vec![]), ("c", "tc", vec!["r".to_string()])]
        );
    }

    #[test]
    fn pairs_a_reworded_chain_through_replaced_parents() {
        let replaced = shapes("commit a\nta p\ncommit b\ntb a\n");
        let replacements = shapes("commit a2\nta p\ncommit b2\ntb a2\n");

        assert_eq!(
            pair_same_shapes(&replaced, &replacements),
            vec![
                ("a".to_string(), "a2".to_string()),
                ("b".to_string(), "b2".to_string())
            ]
        );
    }

    #[test]
    fn leaves_changed_trees_and_ambiguous_shapes_unpaired() {
        // `a` changed its tree, as a fixup would, so neither it nor its child pairs.
        let replaced = shapes("commit a\nta p\ncommit b\ntb a\n");
        let replacements = shapes("commit a2\ntx p\ncommit b2\ntb a2\n");
        assert!(pair_same_shapes(&replaced, &replacements).is_empty());

        // Two replacements share one shape, so the replaced commit cannot choose.
        let replaced = shapes("commit a\nta p\n");
        let replacements = shapes("commit a2\nta p\ncommit a3\nta p\n");
        assert!(pair_same_shapes(&replaced, &replacements).is_empty());
    }
}
