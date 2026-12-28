use super::literal_path::proven_output_path;
use crate::model::domain::NormalizedCommand;
use crate::operations::git::cli_parser::parse_git_cli_args;
use std::path::Path;

/// A directory tool can leave edits even on failure. Trace2 identifies the
/// exposed path, not whether a copy happened or who edited it. Only a later
/// mismatch between the checkpoint and committed bytes tightens projection.
pub(crate) fn exposed_path(
    cmd: &NormalizedCommand,
    same_root: impl FnOnce(&Path) -> bool,
) -> Option<String> {
    // A directory tool can edit the worktree and return any byte exit status.
    if !cmd.trace_derived || !(0..=255).contains(&cmd.exit_code) || !cmd.directory_tool_started {
        return None;
    }
    let parsed = parse_git_cli_args(&super::normalized_args(&cmd.raw_argv));
    if parsed.command.as_deref() != Some("difftool") {
        return None;
    }
    let [flags @ .., revision, separator, path] = parsed.command_args.as_slice() else {
        return None;
    };
    if flags.iter().filter(|v| v.starts_with("--extcmd=")).count() != 1
        || revision != "HEAD"
        || separator != "--"
        || !flags
            .iter()
            .any(|v| matches!(v.as_str(), "-d" | "--dir-diff"))
    {
        return None;
    }
    if !flags.iter().all(|flag| {
        matches!(
            flag.as_str(),
            "-d" | "--dir-diff" | "--symlinks" | "--no-symlinks" | "--no-prompt" | "-y"
        ) || flag.starts_with("--extcmd=")
    }) {
        return None;
    }
    proven_output_path(
        &parsed.global_args,
        cmd.worktree.as_deref()?,
        path,
        same_root,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_a_traced_worktree_comparison_and_a_single_literal_path() {
        let root = std::env::temp_dir().join("diff-output");
        let identify = |args: &[&str], observed: bool| {
            let mut raw = vec!["git", "-C", root.to_str().unwrap(), "difftool"];
            raw.extend(args);
            let mut cmd = super::super::tests::command("difftool", &raw);
            cmd.worktree = Some(root.clone());
            cmd.trace_derived = true;
            cmd.directory_tool_started = observed;
            exposed_path(&cmd, |_| false)
        };
        let worktree = &["-d", "--extcmd=example", "HEAD", "--", "dir/f"];
        assert_eq!(identify(worktree, true).as_deref(), Some("dir/f"));
        assert_eq!(identify(worktree, false), None);
        for args in [
            &["HEAD", "--", "f"][..],
            &["-d", "--extcmd=example", "HEAD~", "HEAD", "--", "f"],
            &["-d", "--extcmd=example", "--cached", "HEAD", "--", "f"],
            &["-d", "--extcmd=example", "HEAD", "--", "f", "g"],
            &["-d", "--extcmd=example", "HEAD", "--", "*.rs"],
            &["-d", "--extcmd=example", "HEAD", "--", "../g"],
            &["-d", "--extcmd=example", "--no-index", "HEAD", "--", "f"],
        ] {
            assert_eq!(identify(args, true), None);
        }
    }
}
