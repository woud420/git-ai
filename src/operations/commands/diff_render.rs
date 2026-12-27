//! Terminal rendering for `git-ai diff` (non-JSON output).
//!
//! Formats an annotated unified diff with ANSI colour and per-line attribution
//! badges for display in a terminal.

use crate::error::GitAiError;
use crate::model::authorship_log::HumanRecord;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::IsTerminal;

use crate::model::diff_json::{Attribution, DiffLineKey, LineSide};
use crate::model::hunk_shift::{HunkCursor, is_hunk_header, parse_hunk_header};
use crate::operations::commands::diff_parsing::get_diff_sections_by_file;
use crate::operations::git::repository::Repository;

// ============================================================================
// Public entry point
// ============================================================================

pub fn format_annotated_diff(
    repo: &Repository,
    from_commit: &str,
    to_commit: &str,
    attributions: &HashMap<DiffLineKey, Attribution>,
    humans: &BTreeMap<String, HumanRecord>,
    included_files: &HashSet<String>,
) -> Result<String, GitAiError> {
    let sections = get_diff_sections_by_file(repo, from_commit, to_commit)?;
    Ok(format_sections(
        sections,
        attributions,
        humans,
        included_files,
        std::io::stdout().is_terminal(),
    ))
}

fn format_sections(
    sections: Vec<(String, String)>,
    attributions: &HashMap<DiffLineKey, Attribution>,
    humans: &BTreeMap<String, HumanRecord>,
    included_files: &HashSet<String>,
    use_color: bool,
) -> String {
    let mut result = String::new();

    for (file_path, section_text) in sections {
        if !included_files.contains(&file_path) {
            continue;
        }

        let mut cursor = HunkCursor::default();
        let mut in_hunk = false;
        let mut skipping_hunk = false;

        for line in section_text.lines() {
            if is_hunk_header(line) {
                let Some(header) = parse_hunk_header(line) else {
                    skipping_hunk = true;
                    continue;
                };
                skipping_hunk = false;
                in_hunk = true;
                cursor = header.cursor();
                result.push_str(&format_line(
                    line,
                    LineType::HunkHeader,
                    use_color,
                    None,
                    humans,
                ));
            } else if skipping_hunk {
                continue;
            } else if is_diff_header_line(line, in_hunk) {
                if line.starts_with("diff --git") {
                    in_hunk = false;
                }
                result.push_str(&format_line(
                    line,
                    LineType::DiffHeader,
                    use_color,
                    None,
                    humans,
                ));
            } else if in_hunk && line.starts_with(['-', '+', ' ']) {
                let Some((old, new)) = cursor.take_line(line) else {
                    skipping_hunk = true;
                    continue;
                };
                let (kind, key) = if line.starts_with('-') {
                    (LineType::Deletion, Some((old, LineSide::Old)))
                } else if line.starts_with('+') {
                    (LineType::Addition, Some((new, LineSide::New)))
                } else {
                    (LineType::Context, None)
                };
                let attribution = key.and_then(|(number, side)| {
                    attributions.get(&DiffLineKey {
                        file: file_path.clone(),
                        line: number,
                        side,
                    })
                });
                result.push_str(&format_line(line, kind, use_color, attribution, humans));
            } else if line.starts_with("Binary files") {
                result.push_str(&format_line(
                    line,
                    LineType::Binary,
                    use_color,
                    None,
                    humans,
                ));
            } else {
                result.push_str(&format_line(
                    line,
                    LineType::Context,
                    use_color,
                    None,
                    humans,
                ));
            }
        }
    }

    result
}

// ============================================================================
// Internal helpers
// ============================================================================

fn is_diff_header_line(line: &str, in_hunk: bool) -> bool {
    line.starts_with("diff --git")
        || line.starts_with("index ")
        || (!in_hunk && (line.starts_with("--- ") || line.starts_with("+++ ")))
}

#[derive(Debug)]
enum LineType {
    DiffHeader,
    HunkHeader,
    Addition,
    Deletion,
    Context,
    Binary,
}

fn format_line(
    line: &str,
    line_type: LineType,
    use_color: bool,
    attribution: Option<&Attribution>,
    humans: &BTreeMap<String, HumanRecord>,
) -> String {
    let annotation = if let Some(attr) = attribution {
        format_attribution(attr, humans)
    } else {
        String::new()
    };

    if use_color {
        match line_type {
            LineType::DiffHeader => {
                format!("\x1b[1m{}\x1b[0m\n", line) // Bold
            }
            LineType::HunkHeader => {
                format!("\x1b[36m{}\x1b[0m\n", line) // Cyan
            }
            LineType::Addition => {
                if annotation.is_empty() {
                    format!("\x1b[32m{}\x1b[0m\n", line) // Green
                } else {
                    format!("\x1b[32m{}\x1b[0m  \x1b[2m{}\x1b[0m\n", line, annotation) // Green + dim annotation
                }
            }
            LineType::Deletion => {
                if annotation.is_empty() {
                    format!("\x1b[31m{}\x1b[0m\n", line) // Red
                } else {
                    format!("\x1b[31m{}\x1b[0m  \x1b[2m{}\x1b[0m\n", line, annotation) // Red + dim annotation
                }
            }
            LineType::Context | LineType::Binary => {
                format!("{}\n", line)
            }
        }
    } else {
        // No color
        if annotation.is_empty() {
            format!("{}\n", line)
        } else {
            format!("{}  {}\n", line, annotation)
        }
    }
}

fn format_attribution(attribution: &Attribution, humans: &BTreeMap<String, HumanRecord>) -> String {
    match attribution {
        Attribution::Ai(tool) => format!("🤖{}", tool),
        Attribution::Human(human_id) => {
            // Resolve human_id (h_-prefixed hash) to actual author name.
            if let Some(human_record) = humans.get(human_id) {
                format!("👤{}", human_record.author)
            } else {
                // Fallback to showing the ID if not found in humans map.
                format!("👤{}", human_id)
            }
        }
        Attribution::NoData => "[no-data]".to_string(),
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::authorship_log::HumanRecord;

    #[test]
    fn test_format_attribution_ai() {
        let humans = BTreeMap::new();
        let attr = Attribution::Ai("cursor".to_string());
        assert_eq!(format_attribution(&attr, &humans), "🤖cursor");

        let attr = Attribution::Ai("claude".to_string());
        assert_eq!(format_attribution(&attr, &humans), "🤖claude");
    }

    #[test]
    fn test_format_attribution_human() {
        let mut humans = BTreeMap::new();
        humans.insert(
            "h_alice123".to_string(),
            HumanRecord {
                author: "alice".to_string(),
            },
        );
        humans.insert(
            "h_bob456".to_string(),
            HumanRecord {
                author: "bob@example.com".to_string(),
            },
        );

        let attr = Attribution::Human("h_alice123".to_string());
        assert_eq!(format_attribution(&attr, &humans), "👤alice");

        let attr = Attribution::Human("h_bob456".to_string());
        assert_eq!(format_attribution(&attr, &humans), "👤bob@example.com");

        // Fallback when human_id not in map.
        let attr = Attribution::Human("h_unknown".to_string());
        assert_eq!(format_attribution(&attr, &humans), "👤h_unknown");
    }

    #[test]
    fn test_format_attribution_no_data() {
        let humans = BTreeMap::new();
        let attr = Attribution::NoData;
        assert_eq!(format_attribution(&attr, &humans), "[no-data]");
    }

    #[test]
    fn test_is_diff_header_line_respects_hunk_state() {
        assert!(is_diff_header_line("diff --git a/f b/f", false));
        assert!(is_diff_header_line("index abc..def 100644", false));
        assert!(is_diff_header_line("--- a/file.txt", false));
        assert!(is_diff_header_line("+++ b/file.txt", false));
        assert!(!is_diff_header_line("--- content line", true));
        assert!(!is_diff_header_line("+++ content line", true));
    }

    #[test]
    fn hunk_overflow_skips_unrepresentable_lines_in_terminal_output() {
        for body in ["+first\n+bad", "-first\n-bad", " first\n bad"] {
            let patch = format!("@@ -4294967294 +4294967294 @@\n{body}\n+tail\n@@ -1 +1 @@\n+next");
            let text = format_sections(
                vec![("f".into(), patch)],
                &HashMap::new(),
                &BTreeMap::new(),
                &HashSet::from(["f".into()]),
                false,
            );
            assert!(text.contains("first") && text.contains("+next"));
            assert!(!text.contains("bad") && !text.contains("tail"));
        }
    }

    #[test]
    fn malformed_hunk_is_omitted_and_rendering_resumes_at_next_header() {
        let patch = "@@ -1 +1 @@\n+first\n@@ -3,x +3 @@\n+bad\n@@ -4 +5 @@\n+last";
        let attribution = DiffLineKey {
            file: "f".into(),
            line: 5,
            side: LineSide::New,
        };
        let text = format_sections(
            vec![("f".into(), patch.into())],
            &HashMap::from([(attribution, Attribution::Ai("agent".into()))]),
            &BTreeMap::new(),
            &HashSet::from(["f".into()]),
            false,
        );
        assert_eq!(text, "@@ -1 +1 @@\n+first\n@@ -4 +5 @@\n+last  🤖agent\n");
    }
}
