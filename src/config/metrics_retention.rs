//! A missing setting preserves the existing year of history. An unreadable
//! policy must never silently shorten a user's retention window.
use super::{FileConfig, load_file_config_public};

pub(crate) const DEFAULT_DAYS: u32 = 365;
const KEY: &str = "GIT_AI_METRICS_RETENTION_DAYS";

pub(crate) fn from_disk() -> Result<u32, String> {
    effective_days(&load_file_config_public()?)
}

pub(crate) fn effective_days(config: &FileConfig) -> Result<u32, String> {
    match std::env::var(KEY) {
        Ok(value) => value
            .trim()
            .parse::<std::num::NonZeroU32>()
            .map(std::num::NonZeroU32::get)
            .map_err(|_| format!("{KEY} must be a positive whole number of days")),
        Err(std::env::VarError::NotPresent) => match config.metrics_retention_days {
            Some(0) => Err("metrics_retention_days must be positive".to_owned()),
            Some(days) => Ok(days),
            None => Ok(DEFAULT_DAYS),
        },
        Err(_) => Err(format!("{KEY} must be valid Unicode")),
    }
}
