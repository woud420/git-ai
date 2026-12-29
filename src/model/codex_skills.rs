//! Interpret recorded skill manifests without accessing the filesystem.
use serde_json::Value;
use std::collections::BTreeMap;

pub(crate) fn bounds(start: Option<i64>, end: Option<i64>) -> Option<(i64, i64)> {
    let (start, end) = (start?, end?);
    (0 < start && start <= end).then_some((start, end))
}

pub(crate) fn compare(
    observation: Option<(i64, i64)>,
    edit: Option<(i64, i64)>,
) -> Option<std::cmp::Ordering> {
    use std::cmp::Ordering::*;
    match (observation, edit) {
        (Some((_, end)), Some((start, _))) if end < start => Some(Less),
        (Some((start, _)), Some((_, end))) if end < start => Some(Greater),
        _ => None,
    }
}

// The historical catalog preserves the advertised name even after a skill moves or is removed.
pub(crate) fn catalog(payload: &Value, mut record: impl FnMut(String, String)) {
    if payload["type"] != "message" || payload["role"] != "developer" {
        return;
    }
    for block in payload["content"].as_array().into_iter().flatten() {
        if block["type"] != "input_text" {
            continue;
        }
        let Some((_, catalog)) = block["text"]
            .as_str()
            .and_then(|s| s.split_once("<skills_instructions>"))
        else {
            continue;
        };
        let Some((catalog, _)) = catalog.split_once("</skills_instructions>") else {
            continue;
        };
        let mut roots = BTreeMap::new();
        let mut section = "";
        for line in catalog.lines() {
            if line.starts_with('#') {
                section = line;
                continue;
            }
            if section == "### Skill roots"
                && let Some((key, root)) = line
                    .strip_prefix("- `")
                    .and_then(|s| s.strip_suffix('`'))
                    .and_then(|s| s.split_once("` = `"))
            {
                roots.insert(key, root);
            }
            if section != "### Available skills" {
                continue;
            }
            let Some((entry, path)) = line
                .strip_prefix("- ")
                .and_then(|s| s.strip_suffix(')'))
                .and_then(|s| s.rsplit_once(" (file: "))
            else {
                continue;
            };
            // Compact Codex catalogs omit descriptions ("- alpha: (file: ...)").
            let Some(name) = entry
                .split_once(": ")
                .map(|(name, _)| name)
                .or_else(|| entry.strip_suffix(':'))
            else {
                continue;
            };
            if name.is_empty() || !path.ends_with("/SKILL.md") {
                continue;
            }
            let path = if path.starts_with('/') {
                path.to_owned()
            } else if let Some((key, rest)) = path.split_once('/')
                && let Some(root) = roots.get(key)
            {
                format!("{root}/{rest}")
            } else {
                continue;
            };
            record(path, name.into());
        }
    }
}

pub(crate) fn command(payload: &Value, mut record: impl FnMut(String)) {
    let item = &payload["item"];
    if item["status"] != "completed"
        || item
            .get("exit_code")
            .or_else(|| item.get("exitCode"))
            .and_then(Value::as_i64)
            != Some(0)
    {
        return;
    }
    let Some(command) = item["command"].as_array() else {
        return;
    };
    let [shell, flag, script] = command.as_slice() else {
        return;
    };
    if !matches!(
        shell.as_str().and_then(|s| s.rsplit('/').next()),
        Some("bash" | "zsh" | "sh")
    ) || !matches!(flag.as_str(), Some("-c" | "-lc"))
    {
        return;
    }
    let Some(script) = script.as_str().filter(|s| s.contains("/SKILL.md")) else {
        return;
    };
    // Restrict the shell grammar before splitting quotes. Expansions, redirects and pipelines
    // could make an apparent filename refer to something the command never read.
    if !script
        .chars()
        .all(|c| c.is_alphanumeric() || "._/'\"+- \t".contains(c))
    {
        return;
    }
    let Some(words) = shlex::split(script) else {
        return;
    };
    let Some((program, files)) = words.split_first() else {
        return;
    };
    if !matches!(program.as_str(), "cat" | "/bin/cat") {
        return;
    }
    let mut paths = Vec::new();
    for file in files {
        let path = if file.starts_with('/') {
            file.clone()
        } else {
            // Codex records the actual command cwd as a file URL. Never
            // substitute the current checkout or follow a live symlink.
            if file.starts_with('-') || file.split('/').any(|part| part == "..") {
                return;
            }
            let Some(cwd) = item["cwd"]
                .as_str()
                .and_then(|s| url::Url::parse(s).ok())
                .filter(|url| {
                    url.scheme() == "file"
                        && url.host().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none()
                })
            else {
                return;
            };
            // Use the recorded POSIX path even when replayed on another OS.
            let base = crate::hex::percent_decode(cwd.path());
            format!(
                "{}/{}",
                base.trim_end_matches('/'),
                file.trim_start_matches("./")
            )
        };
        if path.ends_with("/SKILL.md") {
            paths.push(path);
        }
    }
    paths.into_iter().for_each(&mut record);
}
