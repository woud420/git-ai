//! The Vim and Neovim plugin in `agent-support/vim` reports each save as a
//! known-human edit. These tests run the installed editors headless, with no
//! configuration but the plugin. A missing editor is skipped, but CI must have
//! at least one, so that the plugin is always tested there.
#![cfg(unix)]

use crate::repos::test_file::ExpectedLineExt;
use crate::repos::test_repo::{DaemonTestScope, TestRepo};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const PLUGIN: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/agent-support/vim");

const EDITORS: &[&[&str]] = &[
    &["vim", "-Nu", "NONE", "-i", "NONE", "-es"],
    &["nvim", "--clean", "--headless"],
];

fn installed_editors() -> Vec<&'static [&'static str]> {
    let installed: Vec<_> = EDITORS
        .iter()
        .copied()
        .filter(|editor| {
            Command::new(editor[0])
                .arg("--version")
                .output()
                .is_ok_and(|output| output.status.success())
        })
        .collect();
    assert!(
        !installed.is_empty() || std::env::var_os("CI").is_none(),
        "CI needs vim or nvim to test the editor plugin"
    );
    if installed.is_empty() {
        eprintln!("skipped: neither vim nor nvim is installed");
    }
    installed
}

fn vim_string(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "''"))
}

fn edit(path: &Path) -> String {
    format!(
        "execute 'hide edit' fnameescape({})\ncall append('$', 'typed in the editor')\n",
        vim_string(path)
    )
}

/// Runs `script` in `editor`, with the plugin loaded and `git_ai` as its command.
fn run_editor(repo: &TestRepo, editor: &[&str], git_ai: &Path, script: &str) {
    let temp = tempfile::tempdir().unwrap();
    let session = temp.path().join("session.vim");
    fs::write(
        &session,
        format!(
            "let g:git_ai_command = {}\nlet &runtimepath = {} . ',' . &runtimepath\n\
             runtime plugin/git-ai.vim\n{script}",
            vim_string(git_ai),
            vim_string(Path::new(PLUGIN)),
        ),
    )
    .unwrap();
    // The test daemon's environment, so that the reports reach it.
    let template = repo.git_ai_command_without_pre_sync_for_test(&[], &[]);
    let mut command = Command::new(editor[0]);
    for (key, value) in template.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    let output = command
        .args(&editor[1..])
        .arg("-S")
        .arg(&session)
        .current_dir(repo.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{} failed: {}",
        editor[0],
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn vim_save_keeps_typed_line_from_the_next_agent_checkpoint() {
    for editor in installed_editors() {
        let repo = TestRepo::new();
        let path = repo.path().join("notes.txt");
        fs::write(&path, "one\ntwo\n").unwrap();
        repo.stage_all_and_commit("base").unwrap();

        // Without the report, the agent's checkpoint below would claim the typed line.
        let git_ai = repo.git_ai_command_without_pre_sync_for_test(&[], &[]);
        let before = repo.daemon_total_completion_count();
        run_editor(
            &repo,
            editor,
            Path::new(git_ai.get_program()),
            &format!("{}wq\n", edit(&path)),
        );
        repo.wait_for_daemon_total_completion_count(before, before + 1);

        fs::write(&path, "one\ntwo\ntyped in the editor\nagent line\n").unwrap();
        repo.git_ai(&["checkpoint", "mock_ai", "notes.txt"])
            .unwrap();
        repo.stage_all_and_commit("edits").unwrap();

        repo.filename("notes.txt").assert_committed_lines(lines![
            "one".unattributed_human(),
            "two".unattributed_human(),
            "typed in the editor".human(),
            "agent line".ai(),
        ]);
    }
}

#[test]
fn vim_plugin_sends_one_report_per_write_command() {
    for editor in installed_editors() {
        let repo = TestRepo::new_with_daemon_scope(DaemonTestScope::NoDaemon);
        let outside = tempfile::tempdir().unwrap();
        let reports = outside.path().join("reports");
        let sent = outside.path().join("sent");
        let git_ai = outside.path().join("git-ai");
        fs::write(
            &git_ai,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$4\" >> '{}'\n",
                reports.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&git_ai, fs::Permissions::from_mode(0o755)).unwrap();
        let first = repo.path().join("first.txt");
        let second = repo.path().join("second.txt");

        let script = [
            // Not reported: a commit message, a file outside every repository,
            // and a save made while the plugin is turned off.
            edit(&repo.path().join(".git/COMMIT_EDITMSG")),
            "write\n".to_string(),
            edit(&outside.path().join("elsewhere.txt")),
            "write\n".to_string(),
            "let g:git_ai_enabled = 0\n".to_string(),
            edit(&first),
            "write\nlet g:git_ai_enabled = 1\n".to_string(),
            edit(&second),
            edit(&first),
            "wall\n".to_string(),
            // The report goes out once :wall ends, while the editor is still open.
            format!(
                "let tries = 500\nwhile !filereadable({reports}) && tries > 0\n\
                 sleep 10m\nlet tries -= 1\nendwhile\n\
                 call writefile([filereadable({reports}) ? 'yes' : 'no'], {sent})\nqall!\n",
                reports = vim_string(&reports),
                sent = vim_string(&sent),
            ),
        ]
        .concat();
        run_editor(&repo, editor, &git_ai, &script);
        assert_eq!(
            fs::read_to_string(&sent).unwrap().trim(),
            "yes",
            "{} did not report before quitting",
            editor[0]
        );

        // Leave time for a second, unwanted report from quitting to show up.
        std::thread::sleep(Duration::from_millis(300));
        let reports = fs::read_to_string(&reports).unwrap();
        let reports: Vec<serde_json::Value> = reports
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(reports.len(), 1, "{}: {reports:?}", editor[0]);
        let editor_name = if editor[0] == "nvim" { "neovim" } else { "vim" };
        assert_eq!(reports[0]["editor"], editor_name);
        let mut paths: Vec<PathBuf> = reports[0]["edited_filepaths"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| PathBuf::from(path.as_str().unwrap()))
            .collect();
        paths.sort();
        assert_eq!(paths, [first, second], "{}", editor[0]);
    }
}
