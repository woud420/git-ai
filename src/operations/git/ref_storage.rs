//! The file cursor consumes byte offsets within logs/HEAD and logs/refs.
//! Reftable keeps its reflogs in the table stack, including for linked
//! worktrees. An old logs directory can outlive a storage transition.
use std::io::ErrorKind;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RefStorage {
    Files,
    Reftable,
    Unknown,
}

/// A bounded, negative capability check. A missing stack only permits the
/// existing file evidence checks; it never proves any ref transition.
pub(crate) fn ref_storage(common: &Path) -> RefStorage {
    match common.join("reftable/tables.list").symlink_metadata() {
        Ok(meta) if meta.is_file() => RefStorage::Reftable,
        Err(error) if error.kind() == ErrorKind::NotFound => RefStorage::Files,
        _ => RefStorage::Unknown,
    }
}
