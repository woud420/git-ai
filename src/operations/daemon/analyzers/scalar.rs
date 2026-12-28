//! Scalar starts a Git init, fetch and checkout inside one successful
//! enlistment. The root reports its checkout after init. Its other verbs,
//! including maintenance prefetch, do not establish a clone boundary.
use crate::model::domain::NormalizedCommand;
use std::path::Path;

pub(crate) fn source(cmd: &NormalizedCommand) -> Option<&str> {
    let [executable, verb, flags @ .., url, destination] = cmd.raw_argv.as_slice() else {
        return None;
    };
    let name = executable.rsplit(['/', '\\']).next()?;
    if !(name.eq_ignore_ascii_case("scalar") || name.eq_ignore_ascii_case("scalar.exe"))
        || verb != "clone"
        || !cmd.trace_derived
        || cmd.exit_code != 0
        || url.is_empty()
        || url.starts_with('-')
    {
        return None;
    }
    let mut src = true;
    for flag in flags {
        match flag.as_str() {
            "--src" => src = true,
            "--no-src" => src = false,
            "--no-maintenance" | "--maintenance" | "--full-clone" | "--single-branch" => (),
            _ => return None,
        }
    }
    let mut expected = Path::new(destination).to_owned();
    if !expected.is_absolute() {
        return None;
    }
    if src {
        expected.push("src");
    }
    if cmd.worktree.as_ref() != Some(&expected) {
        return None;
    }
    let mut children = cmd.observed_child_commands.iter().map(String::as_str);
    for required in ["init", "fetch", "checkout"] {
        if !children.any(|child| child == required) {
            return None;
        }
    }
    Some(url)
}
