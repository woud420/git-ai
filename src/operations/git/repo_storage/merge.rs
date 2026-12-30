//! Reconcile independent working logs under the family actor's ordering.
//! Only shared paths require comparison. No worktree or Git reads.
mod conflicts;
mod deliveries;

use super::{
    InitialAttributions, PersistedWorkingLog, checkpoint_journal as journal,
    create_directory_durably,
};
use crate::error::GitAiError;
use crate::model::working_log::{
    Checkpoint, CheckpointKind, WorkingLogEntry,
    reconcile::{Observation, ReconcileError, reconcile},
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Error, ErrorKind, Write};
use std::path::Path;

fn invalid(reason: impl Into<String>) -> GitAiError {
    Error::new(
        ErrorKind::InvalidData,
        format!("cannot merge pending attribution: {}", reason.into()),
    )
    .into()
}

#[derive(serde::Serialize)]
struct Input {
    initial: InitialAttributions,
    checkpoints: Vec<Checkpoint>,
}

impl Input {
    fn read(log: &PersistedWorkingLog) -> Result<Self, GitAiError> {
        let initial: InitialAttributions = match fs::read(&log.initial_file) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(err) if err.kind() == ErrorKind::NotFound => InitialAttributions::default(),
            Err(err) => return Err(err.into()),
        };
        for path in initial.files.keys() {
            if !initial.file_blobs.contains_key(path) {
                return Err(invalid(format!("missing INITIAL snapshot for {path}")));
            }
        }
        let checkpoints = journal::read_for_merge_locked(
            &log.checkpoint_journal_location(),
            PersistedWorkingLog::checkpoints_file_size_limit_bytes(),
        )?;
        Ok(Self {
            initial,
            checkpoints,
        })
    }

    fn seeds(&self) -> Vec<WorkingLogEntry> {
        self.initial
            .files
            .iter()
            .map(|(path, lines)| {
                WorkingLogEntry::new(
                    path.clone(),
                    self.initial.file_blobs[path].clone(),
                    vec![],
                    lines.clone(),
                )
            })
            .collect()
    }

    fn histories<'a>(
        &'a self,
        seeds: &'a [WorkingLogEntry],
    ) -> BTreeMap<&'a str, Vec<(&'a WorkingLogEntry, bool)>> {
        let mut files = BTreeMap::<&str, Vec<_>>::new();
        for seed in seeds {
            files.entry(&seed.file).or_default().push((seed, false));
        }
        for cp in &self.checkpoints {
            for entry in &cp.entries {
                files
                    .entry(&entry.file)
                    .or_default()
                    .push((entry, cp.kind == CheckpointKind::Human));
            }
        }
        files
    }
}

fn blob(log: &PersistedWorkingLog, sha: &str) -> Result<String, GitAiError> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid snapshot reference"));
    }
    let content = log.get_file_version(sha)?;
    if journal::sha256_hex(content.as_bytes()) != sha {
        return Err(invalid(format!("corrupt snapshot {sha}")));
    }
    Ok(content)
}

fn observations<'a>(
    history: &[(&'a WorkingLogEntry, bool)],
    contents: &'a HashMap<&str, String>,
) -> Vec<Observation<'a>> {
    history
        .iter()
        .map(|&(entry, boundary)| Observation {
            entry,
            boundary,
            content: &contents[entry.blob_sha.as_str()],
        })
        .collect()
}

#[derive(Default)]
struct Resolution {
    merged: BTreeMap<String, WorkingLogEntry>,
    disputed: conflicts::Disputes,
}

fn reconcile_paths(
    a: &Input,
    b: &Input,
    source: &PersistedWorkingLog,
    target: &PersistedWorkingLog,
) -> Result<Resolution, GitAiError> {
    let seeds_a = a.seeds();
    let seeds_b = b.seeds();
    let left = a.histories(&seeds_a);
    let right = b.histories(&seeds_b);
    let mut paths = Resolution::default();
    for (path, first) in left {
        let Some(second) = right.get(path) else {
            continue;
        };
        // Plain pre-edit checkpoints carry no claim. Keep both observations
        // in journal order without trying to establish an author or chronology.
        if first
            .iter()
            .chain(second)
            .all(|(entry, _)| entry.line_attributions.is_empty() && entry.attributions.is_empty())
        {
            continue;
        }
        // Bound the blob cache to the one history being reconciled.
        let mut contents = HashMap::new();
        for (history, log) in [(&first, source), (second, target)] {
            for (entry, _) in history {
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    contents.entry(entry.blob_sha.as_str())
                {
                    slot.insert(blob(log, &entry.blob_sha)?);
                }
            }
        }
        match reconcile(
            &observations(&first, &contents),
            &observations(second, &contents),
        ) {
            Err(ReconcileError::Invalid(reason)) => {
                return Err(invalid(format!("{path}: {reason}")));
            }
            Err(ReconcileError::Ambiguous(reason)) => {
                paths.disputed.insert(path.to_owned(), reason);
            }
            Ok(entry) if entry.line_attributions.is_empty() => {
                // Readers skip empty entries, which would revive an earlier claim.
                paths
                    .disputed
                    .insert(path.to_owned(), "no surviving claims");
            }
            Ok(entry) => {
                paths.merged.insert(path.to_owned(), entry);
            }
        }
    }
    Ok(paths)
}

// The first entry for a path is the original delivery. Subsequent
// snapshots of that path are merge results, not part of its identity.
fn original_delivery(cp: &Checkpoint) -> Result<serde_json::Value, GitAiError> {
    let mut original = cp.clone();
    let mut seen = HashSet::new();
    original
        .entries
        .retain(|entry| seen.insert(entry.file.clone()));
    Ok(serde_json::to_value(original)?)
}

fn combine(
    mut a: Input,
    b: Input,
    mut merged: BTreeMap<String, WorkingLogEntry>,
) -> Result<Input, GitAiError> {
    for (id, human) in &b.initial.humans {
        if a.initial.humans.get(id).is_some_and(|h| h != human) {
            return Err(invalid(format!("conflicting human {id}")));
        }
    }
    for (id, session) in &b.initial.sessions {
        if a.initial.sessions.get(id).is_some_and(|s| s != session) {
            return Err(invalid(format!("conflicting session {id}")));
        }
    }
    for (id, prompt) in &b.initial.prompts {
        if a.initial
            .prompts
            .get(id)
            .is_some_and(|p| p.agent_id != prompt.agent_id)
        {
            return Err(invalid(format!("conflicting prompt {id}")));
        }
    }
    a.initial.merge_missing_from(b.initial);
    let mut deliveries = HashMap::new();
    let mut checkpoints: Vec<Checkpoint> = Vec::new();
    for cp in a.checkpoints.into_iter().chain(b.checkpoints) {
        if let Some(id) = &cp.delivery_id {
            if let Some(&index) = deliveries.get(id) {
                if original_delivery(&cp)? != original_delivery(&checkpoints[index])? {
                    return Err(invalid(format!("conflicting delivery {id}")));
                }
                continue;
            }
            deliveries.insert(id.clone(), checkpoints.len());
        }
        checkpoints.push(cp);
    }
    // Entries are replayed in order. Keep every original observation and
    // append the derived state after the last observation of this path.
    // No new agent event, delivery, session or statistics are introduced.
    for cp in checkpoints.iter_mut().rev() {
        let mut snapshots = vec![];
        for original in cp.entries.iter().rev() {
            if let Some(entry) = merged.remove(&original.file)
                && (entry.blob_sha != original.blob_sha
                    || entry.line_attributions != original.line_attributions
                    || entry.attributions != original.attributions)
            {
                snapshots.push(entry);
            }
        }
        cp.entries.extend(snapshots);
    }
    // A path seen only in INITIAL has no checkpoint to update.
    for (path, entry) in merged {
        a.initial.file_blobs.insert(path.clone(), entry.blob_sha);
        a.initial.files.insert(path, entry.line_attributions);
    }
    a.checkpoints = checkpoints;
    Ok(a)
}

const PENDING: &str = ".pending-log-merge";

/// Each referenced snapshot must exist in the log which recorded it.
/// Existing content-addressed blobs are never overwritten on failure.
fn prepare_blobs(
    log: &PersistedWorkingLog,
    input: &Input,
    target: &Path,
) -> Result<(), GitAiError> {
    let mut seen = HashSet::new();
    let hashes = input.initial.file_blobs.values().chain(
        input
            .checkpoints
            .iter()
            .flat_map(|cp| cp.entries.iter().map(|e| &e.blob_sha)),
    );
    for sha in hashes {
        if !seen.insert(sha) {
            continue;
        }
        let content = blob(log, sha)?;
        if log.dir != target {
            let dest = target.join("blobs").join(sha);
            if dest.try_exists()? {
                if fs::read(&dest)? != content.as_bytes() {
                    return Err(invalid(format!("corrupt snapshot {sha}")));
                }
            } else {
                let mut file = tempfile::NamedTempFile::new_in(target.join("blobs"))?;
                file.write_all(content.as_bytes())?;
                file.as_file().sync_all()?;
                file.persist_noclobber(dest).map_err(|e| e.error)?;
            }
        }
    }
    Ok(())
}

pub(super) fn merge_logs(
    source: &PersistedWorkingLog,
    target: &PersistedWorkingLog,
) -> Result<(), GitAiError> {
    let (first, second) = if source.dir < target.dir {
        (source, target)
    } else {
        (target, source)
    };
    let first_guard = journal::acquire_lock(&first.checkpoint_journal_location())?;
    let second_guard = journal::acquire_lock(&second.checkpoint_journal_location())?;
    let (source_guard, _target_guard) = if source.dir == first.dir {
        (first_guard, second_guard)
    } else {
        (second_guard, first_guard)
    };
    stage(source, target)?;
    // Windows cannot rename a directory under an exclusive child handle.
    // The family actor serializes moves. Keep the target locked until done.
    #[cfg(windows)]
    drop(source_guard);
    commit_stage(source, target)?;
    #[cfg(not(windows))]
    drop(source_guard);
    finish(&target.dir)
}

/// The source directory itself is the commit marker. Until its atomic
/// rename, both inputs are authoritative. After it, recovery only has to
/// publish the remaining staged files, never concatenate the logs again.
fn stage(source: &PersistedWorkingLog, target: &PersistedWorkingLog) -> Result<(), GitAiError> {
    let mut a = Input::read(source)?;
    let mut b = Input::read(target)?;
    create_directory_durably(&target.dir.join("blobs"))?;
    prepare_blobs(target, &b, &target.dir)?;
    prepare_blobs(source, &a, &target.dir)?;
    journal::sync_directory(&target.dir.join("blobs"))?;
    let mut excluded = deliveries::Exclusions::default();
    excluded.load(&source.dir, &a)?;
    excluded.load(&target.dir, &b)?;
    excluded.filter_replays(&mut a)?;
    excluded.filter_replays(&mut b)?;
    let paths = reconcile_paths(&a, &b, source, target)?;
    let staged = tempfile::tempdir_in(&target.dir)?;
    let replace_initial = !b.initial.files.is_empty();
    if !paths.disputed.is_empty() {
        conflicts::stage(staged.path(), &paths.disputed, (source, &a), (target, &b))?;
    }
    // Verify delivery identities before excluding any disputed entries.
    let mut data = combine(a, b, paths.merged)?;
    if !paths.disputed.is_empty() {
        excluded.record(&data, &paths.disputed)?;
        data.exclude(&paths.disputed);
    }
    excluded.stage(staged.path(), &target.dir)?;
    let initial = staged.path().join("INITIAL");
    if replace_initial || !data.initial.files.is_empty() {
        let mut file = fs::File::create(&initial)?;
        file.write_all(&serde_json::to_vec_pretty(&data.initial)?)?;
        file.sync_all()?;
    }
    let path = staged.path().join("checkpoints.jsonl");
    journal::stage_locked(
        &target.checkpoint_journal_location(),
        &data.checkpoints,
        &path,
    )?;
    if path.metadata()?.len() > PersistedWorkingLog::checkpoints_file_size_limit_bytes() {
        return Err(invalid("merged journal would exceed size limit"));
    }
    journal::sync_directory(staged.path())?;
    let pending = target.dir.join(PENDING);
    fs::rename(staged.path(), &pending)?;
    journal::sync_directory(&target.dir)?;
    Ok(())
}

fn commit_stage(
    source: &PersistedWorkingLog,
    target: &PersistedWorkingLog,
) -> Result<(), GitAiError> {
    let pending = target.dir.join(PENDING);
    fs::rename(&source.dir, pending.join("source"))?;
    journal::sync_directory(&pending)?;
    journal::sync_directory(target.dir.parent().unwrap())?;
    Ok(())
}

pub(super) fn recover(dir: &Path) -> Result<(), GitAiError> {
    if !dir.join(PENDING).try_exists()? {
        return Ok(());
    }
    let _guard = journal::acquire_lock(&journal::JournalLocation::new(dir, "merge"))?;
    finish(dir)
}

fn finish(dir: &Path) -> Result<(), GitAiError> {
    let pending = dir.join(PENDING);
    if !pending.try_exists()? {
        return Ok(());
    }
    if !pending.symlink_metadata()?.is_dir() {
        return Err(invalid("invalid merge staging directory"));
    }
    if pending.join("source").try_exists()? {
        conflicts::publish(&pending, dir.parent().unwrap())?;
        for name in ["INITIAL", "checkpoints.jsonl", deliveries::FILE] {
            let from = pending.join(name);
            if from.try_exists()? {
                journal::replace_file_durably(&from, &dir.join(name))?;
            }
        }
        journal::sync_directory(&pending)?;
    }
    // Remove the marker atomically before recursive cleanup, including
    // when a crash left an uncommitted staging directory behind.
    let trash = tempfile::tempdir_in(dir)?;
    fs::rename(pending, trash.path().join("completed"))?;
    journal::sync_directory(dir)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::attribution::LineAttribution;

    #[test]
    fn recovery_publishes_only_committed_disputes_and_never_duplicates_them() {
        use super::super::tests::{archives, logs, snapshot};
        for committed in [false, true] {
            let (_tmp, storage, a, b) = logs();
            for (log, who) in [(&a, "alice"), (&b, "bob")] {
                log.write_all_checkpoints(&[snapshot(log, who, Some((1, who)))])
                    .unwrap();
            }
            stage(&a, &b).unwrap();
            if committed {
                commit_stage(&a, &b).unwrap();
                conflicts::publish(&b.dir.join(PENDING), &storage.working_logs).unwrap();
            }
            let reopened = storage.working_log_for_base_commit("b").unwrap();
            assert_eq!(archives(&storage).len(), usize::from(committed));
            assert_eq!(
                reopened.observed_file_snapshot().unwrap().is_empty(),
                committed
            );
            assert_eq!(a.dir.exists(), !committed);
            storage.rename_working_log("a", "b").unwrap();
            assert_eq!(archives(&storage).len(), 1);
            assert!(b.observed_file_snapshot().unwrap().is_empty());
        }
    }

    #[test]
    fn reopening_between_publication_steps_completes_exactly_once() {
        for replace_count in 0..=2 {
            let (_tmp, storage, a, b) = super::super::tests::logs();
            let mut initial = InitialAttributions::default();
            initial.files.insert(
                "other".into(),
                vec![LineAttribution::new(1, 1, "author".into(), None)],
            );
            initial
                .file_blobs
                .insert("other".into(), a.persist_file_version("text").unwrap());
            a.write_initial(initial).unwrap();
            let cp = super::super::tests::snapshot(&a, "agent\n", Some((1, "alice")));
            a.write_all_checkpoints(&[cp]).unwrap();
            let cp = super::super::tests::snapshot(&b, "agent\nbob\n", Some((2, "bob")));
            b.write_all_checkpoints(&[super::super::tests::snapshot(&b, "agent\n", None), cp])
                .unwrap();

            stage(&a, &b).unwrap();
            commit_stage(&a, &b).unwrap();
            for name in ["INITIAL", "checkpoints.jsonl"]
                .into_iter()
                .take(replace_count)
            {
                fs::rename(b.dir.join(PENDING).join(name), b.dir.join(name)).unwrap();
            }
            let reopened = storage.working_log_for_base_commit("b").unwrap();
            storage.rename_working_log("a", "b").unwrap();
            assert!(!a.dir.exists());
            assert!(!b.dir.join(PENDING).exists());
            assert_eq!(reopened.read_all_checkpoints().unwrap().len(), 3);
            let seen = reopened.observed_file_snapshot().unwrap();
            assert_eq!(seen["other"], "text");
            assert_eq!(seen["shared.txt"], "agent\nbob\n");
        }
    }
}
