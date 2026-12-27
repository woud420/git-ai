//! Keep native replacement-view text and metadata. An authorship record
//! addresses the original Git object, so overlay only coordinates that agree
//! with a single canonical blame over the same requested ranges.
use super::hunk_parser::parse_porcelain_blame_output;
use super::{BlameHunk, GitAiBlameOptions};

fn contents(stdout: &[u8]) -> impl Iterator<Item = &[u8]> {
    stdout
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"\t"))
}

pub(super) fn verify(
    hunks: Vec<BlameHunk>,
    visible: &[u8],
    canonical: &[u8],
    file_path: &str,
    options: &GitAiBlameOptions,
) -> Vec<BlameHunk> {
    if visible == canonical {
        return hunks;
    }
    let raw = parse_porcelain_blame_output(&String::from_utf8_lossy(canonical), file_path);
    let mut coordinates = raw
        .iter()
        .flat_map(|hunk| (hunk.range.0..=hunk.range.1).map(move |line| (hunk, line)))
        .zip(contents(canonical));
    let mut text = contents(visible);
    let mut result = Vec::with_capacity(hunks.len());
    for mut hunk in hunks {
        let start = hunk.range.0;
        let mut group = start;
        let mut unverified = false;
        for line in start..=hunk.range.1 {
            let matches = match (text.next(), coordinates.next()) {
                (Some(actual), Some(((other, at), expected))) => {
                    line == at
                        && actual == expected
                        && hunk.commit_sha == other.commit_sha
                        && hunk.git_filename == other.git_filename
                        && hunk.author_email == other.author_email
                        && hunk.orig_range.0 + (line - start)
                            == other.orig_range.0 + (at - other.range.0)
                }
                _ => false,
            };
            if options.porcelain || options.line_porcelain || options.incremental {
                // Keep native grouping in the wire formats.
                unverified |= !matches;
                continue;
            }
            let mismatch = !matches;
            if line > start && unverified != mismatch {
                let mut prefix = hunk.clone();
                prefix.range = (group, line - 1);
                prefix.orig_range = (
                    hunk.orig_range.0 + (group - start),
                    hunk.orig_range.0 + (line - start) - 1,
                );
                prefix.unverified_replacement = unverified;
                result.push(prefix);
                group = line;
            }
            unverified = mismatch;
        }
        hunk.orig_range.0 += group - start;
        hunk.range.0 = group;
        hunk.unverified_replacement = unverified;
        result.push(hunk);
    }
    result
}
