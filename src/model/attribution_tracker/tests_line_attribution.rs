//! `attributions_to_line_attributions_for_checkpoint` against the per-line
//! `String` implementation it replaced, over a seeded corpus.

use super::line_attribution::attributions_to_line_attributions_for_checkpoint;
use crate::model::attribution::{
    Attribution, LineAttribution, ceil_char_boundary, floor_char_boundary,
};
use crate::model::authorship_log::is_ai_author_id;
use crate::model::working_log::CheckpointKind;

/// The previous implementation, kept as the oracle.
fn reference_line_attributions(
    attributions: &[Attribution],
    content: &str,
    is_ai_checkpoint: bool,
) -> Vec<LineAttribution> {
    if content.is_empty() || attributions.is_empty() {
        return Vec::new();
    }

    let mut line_ranges: Vec<(usize, usize)> = Vec::new();
    for line in content.split_inclusive('\n') {
        let start = line_ranges.last().map_or(0, |&(_, end)| end);
        line_ranges.push((start, start + line.len()));
    }

    let mut sorted_indices: Vec<usize> = (0..attributions.len()).collect();
    sorted_indices.sort_by_key(|&idx| (attributions[idx].start, attributions[idx].end, idx));

    let mut next_idx = 0usize;
    let mut active_indices: Vec<usize> = Vec::new();

    // For each line, determine the dominant author using a sweep over overlapping ranges.
    let mut line_authors: Vec<(String, Option<String>)> = Vec::with_capacity(line_ranges.len());

    for &(line_start, line_end) in &line_ranges {
        while next_idx < sorted_indices.len()
            && attributions[sorted_indices[next_idx]].start < line_end
        {
            active_indices.push(sorted_indices[next_idx]);
            next_idx += 1;
        }

        active_indices.retain(|&attr_idx| {
            let attr = &attributions[attr_idx];
            attr.start < line_end && attr.end > line_start
        });

        let line_content = &content[line_start..line_end];
        let is_line_empty =
            line_content.is_empty() || line_content.chars().all(|c| c.is_whitespace());
        let (author, overrode) = find_dominant_author_for_line_candidates(
            line_start,
            line_end,
            is_line_empty,
            &active_indices,
            attributions,
            content,
            is_ai_checkpoint,
        );
        line_authors.push((author, overrode));
    }

    // Merge consecutive lines with the same author
    let mut merged_line_authors = merge_consecutive_line_attributions(line_authors);

    // Strip away all human lines (only AI lines need to be retained)
    merged_line_authors.retain(|line_attr| {
        line_attr.author_id != CheckpointKind::Human.to_str() || line_attr.overrode.is_some()
    });
    merged_line_authors
}

/// Find the dominant author for a specific line from overlapping attribution candidates.
fn find_dominant_author_for_line_candidates(
    line_start: usize,
    line_end: usize,
    is_line_empty: bool,
    candidate_indices: &[usize],
    attributions: &[Attribution],
    full_content: &str,
    is_ai_checkpoint: bool,
) -> (String, Option<String>) {
    let mut candidate_attrs: Vec<&Attribution> = Vec::new();
    for &attr_idx in candidate_indices {
        let attribution = &attributions[attr_idx];
        if !attribution.overlaps(line_start, line_end) {
            continue;
        }

        // Get the substring of the content on this line that is covered by the attribution
        let slice_start = std::cmp::max(line_start, attribution.start);
        let slice_end = std::cmp::min(line_end, attribution.end);
        let mut has_non_whitespace = false;
        if slice_start < slice_end {
            let safe_start = if full_content.is_char_boundary(slice_start) {
                slice_start
            } else {
                floor_char_boundary(full_content, slice_start).max(line_start)
            };
            let safe_end = if full_content.is_char_boundary(slice_end) {
                slice_end
            } else {
                ceil_char_boundary(full_content, slice_end).min(line_end)
            };

            if safe_start < safe_end {
                let content_slice = &full_content[safe_start..safe_end];
                has_non_whitespace = content_slice.chars().any(|c| !c.is_whitespace());
            }
        }
        // Zero-length attributions are deletion markers - they indicate the author
        // deleted content at this position, so they should influence line attribution
        let is_deletion_marker = attribution.start == attribution.end;
        // h_<hash> IDs are known-human attestations; treat them like "human" for
        // whitespace-inclusion purposes so their newline ranges don't bleed into
        // adjacent lines during an AI checkpoint.
        let include_ai_whitespace = is_ai_checkpoint && is_ai_author_id(&attribution.author_id);
        // An attribution covering only whitespace is discarded.
        if has_non_whitespace || is_line_empty || is_deletion_marker || include_ai_whitespace {
            candidate_attrs.push(attribution);
        }
    }

    if candidate_attrs.is_empty() {
        return (CheckpointKind::Human.to_str().to_string(), None);
    }

    // Choose the author with the latest timestamp (keep first match on ties).
    let mut latest_author = candidate_attrs[0];
    for attr in candidate_attrs.iter().skip(1) {
        if attr.ts > latest_author.ts {
            latest_author = attr;
        }
    }

    let mut last_ai_edit: Option<&Attribution> = None;
    let mut last_human_edit: Option<&Attribution> = None;
    for attr in &candidate_attrs {
        // Both legacy "human" and KnownHuman h_<hash> IDs are human edits.
        if is_ai_author_id(&attr.author_id) {
            last_ai_edit = Some(attr);
        } else {
            last_human_edit = Some(attr);
        }
    }
    let overrode = match (last_ai_edit, last_human_edit) {
        (Some(ai), Some(h)) => {
            if h.ts > ai.ts {
                Some(ai.author_id.clone())
            } else {
                None
            }
        }
        _ => None,
    };
    (latest_author.author_id.clone(), overrode)
}

/// Merge consecutive lines with the same author into LineAttribution ranges
fn merge_consecutive_line_attributions(
    line_authorship: Vec<(String, Option<String>)>,
) -> Vec<LineAttribution> {
    let mut result: Vec<LineAttribution> = Vec::new();
    for (idx, (author_id, overrode)) in line_authorship.into_iter().enumerate() {
        let line_num = (idx + 1) as u32;
        if let Some(last) = result.last_mut()
            && last.author_id == author_id
            && last.overrode == overrode
        {
            last.end_line = line_num;
        } else {
            result.push(LineAttribution::new(
                line_num, line_num, author_id, overrode,
            ));
        }
    }
    result
}

/// Deterministic xorshift generator, so every run checks the same corpus.
struct Seeded(u64);

impl Seeded {
    fn below(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % bound as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    fn content(&mut self, pieces: usize) -> String {
        const PIECES: [&str; 14] = [
            "x",
            "let v = 1;",
            "}",
            " ",
            "    ",
            "\t",
            "\n",
            "\n",
            "\r\n",
            "\r",
            "é",
            "名",
            "😀",
            "\u{3000}",
        ];
        (0..pieces).map(|_| self.pick(&PIECES)).collect()
    }

    fn attribution(&mut self, start: usize, end: usize) -> Attribution {
        const AUTHORS: [&str; 5] = ["human", "h_1", "h_2", "s_1::t_1", "s_2::t_2"];
        let author = self.pick(&AUTHORS).to_string();
        // Few distinct timestamps, so ties are common.
        Attribution::new(start, end, author, self.below(4) as u128)
    }

    /// Any byte offsets: overlapping, zero-length, inverted, mid-char or past the end.
    fn irregular_ranges(&mut self, content: &str, count: usize) -> Vec<Attribution> {
        let limit = content.len() + 3;
        (0..count)
            .map(|_| {
                let (start, end) = (self.below(limit), self.below(limit));
                self.attribution(start, end)
            })
            .collect()
    }

    /// Short consecutive ranges with occasional gaps, as real checkpoints produce.
    fn consecutive_ranges(&mut self, content: &str, max_len: usize) -> Vec<Attribution> {
        let mut ranges = Vec::new();
        let mut start = 0;
        while start < content.len() {
            let end = (start + self.below(max_len)).min(content.len());
            ranges.push(self.attribution(start, end));
            start = end + self.below(2);
        }
        ranges
    }
}

/// Compares both implementations and returns how many line ranges carry an override.
fn assert_matches_reference(attributions: &[Attribution], content: &str) -> usize {
    let mut overrides = 0;
    for is_ai_checkpoint in [false, true] {
        let expected = reference_line_attributions(attributions, content, is_ai_checkpoint);
        assert_eq!(
            attributions_to_line_attributions_for_checkpoint(
                attributions,
                content,
                is_ai_checkpoint
            ),
            expected,
            "content {content:?}, ai checkpoint {is_ai_checkpoint}, ranges {attributions:?}"
        );
        overrides += expected.iter().filter(|l| l.overrode.is_some()).count();
    }
    overrides
}

#[test]
fn line_attributions_match_the_reference_for_small_irregular_inputs() {
    let mut seeded = Seeded(0x9e37_79b9_7f4a_7c15);
    let mut overrides = 0;
    for _ in 0..20_000 {
        let pieces = seeded.below(16);
        let content = seeded.content(pieces);
        let count = seeded.below(7);
        let ranges = seeded.irregular_ranges(&content, count);
        overrides += assert_matches_reference(&ranges, &content);
    }
    assert!(overrides > 1_000, "corpus barely exercises overrides");
}

#[test]
fn line_attributions_match_the_reference_for_large_inputs() {
    let mut seeded = Seeded(0x2545_f491_4f6c_dd1d);
    for max_len in [2, 9, 60, 900] {
        let content = seeded.content(12_000);
        let mut ranges = seeded.consecutive_ranges(&content, max_len);
        assert_matches_reference(&ranges, &content);

        // Overlapping and unsorted on top of the consecutive ones.
        ranges.extend(seeded.irregular_ranges(&content, 40));
        assert_matches_reference(&ranges, &content);
    }
}
