use super::command_capture::run_command_capture;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

pub(super) const MIN_GIT_VERSION: GitVersion = GitVersion {
    major: 2,
    minor: 22,
    patch: 0,
};
pub(super) const MIN_GIT_VERSION_DISPLAY: &str = "2.22.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct GitVersion {
    pub(super) major: u32,
    pub(super) minor: u32,
    pub(super) patch: u32,
}

impl std::fmt::Display for GitVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

pub(super) fn append_git_version_check(out: &mut String, label: &str, version_output: &str) {
    match parse_git_version(version_output) {
        Some(version) if version >= MIN_GIT_VERSION => {
            let _ = writeln!(
                out,
                "{}: version meets or exceeds minimum version of {}",
                label, MIN_GIT_VERSION_DISPLAY
            );
        }
        Some(version) => {
            let _ = writeln!(
                out,
                "{}: ERROR: detected Git version {} is below minimum version {}",
                label, version, MIN_GIT_VERSION_DISPLAY
            );
        }
        None => {
            let _ = writeln!(
                out,
                "{}: <error: could not parse Git version from '{}'; minimum version is {}>",
                label, version_output, MIN_GIT_VERSION_DISPLAY
            );
        }
    }
}

pub(super) fn parse_git_version(output: &str) -> Option<GitVersion> {
    output.split_whitespace().find_map(parse_git_version_token)
}

fn parse_git_version_token(token: &str) -> Option<GitVersion> {
    let token = token.trim_start_matches('v');
    let mut parts = token.split('.');
    let major = parse_leading_u32(parts.next()?)?;
    let minor = parse_leading_u32(parts.next()?)?;
    let patch = parts.next().map(parse_leading_u32).unwrap_or(Some(0))?;

    Some(GitVersion {
        major,
        minor,
        patch,
    })
}

fn parse_leading_u32(value: &str) -> Option<u32> {
    let digits = value
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>();
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

pub(super) struct ShellGitLookup {
    pub(super) command: String,
    pub(super) path: Result<String, String>,
}

pub(super) fn collect_shell_git_lookup() -> ShellGitLookup {
    #[cfg(windows)]
    {
        collect_windows_shell_git_lookup()
    }

    #[cfg(not(windows))]
    {
        collect_unix_shell_git_lookup()
    }
}

#[cfg(not(windows))]
fn collect_unix_shell_git_lookup() -> ShellGitLookup {
    let shell = env::var("SHELL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "sh".to_string());
    let command = format!("{} -lc 'which git'", shell);
    let path = run_command_capture(&shell, &["-lc", "which git"])
        .and_then(|output| select_lookup_path(&output));

    ShellGitLookup { command, path }
}

#[cfg(windows)]
fn collect_windows_shell_git_lookup() -> ShellGitLookup {
    let comspec = env::var("ComSpec")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "cmd.exe".to_string());
    let command = format!("{} /C where git", comspec);
    let path = run_command_capture(&comspec, &["/C", "where git"])
        .and_then(|output| select_lookup_path(&output));

    ShellGitLookup { command, path }
}

pub(super) fn select_lookup_path(output: &str) -> Result<String, String> {
    let mut first_non_empty = None;

    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        if first_non_empty.is_none() {
            first_non_empty = Some(trimmed.to_string());
        }

        if Path::new(trimmed).exists() {
            return Ok(trimmed.to_string());
        }
    }

    first_non_empty.ok_or_else(|| "empty output".to_string())
}

pub(super) fn realpath_for_display(path: &str) -> String {
    fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|e| format!("<error: {}>", e))
}
