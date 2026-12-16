use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::TestRepo;
use std::fs;

/// Regression test for AI reflow (line collapse) being incorrectly attributed to human.
///
/// Scenario: Human writes a two-line expression, AI reformats it into a single line.
/// The resulting line should be attributed to AI, not human.
///
/// This uses raw fs::write + checkpoint mock_ai to replicate the exact real-world
/// flow rather than the helper utilities which use a different checkpointing approach.
#[test]
fn test_ai_reflow_two_lines_to_one_attributed_to_ai() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("test_repo.rs");

    // Step 1: Human writes initial content with a two-line chained call.
    // Use checkpoint + stage_all_and_commit so git-ai tracks authorship from the start.
    let initial_content = "\
fn ensure_isolated_process_home() {
    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    PROCESS_HOME.get_or_init(|| {
        let home = std::env::temp_dir()
            .join(format!(\"git-ai-test-home-{}\", std::process::id()));
        fs::create_dir_all(&home).expect(\"create isolated process HOME\");
        home
    });
}
";
    fs::write(&file_path, initial_content).unwrap();
    repo.git_ai(&["checkpoint", "--", "test_repo.rs"]).unwrap();
    repo.stage_all_and_commit("Initial human implementation")
        .unwrap();

    // Step 2: AI reformats the two-line chained call into a single line (reflow)
    let ai_reflowed_content = "\
fn ensure_isolated_process_home() {
    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    PROCESS_HOME.get_or_init(|| {
        let home = std::env::temp_dir().join(format!(\"git-ai-test-home-{}\", std::process::id()));
        fs::create_dir_all(&home).expect(\"create isolated process HOME\");
        home
    });
}
";
    fs::write(&file_path, ai_reflowed_content).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "test_repo.rs"])
        .unwrap();
    repo.stage_all_and_commit("AI reflows chained call to single line")
        .unwrap();

    // Step 3: Assert the reflowed line is attributed to AI, not human
    let mut file = repo.filename("test_repo.rs");
    file.assert_lines_and_blame(crate::lines![
        "fn ensure_isolated_process_home() {".human(),
        "    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();".human(),
        "    PROCESS_HOME.get_or_init(|| {".human(),
        "        let home = std::env::temp_dir().join(format!(\"git-ai-test-home-{}\", std::process::id()));".ai(),
        "        fs::create_dir_all(&home).expect(\"create isolated process HOME\");".human(),
        "        home".human(),
        "    });".human(),
        "}".human(),
    ]);
}

/// Inverse regression test: when a human does the same reflow on AI-attributed code,
/// the attribution should remain AI (not switch to human).
///
/// This ensures that formatting scripts or human reflows don't steal AI attribution.
///
/// Intra-commit: AI checkpoint then human checkpoint in the same session
/// (no commit between them), so the working log retains AI attributions and
/// the attribution tracker handles the reflow purely through its own logic.
#[test]
fn test_human_reflow_on_ai_code_retains_ai_attribution() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("test_repo.rs");

    // Step 1: Human writes initial boilerplate (context lines).
    let initial_content = "\
fn ensure_isolated_process_home() {
    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
}
";
    fs::write(&file_path, initial_content).unwrap();
    repo.git_ai(&["checkpoint", "--", "test_repo.rs"]).unwrap();
    repo.stage_all_and_commit("Initial human boilerplate")
        .unwrap();

    // Step 2: AI writes a two-line chained call (AI checkpoint, no commit yet)
    let ai_content = "\
fn ensure_isolated_process_home() {
    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    PROCESS_HOME.get_or_init(|| {
        let home = std::env::temp_dir()
            .join(format!(\"git-ai-test-home-{}\", std::process::id()));
        fs::create_dir_all(&home).expect(\"create isolated process HOME\");
        home
    });
}
";
    fs::write(&file_path, ai_content).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "test_repo.rs"])
        .unwrap();

    // Step 3: Human (or formatter) reflows the AI's two-line call to single line.
    // This is a human checkpoint in the SAME session (no commit between AI and human).
    let human_reflowed_content = "\
fn ensure_isolated_process_home() {
    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();
    PROCESS_HOME.get_or_init(|| {
        let home = std::env::temp_dir().join(format!(\"git-ai-test-home-{}\", std::process::id()));
        fs::create_dir_all(&home).expect(\"create isolated process HOME\");
        home
    });
}
";
    fs::write(&file_path, human_reflowed_content).unwrap();
    repo.git_ai(&["checkpoint", "--", "test_repo.rs"]).unwrap();
    repo.stage_all_and_commit("Commit with AI content + human reflow")
        .unwrap();

    // Step 4: Assert the reflowed line retains AI attribution
    let mut file = repo.filename("test_repo.rs");
    file.assert_lines_and_blame(crate::lines![
        "fn ensure_isolated_process_home() {".human(),
        "    static PROCESS_HOME: OnceLock<std::path::PathBuf> = OnceLock::new();".human(),
        "    PROCESS_HOME.get_or_init(|| {".ai(),
        "        let home = std::env::temp_dir().join(format!(\"git-ai-test-home-{}\", std::process::id()));".ai(),
        "        fs::create_dir_all(&home).expect(\"create isolated process HOME\");".ai(),
        "        home".ai(),
        "    });".ai(),
        "}".human(),
    ]);
}

/// Regression test that mirrors the Chinese reflow scenario exactly.
///
/// Uses the same two-phase checkpoint approach as set_contents():
/// 1. Human checkpoint with placeholder content
/// 2. AI checkpoint with real content
///
/// Then a human reflows the AI content into multiple lines — intra-commit
/// (no commit between AI and human checkpoints).
///
/// All reflowed lines should retain AI attribution.
#[test]
fn test_human_reflow_of_ai_set_contents_retains_ai() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("reflow.txt");

    // Step 1: Two-phase checkpoint approach (same as set_contents helper):
    //   Phase A: Human checkpoint with placeholder
    let placeholder = "||__AI LINE__ PENDING__||";
    fs::write(&file_path, placeholder).unwrap();
    repo.git(&["add", "-A"]).unwrap();
    repo.git_ai(&["checkpoint", "--", "reflow.txt"]).unwrap();

    //   Phase B: AI checkpoint with real content
    let ai_content = "调用(参数一, 参数二, 参数三)";
    fs::write(&file_path, ai_content).unwrap();
    repo.git(&["add", "-A"]).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "reflow.txt"])
        .unwrap();

    // Step 2: Human (or formatter) reflows the single AI line into multiple lines.
    // This is a human checkpoint in the SAME session (no commit between AI and human).
    let human_reflowed = "调用(\n  参数一,\n  参数二,\n  参数三\n)";
    fs::write(&file_path, human_reflowed).unwrap();
    repo.git_ai(&["checkpoint", "--", "reflow.txt"]).unwrap();
    repo.stage_all_and_commit("Commit with AI content + human reflow")
        .unwrap();

    // Step 3: All lines should retain AI attribution
    let mut file = repo.filename("reflow.txt");
    file.assert_lines_and_blame(crate::lines![
        "调用(".ai(),
        "  参数一,".ai(),
        "  参数二,".ai(),
        "  参数三".ai(),
        ")".ai(),
    ]);
}

/// Inverse: AI reflows human single-line content into multiple lines.
/// All reflowed lines should be attributed to AI.
///
/// NOTE: This now uses a whitespace-only-change check to detect true reflows
/// vs appends, so it only force-splits when the non-whitespace content matches.
#[test]
fn test_ai_reflow_of_human_content_one_to_many_lines_attributed_to_ai() {
    let repo = TestRepo::new();
    let file_path = repo.path().join("reflow2.txt");

    // Step 1: Human writes single-line content
    let human_content = "call(arg1, arg2, arg3)";
    fs::write(&file_path, human_content).unwrap();
    repo.git_ai(&["checkpoint", "--", "reflow2.txt"]).unwrap();
    repo.stage_all_and_commit("Initial human content").unwrap();

    // Step 2: AI reflows to multiple lines
    let ai_reflowed = "call(\n  arg1,\n  arg2,\n  arg3\n)";
    fs::write(&file_path, ai_reflowed).unwrap();
    repo.git_ai(&["checkpoint", "mock_ai", "reflow2.txt"])
        .unwrap();
    repo.stage_all_and_commit("AI reflows to multiple lines")
        .unwrap();

    // Step 3: All lines should be attributed to AI
    let mut file = repo.filename("reflow2.txt");
    file.assert_lines_and_blame(crate::lines![
        "call(".ai(),
        "  arg1,".ai(),
        "  arg2,".ai(),
        "  arg3".ai(),
        ")".ai(),
    ]);
}

const HUMAN: &str = "mock_known_human";
const AI: &str = "mock_ai";

const JOINED: &str = "items = [alpha, beta, gamma, delta, epsilon, zeta]\n";
const SPLIT: &str =
    "items = [\n    alpha,\n    beta,\n    gamma,\n    delta,\n    epsilon,\n    zeta,\n]\n";
const TAIL: &str = "x = 1\ny = 2\nz = 3\n";

/// Commits `committed` after each author in turn appended a block to `f.py` and
/// recorded a checkpoint. `unstaged` is written after `committed` was staged.
fn commit_reflowed(blocks: &[(&str, &str)], committed: &str, unstaged: &str) -> TestRepo {
    let repo = TestRepo::new();
    let path = repo.path().join("f.py");
    let mut content = String::new();
    for (author, block) in blocks {
        content.push_str(block);
        fs::write(&path, &content).unwrap();
        repo.git_ai(&["checkpoint", author, "f.py"]).unwrap();
    }
    fs::write(&path, committed).unwrap();
    repo.git(&["add", "f.py"]).unwrap();
    fs::write(&path, format!("{committed}{unstaged}")).unwrap();
    repo.commit("Commit reflowed file").unwrap();
    repo
}

/// The HEAD note's credit for `f.py`, one letter per committed line: `A` for AI,
/// `H` for a known human and `-` for no attestation.
fn credit(repo: &TestRepo) -> String {
    let head = repo.git_og(&["rev-parse", "HEAD"]).unwrap();
    let content = repo.git_og(&["show", "HEAD:f.py"]).unwrap();
    let log = repo.require_authorship_log(head.trim());
    let entries: Vec<_> = log
        .attestations
        .iter()
        .filter(|file| file.file_path == "f.py")
        .flat_map(|file| &file.entries)
        .collect();
    (1..=content.lines().count() as u32)
        .map(|line| {
            let authors: Vec<_> = entries
                .iter()
                .filter(|entry| entry.line_ranges.iter().any(|range| range.contains(line)))
                .map(|entry| entry.hash.as_str())
                .collect();
            match authors[..] {
                [] => '-',
                [author] if author.starts_with("h_") => 'H',
                [_] => 'A',
                _ => panic!("line {line} has several authors: {authors:?}"),
            }
        })
        .collect()
}

#[test]
fn test_uncheckpointed_split_keeps_ai_credit() {
    let repo = commit_reflowed(
        &[(AI, &format!("{JOINED}{TAIL}"))],
        &format!("{SPLIT}{TAIL}"),
        "",
    );
    assert_eq!(credit(&repo), "AAAAAAAAAAA");
    repo.filename("f.py").assert_committed_lines(crate::lines![
        "items = [".ai(),
        "    alpha,".ai(),
        "    beta,".ai(),
        "    gamma,".ai(),
        "    delta,".ai(),
        "    epsilon,".ai(),
        "    zeta,".ai(),
        "]".ai(),
        "x = 1".ai(),
        "y = 2".ai(),
        "z = 3".ai(),
    ]);
}

#[test]
fn test_uncheckpointed_split_keeps_ai_credit_for_unstaged_line() {
    let repo = commit_reflowed(
        &[(AI, &format!("{JOINED}{TAIL}extra = 4\n"))],
        &format!("{SPLIT}{TAIL}"),
        "extra = 4\n",
    );
    assert_eq!(credit(&repo), "AAAAAAAAAAA");

    repo.stage_all_and_commit("Commit the remaining AI line")
        .unwrap();
    assert_eq!(credit(&repo), "-----------A");
}

/// The worse half of the bug: the human's lines were credited to AI.
#[test]
fn test_uncheckpointed_split_of_human_line_is_not_credited_to_ai() {
    let repo = commit_reflowed(
        &[(HUMAN, JOINED), (AI, TAIL)],
        &format!("{SPLIT}{TAIL}"),
        "",
    );
    assert_eq!(credit(&repo), "HHHHHHHHAAA");
    repo.filename("f.py").assert_committed_lines(crate::lines![
        "items = [".human(),
        "    alpha,".human(),
        "    beta,".human(),
        "    gamma,".human(),
        "    delta,".human(),
        "    epsilon,".human(),
        "    zeta,".human(),
        "]".human(),
        "x = 1".ai(),
        "y = 2".ai(),
        "z = 3".ai(),
    ]);
}

#[test]
fn test_uncheckpointed_split_of_human_line_with_unstaged_ai_line() {
    let repo = commit_reflowed(
        &[(HUMAN, JOINED), (AI, &format!("{TAIL}extra = 4\n"))],
        &format!("{SPLIT}{TAIL}"),
        "extra = 4\n",
    );
    assert_eq!(credit(&repo), "HHHHHHHHAAA");

    repo.stage_all_and_commit("Commit the remaining AI line")
        .unwrap();
    assert_eq!(credit(&repo), "-----------A");
}

#[test]
fn test_uncheckpointed_join_keeps_credit_below_it() {
    let committed = format!("{JOINED}{TAIL}");
    let repo = commit_reflowed(&[(HUMAN, SPLIT), (AI, TAIL)], &committed, "");
    assert_eq!(credit(&repo), "HAAA");

    let repo = commit_reflowed(&[(AI, SPLIT), (HUMAN, TAIL)], &committed, "");
    assert_eq!(credit(&repo), "AHHH");
}

#[test]
fn test_uncheckpointed_split_at_end_of_file() {
    let committed = format!("{TAIL}{SPLIT}");
    // The formatter also adds the missing final newline.
    let repo = commit_reflowed(&[(AI, TAIL), (HUMAN, JOINED.trim_end())], &committed, "");
    assert_eq!(credit(&repo), "AAAHHHHHHHH");

    let repo = commit_reflowed(&[(HUMAN, TAIL), (AI, JOINED.trim_end())], &committed, "");
    assert_eq!(credit(&repo), "HHHAAAAAAAA");
}

#[test]
fn test_uncheckpointed_split_of_human_line_between_ai_lines() {
    let repo = commit_reflowed(
        &[(AI, "a = 0\n"), (HUMAN, JOINED), (AI, TAIL)],
        &format!("a = 0\n{SPLIT}{TAIL}"),
        "",
    );
    assert_eq!(credit(&repo), "AHHHHHHHHAAA");
}

/// A line that holds a known human's text stays out of AI credit, even when the
/// formatter joined it with an agent's text between two AI lines.
#[test]
fn test_uncheckpointed_join_of_human_and_ai_text_is_not_credited_to_ai() {
    let repo = commit_reflowed(
        &[
            (AI, "a = 0\n"),
            (HUMAN, "items = [\n    alpha,\n"),
            (AI, &format!("    beta,\n]\n{TAIL}")),
        ],
        &format!("a = 0\nitems = [alpha, beta]\n{TAIL}"),
        "",
    );
    assert_eq!(credit(&repo), "AHAAA");
}

/// The human's split line ends in a `)` identical to the agent's line below it.
#[test]
fn test_uncheckpointed_split_next_to_identical_ai_line() {
    let repo = commit_reflowed(
        &[(HUMAN, "outer(inner(alpha)\n"), (AI, ")\nx = 1\n")],
        "outer(inner(\nalpha\n)\n)\nx = 1\n",
        "",
    );
    assert_eq!(credit(&repo), "HHHAA");
}

/// The same when both authors edited lines that an earlier commit already had.
#[test]
fn test_uncheckpointed_split_of_edited_lines_next_to_identical_ai_line() {
    let repo = TestRepo::new();
    let path = repo.path().join("f.py");
    fs::write(&path, "outer(alpha)\nx = 0\n").unwrap();
    repo.stage_all_and_commit("Base commit").unwrap();

    fs::write(&path, "outer(inner(alpha)\nx = 0\n").unwrap();
    repo.git_ai(&["checkpoint", HUMAN, "f.py"]).unwrap();
    fs::write(&path, "outer(inner(alpha)\n)\nx = 1\n").unwrap();
    repo.git_ai(&["checkpoint", AI, "f.py"]).unwrap();
    fs::write(&path, "outer(inner(\nalpha\n)\n)\nx = 1\n").unwrap();
    repo.stage_all_and_commit("Commit reflowed file").unwrap();

    assert_eq!(credit(&repo), "---AA");
}

/// Only one of two identical lines was committed, so which author wrote it is unknown.
#[test]
fn test_uncheckpointed_split_with_one_of_two_identical_lines_staged() {
    let committed = format!("{SPLIT}done()\n");
    let repo = commit_reflowed(
        &[(HUMAN, JOINED), (AI, "done()\n"), (HUMAN, "done()\n")],
        &committed,
        "done()\n",
    );
    let credit = credit(&repo);
    assert!(!credit.contains('A'), "ambiguous AI credit: {credit}");
}

crate::reuse_tests_in_worktree!(
    test_ai_reflow_two_lines_to_one_attributed_to_ai,
    test_ai_reflow_of_human_content_one_to_many_lines_attributed_to_ai,
    test_human_reflow_on_ai_code_retains_ai_attribution,
    test_human_reflow_of_ai_set_contents_retains_ai,
);
