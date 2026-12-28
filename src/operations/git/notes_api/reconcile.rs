//! An explicit refresh never promotes a cache entry to primary authority.
use super::{AuthorshipLog, Config, GitAiError, NotesBackendKind, Repository};
use crate::clients::git_cli::exec_git;
use crate::model::authorship_log::metadata_key;
use crate::model::authorship_log_serialization::AUTHORSHIP_LOG_VERSION;
use crate::model::git_oid::is_non_zero_oid;
use crate::model::repository::notes_db::NotesDatabase;
use crate::operations::authorship::diff_base::empty_tree_for;
use crate::operations::git::refs::AI_AUTHORSHIP_FULL_REF;
use crate::operations::git::repository::{
    discover_repository_in_path_no_git_exec, discover_repository_policy_location_no_git_exec,
    load_repository_policy_context_no_git_exec,
};
use std::io;

const MAX_NOTE_BYTES: usize = 8 * 1024 * 1024;

fn invalid(message: &'static str) -> GitAiError {
    io::Error::new(io::ErrorKind::InvalidData, message).into()
}

pub(crate) fn reconcile_ref_cache(oid: &str) -> Result<bool, GitAiError> {
    if !is_non_zero_oid(oid) {
        return Err(invalid("expected a full commit ID"));
    }
    let config = Config::fresh();
    if config.notes_backend_kind() != NotesBackendKind::Sqlite {
        return Err(invalid("reconciliation requires the SQLite backend"));
    }
    let cwd = std::env::current_dir()?;
    let location = discover_repository_policy_location_no_git_exec(&cwd)?;
    if !load_repository_policy_context_no_git_exec(&location)?.is_collection_allowed(&config) {
        return Err(invalid("repository is outside collection policy"));
    }
    let repo = discover_repository_in_path_no_git_exec(&cwd)?;
    if repo.canonical_workdir() != location.repository_root()
        || !repo.is_collection_allowed(&config)
    {
        return Err(invalid("repository is outside collection policy"));
    }
    let tip = notes_tip(&repo)?;
    if tip.len() != oid.len() || git(&repo, &["cat-file", "-t", oid])? != b"commit\n" {
        return Err(invalid("expected a commit in this repository"));
    }
    let mut db = NotesDatabase::open_primary_for_reconciliation()?;
    let previous = db.get_note(oid)?;
    let note = read_at(&repo, &tip, oid)?;
    let refreshed = Config::fresh();
    if notes_tip(&repo)? != tip
        || refreshed.notes_backend_kind() != NotesBackendKind::Sqlite
        || !repo.is_collection_allowed(&refreshed)
    {
        return Err(invalid("notes ref or repository policy changed"));
    }
    db.reconcile_ref_note(repo.common_dir(), oid, previous.as_deref(), note.as_deref())
}

fn git(repo: &Repository, args: &[&str]) -> Result<Vec<u8>, GitAiError> {
    let mut command = repo.global_args_for_exec();
    command.push("--no-replace-objects".to_owned());
    command.extend(args.iter().map(|s| s.to_string()));
    Ok(exec_git(&command)?.stdout)
}

fn notes_tip(repo: &Repository) -> Result<String, GitAiError> {
    let spec = format!("{AI_AUTHORSHIP_FULL_REF}^{{commit}}");
    let value = String::from_utf8(git(repo, &["rev-parse", "--verify", &spec])?)?;
    let oid = value.trim();
    if !is_non_zero_oid(oid) {
        return Err(invalid("invalid notes tip"));
    }
    Ok(oid.to_owned())
}

fn read_at(repo: &Repository, tip: &str, oid: &str) -> Result<Option<String>, GitAiError> {
    // Native notes accept either hex case. Unlike ls-tree, diff-tree supports
    // icase pathspecs, so compare the pinned tree to the empty tree only at
    // the possible fanout paths. Multiple matches cannot prove provenance.
    const MAGIC: &str = ":(top,icase,literal)";
    let mut names = Vec::new();
    let mut prefix = String::new();
    for start in (0..oid.len()).step_by(2) {
        names.push(format!("{MAGIC}{prefix}{}", &oid[start..]));
        prefix.push_str(&oid[start..start + 2]);
        prefix.push('/');
    }
    let mut args = vec![
        "--no-literal-pathspecs",
        "diff-tree",
        "--no-renames",
        "--no-abbrev",
        "--no-relative",
        "--raw",
        "-r",
        "-z",
        empty_tree_for(oid),
        tip,
        "--",
    ];
    args.extend(names.iter().map(String::as_str));
    let output = git(repo, &args)?;
    if output.is_empty() {
        return Ok(None);
    }
    let bad = || invalid("ambiguous or invalid native note");
    let raw = std::str::from_utf8(&output).map_err(|_| bad())?;
    let (header, path) = raw
        .strip_suffix('\0')
        .and_then(|r| r.split_once('\0'))
        .ok_or_else(bad)?;
    let parts: Vec<_> = header.split_ascii_whitespace().collect();
    let [":000000", "100644", _, blob, "A"] = parts.as_slice() else {
        return Err(bad());
    };
    if !names
        .iter()
        .any(|candidate| candidate[MAGIC.len()..].eq_ignore_ascii_case(path))
        || !is_non_zero_oid(blob)
        || blob.len() != oid.len()
    {
        return Err(bad());
    }
    let size = git(repo, &["cat-file", "-s", blob])?;
    if !std::str::from_utf8(&size)
        .map_err(|_| bad())?
        .trim()
        .parse::<usize>()
        .is_ok_and(|n| n <= MAX_NOTE_BYTES)
    {
        return Err(bad());
    }
    let text = String::from_utf8(git(repo, &["cat-file", "blob", blob])?).map_err(|_| bad())?;
    let log = AuthorshipLog::deserialize_from_string(&text).map_err(|_| bad())?;
    if log.metadata.base_commit_sha != oid || log.metadata.schema_version != AUTHORSHIP_LOG_VERSION
    {
        return Err(bad());
    }
    // The compatibility reader tolerates orphan paths and empty range
    // tokens. Reconciliation must never treat dropped text as deletion.
    let canonical = log.serialize_to_string().map_err(|_| bad())?;
    if !canonical
        .lines()
        .take_while(|s| *s != "---")
        .eq(text.lines().take_while(|s| *s != "---"))
    {
        return Err(bad());
    }
    for file in &log.attestations {
        if file
            .file_path
            .split('/')
            .any(|part| matches!(part, "" | "." | ".."))
            || file.file_path.contains(['\0', '\r', '\n'])
            || file.entries.is_empty()
        {
            return Err(bad());
        }
        for entry in &file.entries {
            let key = metadata_key(&entry.hash);
            if !(log.metadata.prompts.contains_key(key)
                || log.metadata.sessions.contains_key(key)
                || log.metadata.humans.contains_key(&entry.hash))
                || entry.line_ranges.is_empty()
                || entry.line_ranges.iter().any(|range| {
                    let (first, last) = range.inclusive_bounds();
                    first == 0 || last < first
                })
            {
                return Err(bad());
            }
        }
    }
    Ok(Some(text))
}
