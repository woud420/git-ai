//! Preserve disputed observations outside the active logs. The existing
//! old-* retention policy applies, and a retry publishes the same archive.
use super::{GitAiError, Input, PersistedWorkingLog, journal, prepare_blobs};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;

pub(super) type Disputes = BTreeMap<String, &'static str>;
const PREFIX: &str = "old-merge-";

impl Input {
    fn retain_paths(&mut self, keep: impl Fn(&str) -> bool) {
        self.initial.files.retain(|path, _| keep(path));
        self.initial.file_blobs.retain(|path, _| keep(path));
        for cp in &mut self.checkpoints {
            cp.entries.retain(|entry| keep(&entry.file));
        }
    }

    pub(super) fn exclude(&mut self, disputes: &Disputes) {
        // Keep delivery IDs even when every entry of that delivery is
        // disputed. An outbox retry must not put those entries back.
        self.retain_paths(|path| !disputes.contains_key(path));
    }
}

pub(super) fn stage(
    staging: &Path,
    disputes: &Disputes,
    source: (&PersistedWorkingLog, &Input),
    target: (&PersistedWorkingLog, &Input),
) -> Result<(), GitAiError> {
    let archive = tempfile::Builder::new()
        .prefix(PREFIX)
        .tempdir_in(staging)?;
    let dir = archive.path();
    let blobs = dir.join("blobs");
    fs::create_dir(&blobs)?;
    for (side, (log, input)) in [("source", source), ("target", target)] {
        let mut selected = Input {
            initial: input.initial.clone(),
            checkpoints: input
                .checkpoints
                .iter()
                .filter(|cp| cp.entries.iter().any(|e| disputes.contains_key(&e.file)))
                .cloned()
                .collect(),
        };
        selected.retain_paths(|path| disputes.contains_key(path));
        prepare_blobs(log, &selected, dir)?;
        let mut file = BufWriter::new(fs::File::create(dir.join(format!("{side}.json")))?);
        serde_json::to_writer(&mut file, &selected)?;
        file.flush()?;
        file.get_ref().sync_all()?;
    }
    journal::sync_directory(&blobs)?;
    let file = fs::File::create(dir.join("conflicts.json"))?;
    serde_json::to_writer(
        &file,
        &serde_json::json!({
            "source": source.0.base_commit, "target": target.0.base_commit, "paths": disputes,
        }),
    )?;
    file.sync_all()?;
    let marker = dir.join(".archived_at");
    fs::write(&marker, crate::model::clock::now_secs().to_string())?;
    fs::OpenOptions::new()
        .write(true)
        .open(marker)?
        .sync_all()?;
    journal::sync_directory(dir)?;
    let _ = archive.keep();
    Ok(())
}

pub(super) fn publish(pending: &Path, logs: &Path) -> Result<(), GitAiError> {
    for entry in fs::read_dir(pending)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(PREFIX) {
            let archive = logs.join(entry.file_name());
            fs::rename(entry.path(), &archive)?;
            journal::sync_directory(logs)?;
            tracing::warn!(
                ?archive,
                "Archived disputed pending paths without assigning authorship"
            );
        }
    }
    Ok(())
}
