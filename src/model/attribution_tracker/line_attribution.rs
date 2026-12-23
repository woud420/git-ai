//! Line-granularity attribution conversion.
//!
//! Converts between character-offset `Attribution` vectors and 1-indexed
//! `LineAttribution` ranges.  All logic is pure algebra over the content
//! string and attribution slices; no I/O or git calls occur here.

use crate::model::attribution::{
    Attribution, LineAttribution, ceil_char_boundary, floor_char_boundary,
};
use crate::model::authorship_log::is_ai_author_id;
use crate::model::working_log::CheckpointKind;
use std::cell::LazyCell;

/// Helper struct to track line boundaries in content
struct LineBoundaries {
    /// Maps line number (1-indexed) to (start_byte, end_byte) exclusive end
    line_ranges: Vec<(usize, usize)>,
}

impl LineBoundaries {
    fn new(content: &str) -> Self {
        let mut line_ranges = Vec::new();
        let mut start = 0;

        for (idx, _) in content.match_indices('\n') {
            // Line from start to idx (inclusive of newline)
            line_ranges.push((start, idx + 1));
            start = idx + 1;
        }

        // Handle last line if it doesn't end with newline
        if start < content.len() {
            line_ranges.push((start, content.len()));
        }

        LineBoundaries { line_ranges }
    }

    fn get_line_range(&self, line_num: u32) -> Option<(usize, usize)> {
        if line_num < 1 || line_num as usize > self.line_ranges.len() {
            None
        } else {
            Some(self.line_ranges[line_num as usize - 1])
        }
    }
}

/// Convert line-based attributions to character-based attributions.
///
/// # Arguments
/// * `line_attributions` - Line-based attributions to convert
/// * `content` - The file content to map line numbers to character positions
///
/// # Returns
/// A vector of character-based attributions covering the same ranges
pub fn line_attributions_to_attributions(
    line_attributions: &Vec<LineAttribution>,
    content: &str,
    ts: u128,
) -> Vec<Attribution> {
    if line_attributions.is_empty() || content.is_empty() {
        return Vec::new();
    }

    let boundaries = LineBoundaries::new(content);
    let mut result = Vec::new();

    for line_attr in line_attributions {
        // Get character ranges for start and end lines
        let start_range = boundaries.get_line_range(line_attr.start_line);
        let end_range = boundaries.get_line_range(line_attr.end_line);

        if let (Some((start_char, _)), Some((_, end_char))) = (start_range, end_range) {
            result.push(Attribution::new(
                start_char,
                end_char,
                line_attr.author_id.clone(),
                ts,
            ));
        }
    }

    result
}

/// Convert character-based attributions to line-based attributions.
/// For each line, selects the "dominant" author based on who contributed
/// the most non-whitespace characters to that line.
/// Finally, strip away all human-authored lines that aren't overrides.
///
/// # Arguments
/// * `attributions` - Character-based attributions
/// * `content` - The file content being attributed
///
/// # Returns
/// A vector of line attributions with consecutive lines by the same author merged
pub fn attributions_to_line_attributions(
    attributions: &[Attribution],
    content: &str,
) -> Vec<LineAttribution> {
    attributions_to_line_attributions_for_checkpoint(attributions, content, false)
}

pub fn attributions_to_line_attributions_for_checkpoint(
    attributions: &[Attribution],
    content: &str,
    is_ai_checkpoint: bool,
) -> Vec<LineAttribution> {
    if content.is_empty() || attributions.is_empty() {
        return Vec::new();
    }

    let boundaries = LineBoundaries::new(content);

    let mut sorted_indices: Vec<usize> = (0..attributions.len()).collect();
    sorted_indices.sort_by_key(|&idx| (attributions[idx].start, attributions[idx].end, idx));

    let mut next_idx = 0usize;
    let mut active_indices: Vec<usize> = Vec::new();

    // For each line, determine the dominant author using a sweep over overlapping ranges.
    let mut line_authors: Vec<(&str, Option<&str>)> =
        Vec::with_capacity(boundaries.line_ranges.len());

    for &(line_start, line_end) in &boundaries.line_ranges {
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

        line_authors.push(find_dominant_author_for_line_candidates(
            line_start,
            line_end,
            &active_indices,
            attributions,
            content,
            is_ai_checkpoint,
        ));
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
fn find_dominant_author_for_line_candidates<'a>(
    line_start: usize,
    line_end: usize,
    candidate_indices: &[usize],
    attributions: &'a [Attribution],
    full_content: &str,
    is_ai_checkpoint: bool,
) -> (&'a str, Option<&'a str>) {
    let is_line_blank = LazyCell::new(|| is_whitespace(&full_content[line_start..line_end]));
    // The latest timestamp wins (first match on ties).
    let mut latest: Option<&Attribution> = None;
    let mut last_ai_edit: Option<&Attribution> = None;
    let mut last_human_edit: Option<&Attribution> = None;

    for &attr_idx in candidate_indices {
        let attribution = &attributions[attr_idx];
        if !attribution.overlaps(line_start, line_end) {
            continue;
        }

        // Both legacy "human" and KnownHuman h_<hash> IDs are human edits.
        let is_ai_author = is_ai_author_id(&attribution.author_id);
        // A range over the whole line always counts: the line either has
        // non-whitespace text or is blank.
        let covers_line = attribution.start <= line_start && attribution.end >= line_end;
        // Zero-length attributions are deletion markers - they indicate the author
        // deleted content at this position, so they should influence line attribution
        let is_deletion_marker = attribution.start == attribution.end;
        // h_<hash> IDs are known-human attestations; treat them like "human" for
        // whitespace-inclusion purposes so their newline ranges don't bleed into
        // adjacent lines during an AI checkpoint.
        let include_ai_whitespace = is_ai_checkpoint && is_ai_author;
        // An attribution covering only whitespace is discarded, except on a blank line.
        if !(covers_line
            || is_deletion_marker
            || include_ai_whitespace
            || has_non_whitespace_on_line(attribution, line_start, line_end, full_content)
            || *is_line_blank)
        {
            continue;
        }

        if latest.is_none_or(|latest| attribution.ts > latest.ts) {
            latest = Some(attribution);
        }
        if is_ai_author {
            last_ai_edit = Some(attribution);
        } else {
            last_human_edit = Some(attribution);
        }
    }

    let Some(latest) = latest else {
        return (CheckpointKind::Human.to_str(), None);
    };
    let overrode = match (last_ai_edit, last_human_edit) {
        (Some(ai), Some(h)) if h.ts > ai.ts => Some(ai.author_id.as_str()),
        _ => None,
    };
    (&latest.author_id, overrode)
}

/// Whether the part of the line that the attribution covers has non-whitespace text.
fn has_non_whitespace_on_line(
    attribution: &Attribution,
    line_start: usize,
    line_end: usize,
    full_content: &str,
) -> bool {
    let Some((start, end)) = attribution.intersection(line_start, line_end) else {
        return false;
    };
    // Lines start and end on char boundaries, so rounding outward stays inside the line.
    let start = floor_char_boundary(full_content, start);
    let end = ceil_char_boundary(full_content, end);
    !is_whitespace(&full_content[start..end])
}

fn is_whitespace(text: &str) -> bool {
    text.chars().all(char::is_whitespace)
}

/// Merge consecutive lines with the same author into LineAttribution ranges
fn merge_consecutive_line_attributions(
    line_authorship: Vec<(&str, Option<&str>)>,
) -> Vec<LineAttribution> {
    let mut result: Vec<LineAttribution> = Vec::new();
    for (idx, (author_id, overrode)) in line_authorship.into_iter().enumerate() {
        let line_num = (idx + 1) as u32;
        if let Some(last) = result.last_mut()
            && last.author_id == author_id
            && last.overrode.as_deref() == overrode
        {
            last.end_line = line_num;
        } else {
            result.push(LineAttribution::new(
                line_num,
                line_num,
                author_id.to_string(),
                overrode.map(str::to_string),
            ));
        }
    }
    result
}
