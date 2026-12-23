use super::*;

#[cfg(windows)]
#[test]
fn test_is_git_process_name() {
    assert!(is_git_process_name("git"));
    assert!(is_git_process_name("git.exe"));
    assert!(is_git_process_name(r"C:\Program Files\Git\cmd\git.exe"));
    assert!(!is_git_process_name("git-ai.exe"));
    assert!(!is_git_process_name("powershell.exe"));
}

#[cfg(windows)]
#[test]
fn test_should_block_git_extension_upgrade() {
    assert!(should_block_git_extension_upgrade(Some("git.exe"), false));
    assert!(should_block_git_extension_upgrade(
        Some(r"C:\Program Files\Git\cmd\git.exe"),
        false
    ));
    assert!(!should_block_git_extension_upgrade(Some("git.exe"), true));
    assert!(!should_block_git_extension_upgrade(
        Some("powershell.exe"),
        false
    ));
    assert!(!should_block_git_extension_upgrade(None, false));
}
