//! Places checkpoint line authors on a commit that was reformatted after the
//! last checkpoint. The carryover snapshot then still has the checkpoint's line
//! numbers, so the commit's lines have to be matched by content instead.

use crate::model::attribution_tracker::LineAttribution;
use crate::model::authorship_log::is_ai_author_id;
use crate::model::working_log::CheckpointKind;
use imara_diff::{Algorithm, Diff, Hunk, InternedInput};
use std::ops::Range;

/// The checkpoint author of a line, or `None` when no checkpoint claims it.
type Author<'a> = Option<&'a str>;

/// The author of each committed line (index 0 is line 1). Returns `None` when
/// the commit replaced no checkpointed block with a differently laid out one.
pub(super) fn reflowed_line_authors<'a>(
    attrs: &'a [LineAttribution],
    observed: &str,
    committed: &str,
) -> Option<Vec<Author<'a>>> {
    let old: Vec<&str> = observed.lines().collect();
    let new: Vec<&str> = committed.lines().collect();
    let hunks = aligned_hunks(&old, &new);
    let changes_layout = |hunk: &Hunk| {
        !hunk.after.is_empty() && (hunk.before.len() != hunk.after.len() || hunk.before.len() > 1)
    };
    if !hunks.iter().any(changes_layout) {
        return None;
    }

    let old_authors = authors_by_line(attrs, old.len());
    let mut authors = Vec::with_capacity(new.len());
    let mut rewritten = Vec::new();
    let mut unchanged_from = 0;
    for hunk in &hunks {
        let before = hunk.before.start as usize..hunk.before.end as usize;
        let after = hunk.after.start as usize..hunk.after.end as usize;
        authors.extend_from_slice(&old_authors[unchanged_from..before.start]);
        unchanged_from = before.end;

        let replaced = &old_authors[before.clone()];
        if let Some(reflowed) = reflow_authors(&old[before.clone()], &new[after.clone()], replaced)
        {
            authors.extend(reflowed);
        } else {
            authors.extend(rewrite_authors(replaced, after.len()));
            rewritten.push((before, after));
        }
    }
    authors.extend_from_slice(&old_authors[unchanged_from..]);

    for (before, after) in rewritten {
        forget_ambiguous_ai_lines(&mut authors, &old, &new, &old_authors, before, after);
    }
    if let Some(reflowed) = reflow_authors(&old, &new, &old_authors) {
        // Only the layout changed, so the text itself places every line, even
        // where repeated lines let the diff above pair up the wrong ones.
        for (line, author) in reflowed.into_iter().enumerate() {
            if !new[line].trim().is_empty() {
                authors[line] = author;
            }
        }
    }
    Some(authors)
}

/// An unchanged line next to a rewritten block may equal a line that the rewrite
/// added, or another author's line that it dropped. Which of the two the agent
/// wrote is unknown, so the unchanged one loses its AI credit.
fn forget_ambiguous_ai_lines(
    authors: &mut [Author],
    old: &[&str],
    new: &[&str],
    old_authors: &[Author],
    before: Range<usize>,
    after: Range<usize>,
) {
    let mut forget_if_ambiguous = |line: usize| {
        let author = authors[line];
        let repeated = new[after.clone()].contains(&new[line])
            || before
                .clone()
                .any(|dropped| old[dropped] == new[line] && old_authors[dropped] != author);
        if repeated
            && author.is_some_and(is_ai_author_id)
            && old_authors.iter().any(|other| *other != author)
        {
            authors[line] = None;
        }
        repeated
    };
    let _ = (0..after.start).rev().all(&mut forget_if_ambiguous);
    let _ = (after.end..new.len()).all(&mut forget_if_ambiguous);
}

/// Line hunks, slid onto neighbouring changes as Git does, so that a repeated
/// line such as `}` does not split one replaced block in two.
fn aligned_hunks(old: &[&str], new: &[&str]) -> Vec<Hunk> {
    let mut input = InternedInput::default();
    input.update_before(old.iter().copied());
    input.update_after(new.iter().copied());
    let mut diff = Diff::compute(Algorithm::Myers, &input);
    diff.postprocess_lines(&input);
    diff.hunks().collect()
}

fn authors_by_line(attrs: &[LineAttribution], line_count: usize) -> Vec<Author<'_>> {
    let mut authors = vec![None; line_count];
    for attr in attrs {
        if attr.author_id == CheckpointKind::Human.to_str() {
            continue;
        }
        let start = (attr.start_line.max(1) - 1) as usize;
        for author in authors.iter_mut().take(attr.end_line as usize).skip(start) {
            *author = Some(attr.author_id.as_str());
        }
    }
    authors
}

/// Authors of a block whose text only moved between lines: each new line belongs
/// to the author of the old lines its text came from. Returns `None` if anything
/// but whitespace and commas (formatters add trailing ones) changed.
fn reflow_authors<'a>(
    old: &[&str],
    new: &[&str],
    authors: &[Author<'a>],
) -> Option<Vec<Author<'a>>> {
    fn text<'t>(lines: &'t [&str]) -> impl Iterator<Item = (usize, char)> + 't {
        lines.iter().enumerate().flat_map(|(index, line)| {
            line.chars()
                .filter(|c| !c.is_whitespace() && *c != ',')
                .map(move |c| (index, c))
        })
    }

    let mut sources: Vec<Vec<Author<'a>>> = vec![Vec::new(); new.len()];
    let mut old_text = text(old);
    for (new_line, new_char) in text(new) {
        let (old_line, old_char) = old_text.next()?;
        if old_char != new_char {
            return None;
        }
        if sources[new_line].last() != Some(&authors[old_line]) {
            sources[new_line].push(authors[old_line]);
        }
    }
    if old_text.next().is_some() {
        return None;
    }
    Some(sources.iter().map(|sources| sole_author(sources)).collect())
}

/// One author for text from several: a known human if any took part, so that the
/// human's text is never credited to AI, and otherwise only an undisputed author.
fn sole_author<'a>(sources: &[Author<'a>]) -> Author<'a> {
    let first = *sources.first()?;
    sources
        .iter()
        .copied()
        .find(|author| author.is_some_and(|id| !is_ai_author_id(id)))
        .unwrap_or_else(|| first.filter(|_| sources.iter().all(|author| *author == first)))
}

/// Authors of a block whose text changed as well. Lines keep their position, as
/// for any edit without a checkpoint, but a resized block of several authors does
/// not show which lines are the agent's: only its known-human lines are kept.
fn rewrite_authors<'a>(replaced: &[Author<'a>], new_len: usize) -> Vec<Author<'a>> {
    if replaced.len() == new_len {
        return replaced.to_vec();
    }
    let mut authors = vec![None; new_len];
    let Some(last) = new_len.checked_sub(1) else {
        return authors;
    };
    let one_author = replaced.windows(2).all(|pair| pair[0] == pair[1]);
    for (line, author) in replaced.iter().enumerate() {
        if author.is_some_and(|id| !is_ai_author_id(id)) {
            authors[line.min(last)] = *author;
        } else if one_author && line <= last {
            authors[line] = *author;
        }
    }
    authors
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `checkpoint` lists each line with its author: `A` and `B` are agents, `H` is
    /// a known human and `-` is nobody. Returns the committed lines' authors.
    fn credit(checkpoint: &[(char, &str)], committed: &[&str]) -> Option<String> {
        let id = |author| match author {
            'H' => "h_human",
            'A' => "s_a::t_1",
            _ => "s_b::t_1",
        };
        let attrs: Vec<_> = (1u32..)
            .zip(checkpoint)
            .filter(|(_, (author, _))| *author != '-')
            .map(|(line, (author, _))| LineAttribution::new(line, line, id(*author).into(), None))
            .collect();
        let observed: String = checkpoint
            .iter()
            .map(|(_, line)| format!("{line}\n"))
            .collect();
        let committed_text: String = committed.iter().map(|line| format!("{line}\r\n")).collect();
        let authors = reflowed_line_authors(&attrs, &observed, &committed_text)?;
        assert_eq!(authors.len(), committed.len());
        let letter = |author: Author| match author {
            None => '-',
            Some(author) => ['H', 'A', 'B']
                .into_iter()
                .find(|a| id(*a) == author)
                .unwrap(),
        };
        Some(authors.into_iter().map(letter).collect())
    }

    #[test]
    fn unchanged_layout_is_left_to_the_carryover_snapshot() {
        assert_eq!(credit(&[('A', "a"), ('A', "b")], &["a", "b"]), None);
        assert_eq!(credit(&[('A', "a"), ('A', "b")], &["a", "c"]), None);
        assert_eq!(credit(&[('A', "a"), ('A', "b")], &["b"]), None);
    }

    #[test]
    fn reflowed_lines_follow_their_text() {
        let checkpoint = [('H', "f(a, b)"), ('A', "g(c)"), ('-', "h(d)"), ('B', "x")];
        let committed = [
            "f(", " a,", " b,", ")", "g(", " c", ")", "h(", " d", ")", "x",
        ];
        assert_eq!(credit(&checkpoint, &committed).unwrap(), "HHHHAAA---B");
    }

    #[test]
    fn joined_line_of_several_authors_is_not_credited_to_ai() {
        for (authors, expected) in [("AA", "AA"), ("AB", "-A"), ("A-", "-A"), ("AH", "HA")] {
            let mut authors = authors.chars();
            let checkpoint = [
                (authors.next().unwrap(), "f("),
                (authors.next().unwrap(), "  a)"),
                ('A', "x"),
            ];
            assert_eq!(credit(&checkpoint, &["f(a)", "x"]).unwrap(), expected);
        }
    }

    #[test]
    fn resized_rewrite_of_several_authors_keeps_only_known_human_lines() {
        let rewrite = ["p", "q", "r", "x"];
        assert_eq!(
            credit(&[('A', "a"), ('H', "b"), ('A', "x")], &rewrite).unwrap(),
            "-H-A"
        );
        assert_eq!(
            credit(&[('A', "a"), ('-', "b"), ('A', "x")], &rewrite).unwrap(),
            "---A"
        );
        assert_eq!(
            credit(&[('A', "a"), ('A', "b"), ('A', "x")], &rewrite).unwrap(),
            "AA-A"
        );
        let shorter = [('A', "a"), ('A', "b"), ('H', "c"), ('A', "x")];
        assert_eq!(credit(&shorter, &["p", "x"]).unwrap(), "HA");
    }

    #[test]
    fn repeated_line_does_not_move_between_authors() {
        // The human's split line ends in the agent's own next line.
        let checkpoint = [('H', "f(a)"), ('A', ")"), ('A', "x")];
        assert_eq!(
            credit(&checkpoint, &["f(", "a", ")", ")", "x"]).unwrap(),
            "HHHAA"
        );
        // One of two identical lines is gone, and nothing says whose.
        let checkpoint = [('H', "f(a)"), ('A', "x"), ('H', "x")];
        let credit = credit(&checkpoint, &["f(", "a", ")", "x"]).unwrap();
        assert!(!credit.contains('A'), "{credit}");
    }

    /// A line diff pairs the agent's `a` with the one inside the human's block.
    #[test]
    fn layout_only_change_places_repeated_lines_by_text() {
        let checkpoint = [('H', "g(a)"), ('H', "k(b,)"), ('A', "a"), ('A', "k(b,)")];
        let committed = ["g(", "a", ")", "k(", "b,", ")", "a", "k(", "b,", ")"];
        assert_eq!(credit(&checkpoint, &committed).unwrap(), "HHHHHHAAAA");
    }
}
