//! Use-case implementations and domain engines.

pub mod authorship;
pub mod ci;
pub mod codex_turns;
pub mod commands;
pub(crate) mod commit_links;
pub mod daemon;
pub mod git;
pub mod jj;
pub mod mdm;
mod metric_context;
pub mod streams;
pub mod workspace_context;
