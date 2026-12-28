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
    let replaced = commits_only_in(repo, &old_tips, &new_tips, None)?;
    let replacements = commits_only_in(repo, &new_tips, &old_tips, None)?;
    Ok(pair_same_shapes(&replaced, &replacements))
}

// Message filters can execute arbitrary shell code. Verify both sides of the
// rewrite independently, including the complete parent topology. A state map
// is corroborating evidence only, never authority for unrelated pairs.
const FILTER_LIMIT: usize = 4096;

pub(super) fn filter_mappings(
    repo: &Repository,
    rewrite: &crate::model::domain::FilterBranchRewrite,
) -> Result<Vec<(String, String)>, GitAiError> {
    let old = std::slice::from_ref(&rewrite.old);
    let new = std::slice::from_ref(&rewrite.new);
    let before = commits_only_in(repo, old, new, Some(FILTER_LIMIT))?;
    if before.is_empty() || before.len() > FILTER_LIMIT {
        return Ok(Vec::new());
    }
    let after = commits_only_in(repo, new, old, Some(FILTER_LIMIT))?;
    let pairs = pair_same_shapes(&before, &after);
    let unique = pairs
        .iter()
        .map(|(_, dst)| dst)
        .collect::<std::collections::HashSet<_>>();
    if before.len() != after.len()
        || before.len() != pairs.len()
        || unique.len() != pairs.len()
        || !pairs
            .iter()
            .any(|(src, dst)| src == &rewrite.old && dst == &rewrite.new)
    {
        return Ok(Vec::new());
    }
    if let Some(state) = &rewrite.state {
        let Some(map) = read_filter_map(repo, state) else {
            return Ok(Vec::new());
        };
        if !map_agrees(&pairs, &map) {
            return Ok(Vec::new());
        }
    }
    Ok(pairs)
}

fn read_filter_map(repo: &Repository, state: &str) -> Option<String> {
    // Read one immutable blob. Bound its size before buffering the payload.
    let read = |kind: &str| {
        let mut args = repo.global_args_for_exec();
        args.extend([
            "--no-replace-objects".into(),
            "cat-file".into(),
            kind.into(),
            format!("{state}:filter.map"),
        ]);
        let output = crate::clients::git_cli::exec_git(&args).ok()?;
        String::from_utf8(output.stdout).ok()
    };
    let size = read("-s")?.trim().parse::<usize>().ok()?;
    if size > FILTER_LIMIT * 130 {
        return None;
    }
    read("blob")
}

fn map_agrees(pairs: &[(String, String)], text: &str) -> bool {
    use crate::model::git_oid::is_non_zero_oid;
    use std::collections::HashSet;
    let mut expected: HashMap<_, _> = pairs
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let mut sources = HashSet::new();
    let mut destinations = HashSet::new();
    for row in text.lines() {
        let Some((old, new)) = row.split_once(':') else {
            return false;
        };
        if !is_non_zero_oid(old)
            || !is_non_zero_oid(new)
            || old.len() != new.len()
            || !sources.insert(old)
            || !destinations.insert(new)
            || sources.len() > FILTER_LIMIT
            || (old != new && expected.remove(old) != Some(new))
        {
            return false;
        }
    }
    expected.is_empty()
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
    limit: Option<usize>,
) -> Result<Vec<CommitShape>, GitAiError> {
    let mut args = repo.global_args_for_exec();
    if limit.is_some() {
        args.push("--no-replace-objects".into());
    }
    args.push("rev-list".into());
    if let Some(limit) = limit {
        args.push(format!("--max-count={}", limit + 1));
    }
    args.extend(["--topo-order", "--reverse", "--format=%T %P", "--stdin"].map(String::from));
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

    #[test]
    fn state_map_must_confirm_the_complete_unique_projection() {
        let [a, b, c, d, e] = ["a", "b", "c", "d", "e"].map(|s| s.repeat(40));
        let pairs = [(a.clone(), b.clone()), (c.clone(), d.clone())];
        let good = format!("{a}:{b}\n{c}:{d}\n{e}:{e}\n");
        assert!(map_agrees(&pairs, &good));
        for bad in [
            format!("{a}:{b}"),
            format!("{a}:{b}\n{c}:{b}"),
            format!("{a}:{d}\n{c}:{b}"),
            format!("{good}{a}:{b}"),
            format!("{good}{b}:{a}"),
            format!("{good}bad-row"),
        ] {
            assert!(!map_agrees(&pairs, &bad));
        }
    }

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
