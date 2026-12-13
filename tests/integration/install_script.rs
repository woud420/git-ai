//! End-to-end runs of install.sh with a local binary in an isolated home. A
//! second run stands in for `git-ai upgrade`, which re-runs install.sh with
//! the environment the manifest gives (`InstallManifest::install_env`).
#![cfg(unix)]

use crate::install_hooks_comprehensive::git_config_file;
use crate::repos::test_repo::{get_binary_path, real_git_executable};
use git_ai::operations::commands::install_manifest::{FENCE_OPEN, InstallManifest};
use git_ai::operations::daemon::DaemonConfig;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// A home with shell rc files and a Claude Code config dir (which is how
/// install-hooks detects Claude Code).
fn sandbox_home(root: &Path) -> PathBuf {
    let home = root.join("home");
    fs::create_dir_all(home.join(".claude")).unwrap();
    fs::write(home.join(".zshrc"), "export FOO=1\n").unwrap();
    fs::write(home.join(".bashrc"), "export FOO=1\n").unwrap();
    home
}

/// Runs install.sh in a clean environment; `path_dirs` lead PATH.
fn run_install_sh(
    root: &Path,
    home: &Path,
    path_dirs: &[&Path],
    envs: &[(&str, &OsStr)],
) -> String {
    let git_dir = Path::new(real_git_executable()).parent().unwrap();
    let system_dirs = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(Path::new);
    let path = std::env::join_paths(
        path_dirs
            .iter()
            .copied()
            .chain([git_dir])
            .chain(system_dirs),
    )
    .unwrap();

    let mut command = Command::new("bash");
    command
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("install.sh"))
        .env_clear()
        .env("HOME", home)
        .env("PATH", path)
        .env("SHELL", "/bin/bash")
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AI_LOCAL_BINARY", get_binary_path())
        // Keeps install-hooks from restarting a daemon.
        .env("GIT_AI_TEST_DB_PATH", root.join("test-db"))
        .envs(envs.iter().copied());
    // The daemon's socket path falls back to the temp dir when it is long;
    // keep it the same as in this process.
    if let Some(tmpdir) = std::env::var_os("TMPDIR") {
        command.env("TMPDIR", tmpdir);
    }

    let output = command.output().unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "install.sh failed:\n{combined}");
    combined
}

fn read_all(paths: &[&PathBuf]) -> Vec<String> {
    paths
        .iter()
        .map(|path| fs::read_to_string(path).unwrap())
        .collect()
}

/// A dotfiles-managed machine: git-ai installed into `~/.local/bin` (already
/// on PATH), its home moved with `GIT_AI_HOME`, and trace2 set from an
/// included machine-local file. Neither the install nor the upgrade re-run
/// may touch the shell rc files or the global Git config.
#[test]
fn install_sh_with_custom_install_dir_and_home_leaves_dotfiles_alone_across_upgrade() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let home = sandbox_home(root);
    let git_ai_home = root.join("git-ai-home");
    let install_dir = home.join(".local").join("bin");
    let binary = install_dir.join("git-ai");

    // The socket stays under ~/.git-ai even though GIT_AI_HOME moves the rest.
    let target = DaemonConfig::from_home(&home).trace2_event_target();
    let global = home.join(".gitconfig");
    let local = home.join(".gitconfig.local");
    git_config_file(&local, &["trace2.eventTarget", &target]);
    git_config_file(&local, &["trace2.eventNesting", "0"]);
    git_config_file(&global, &["include.path", &local.to_string_lossy()]);
    let dotfiles = [&global, &local, &home.join(".zshrc"), &home.join(".bashrc")];
    let before = read_all(&dotfiles);

    let mut install_env = vec![("GIT_AI_INSTALL_DIR", install_dir.clone().into_os_string())];
    // The daemon also upgrades, and its PATH may lack the install directory.
    for (run, path_dirs) in [("install", &[install_dir.as_path()][..]), ("upgrade", &[])] {
        let envs: Vec<_> = install_env
            .iter()
            .map(|(name, value)| (*name, value.as_os_str()))
            .chain([("GIT_AI_HOME", git_ai_home.as_os_str())])
            .collect();
        let output = run_install_sh(root, &home, path_dirs, &envs);

        assert!(
            fs::symlink_metadata(&binary).unwrap().is_file(),
            "{run}: the binary must be a regular file:\n{output}"
        );
        assert!(
            !home.join(".git-ai").join("bin").exists(),
            "{run}: nothing may be installed to the default directory:\n{output}"
        );
        assert_eq!(
            read_all(&dotfiles),
            before,
            "{run}: install.sh changed a dotfile:\n{output}"
        );
        let manifest: InstallManifest =
            serde_json::from_slice(&fs::read(git_ai_home.join("install-manifest.json")).unwrap())
                .unwrap();
        assert_eq!(manifest.binary_path.as_deref(), binary.to_str());
        assert!(manifest.symlinks.is_empty() && manifest.rc_files.is_empty());
        let hook = format!(
            "{} checkpoint claude",
            fs::canonicalize(&binary).unwrap().display()
        );
        let settings = fs::read_to_string(home.join(".claude").join("settings.json")).unwrap();
        assert!(
            settings.contains(&hook),
            "{run}: Claude Code hook must run {hook}:\n{settings}"
        );

        install_env = manifest.install_env();
    }
}

/// Default layout: rc files get a PATH block only when git-ai is not already
/// on PATH (here through the `~/.local/bin` symlink), and never with
/// `GIT_AI_NO_MODIFY_PATH=1`.
#[test]
fn install_sh_edits_shell_rc_files_only_when_git_ai_is_not_on_path() {
    let no_modify_path = [("GIT_AI_NO_MODIFY_PATH", OsStr::new("1"))];
    for (local_bin_on_path, envs, expect_rc_edit) in [
        (false, &[][..], true),
        (true, &[][..], false),
        (false, &no_modify_path[..], false),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let home = sandbox_home(root);
        let local_bin = home.join(".local").join("bin");
        let path_dirs: &[&Path] = if local_bin_on_path {
            &[&local_bin]
        } else {
            &[]
        };

        let output = run_install_sh(root, &home, path_dirs, envs);

        let zshrc = fs::read_to_string(home.join(".zshrc")).unwrap();
        assert_eq!(
            zshrc.contains(FENCE_OPEN),
            expect_rc_edit,
            "local bin on PATH: {local_bin_on_path}, env: {envs:?}:\n{output}"
        );
        assert_eq!(
            fs::read_link(local_bin.join("git-ai")).unwrap(),
            home.join(".git-ai").join("bin").join("git-ai"),
            "the default layout keeps the ~/.local/bin symlink"
        );
    }
}
