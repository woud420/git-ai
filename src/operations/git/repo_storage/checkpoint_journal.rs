use crate::error::GitAiError;
use crate::model::authorship_log_serialization::generate_short_hash;
use crate::model::repository::error::PersistenceError;
use crate::model::repository::lock_file::LockFile;
use crate::model::working_log::{CHECKPOINT_API_VERSION, Checkpoint};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

mod cache;
mod reader;
mod revision;
mod shared_prefix;
mod wire_v1;
mod wire_v2;

pub(crate) use cache::JournalLease;
pub(super) use cache::reset;
pub(super) use reader::read_for_merge_locked;

#[cfg(test)]
mod cache_tests;

/// Bounds stale records while keeping full rewrites off ordinary checkpoints.
pub(super) const COMPACTION_INTERVAL: usize = 256;

#[derive(Clone, Copy)]
pub(super) struct JournalLocation<'a> {
    directory: &'a Path,
    base_commit: &'a str,
}

impl<'a> JournalLocation<'a> {
    pub(super) fn new(directory: &'a Path, base_commit: &'a str) -> Self {
        Self {
            directory,
            base_commit,
        }
    }

    fn checkpoints_file(&self) -> PathBuf {
        self.directory.join("checkpoints.jsonl")
    }

    fn blobs_directory(&self) -> PathBuf {
        self.directory.join("blobs")
    }

    fn lock_file(&self) -> PathBuf {
        self.directory.join(".checkpoint-journal.lock")
    }
}

pub(crate) struct LoadedJournal {
    checkpoints: Vec<Checkpoint>,
    contains_legacy_records: bool,
}

impl LoadedJournal {
    fn empty() -> Self {
        Self {
            checkpoints: Vec::new(),
            contains_legacy_records: false,
        }
    }

    pub(super) fn from_checkpoints(
        checkpoints: Vec<Checkpoint>,
        contains_legacy_records: bool,
    ) -> Self {
        Self {
            checkpoints,
            contains_legacy_records,
        }
    }

    pub(super) fn as_mut_slice(&mut self) -> &mut [Checkpoint] {
        &mut self.checkpoints
    }

    pub(super) fn contains_legacy_records(&self) -> bool {
        self.contains_legacy_records
    }

    pub(super) fn push(&mut self, checkpoint: Checkpoint) {
        self.checkpoints.push(checkpoint);
    }

    pub(super) fn mark_rewritten(&mut self) {
        self.contains_legacy_records = false;
    }

    pub(super) fn into_checkpoints(self) -> Vec<Checkpoint> {
        self.checkpoints
    }
}

impl Deref for LoadedJournal {
    type Target = [Checkpoint];

    fn deref(&self) -> &Self::Target {
        &self.checkpoints
    }
}

#[derive(Debug)]
pub(crate) enum CheckpointJournalError {
    Json(serde_json::Error),
    Integrity(String),
}

impl fmt::Display for CheckpointJournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "checkpoint journal JSON error: {error}"),
            Self::Integrity(message) => {
                write!(f, "checkpoint journal integrity error: {message}")
            }
        }
    }
}

impl std::error::Error for CheckpointJournalError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Integrity(_) => None,
        }
    }
}

impl From<serde_json::Error> for CheckpointJournalError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<CheckpointJournalError> for GitAiError {
    fn from(error: CheckpointJournalError) -> Self {
        match error {
            CheckpointJournalError::Json(error) => Self::JsonError(error),
            CheckpointJournalError::Integrity(message) => Self::IoError(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                message,
            )),
        }
    }
}

#[cfg(test)]
pub(crate) fn decode(bytes: &[u8]) -> Result<Checkpoint, CheckpointJournalError> {
    decode_record(bytes).map(|(checkpoint, _)| checkpoint)
}

fn decode_record(bytes: &[u8]) -> Result<(Checkpoint, bool), CheckpointJournalError> {
    #[cfg(test)]
    cache::record_decode();

    if let Some(checkpoint) = wire_v2::decode_if_terminal(bytes)? {
        return Ok((checkpoint, true));
    }

    let value: Value = serde_json::from_slice(bytes)?;
    if !value.is_object() {
        return Err(CheckpointJournalError::Integrity(
            "checkpoint record is not a JSON object".to_string(),
        ));
    }

    if wire_v2::claims_version(&value) {
        return wire_v2::decode(bytes).map(|checkpoint| (checkpoint, true));
    }
    if wire_v2::claims_checksum(&value) {
        return Err(CheckpointJournalError::Integrity(
            "compact journal checksum is missing a record version".to_string(),
        ));
    }
    if wire_v1::has_terminal_checksum(bytes)? {
        return wire_v1::decode(bytes).map(|checkpoint| (checkpoint, true));
    }
    if wire_v1::claims_version(&value) {
        return wire_v1::decode(bytes).map(|checkpoint| (checkpoint, true));
    }
    if wire_v1::claims_checksum(&value) {
        return Err(CheckpointJournalError::Integrity(
            "journal metadata is missing a record version".to_string(),
        ));
    }
    Ok((serde_json::from_value(value)?, false))
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    crate::hex::encode(&hasher.finalize())
}

#[cfg(any(test, feature = "test-support"))]
pub(super) fn append(
    location: &JournalLocation<'_>,
    checkpoint: &Checkpoint,
) -> Result<(), GitAiError> {
    let _lock = acquire_lock(location)?;
    let path = location.checkpoints_file();
    let created = !path.exists();
    sync_checkpoint_blobs(location, std::iter::once(checkpoint), false)?;
    let mut record = wire_v2::encode(checkpoint)?;
    record.push(b'\n');

    crate::observability::wltrace::record("working_log.append.begin", &path, || {
        format!("bytes={}", record.len())
    });

    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    file.write_all(&record)?;
    file.sync_all()?;
    if created {
        sync_parent_directory(&path)?;
    }
    crate::observability::wltrace::record("working_log.append.end", &path, || {
        format!("bytes={}", record.len())
    });
    Ok(())
}

pub(super) fn rewrite(
    location: &JournalLocation<'_>,
    checkpoints: &[Checkpoint],
) -> Result<(), GitAiError> {
    let _lock = acquire_lock(location)?;
    let path = location.checkpoints_file();
    let temp_path = path.with_extension("jsonl.tmp");
    stage_locked(location, checkpoints, &temp_path)?;
    replace_file_durably(&temp_path, &path)?;
    crate::observability::wltrace::record("working_log.rewrite.end", &path, || {
        format!("checkpoints={}", checkpoints.len())
    });
    Ok(())
}

/// Migration holds both journal locks and publishes the staged files together.
pub(super) fn stage_locked(
    location: &JournalLocation<'_>,
    checkpoints: &[Checkpoint],
    temp_path: &Path,
) -> Result<(), GitAiError> {
    let path = location.checkpoints_file();
    crate::observability::wltrace::record("working_log.rewrite.begin", &path, || {
        format!("checkpoints={}", checkpoints.len())
    });
    let mut output = BufWriter::new(fs::File::create(temp_path)?);

    sync_checkpoint_blobs(location, checkpoints.iter(), true)?;
    for checkpoint in checkpoints {
        output.write_all(&wire_v2::encode(checkpoint)?)?;
        output.write_all(b"\n")?;
    }

    output.flush()?;
    output
        .into_inner()
        .map_err(|error| error.into_error())?
        .sync_all()?;
    Ok(())
}

#[cfg(test)]
pub(super) fn ensure_durable(
    location: &JournalLocation<'_>,
    checkpoint: &Checkpoint,
) -> Result<(), GitAiError> {
    let path = location.checkpoints_file();
    let _lock = acquire_lock(location)?;
    sync_checkpoint_blobs(location, std::iter::once(checkpoint), true)?;
    OpenOptions::new().write(true).open(&path)?.sync_all()?;
    sync_parent_directory(&path)?;
    Ok(())
}

pub(super) fn read(
    location: &JournalLocation<'_>,
    max_bytes: u64,
) -> Result<LoadedJournal, GitAiError> {
    let _lock = acquire_lock(location)?;
    reader::read_locked(location, max_bytes).map(|result| result.journal)
}

pub(super) fn read_cached(
    location: &JournalLocation<'_>,
    max_bytes: u64,
) -> Result<JournalLease<'static>, GitAiError> {
    cache::read_cached(location, max_bytes)
}

fn reset_if_oversized(location: &JournalLocation<'_>, max_bytes: u64) -> Result<bool, GitAiError> {
    let checkpoints_file = location.checkpoints_file();
    let metadata = match fs::metadata(&checkpoints_file) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let size_bytes = metadata.len();
    if size_bytes <= max_bytes {
        return Ok(false);
    }

    let message = format!(
        "checkpoints.jsonl exceeded maximum size: {} bytes > {} bytes; resetting {}",
        size_bytes,
        max_bytes,
        checkpoints_file.display()
    );
    tracing::error!(
        base_commit = %location.base_commit,
        path = %checkpoints_file.display(),
        size_bytes,
        max_bytes,
        "checkpoints.jsonl exceeded maximum size; atomically publishing empty file"
    );
    let error: GitAiError = PersistenceError::Io {
        operation: "Generic error",
        path: String::new(),
        kind: std::io::ErrorKind::InvalidData,
        message,
    }
    .into();
    crate::observability::log_error(
        &error,
        Some(serde_json::json!({
            "event": "checkpoints_jsonl_oversized_reset",
            "base_commit": location.base_commit,
            "path": checkpoints_file.to_string_lossy(),
            "size_bytes": size_bytes,
            "max_bytes": max_bytes,
        })),
    );

    reset_file_durably(&checkpoints_file)?;
    Ok(true)
}

fn sync_checkpoint_blobs<'a>(
    location: &JournalLocation<'_>,
    checkpoints: impl IntoIterator<Item = &'a Checkpoint>,
    verify_contents: bool,
) -> Result<(), GitAiError> {
    let blobs_dir = location.blobs_directory();
    let checkpoints = checkpoints.into_iter();
    let mut shared_prefix = (verify_contents && checkpoints.size_hint().0 > 1)
        .then(shared_prefix::SharedPrefix::default);
    let mut synced = HashSet::new();
    for checkpoint in checkpoints {
        for entry in &checkpoint.entries {
            if !synced.insert(entry.blob_sha.as_str()) {
                continue;
            }
            let blob_path = blobs_dir.join(&entry.blob_sha);
            if verify_contents {
                let bytes = fs::read(&blob_path)?;
                let actual = match &mut shared_prefix {
                    Some(prefix) => prefix.digest(bytes),
                    None => sha256_hex(&bytes),
                };
                if actual != entry.blob_sha {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("checkpoint blob hash mismatch for {}", entry.blob_sha),
                    )
                    .into());
                }
            }
            OpenOptions::new()
                .write(true)
                .open(&blob_path)?
                .sync_all()?;
        }
    }
    if !synced.is_empty() {
        sync_directory(&blobs_dir)?;
    }
    Ok(())
}

fn migrate_prompt_hashes(checkpoints: &mut [Checkpoint]) {
    let mut old_to_new_hash: HashMap<String, String> = HashMap::new();
    for checkpoint in checkpoints.iter() {
        if let Some(agent_id) = &checkpoint.agent_id {
            let new_hash = generate_short_hash(&agent_id.id, &agent_id.tool);
            old_to_new_hash.insert(new_hash[..7].to_string(), new_hash);
        }
    }

    for checkpoint in checkpoints {
        for entry in &mut checkpoint.entries {
            for attribution in &mut entry.attributions {
                if attribution.author_id.len() == 7
                    && let Some(new_hash) = old_to_new_hash.get(&attribution.author_id)
                {
                    attribution.author_id = new_hash.clone();
                }
            }
            for attribution in &mut entry.line_attributions {
                if attribution.author_id.len() == 7
                    && let Some(new_hash) = old_to_new_hash.get(&attribution.author_id)
                {
                    attribution.author_id = new_hash.clone();
                }
                if let Some(overrode) = &attribution.overrode
                    && overrode.len() == 7
                    && let Some(new_hash) = old_to_new_hash.get(overrode)
                {
                    attribution.overrode = Some(new_hash.clone());
                }
            }
        }
    }
}

pub(super) fn prune_old_char_attributions(checkpoints: &mut [Checkpoint]) {
    let mut newest_for_file: HashMap<String, usize> = HashMap::new();
    for (checkpoint_idx, checkpoint) in checkpoints.iter().enumerate().rev() {
        for entry in &checkpoint.entries {
            newest_for_file
                .entry(entry.file.clone())
                .or_insert(checkpoint_idx);
        }
    }

    for (checkpoint_idx, checkpoint) in checkpoints.iter_mut().enumerate() {
        for entry in &mut checkpoint.entries {
            if let Some(&newest_idx) = newest_for_file.get(&entry.file)
                && checkpoint_idx != newest_idx
            {
                entry.attributions = Vec::new();
            }
        }
    }
}

pub(super) fn acquire_lock(location: &JournalLocation<'_>) -> Result<LockFile, GitAiError> {
    let path = location.lock_file();
    let started = Instant::now();
    loop {
        if let Some(lock) = LockFile::try_acquire(&path) {
            return Ok(lock);
        }
        if started.elapsed() >= Duration::from_secs(5) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!(
                    "timed out acquiring checkpoint journal lock {}",
                    path.display()
                ),
            )
            .into());
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn sync_parent_directory(path: &Path) -> Result<(), GitAiError> {
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        sync_directory(parent)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn reset_file_durably(path: &Path) -> Result<(), GitAiError> {
    let temp_path = path.with_extension("jsonl.reset.tmp");
    fs::File::create(&temp_path)?.sync_all()?;
    replace_file_durably(&temp_path, path)
}

#[cfg(not(windows))]
pub(super) fn replace_file_durably(temp_path: &Path, path: &Path) -> Result<(), GitAiError> {
    fs::rename(temp_path, path)?;
    sync_parent_directory(path)
}

#[cfg(windows)]
pub(super) fn replace_file_durably(temp_path: &Path, path: &Path) -> Result<(), GitAiError> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    fn wide_path(path: &Path) -> Result<Vec<u16>, GitAiError> {
        let mut encoded = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if encoded.contains(&0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "checkpoint journal path contains an interior NUL",
            )
            .into());
        }
        encoded.push(0);
        Ok(encoded)
    }

    let source = wide_path(temp_path)?;
    let target = wide_path(path)?;
    // Same-directory replacement remains atomic; WRITE_THROUGH supplies the
    // metadata durability fence that a directory fsync supplies on Unix.
    let moved = unsafe {
        MoveFileExW(
            source.as_ptr(),
            target.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if moved == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

pub(super) fn sync_directory(path: &Path) -> Result<(), GitAiError> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests;
