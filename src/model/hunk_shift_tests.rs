use super::{
    AttestationEntry, DiffHunk, FileAttestation, HunkWarnings, LineAttribution, LineRange,
    apply_hunk_shifts_to_attestation_entries, apply_hunk_shifts_to_file_attestation,
    apply_hunk_shifts_to_line_attributions, parse_hunk_header, parse_range_spec,
    shift_trusted_prefix,
};

#[test]
fn test_parse_range_spec_with_count() {
    assert_eq!(parse_range_spec("10,5"), Some((10, 5)));
    assert_eq!(parse_range_spec("1,0"), Some((1, 0)));
    assert_eq!(parse_range_spec("100,200"), Some((100, 200)));
}

#[test]
fn test_parse_range_spec_without_count() {
    assert_eq!(parse_range_spec("10"), Some((10, 1)));
    assert_eq!(parse_range_spec("1"), Some((1, 1)));
}

#[test]
fn test_parse_range_spec_invalid() {
    assert_eq!(parse_range_spec("abc"), None);
    assert_eq!(parse_range_spec(""), None);
    assert_eq!(parse_range_spec("10,abc"), None);
}

#[test]
fn test_parse_hunk_header_basic() {
    let hunk = parse_hunk_header("@@ -10,5 +12,6 @@ some context").unwrap();
    assert_eq!(hunk.old_start, 10);
    assert_eq!(hunk.old_count, 5);
    assert_eq!(hunk.new_start, 12);
    assert_eq!(hunk.new_count, 6);
}

#[test]
fn test_parse_hunk_header_single_line() {
    let hunk = parse_hunk_header("@@ -5 +5 @@").unwrap();
    assert_eq!(hunk.old_start, 5);
    assert_eq!(hunk.old_count, 1);
    assert_eq!(hunk.new_start, 5);
    assert_eq!(hunk.new_count, 1);
}

#[test]
fn test_parse_hunk_header_insertion_only() {
    let hunk = parse_hunk_header("@@ -3,0 +4,2 @@").unwrap();
    assert_eq!(hunk.old_start, 3);
    assert_eq!(hunk.old_count, 0);
    assert_eq!(hunk.new_start, 4);
    assert_eq!(hunk.new_count, 2);
}

#[test]
fn malformed_hunk_headers_are_rejected() {
    for header in [
        "@@ -x +12 @@",
        "@@ -10 +x @@",
        "@@ -10,x +12 @@",
        "@@ -10 +12,x @@",
        "@@ 10 +12 @@",
        "@@ -10 12 @@",
        "@@ +12 -10 @@",
        "@@ -+10 +12 @@",
        "@@ -10 ++12 @@",
        "@@ --10 +12 @@",
        "@@ -10,+3 +12 @@",
        "@@ -10 +12,+3 @@",
        "@@",
        "@@ -10 +12",
        "@@ -10 +12 context",
        "@@ -10 +12, @@",
    ] {
        assert!(parse_hunk_header(header).is_none(), "{header}");
    }
}

#[test]
fn hunk_overflow_rejects_unrepresentable_end_on_either_side() {
    for header in [
        "@@ -4294967295,0 +1 @@",
        "@@ -1 +4294967295,2 @@",
        "@@ -4294967294,2 +1 @@",
        "@@ -1 +4294967295,0 @@",
    ] {
        assert!(parse_hunk_header(header).is_none(), "{header}");
    }
    let last = parse_hunk_header("@@ -4294967294,1 +1 @@").unwrap();
    assert_eq!((last.old_start, last.old_count), (u32::MAX - 1, 1));
}

#[test]
fn rejected_hunk_headers_keep_only_bounded_utf8_samples() {
    let mut warnings = HunkWarnings::default();
    let header = format!("@@ {}", "界".repeat(100));
    for path in ["one", "two", "three", "four"] {
        warnings.reject(path, &header);
    }
    assert_eq!(warnings.file_count, 4);
    assert_eq!(warnings.paths, ["one", "two", "three"]);
    assert_eq!(warnings.first_header, &header[..126]);

    let mut warnings = HunkWarnings::default();
    warnings.reject("f", "@@ bad @@ source context");
    assert_eq!(warnings.first_header, "@@ bad @@");
}

#[test]
fn test_parse_hunk_header_invalid() {
    assert!(parse_hunk_header("not a hunk").is_none());
    assert!(parse_hunk_header("@@ garbage @@").is_none());
}

#[test]
fn test_no_hunks_entries_unchanged() {
    let entries = vec![AttestationEntry::new(
        "abc123".to_string(),
        vec![LineRange::Range(1, 10)],
    )];
    let result = apply_hunk_shifts_to_attestation_entries(&entries, &[]);
    assert_eq!(result, entries);
}

#[test]
fn test_pure_insertion_shifts_lines_after() {
    // Insert 2 lines after line 3
    let hunks = vec![DiffHunk {
        old_start: 3,
        old_count: 0,
        new_start: 4,
        new_count: 2,
    }];

    let entries = vec![
        AttestationEntry::new("a".to_string(), vec![LineRange::Range(1, 3)]),
        AttestationEntry::new("b".to_string(), vec![LineRange::Range(4, 6)]),
    ];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    assert_eq!(result.len(), 2);
    // Lines 1-3 are before/at the insertion point — preserved with no shift
    assert_eq!(result[0].line_ranges, vec![LineRange::Range(1, 3)]);
    // Lines 4-6 are after — shifted by +2
    assert_eq!(result[1].line_ranges, vec![LineRange::Range(6, 8)]);
}

#[test]
fn test_pure_deletion_removes_and_shifts() {
    // Delete lines 3-5 (3 lines)
    let hunks = vec![DiffHunk {
        old_start: 3,
        old_count: 3,
        new_start: 3,
        new_count: 0,
    }];

    let entries = vec![
        AttestationEntry::new("a".to_string(), vec![LineRange::Range(1, 2)]),
        AttestationEntry::new("b".to_string(), vec![LineRange::Range(3, 5)]),
        AttestationEntry::new("c".to_string(), vec![LineRange::Range(6, 8)]),
    ];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    // "a" survives unchanged (lines 1-2 before the hunk)
    // "b" is fully inside the deletion — dropped
    // "c" shifts by -3 (lines 6-8 become 3-5)
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].hash, "a");
    assert_eq!(result[0].line_ranges, vec![LineRange::Range(1, 2)]);
    assert_eq!(result[1].hash, "c");
    assert_eq!(result[1].line_ranges, vec![LineRange::Range(3, 5)]);
}

#[test]
fn test_replacement_drops_replaced_lines() {
    // Replace lines 3-4 with 3 new lines
    let hunks = vec![DiffHunk {
        old_start: 3,
        old_count: 2,
        new_start: 3,
        new_count: 3,
    }];

    let entries = vec![AttestationEntry::new(
        "a".to_string(),
        vec![LineRange::Range(1, 5)],
    )];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    assert_eq!(result.len(), 1);
    // Lines 1-2 preserved at offset 0, lines 3-4 dropped, line 5 shifted by +1
    assert_eq!(
        result[0].line_ranges,
        vec![LineRange::Range(1, 2), LineRange::Single(6)]
    );
}

#[test]
fn test_multiple_hunks_accumulate_offsets() {
    let hunks = vec![
        // Insert 1 line after line 2
        DiffHunk {
            old_start: 2,
            old_count: 0,
            new_start: 3,
            new_count: 1,
        },
        // Delete line 5
        DiffHunk {
            old_start: 5,
            old_count: 1,
            new_start: 6,
            new_count: 0,
        },
    ];

    let entries = vec![
        AttestationEntry::new("a".to_string(), vec![LineRange::Single(1)]),
        AttestationEntry::new("b".to_string(), vec![LineRange::Single(3)]),
        AttestationEntry::new("c".to_string(), vec![LineRange::Single(5)]),
        AttestationEntry::new("d".to_string(), vec![LineRange::Single(6)]),
    ];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    // Line 1: before first hunk, offset 0 → 1
    assert_eq!(result[0].line_ranges, vec![LineRange::Single(1)]);
    // Line 3: between hunks, offset +1 → 4
    assert_eq!(result[1].line_ranges, vec![LineRange::Single(4)]);
    // Line 5: inside second hunk deletion → dropped
    // Line 6: after second hunk, offset +1-1=0 → 6
    assert_eq!(result.len(), 3);
    assert_eq!(result[2].hash, "d");
    assert_eq!(result[2].line_ranges, vec![LineRange::Single(6)]);
}

#[test]
fn test_entry_fully_inside_hunk_removed() {
    let hunks = vec![DiffHunk {
        old_start: 1,
        old_count: 10,
        new_start: 1,
        new_count: 5,
    }];

    let entries = vec![AttestationEntry::new(
        "doomed".to_string(),
        vec![LineRange::Range(3, 7)],
    )];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    assert!(result.is_empty());
}

#[test]
fn test_file_attestation_returns_none_when_all_emptied() {
    let hunks = vec![DiffHunk {
        old_start: 1,
        old_count: 10,
        new_start: 1,
        new_count: 0,
    }];

    let file = FileAttestation {
        file_path: "foo.rs".to_string(),
        entries: vec![AttestationEntry::new(
            "x".to_string(),
            vec![LineRange::Range(1, 10)],
        )],
    };

    let result = apply_hunk_shifts_to_file_attestation(&file, &hunks);
    assert!(result.is_none());
}

#[test]
fn test_file_attestation_returns_some_when_entries_survive() {
    let hunks = vec![DiffHunk {
        old_start: 5,
        old_count: 2,
        new_start: 5,
        new_count: 0,
    }];

    let file = FileAttestation {
        file_path: "bar.rs".to_string(),
        entries: vec![AttestationEntry::new(
            "x".to_string(),
            vec![LineRange::Range(1, 3)],
        )],
    };

    let result = apply_hunk_shifts_to_file_attestation(&file, &hunks);
    assert!(result.is_some());
    let fa = result.unwrap();
    assert_eq!(fa.file_path, "bar.rs");
    assert_eq!(fa.entries[0].line_ranges, vec![LineRange::Range(1, 3)]);
}

#[test]
fn test_line_attributions_shift() {
    // Delete lines 2-3, insert 1 line in their place
    let hunks = vec![DiffHunk {
        old_start: 2,
        old_count: 2,
        new_start: 2,
        new_count: 1,
    }];

    let attrs = vec![
        LineAttribution::new(1, 1, "human".to_string(), None),
        LineAttribution::new(2, 3, "ai".to_string(), None),
        LineAttribution::new(4, 6, "ai2".to_string(), None),
    ];

    let result = apply_hunk_shifts_to_line_attributions(&attrs, &hunks);
    // Line 1: preserved, offset 0
    assert_eq!(result[0].start_line, 1);
    assert_eq!(result[0].end_line, 1);
    assert_eq!(result[0].author_id, "human");
    // Lines 2-3: inside hunk → dropped
    // Lines 4-6: shifted by -1 → 3-5
    assert_eq!(result.len(), 2);
    assert_eq!(result[1].start_line, 3);
    assert_eq!(result[1].end_line, 5);
    assert_eq!(result[1].author_id, "ai2");
}

#[test]
fn test_line_attributions_no_hunks_unchanged() {
    let attrs = vec![LineAttribution::new(1, 5, "x".to_string(), None)];
    let result = apply_hunk_shifts_to_line_attributions(&attrs, &[]);
    assert_eq!(result, attrs);
}

#[test]
fn test_single_line_range_handling() {
    // Delete line 3
    let hunks = vec![DiffHunk {
        old_start: 3,
        old_count: 1,
        new_start: 3,
        new_count: 0,
    }];

    let entries = vec![
        AttestationEntry::new("a".to_string(), vec![LineRange::Single(2)]),
        AttestationEntry::new("b".to_string(), vec![LineRange::Single(3)]),
        AttestationEntry::new("c".to_string(), vec![LineRange::Single(4)]),
    ];

    let result = apply_hunk_shifts_to_attestation_entries(&entries, &hunks);
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].line_ranges, vec![LineRange::Single(2)]);
    assert_eq!(result[1].line_ranges, vec![LineRange::Single(3)]);
}

fn prefix_file(ranges: Vec<LineRange>) -> FileAttestation {
    FileAttestation {
        file_path: "prefix.rs".into(),
        entries: vec![AttestationEntry::new("agent".into(), ranges)],
    }
}

#[test]
fn trusted_prefix_requires_a_hunk_and_a_surviving_range() {
    let file = prefix_file(vec![LineRange::Range(6, 8)]);
    assert!(shift_trusted_prefix(&file, &[]).is_none());
    let insertion = parse_hunk_header("@@ -5,0 +6,2 @@").unwrap();
    assert!(shift_trusted_prefix(&file, &[insertion]).is_none());
}

#[test]
fn trusted_prefix_ends_at_the_last_preserved_old_line() {
    // Inserting after line 5 preserves it. Replacing or deleting it does not.
    for (header, end) in [
        ("@@ -5,0 +6,2 @@", 5),
        ("@@ -5,2 +4,0 @@", 4),
        ("@@ -5,2 +5,1 @@", 4),
    ] {
        let file = prefix_file(vec![LineRange::Range(3, 7), LineRange::Single(9)]);
        let hunks = [parse_hunk_header(header).unwrap()];
        assert_eq!(
            shift_trusted_prefix(&file, &hunks),
            Some(prefix_file(vec![LineRange::Range(3, end)])),
            "{header}"
        );
    }
}

#[test]
fn trusted_prefix_shifts_and_clips_before_dropping_the_unknown_tail() {
    let file = prefix_file(vec![
        LineRange::Range(3, 4),
        LineRange::Range(6, 9),
        LineRange::Single(10),
    ]);
    let hunks = [
        parse_hunk_header("@@ -1,0 +2,3 @@").unwrap(),
        parse_hunk_header("@@ -2 +4,0 @@").unwrap(),
        parse_hunk_header("@@ -8 +10 @@").unwrap(),
    ];
    assert_eq!(
        shift_trusted_prefix(&file, &hunks),
        Some(prefix_file(vec![
            LineRange::Range(5, 6),
            LineRange::Range(8, 9)
        ]))
    );
}
