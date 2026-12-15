/// The stash named by the arguments of `git stash apply`, `pop`, `drop` or
/// `branch`, defaulting to the newest like Git does. `None` means that the
/// arguments are not understood, so the caller must not assume any stash.
pub(super) fn stash_target_spec(stash_args: &[String]) -> Option<&str> {
    let (kind, args) = stash_args.split_first()?;
    let flags: &[&str] = match kind.as_str() {
        "apply" | "pop" => &["-q", "--quiet", "--no-quiet", "--index", "--no-index"],
        "drop" => &["-q", "--quiet", "--no-quiet"],
        "branch" => &[],
        _ => return None,
    };

    let mut positionals = Vec::new();
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        if arg == "--" {
            positionals.extend(args);
            break;
        }
        if !arg.starts_with('-') {
            positionals.push(arg);
        } else if kind == "apply" && is_conflict_label_option(arg) {
            if !arg.contains('=') {
                args.next()?;
            }
        } else if !flags.contains(&arg) {
            return None;
        }
    }

    let selectors = if kind == "branch" {
        positionals.get(1..)?
    } else {
        &positionals
    };
    match selectors {
        [] => Some("stash@{0}"),
        [selector] => Some(selector),
        _ => None,
    }
}

fn is_conflict_label_option(arg: &str) -> bool {
    let name = arg.split_once('=').map_or(arg, |(name, _)| name);
    matches!(name, "--label-ours" | "--label-theirs" | "--label-base")
}

/// The stash list position of `stash`, `refs/stash`, `stash@{N}` or plain `N`.
/// A full commit ID made only of digits overflows `usize`, so it has no index.
pub(super) fn stash_target_index(target: &str) -> Option<usize> {
    if matches!(target, "stash" | "refs/stash") {
        return Some(0);
    }
    let index = target
        .strip_prefix("stash@{")
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or(target);
    // `parse` alone would also accept a leading `+`, which Git reads as a date.
    index
        .bytes()
        .all(|byte| byte.is_ascii_digit())
        .then(|| index.parse().ok())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(args: &str) -> Option<String> {
        let args: Vec<String> = args.split(' ').map(str::to_string).collect();
        stash_target_spec(&args).map(str::to_string)
    }

    #[test]
    fn flags_do_not_hide_the_stash_selector() {
        for (args, expected) in [
            ("pop", "stash@{0}"),
            ("pop --index", "stash@{0}"),
            ("pop -q 1", "1"),
            ("pop 1 --quiet --index", "1"),
            ("apply --no-index --no-quiet stash@{1}", "stash@{1}"),
            ("apply -q -- 1", "1"),
            ("apply --label-ours mine 1", "1"),
            ("apply 1 --label-theirs=theirs --label-base=base", "1"),
            ("drop 1 -q", "1"),
            ("branch topic", "stash@{0}"),
            ("branch topic 1", "1"),
            ("branch -- topic 1", "1"),
        ] {
            assert_eq!(spec(args).as_deref(), Some(expected), "{args}");
        }
    }

    #[test]
    fn unreadable_arguments_name_no_stash() {
        for args in [
            "pop --unknown",
            "pop --unknown 1",
            "pop 1 2",
            "pop --label-ours mine",
            "apply --label-ours",
            "drop --index",
            "branch",
            "branch -q topic 1",
            "push",
            "list",
        ] {
            assert_eq!(spec(args), None, "{args}");
        }
    }

    #[test]
    fn numeric_selector_is_a_stash_index() {
        for (target, expected) in [
            ("stash", Some(0)),
            ("refs/stash", Some(0)),
            ("stash@{1}", Some(1)),
            ("1", Some(1)),
            ("01", Some(1)),
            ("", None),
            ("+1", None),
            ("stash@{+1}", None),
            ("stash@{yesterday}", None),
            ("1111111111111111111111111111111111111111", None),
        ] {
            assert_eq!(stash_target_index(target), expected, "{target}");
        }
    }
}
