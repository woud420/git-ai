//! Attribution tracker state machine — struct and orchestration.
//!
//! `AttributionTracker` owns the four-phase pipeline that lives in
//! `diff_pipeline.rs`, `move_integration.rs`, and `transform.rs`.
//! This file holds the public constructors, the top-level
//! `update_attributions*` orchestrators, and `merge_attributions`.

use crate::error::GitAiError;
use std::borrow::Cow;
use std::cmp::Ordering;

use super::coverage::{covered_char_ranges, uncovered_ranges};
use crate::model::attribution::Attribution;
use crate::model::imara_diff_utils::normalize_line_endings;

/// Configuration for the attribution tracker
pub struct AttributionConfig {
    pub(super) move_lines_threshold: usize,
}

impl Default for AttributionConfig {
    fn default() -> Self {
        AttributionConfig {
            move_lines_threshold: 3,
        }
    }
}

/// Main attribution tracker
pub struct AttributionTracker {
    pub(super) config: AttributionConfig,
}

impl AttributionTracker {
    /// Create a new attribution tracker with default configuration
    pub fn new() -> Self {
        AttributionTracker {
            config: AttributionConfig::default(),
        }
    }

    /// Create a new attribution tracker with custom configuration
    pub fn with_config(config: AttributionConfig) -> Self {
        AttributionTracker { config }
    }

    /// Attribute all unattributed ranges to the given author
    pub fn attribute_unattributed_ranges(
        &self,
        content: &str,
        prev_attributions: &[Attribution],
        author: &str,
        ts: u128,
    ) -> Vec<Attribution> {
        // A char is attributed when any range touches one of its bytes, so the
        // gaps between the covered ranges fall on UTF-8 boundaries.
        let covered =
            covered_char_ranges(content, prev_attributions.iter().map(|a| (a.start, a.end)));
        let mut attributions = prev_attributions.to_vec();
        for (start, end) in uncovered_ranges(&covered, 0, content.len()) {
            attributions.push(Attribution::new(start, end, author.to_string(), ts));
        }
        attributions
    }

    /// Update attributions from old content to new content
    ///
    /// # Arguments
    /// * `old_content` - The previous version of the file
    /// * `new_content` - The new version of the file
    /// * `old_attributions` - Attributions from the previous version
    /// * `current_author` - Author ID to use for new changes
    ///
    /// # Returns
    /// A vector of updated attributions for the new content
    pub fn update_attributions(
        &self,
        old_content: &str,
        new_content: &str,
        old_attributions: &[Attribution],
        current_author: &str,
        ts: u128,
    ) -> Result<Vec<Attribution>, GitAiError> {
        self.update_attributions_for_checkpoint(
            old_content,
            new_content,
            old_attributions,
            current_author,
            ts,
            false,
        )
    }

    pub fn update_attributions_for_checkpoint(
        &self,
        old_content: &str,
        new_content: &str,
        old_attributions: &[Attribution],
        current_author: &str,
        ts: u128,
        is_ai_checkpoint: bool,
    ) -> Result<Vec<Attribution>, GitAiError> {
        // AI checkpoints claim entire changed lines. Compare in LF coordinates
        // so a CRLF checkout of an LF blob doesn't look like a full rewrite.
        let (diff_old, diff_new) = if is_ai_checkpoint {
            (
                normalize_line_endings(old_content),
                normalize_line_endings(new_content),
            )
        } else {
            (Cow::Borrowed(old_content), Cow::Borrowed(new_content))
        };
        let mut prior = Cow::Borrowed(old_attributions);
        if diff_old.len() != old_content.len() {
            let removed: Vec<_> = old_content.match_indices("\r\n").map(|(i, _)| i).collect();
            remap_offsets(prior.to_mut(), |pos| {
                pos - removed.partition_point(|&i| i < pos)
            });
        }

        // Cursor-based scans in transform_attributions assume sorted ranges.
        if !is_attribution_list_sorted(&prior) {
            prior.to_mut().sort_by(compare_attribution_order);
        }

        // Phase 1: Compute diff
        let diff_result = self.compute_diffs(&diff_old, &diff_new, is_ai_checkpoint)?;

        // Phase 2: Build deletion and insertion catalogs
        let (deletions, insertions) = self.build_diff_catalog(&diff_result.diffs);

        // Phase 3: Detect move operations
        let move_mappings = if is_ai_checkpoint {
            // AI formatting/refactor checkpoints should attribute rewritten regions to AI
            // instead of preserving original ownership through move detection.
            Vec::new()
        } else if self.should_skip_move_detection(old_content, new_content, &deletions, &insertions)
        {
            Vec::new()
        } else {
            self.detect_moves(old_content, new_content, &deletions, &insertions)
        };

        // Phase 4: Transform attributions through the diff
        let new_attributions = self.transform_attributions(
            &diff_result.diffs,
            &prior,
            current_author,
            &insertions,
            &move_mappings,
            ts,
            &diff_result.substantive_new_ranges,
            is_ai_checkpoint,
        );

        // Phase 5: Merge and clean up
        let mut updated = self.merge_attributions(new_attributions);
        if diff_new.len() != new_content.len() {
            // Each preceding CR shifts the next newline one byte left in the diff.
            let newlines: Vec<_> = new_content
                .match_indices("\r\n")
                .enumerate()
                .map(|(count, (i, _))| i - count)
                .collect();
            remap_offsets(&mut updated, |pos| {
                pos + newlines.partition_point(|&i| i < pos)
            });
        }
        Ok(updated)
    }

    /// Merge and clean up attributions
    pub(super) fn merge_attributions(
        &self,
        mut attributions: Vec<Attribution>,
    ) -> Vec<Attribution> {
        if attributions.is_empty() {
            return attributions;
        }

        // Sort by position first, then stable author/timestamp metadata.
        attributions.sort_by(|a, b| {
            a.start
                .cmp(&b.start)
                .then_with(|| a.end.cmp(&b.end))
                .then_with(|| a.author_id.cmp(&b.author_id))
                .then_with(|| a.ts.cmp(&b.ts))
        });

        // Remove exact duplicates
        attributions.dedup();

        // Coalesce adjacent/overlapping ranges with identical attribution metadata.
        // This keeps attribution vectors compact during long rewrite chains.
        let mut merged: Vec<Attribution> = Vec::with_capacity(attributions.len());
        for attr in attributions {
            if let Some(last) = merged.last_mut()
                && last.author_id == attr.author_id
                && last.ts == attr.ts
                && last.start < last.end
                && attr.start < attr.end
                && attr.start <= last.end
            {
                last.end = last.end.max(attr.end);
                continue;
            }
            merged.push(attr);
        }

        merged
    }
}

impl Default for AttributionTracker {
    fn default() -> Self {
        Self::new()
    }
}

fn compare_attribution_order(a: &Attribution, b: &Attribution) -> Ordering {
    a.start
        .cmp(&b.start)
        .then_with(|| a.end.cmp(&b.end))
        .then_with(|| a.author_id.cmp(&b.author_id))
        .then_with(|| a.ts.cmp(&b.ts))
}

pub(super) fn is_attribution_list_sorted(attributions: &[Attribution]) -> bool {
    attributions
        .windows(2)
        .all(|pair| compare_attribution_order(&pair[0], &pair[1]) != Ordering::Greater)
}

fn remap_offsets(attributions: &mut [Attribution], map: impl Fn(usize) -> usize) {
    for attr in attributions {
        attr.start = map(attr.start);
        attr.end = map(attr.end);
    }
}
