use super::command_policy::{is_builtin_command, is_repo_admin_command, is_transport_command};
use super::*;

#[test]
fn read_only_commands_detected() {
    assert!(is_definitely_read_only_command("check-ignore"));
    assert!(is_definitely_read_only_command("rev-parse"));
    assert!(is_definitely_read_only_command("status"));
    assert!(is_definitely_read_only_command("diff"));
    assert!(is_definitely_read_only_command("log"));
    assert!(is_definitely_read_only_command("cat-file"));
    assert!(is_definitely_read_only_command("ls-files"));
}

#[test]
fn mutating_commands_not_read_only() {
    assert!(!is_definitely_read_only_command("commit"));
    assert!(!is_definitely_read_only_command("push"));
    assert!(!is_definitely_read_only_command("pull"));
    assert!(!is_definitely_read_only_command("rebase"));
    assert!(!is_definitely_read_only_command("merge"));
    assert!(!is_definitely_read_only_command("checkout"));
    assert!(!is_definitely_read_only_command("stash"));
    assert!(!is_definitely_read_only_command("reset"));
    assert!(!is_definitely_read_only_command("fetch"));
}

#[test]
fn unknown_commands_not_read_only() {
    assert!(!is_definitely_read_only_command("my-custom-alias"));
    assert!(!is_definitely_read_only_command(""));
}

#[test]
fn canonical_policy_preserves_cross_consumer_categories() {
    for command in ["clone", "fetch", "pull", "push", "remote", "ls-remote"] {
        assert!(
            is_transport_command(command),
            "{command} should be transport"
        );
    }
    for command in [
        "config",
        "credential",
        "gc",
        "maintenance",
        "fsck",
        "prune",
        "pack-refs",
        "reflog",
        "worktree",
    ] {
        assert!(
            is_repo_admin_command(command),
            "{command} should be repository-admin"
        );
    }

    assert!(is_builtin_command("commit"));
    assert!(!is_builtin_command("ls-remote"));
    assert!(!is_builtin_command("daemon_preconnect"));
}

#[test]
fn stash_list_is_read_only_invocation() {
    assert!(is_definitely_read_only_git_invocation(
        "stash",
        &["list".to_string()]
    ));
}

#[test]
fn stash_show_is_read_only_invocation() {
    assert!(is_definitely_read_only_git_invocation(
        "stash",
        &["show".to_string()]
    ));
}

#[test]
fn stash_mutating_subcommands_are_not_read_only() {
    for subcommand in ["pop", "apply", "drop", "branch", "push", "save"] {
        assert!(!is_definitely_read_only_git_invocation(
            "stash",
            &[subcommand.to_string()]
        ));
    }
    // stash with no subcommand defaults to stash push (mutating)
    assert!(!is_definitely_read_only_git_invocation("stash", &[]));
}

#[test]
fn worktree_list_is_read_only_invocation() {
    assert!(is_definitely_read_only_git_invocation(
        "worktree",
        &["list".to_string()]
    ));
}

#[test]
fn worktree_mutating_subcommands_are_not_read_only() {
    for subcommand in ["add", "remove", "move", "lock", "unlock", "prune"] {
        assert!(!is_definitely_read_only_git_invocation(
            "worktree",
            &[subcommand.to_string()]
        ));
    }
    assert!(!is_definitely_read_only_git_invocation("worktree", &[]));
}

#[test]
fn notes_read_only_subcommands_are_read_only_invocations() {
    assert!(is_definitely_read_only_git_invocation(
        "notes",
        &["show".to_string()]
    ));
    assert!(is_definitely_read_only_git_invocation(
        "notes",
        &["list".to_string()]
    ));
    assert!(is_definitely_read_only_git_invocation(
        "notes",
        &["get-ref".to_string()]
    ));
}

#[test]
fn notes_mutating_subcommands_are_not_read_only_invocations() {
    for subcommand in &["add", "append", "copy", "edit", "merge", "prune", "remove"] {
        assert!(
            !is_definitely_read_only_git_invocation("notes", &[subcommand.to_string()]),
            "git notes {subcommand:?} should not be read-only"
        );
    }
    // Bare `git notes` (no subcommand) is not read-only either.
    assert!(!is_definitely_read_only_git_invocation("notes", &[]));
}

#[test]
fn standard_read_only_commands_are_read_only_invocations_regardless_of_args() {
    for cmd in &[
        "status",
        "diff",
        "show",
        "log",
        "cat-file",
        "rev-parse",
        "for-each-ref",
        "blame",
        "grep",
        "ls-files",
        "ls-tree",
    ] {
        assert!(
            is_definitely_read_only_git_invocation(cmd, &[]),
            "{cmd} should be read-only with no args"
        );
        assert!(
            is_definitely_read_only_git_invocation(
                cmd,
                &["anything".to_string(), "--flag".to_string()]
            ),
            "{cmd} should be read-only regardless of args"
        );
    }
}

#[test]
fn mutating_commands_are_not_read_only_invocations() {
    for cmd in &[
        "checkout",
        "cherry-pick",
        "clone",
        "commit",
        "fetch",
        "history",
        "init",
        "merge",
        "pull",
        "push",
        "rebase",
        "reset",
        "revert",
        "switch",
        "update-ref",
    ] {
        assert!(
            !is_definitely_read_only_git_invocation(cmd, &[]),
            "{cmd} should not be read-only"
        );
    }

    for (cmd, args) in [
        ("branch", vec!["feature"]),
        ("remote", vec!["add", "origin", "/tmp/repo.git"]),
        ("stash", vec!["push"]),
        ("tag", vec!["v1"]),
        ("worktree", vec!["add", "../wt"]),
    ] {
        let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            !is_definitely_read_only_git_invocation(cmd, &args),
            "git {cmd} {args:?} should not be read-only"
        );
    }
}

#[test]
fn mutating_trace_commands_are_centrally_classified() {
    for cmd in &[
        "branch",
        "checkout",
        "cherry-pick",
        "clone",
        "commit",
        "fetch",
        "history",
        "init",
        "merge",
        "pull",
        "push",
        "rebase",
        "remote",
        "reset",
        "revert",
        "stash",
        "switch",
        "tag",
        "update-ref",
        "worktree",
    ] {
        assert!(
            may_mutate_repo_state_command(cmd),
            "{cmd} should be treated as a potentially mutating trace root"
        );
    }

    for cmd in &["status", "diff", "show", "log", "cat-file", "rev-parse"] {
        assert!(
            !may_mutate_repo_state_command(cmd),
            "{cmd} should not be treated as mutating"
        );
    }
}

#[test]
fn clone_and_init_mutate_but_do_not_join_existing_family_sequencer() {
    for cmd in ["clone", "init"] {
        assert!(
            may_mutate_repo_state_command(cmd),
            "{cmd} should still be treated as mutating"
        );
        assert!(
            !participates_in_family_sequencer_command(cmd),
            "{cmd} should not be sequenced under an existing repo family"
        );
    }

    for cmd in [
        "commit",
        "history",
        "rebase",
        "reset",
        "stash",
        "update-ref",
    ] {
        assert!(
            participates_in_family_sequencer_command(cmd),
            "{cmd} should be sequenced inside its repo family"
        );
    }
}

#[test]
fn branch_invocation_classification_distinguishes_read_only_queries_from_ref_updates() {
    for args in [
        vec![],
        vec!["--show-current"],
        vec!["--list"],
        vec!["-l"],
        vec!["--contains", "HEAD"],
        vec!["--merged", "main"],
        vec!["--points-at", "HEAD"],
        vec!["--format=%(refname:short)"],
        vec!["--color"],
        vec!["--column"],
        vec!["-vv"],
    ] {
        let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            is_definitely_read_only_git_invocation("branch", &args),
            "git branch {args:?} should be classified as read-only"
        );
        assert!(
            !git_invocation_may_mutate_repo_state("branch", &args),
            "git branch {args:?} should not hold checkpoint sequencing"
        );
    }

    for args in [
        vec!["feature"],
        vec!["-d", "feature"],
        vec!["-D", "feature"],
        vec!["-m", "old", "new"],
        vec!["-M", "old", "new"],
        vec!["-c", "old", "new"],
        vec!["-C", "old", "new"],
        vec!["--set-upstream-to", "origin/main"],
        vec!["--unset-upstream"],
    ] {
        let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            git_invocation_may_mutate_repo_state("branch", &args),
            "git branch {args:?} should be classified as mutating"
        );
        assert!(
            git_invocation_participates_in_family_sequencer("branch", &args),
            "git branch {args:?} should be ordered in the family sequencer"
        );
    }
}

#[test]
fn remote_and_tag_invocation_classification_distinguishes_queries_from_mutations() {
    for (command, args) in [
        ("remote", vec![]),
        ("remote", vec!["-v"]),
        ("remote", vec!["show", "origin"]),
        ("remote", vec!["get-url", "origin"]),
        ("tag", vec![]),
        ("tag", vec!["--list"]),
        ("tag", vec!["-l", "v*"]),
        ("tag", vec!["--points-at", "HEAD"]),
        ("tag", vec!["--contains", "HEAD"]),
        ("tag", vec!["--color"]),
        ("tag", vec!["--column"]),
    ] {
        let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            is_definitely_read_only_git_invocation(command, &args),
            "git {command} {args:?} should be classified as read-only"
        );
        assert!(
            !git_invocation_may_mutate_repo_state(command, &args),
            "git {command} {args:?} should not be classified as mutating"
        );
    }

    for (command, args) in [
        ("remote", vec!["add", "origin", "/tmp/repo.git"]),
        ("remote", vec!["remove", "origin"]),
        ("remote", vec!["rename", "origin", "upstream"]),
        ("remote", vec!["set-url", "origin", "/tmp/repo.git"]),
        ("remote", vec!["prune", "origin"]),
        ("tag", vec!["v1"]),
        ("tag", vec!["-a", "v1", "-m", "release"]),
        ("tag", vec!["-d", "v1"]),
        ("tag", vec!["--delete", "v1"]),
        ("tag", vec!["-f", "v1"]),
    ] {
        let args = args.into_iter().map(str::to_string).collect::<Vec<_>>();
        assert!(
            git_invocation_may_mutate_repo_state(command, &args),
            "git {command} {args:?} should be classified as mutating"
        );
        assert!(
            git_invocation_participates_in_family_sequencer(command, &args),
            "git {command} {args:?} should be ordered in the family sequencer"
        );
    }
}

#[test]
fn only_plain_config_get_and_reflog_show_are_read_only() {
    let args = |args: &[&str]| args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>();
    for (command, command_args) in [
        ("config", args(&["--get", "user.name"])),
        ("config", args(&["--get", "branch.feature/topic.merge"])),
        ("reflog", args(&["show"])),
    ] {
        assert!(
            is_definitely_read_only_git_invocation(command, &command_args),
            "git {command} {command_args:?} should be read-only"
        );
    }

    for (command, command_args) in [
        // Writes.
        ("config", args(&["user.name", "Someone"])),
        ("config", args(&["set", "user.name", "Someone"])),
        ("config", args(&["unset", "user.name"])),
        ("config", args(&["--add", "user.name", "Someone"])),
        ("config", args(&["--replace-all", "user.name", "Someone"])),
        ("config", args(&["--unset", "user.name"])),
        ("config", args(&["--unset-all", "user.name"])),
        ("config", args(&["--rename-section", "user", "person"])),
        ("config", args(&["--remove-section", "user"])),
        ("config", args(&["--edit"])),
        ("reflog", args(&["expire", "--all"])),
        ("reflog", args(&["delete", "HEAD@{0}"])),
        ("reflog", args(&["drop", "--all"])),
        // `show` takes log options, and `--output` writes a file.
        ("reflog", args(&["show", "--output=reflog.txt"])),
        // Not the plain form, so it stays in the queue.
        ("config", args(&["--get"])),
        ("config", args(&["--get", ""])),
        ("config", args(&["--get", "--unset"])),
        ("config", args(&["--get", "user.name", "Someone"])),
        ("config", args(&["--global", "--get", "user.name"])),
        ("config", args(&["user.name", "--get"])),
        ("reflog", args(&["HEAD"])),
        // A `cmd_name` frame carries no arguments, so a bare name proves nothing.
        ("config", args(&[])),
        ("reflog", args(&[])),
    ] {
        assert!(
            !is_definitely_read_only_git_invocation(command, &command_args),
            "git {command} {command_args:?} should stay in the queue"
        );
    }
}
