use super::{PersistedWorkingLog, persistence_error};
use crate::error::GitAiError;
use crate::model::working_log::{Checkpoint, InitialAttributions};
use std::collections::HashMap;

/// A working log's recorded state, read from disk once so that every step of
/// one operation works from the same copy.
pub(crate) struct LoadedWorkingLog<'a> {
    pub log: &'a PersistedWorkingLog,
    pub initial: InitialAttributions,
    pub checkpoints: Vec<Checkpoint>,
}

impl<'a> LoadedWorkingLog<'a> {
    pub(crate) fn read(log: &'a PersistedWorkingLog) -> Result<Self, GitAiError> {
        Ok(Self {
            log,
            checkpoints: log.read_all_checkpoints()?,
            initial: log.read_initial_attributions(),
        })
    }

    pub(crate) fn observed_file_snapshot(&self) -> Result<HashMap<String, String>, GitAiError> {
        let mut snapshot = self.log.initial_file_snapshot(&self.initial)?;
        self.log
            .apply_checkpoint_contents(&mut snapshot, &self.checkpoints)?;
        Ok(snapshot)
    }
}

impl PersistedWorkingLog {
    /// Reports a missing INITIAL snapshot before touching the checkpoint journal.
    pub fn observed_file_snapshot(&self) -> Result<HashMap<String, String>, GitAiError> {
        let mut snapshot = self.initial_file_snapshot(&self.read_initial_attributions())?;
        self.apply_checkpoint_contents(&mut snapshot, &self.read_all_checkpoints()?)?;
        Ok(snapshot)
    }

    fn initial_file_snapshot(
        &self,
        initial: &InitialAttributions,
    ) -> Result<HashMap<String, String>, GitAiError> {
        let mut snapshot = HashMap::new();
        for file_path in initial.files.keys() {
            let content = self
                .stored_initial_file_content_from(initial, file_path)
                .ok_or_else(|| {
                    persistence_error(
                        std::io::ErrorKind::NotFound,
                        format!("INITIAL missing persisted file snapshot for {}", file_path),
                    )
                })?;
            snapshot.insert(file_path.clone(), content);
        }
        Ok(snapshot)
    }

    fn apply_checkpoint_contents(
        &self,
        snapshot: &mut HashMap<String, String>,
        checkpoints: &[Checkpoint],
    ) -> Result<(), GitAiError> {
        for checkpoint in checkpoints {
            for entry in &checkpoint.entries {
                let content = self.get_file_version(&entry.blob_sha)?;
                snapshot.insert(entry.file.clone(), content);
            }
        }
        Ok(())
    }
}
