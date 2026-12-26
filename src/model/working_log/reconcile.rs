//! Reconcile two independent histories of one path using only observed text.
//! A checkpoint is a snapshot. A pre-edit boundary can witness an earlier
//! edit without claiming authorship of it.
use super::{Attribution, LineAttribution, WorkingLogEntry};
use crate::model::attribution_tracker::attributions_to_line_attributions;
use crate::model::imara_diff_utils::{DiffOp, capture_diff_slices};
use std::collections::{BTreeMap, HashSet};

pub(crate) struct Observation<'a> {
    pub entry: &'a WorkingLogEntry,
    pub content: &'a str,
    pub boundary: bool,
}

#[derive(Debug)]
pub(crate) enum ReconcileError {
    Invalid(&'static str),
    Ambiguous(&'static str),
}

use ReconcileError::{Ambiguous, Invalid};

// Keep byte ranges relative to the line while its absolute position changes.
struct Claim {
    author: String,
    overrode: Option<String>,
    spans: Vec<Attribution>,
}
type Claims = BTreeMap<usize, Claim>;

fn claims(tip: &Observation<'_>) -> Result<Claims, ReconcileError> {
    let entry = tip.entry;
    let text = tip.content;
    let offsets = offsets(text);
    for span in &entry.attributions {
        if span.start > span.end
            || !text.is_char_boundary(span.start)
            || !text.is_char_boundary(span.end)
        {
            return Err(Invalid("invalid byte range"));
        }
    }
    let derived;
    let lines = if entry.line_attributions.is_empty() {
        derived = attributions_to_line_attributions(&entry.attributions, text);
        &derived
    } else {
        &entry.line_attributions
    };
    let mut result = Claims::new();
    for line in lines {
        if line.start_line == 0
            || line.start_line > line.end_line
            || line.end_line as usize >= offsets.len()
        {
            return Err(Invalid("invalid line range"));
        }
        if line.author_id == "human" && line.overrode.is_none() {
            continue;
        }
        for index in (line.start_line as usize - 1)..line.end_line as usize {
            let claim = Claim {
                author: line.author_id.clone(),
                overrode: line.overrode.clone(),
                spans: vec![],
            };
            if result.insert(index, claim).is_some() {
                return Err(Invalid("overlapping line claims"));
            }
        }
    }
    for span in &entry.attributions {
        if span.is_empty() {
            continue;
        }
        let start = offsets.partition_point(|&n| n <= span.start) - 1;
        let end = offsets.partition_point(|&n| n < span.end);
        for (&i, claim) in result.range_mut(start..end) {
            if let Some((lo, hi)) = span.intersection(offsets[i], offsets[i + 1]) {
                claim.spans.push(Attribution::new(
                    lo - offsets[i],
                    hi - offsets[i],
                    span.author_id.clone(),
                    span.ts,
                ));
            }
        }
    }
    Ok(result)
}

fn offsets(text: &str) -> Vec<usize> {
    let mut result = vec![0];
    for line in text.split_inclusive('\n') {
        result.push(result.last().unwrap() + line.len());
    }
    result
}

fn repeated<'a>(lines: &[&'a str]) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    lines.iter().copied().filter(|s| !seen.insert(*s)).collect()
}

/// Map only exact, unambiguous lines. A deletion followed by an insertion
/// with the same text must not silently re-create the old author's claim.
fn carry(from: &str, to: &str, input: &Claims) -> BTreeMap<usize, usize> {
    if from == to {
        return input.keys().map(|&n| (n, n)).collect();
    }
    let before: Vec<_> = from.split_inclusive('\n').collect();
    let after: Vec<_> = to.split_inclusive('\n').collect();
    let mut ambiguous = repeated(&before);
    ambiguous.extend(repeated(&after));
    let mut mapped = BTreeMap::new();
    for op in capture_diff_slices(&before, &after) {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        {
            for (&i, _) in input.range(old_index..old_index + len) {
                if !ambiguous.contains(before[i]) {
                    mapped.insert(i, new_index + (i - old_index));
                }
            }
        }
    }
    mapped
}

fn precedes(tip: &Observation<'_>, claims: &Claims, later: &[Observation<'_>]) -> bool {
    let first = &later[0];
    first.boundary
        && !claims.is_empty()
        && carry(tip.content, first.content, claims).len() == claims.len()
}

/// Equal tips cannot prove a continuous history. A line removed anywhere
/// in the other log may have been retyped, even when its final bytes match.
fn removed_lines<'a>(history: &[Observation<'a>]) -> HashSet<&'a str> {
    let mut removed = HashSet::new();
    for pair in history.windows(2) {
        if pair[0].content == pair[1].content {
            continue;
        }
        let before: Vec<_> = pair[0].content.split_inclusive('\n').collect();
        let after: Vec<_> = pair[1].content.split_inclusive('\n').collect();
        for op in capture_diff_slices(&before, &after) {
            if let DiffOp::Delete {
                old_index, old_len, ..
            }
            | DiffOp::Replace {
                old_index, old_len, ..
            } = op
            {
                removed.extend(&before[old_index..old_index + old_len]);
            }
        }
    }
    removed
}

pub(crate) fn reconcile(
    left: &[Observation<'_>],
    right: &[Observation<'_>],
) -> Result<WorkingLogEntry, ReconcileError> {
    let a = left.last().ok_or(Invalid("empty source history"))?;
    let b = right.last().ok_or(Invalid("empty target history"))?;
    let mut ac = claims(a)?;
    let mut bc = claims(b)?;

    // A direction is justified only when one side already observed the
    // other's claims at its first pre-edit boundary. Never sort by timestamp.
    let (mut text, mut carried, later, latest) =
        match (precedes(a, &ac, right), precedes(b, &bc, left)) {
            (true, false) => (a.content, ac, right, bc),
            (false, true) => (b.content, bc, left, ac),
            _ if a.content == b.content => {
                let removed_left = removed_lines(left);
                let removed_right = removed_lines(right);
                for (i, line) in a.content.split_inclusive('\n').enumerate() {
                    // Only import a one-sided claim if the other log hasn't
                    // broken its continuity. Keep explicit conflicts visible.
                    if !bc.contains_key(&i) && removed_right.contains(line) {
                        ac.remove(&i);
                    } else if !ac.contains_key(&i) && removed_left.contains(line) {
                        bc.remove(&i);
                    }
                }
                return combine(a, ac, bc);
            }
            _ => {
                return Err(Ambiguous(
                    "no unique pre-edit boundary between pending versions",
                ));
            }
        };
    let terminal = later.last().unwrap();
    for step in later {
        let mapped = carry(text, step.content, &carried);
        if mapped.len() != carried.len() {
            // A replaced line can be dropped only if its text is absent
            // both now and at the tip. Repeated, moved or retyped text
            // cannot be resolved by choosing the first matching line.
            let observed: HashSet<_> = step
                .content
                .split_inclusive('\n')
                .chain(terminal.content.split_inclusive('\n'))
                .collect();
            for (i, line) in text.split_inclusive('\n').enumerate() {
                if carried.contains_key(&i) && !mapped.contains_key(&i) && observed.contains(line) {
                    return Err(Ambiguous("ambiguous or reintroduced claim"));
                }
            }
        }
        carried = carried
            .into_iter()
            .filter_map(|(i, c)| mapped.get(&i).map(|&j| (j, c)))
            .collect();
        text = step.content;
    }
    combine(terminal, latest, carried)
}

fn combine(
    tip: &Observation<'_>,
    mut claims: Claims,
    other: Claims,
) -> Result<WorkingLogEntry, ReconcileError> {
    for (i, c) in other {
        if let Some(existing) = claims.get(&i) {
            if existing.author != c.author || existing.overrode != c.overrode {
                return Err(Ambiguous("conflicting pending authorship"));
            }
            if !existing.spans.is_empty() {
                continue;
            }
        }
        claims.insert(i, c);
    }
    let mut entry = WorkingLogEntry::new(
        tip.entry.file.clone(),
        tip.entry.blob_sha.clone(),
        vec![],
        vec![],
    );
    let offsets = offsets(tip.content);
    for (i, c) in claims {
        let n = (i + 1) as u32;
        let start = offsets[i];
        if c.spans.is_empty() {
            // INITIAL and compacted snapshots can have only line evidence.
            entry
                .attributions
                .push(Attribution::new(start, offsets[i + 1], c.author.clone(), 0));
        } else {
            for mut span in c.spans {
                span.start += start;
                span.end += start;
                entry.attributions.push(span);
            }
        }
        if let Some(prev) = entry.line_attributions.last_mut()
            && prev.end_line + 1 == n
            && prev.author_id == c.author
            && prev.overrode == c.overrode
        {
            prev.end_line = n;
        } else {
            entry
                .line_attributions
                .push(LineAttribution::new(n, n, c.author, c.overrode));
        }
    }
    entry.attributions.sort_by_key(|a| a.start);
    Ok(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(line: Option<(u32, &str)>) -> WorkingLogEntry {
        let claims = line
            .map(|(n, id)| LineAttribution::new(n, n, id.into(), None))
            .into_iter()
            .collect();
        WorkingLogEntry::new("file".into(), "snapshot".into(), vec![], claims)
    }

    fn observe<'a>(entry: &'a WorkingLogEntry, content: &'a str) -> Observation<'a> {
        Observation {
            entry,
            content,
            boundary: entry.line_attributions.is_empty(),
        }
    }

    #[test]
    fn equal_tips_without_unique_order_do_not_restore_retyped_credit() {
        let boundary = entry(None);
        let first = entry(Some((1, "first")));
        let last = entry(Some((3, "last")));
        let tip = "first\nbase\nlast\n";
        // Either both pre-edit boundaries witness the opposite claim, or
        // neither does. Only `first` disappears and returns in the other log.
        for both in [false, true] {
            let a = [
                observe(&boundary, if both { "base\nlast\n" } else { "base\n" }),
                observe(&first, tip),
            ];
            let b = [
                observe(&boundary, if both { tip } else { "scratch\n" }),
                observe(&boundary, tip),
                observe(&boundary, "base\nlast\n"),
                observe(&boundary, "first\nbase\n"),
                observe(&last, tip),
            ];
            for (left, right) in [(&a[..], &b[..]), (&b[..], &a[..])] {
                let result = reconcile(left, right).unwrap();
                assert_eq!(result.line_attributions, last.line_attributions);
                assert_eq!(result.attributions.len(), 1);
                assert_eq!(result.attributions[0].author_id, "last");
            }
        }
    }

    #[test]
    fn equal_tips_preserve_disjoint_claims_through_prefix_changes() {
        let boundary = entry(None);
        let first = entry(Some((1, "first")));
        let last = entry(Some((3, "last")));
        let tip = "first\nbase\nlast\n";
        let a = [observe(&first, tip)];
        let b = [
            observe(&boundary, "base\n"),
            observe(&boundary, "prefix\nfirst\nbase\n"),
            observe(&boundary, "first\nbase\n"),
            observe(&last, tip),
        ];
        let result = reconcile(&a, &b).unwrap();
        assert_eq!(
            result.line_attributions,
            [first.line_attributions, last.line_attributions].concat()
        );
    }
}
