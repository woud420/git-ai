//! A disputed entry leaves active replay, but its delivery ID is still live.
//! Keep a fingerprint only for the original entries we excluded. Otherwise a
//! third log with an exact copy of the delivery would look like a conflicting
//! reuse of its ID, or could reintroduce the disputed evidence.
use super::{GitAiError, Input, conflicts::Disputes, invalid, journal};
use crate::model::working_log::WorkingLogEntry;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(super) const FILE: &str = "excluded-deliveries.json";
type ByPath = BTreeMap<String, String>;
type ByDelivery = BTreeMap<String, ByPath>;

#[derive(Default)]
pub(super) struct Exclusions(ByDelivery);

fn fingerprint(entry: &WorkingLogEntry) -> Result<String, GitAiError> {
    Ok(journal::sha256_hex(&serde_json::to_vec(entry)?))
}

impl Exclusions {
    pub(super) fn load(&mut self, dir: &Path, input: &Input) -> Result<(), GitAiError> {
        let data = match fs::read(dir.join(FILE)) {
            Ok(data) => data,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err.into()),
        };
        let live: HashSet<_> = input
            .checkpoints
            .iter()
            .filter_map(|cp| cp.delivery_id.as_ref())
            .collect();
        for (id, excluded) in serde_json::from_slice::<ByDelivery>(&data)? {
            if !live.contains(&id) {
                continue;
            }
            let known = self.0.entry(id.clone()).or_default();
            for (path, digest) in excluded {
                if known
                    .insert(path, digest.clone())
                    .is_some_and(|old| old != digest)
                {
                    return Err(invalid(format!("conflicting delivery {id}")));
                }
            }
        }
        Ok(())
    }

    /// Normalize both sides before extracting histories. Later entries for the
    /// same path are derived projections and share the first entry's identity.
    pub(super) fn filter_replays(&self, input: &mut Input) -> Result<(), GitAiError> {
        if self.0.is_empty() {
            return Ok(());
        }
        for cp in &mut input.checkpoints {
            let Some(id) = &cp.delivery_id else { continue };
            let Some(paths) = self.0.get(id) else {
                continue;
            };
            let mut seen = HashSet::new();
            for entry in &cp.entries {
                if let Some(expected) = paths.get(&entry.file)
                    && seen.insert(&entry.file)
                    && fingerprint(entry)? != *expected
                {
                    return Err(invalid(format!("conflicting delivery {id}")));
                }
            }
            cp.entries.retain(|e| !paths.contains_key(&e.file));
        }
        Ok(())
    }

    pub(super) fn record(&mut self, input: &Input, disputes: &Disputes) -> Result<(), GitAiError> {
        for cp in &input.checkpoints {
            let Some(id) = &cp.delivery_id else { continue };
            for entry in &cp.entries {
                if disputes.contains_key(&entry.file) {
                    self.0
                        .entry(id.clone())
                        .or_default()
                        .entry(entry.file.clone())
                        .or_insert(fingerprint(entry)?);
                }
            }
        }
        Ok(())
    }

    pub(super) fn stage(&self, staging: &Path, target: &Path) -> Result<(), GitAiError> {
        if !self.0.is_empty() || target.join(FILE).try_exists()? {
            let file = fs::File::create(staging.join(FILE))?;
            serde_json::to_writer(&file, &self.0)?;
            file.sync_all()?;
        }
        Ok(())
    }
}
