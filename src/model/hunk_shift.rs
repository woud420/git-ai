use crate::model::attribution::LineAttribution;
use crate::model::authorship_log::LineRange;
use crate::model::authorship_log_serialization::{AttestationEntry, FileAttestation};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
}

pub fn parse_range_spec(spec: &str) -> Option<(u32, u32)> {
    let decimal = |s: &str| {
        if s.bytes().all(|b| b.is_ascii_digit()) {
            s.parse::<u32>().ok()
        } else {
            None
        }
    };
    let (start, count) = spec.split_once(',').unwrap_or((spec, "1"));
    Some((decimal(start)?, decimal(count)?))
}

/// A two-sided patch header, including one truncated immediately after its marker.
pub(crate) fn is_hunk_header(line: &str) -> bool {
    line.starts_with("@@") && !line.starts_with("@@@")
}

/// Accept only `@@ -start[,count] +start[,count] @@` followed by optional context.
/// Both ranges must contain unsigned decimal numbers, even if the caller needs only one.
pub fn parse_hunk_header(line: &str) -> Option<DiffHunk> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "@@" {
        return None;
    }
    let (old_start, old_count) = parse_range_spec(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_count) = parse_range_spec(parts.next()?.strip_prefix('+')?)?;
    if parts.next()? != "@@" {
        return None;
    }

    // Empty ranges still need a representable line after the insertion point.
    old_start.checked_add(old_count.max(1))?;
    new_start.checked_add(new_count.max(1))?;

    Some(DiffHunk {
        old_start,
        old_count,
        new_start,
        new_count,
    })
}

#[derive(Default)]
pub(crate) struct HunkCursor {
    old: u32,
    new: u32,
}

impl DiffHunk {
    pub(crate) fn cursor(&self) -> HunkCursor {
        HunkCursor {
            old: self.old_start,
            new: self.new_start,
        }
    }
}

impl HunkCursor {
    /// Return the coordinates before this line, only if both next positions fit.
    /// A damaged patch can have more body lines than its header declared.
    pub(crate) fn take_line(&mut self, line: &str) -> Option<(u32, u32)> {
        let (old, new) = (self.old, self.new);
        match line.as_bytes().first() {
            Some(b'-') => self.old = old.checked_add(1)?,
            Some(b'+') => self.new = new.checked_add(1)?,
            Some(b' ') => (self.old, self.new) = (old.checked_add(1)?, new.checked_add(1)?),
            _ => {}
        }
        Some((old, new))
    }
}

/// A bounded diagnostic sample. Parsers that stop on the first rejected
/// header of a file report it once, without retaining any patch body.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct HunkWarnings {
    pub(crate) file_count: usize,
    pub(crate) paths: Vec<String>,
    pub(crate) first_header: String,
}

impl HunkWarnings {
    pub(crate) fn reject(&mut self, path: &str, line: &str) {
        if self.file_count == 0 {
            // Exclude the optional source context after Git's closing marker.
            let header = line
                .strip_prefix("@@")
                .and_then(|s| s.find("@@"))
                .map_or(line, |i| &line[..i + 4]);
            self.first_header = header[..header.floor_char_boundary(128)].to_owned();
        }
        self.file_count += 1;
        if self.paths.len() < 3 {
            self.paths
                .push(path[..path.floor_char_boundary(160)].to_owned());
        }
    }

    pub(crate) fn warn(&self, consumer: &'static str) {
        if self.file_count > 0 {
            tracing::warn!(
                consumer,
                file_count = self.file_count,
                paths = ?self.paths,
                first_header = ?self.first_header,
                "Stopped trusting files at malformed diff headers"
            );
        }
    }
}

/// (seg_start, seg_end, offset) — old line range [seg_start, seg_end] inclusive maps to
/// new line = old_line + offset.
fn build_preserved_segments(hunks: &[DiffHunk], include_tail: bool) -> Vec<(u32, u32, i64)> {
    let mut segments: Vec<(u32, u32, i64)> = Vec::with_capacity(hunks.len() + 1);
    let mut offset: i64 = 0;
    let mut prev_old_end: u32 = 1;

    for hunk in hunks {
        if prev_old_end < hunk.old_start + 1 {
            // For pure insertions (old_count=0), old_start points to the line AFTER which
            // insertion happens, so lines up to and including old_start are preserved.
            let seg_end = if hunk.old_count == 0 {
                hunk.old_start
            } else {
                hunk.old_start.saturating_sub(1)
            };
            if prev_old_end <= seg_end {
                segments.push((prev_old_end, seg_end, offset));
            }
        }

        offset += hunk.new_count as i64 - hunk.old_count as i64;

        if hunk.old_count == 0 {
            prev_old_end = hunk.old_start + 1;
        } else {
            prev_old_end = hunk.old_start + hunk.old_count;
        }
    }

    if include_tail {
        segments.push((prev_old_end, u32::MAX, offset));
    }
    segments
}

pub fn apply_hunk_shifts_to_attestation_entries(
    entries: &[AttestationEntry],
    hunks: &[DiffHunk],
) -> Vec<AttestationEntry> {
    if hunks.is_empty() {
        return entries.to_vec();
    }

    shift_entries(entries, &build_preserved_segments(hunks, true))
}

fn shift_entries(
    entries: &[AttestationEntry],
    segments: &[(u32, u32, i64)],
) -> Vec<AttestationEntry> {
    let mut result: Vec<AttestationEntry> = Vec::with_capacity(entries.len());

    for entry in entries {
        let mut new_ranges: Vec<LineRange> = Vec::new();

        for range in &entry.line_ranges {
            let (range_start, range_end) = range.inclusive_bounds();

            for &(seg_start, seg_end, seg_offset) in segments {
                let overlap_start = range_start.max(seg_start);
                let overlap_end = range_end.min(seg_end);

                if overlap_start <= overlap_end {
                    let new_start = (overlap_start as i64 + seg_offset).max(1) as u32;
                    let new_end = (overlap_end as i64 + seg_offset).max(1) as u32;

                    if new_start == new_end {
                        new_ranges.push(LineRange::Single(new_start));
                    } else {
                        new_ranges.push(LineRange::Range(new_start, new_end));
                    }
                }
            }
        }

        if !new_ranges.is_empty() {
            result.push(AttestationEntry {
                hash: entry.hash.clone(),
                line_ranges: new_ranges,
            });
        }
    }

    result
}

pub fn apply_hunk_shifts_to_file_attestation(
    file: &FileAttestation,
    hunks: &[DiffHunk],
) -> Option<FileAttestation> {
    file_with_shifted_entries(
        file,
        apply_hunk_shifts_to_attestation_entries(&file.entries, hunks),
    )
}

/// Shift only intervals bounded by a known hunk. A missing hunk makes every later offset unknown.
pub(crate) fn shift_trusted_prefix(
    file: &FileAttestation,
    hunks: &[DiffHunk],
) -> Option<FileAttestation> {
    file_with_shifted_entries(
        file,
        shift_entries(&file.entries, &build_preserved_segments(hunks, false)),
    )
}

fn file_with_shifted_entries(
    file: &FileAttestation,
    entries: Vec<AttestationEntry>,
) -> Option<FileAttestation> {
    if entries.is_empty() {
        None
    } else {
        Some(FileAttestation {
            file_path: file.file_path.clone(),
            entries,
        })
    }
}

pub fn apply_hunk_shifts_to_line_attributions(
    attrs: &[LineAttribution],
    hunks: &[DiffHunk],
) -> Vec<LineAttribution> {
    if hunks.is_empty() {
        return attrs.to_vec();
    }

    let segments = build_preserved_segments(hunks, true);

    let mut new_attrs: Vec<LineAttribution> = Vec::with_capacity(attrs.len());

    for attr in attrs {
        for &(seg_start, seg_end, seg_offset) in &segments {
            let range_start = attr.start_line.max(seg_start);
            let range_end = attr.end_line.min(seg_end);

            if range_start <= range_end {
                let new_start = (range_start as i64 + seg_offset).max(1) as u32;
                let new_end = (range_end as i64 + seg_offset).max(1) as u32;
                new_attrs.push(LineAttribution {
                    start_line: new_start,
                    end_line: new_end,
                    author_id: attr.author_id.clone(),
                    overrode: attr.overrode.clone(),
                });
            }
        }
    }

    new_attrs
}

#[cfg(test)]
#[path = "hunk_shift_tests.rs"]
mod tests;
