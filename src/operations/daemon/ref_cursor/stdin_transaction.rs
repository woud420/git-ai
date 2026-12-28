use super::*;

// A token consumed as a message cannot also be an option. A successful
// --batch-updates does not identify the accepted subset in trace2.
pub(super) fn reason(args: &[String]) -> Option<&str> {
    let mut iter = args.iter().map(String::as_str);
    let mut reason = "";
    while let Some(arg) = iter.next() {
        match arg {
            "update-ref" | "--stdin" | "-z" | "--create-reflog" | "--no-deref"
            | "--no-batch-updates" => (),
            "-m" | "--message" => reason = iter.next()?,
            // Git accepts abbreviations of --batch-updates. Decline any
            // option whose effect on the transaction we cannot establish.
            _ => {
                reason = arg
                    .strip_prefix("-m")
                    .or_else(|| arg.strip_prefix("--message="))?
            }
        }
    }
    Some(reason)
}

// Stdin is invisible in trace2. A symbolic update can produce the same pair
// of HEAD and branch rows as publication of a new commit. In particular a
// pre-existing branch at the destination is a competing explanation.
struct StdinBoundary<'a> {
    reason: &'a str,
    window: ReflogTimestampWindow,
    offsets: &'a HashMap<String, u64>,
    tips: HashMap<&'a str, Option<&'a str>>,
}

impl<'a> StdinBoundary<'a> {
    fn new(cmd: &'a NormalizedCommand, reason: &'a str, refs: &'a HashMap<String, String>) -> Self {
        let mut tips = HashMap::new();
        for (name, oid) in refs {
            if name != "HEAD" {
                tips.entry(oid.as_str())
                    .and_modify(|unique| *unique = None)
                    .or_insert(Some(name.as_str()));
            }
        }
        Self {
            reason,
            window: reflog_timestamp_window(cmd),
            offsets: &cmd.reflog_start_offsets,
            tips,
        }
    }

    fn adjacent(&self, entry: &CursorEntry) -> bool {
        entry.message == self.reason
            && entry
                .timestamp_secs
                .is_some_and(|t| self.window.contains(t))
            && self
                .offsets
                .get(&entry.key)
                .is_some_and(|offset| *offset == entry.start_offset || *offset == entry.end_offset)
    }

    fn ambiguous_target(&self, branch: &CursorEntry) -> bool {
        self.tips
            .get(branch.new.as_str())
            .is_some_and(|owner| *owner != Some(branch.reference.as_str()))
    }
}

// All inputs are already in memory. Never infer a target from the current
// worktree or resolve a ref to fill a missing transaction field.
pub(super) fn select(
    cmd: &NormalizedCommand,
    reason: &str,
    refs: &HashMap<String, String>,
    head: Option<CursorEntry>,
    mut changes: Vec<CursorEntry>,
) -> Vec<CursorEntry> {
    if cmd.worktree.is_none() {
        return changes;
    }
    let boundary = StdinBoundary::new(cmd, reason, refs);
    changes.retain(|entry| boundary.adjacent(entry) && !boundary.ambiguous_target(entry));
    if let Some(head) = head {
        let mirrors = changes
            .iter()
            .filter(|entry| {
                entry.reference.starts_with("refs/heads/")
                    && entry.old == head.old
                    && entry.new == head.new
                    && entry.timestamp_secs == head.timestamp_secs
            })
            .count();
        // Unpaired HEAD rows include detached or symbolic switches and
        // fabricated history. More than one mirror has no unique owner.
        if mirrors > 1 || (mirrors == 1 && !boundary.adjacent(&head)) {
            return Vec::new();
        }
        if mirrors == 1 {
            changes.insert(0, head);
        }
    }
    changes
}
