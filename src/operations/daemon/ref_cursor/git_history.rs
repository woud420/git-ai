use super::*;
use crate::operations::git::cli_parser::is_dry_run;

impl RefCursor {
    /// `git history` moves HEAD and every rewritten branch in one ref
    /// transaction, which writes the same reflog message to each row, such
    /// as `reword: updating HEAD~1`. A dry run writes no row.
    pub(super) fn enrich_history(&mut self, cmd: &mut NormalizedCommand) -> Result<(), GitAiError> {
        let args = command_args(cmd);
        let Some(prefix) = history_reflog_prefix(&args) else {
            return Ok(());
        };
        let prefixes = [prefix];
        let mut changes = Vec::new();
        if let Some(entry) =
            self.find_head_entry(cmd.worktree.as_deref(), &prefixes, Default::default())?
        {
            self.consume_entry(&entry)?;
            changes.push(entry_to_ref_change(&entry));
        }
        for reference in self.discover_common_refs()? {
            if !reference.starts_with("refs/heads/") {
                continue;
            }
            if let Some(entry) =
                self.find_common_ref_entry(&reference, Default::default(), &prefixes)?
            {
                self.consume_entry(&entry)?;
                changes.push(entry_to_ref_change(&entry));
            }
        }
        cmd.ref_changes = changes;
        Ok(())
    }
}

/// The subcommand of `git history` arguments, such as `reword`.
pub(crate) fn history_subcommand(args: &[String]) -> Option<&str> {
    args.iter()
        .find(|arg| !arg.starts_with('-'))
        .map(String::as_str)
}

/// The reflog message prefix of a `git history` subcommand that rewrites
/// commits without stopping, or `None` for a dry run or any other form.
fn history_reflog_prefix(args: &[String]) -> Option<&'static str> {
    if is_dry_run(args) {
        return None;
    }
    match history_subcommand(args)? {
        "reword" => Some("reword: updating "),
        "fixup" => Some("fixup: updating "),
        "drop" => Some("drop: dropping "),
        _ => None,
    }
}
