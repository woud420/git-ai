pub(crate) mod atomic_write;
pub(crate) mod checkpoint_content_budget;
#[rustfmt::skip]
#[allow(dead_code)]
#[path = "../schemas/generated/checkpoint_capnp.rs"]
pub(crate) mod checkpoint_capnp;
pub mod cli;
pub mod clients;
pub mod config;
pub mod diagnostic_sentinels;
pub(crate) mod env_override;
pub mod error;
pub mod feature_flags;
pub mod hex;
pub mod metrics;
pub mod model;
pub mod notes;
pub mod observability;
pub mod operations;
pub mod process_spawn;
pub mod process_timeout;
pub mod regular_file;
pub mod tokio_runtime;
pub mod uuid;

#[cfg(unix)]
pub(crate) mod unix_directory;

#[cfg(target_os = "macos")]
pub(crate) mod unix_acl;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) mod unix_publication;
