use super::literal_path::proven_literal_worktree_path;
use crate::model::domain::NormalizedCommand;
use crate::operations::git::cli_parser::parse_git_cli_args;
use unicode_normalization::UnicodeNormalization;

/// In-place merge-file replaces its first argument, including on conflicts.
/// A receipt may restrict later projection. It says nothing about the writer
/// of any input or the provenance of any new line in the result.
pub(crate) fn written_path(
    cmd: &NormalizedCommand,
    same_root: impl FnOnce(&std::path::Path) -> bool,
) -> Option<String> {
    if !cmd.trace_derived || !(0..=127).contains(&cmd.exit_code) {
        return None;
    }
    let parsed = parse_git_cli_args(&super::normalized_args(&cmd.raw_argv));
    if parsed.command.as_deref() != Some("merge-file") {
        return None;
    }
    let mut args = parsed.command_args.as_slice();
    while let Some(arg) = args.first() {
        match arg.as_str() {
            "--" => {
                args = &args[1..];
                break;
            }
            "-L" => args = args.get(2..)?,
            "-q" | "--quiet" | "--diff3" | "--zdiff3" | "--ours" | "--theirs" | "--union" => {
                args = &args[1..]
            }
            value
                if value.starts_with("--marker-size=")
                    || value.starts_with("--diff-algorithm=") =>
            {
                args = &args[1..]
            }
            // Includes stdout, object-id mode, clusters and unknown options.
            value if value.starts_with('-') => return None,
            _ => break,
        }
    }
    let [current, _, _] = args else { return None };
    let root = cmd.worktree.as_deref()?;
    let literal = |dir| proven_literal_worktree_path(&parsed.global_args, dir, current);
    let path = literal(root).or_else(|| {
        // Git can report the canonical worktree while argv uses an alias
        // for the same root. Never resolve a possibly replaced output file.
        let [flag, directory] = parsed.global_args.as_slice() else {
            return None;
        };
        let directory = std::path::Path::new(directory);
        if flag != "-C" || !directory.is_absolute() || !same_root(directory) {
            return None;
        }
        literal(directory)
    })?;
    Some(path.nfc().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_in_place_output_and_an_unambiguous_worktree_path() {
        let root = std::env::temp_dir().join("merge-output-root");
        let path = root.to_str().unwrap();
        let candidate = |opts: &[&str], current: &str, code: i32| {
            let mut raw = vec!["git", "-C", path, "merge-file"];
            raw.extend_from_slice(opts);
            raw.extend([current, "base", "theirs"]);
            let mut cmd = super::super::tests::command("merge-file", &raw);
            cmd.worktree = Some(root.clone());
            cmd.trace_derived = true;
            cmd.exit_code = code;
            written_path(&cmd, |_| false)
        };
        assert_eq!(
            candidate(&["--diff3", "-L", "-p", "--"], "dir/name", 127).as_deref(),
            Some("dir/name")
        );
        for args in [
            &["-p"][..],
            &["--stdout"],
            &["-qp"],
            &["--object-id"],
            &["--unknown"],
        ] {
            assert_eq!(candidate(args, "file", 0), None);
        }
        for path in ["../other", "a/../b", "*"] {
            assert_eq!(candidate(&[], path, 0), None);
        }
        for code in [-1, 128, 255] {
            assert_eq!(candidate(&[], "file", code), None);
        }
        let mut cmd = super::super::tests::command(
            "merge-file",
            &["git", "merge-file", "file", "base", "theirs"],
        );
        cmd.worktree = Some(root);
        cmd.trace_derived = true;
        assert_eq!(written_path(&cmd, |_| true), None);
    }
}
