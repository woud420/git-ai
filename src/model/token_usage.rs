//! Local token accounting. No provider IDs, file names or message contents are
//! part of the resumable state or the normalized entries.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub type Key = [u8; 32];

pub const MAX_RECORDS: usize = 256;

pub(crate) fn valid_model(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:".contains(&c))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Tool {
    Claude,
    Codex,
}

impl Tool {
    pub fn parser(self) -> &'static str {
        match self {
            Self::Claude => "claude-jsonl/v1",
            Self::Codex => "codex-jsonl/v1",
        }
    }
}

fn hash(fields: &[&[u8]]) -> Key {
    let mut digest = Sha256::new();
    for field in fields {
        digest.update((field.len() as u64).to_be_bytes());
        digest.update(field);
    }
    digest.finalize().into()
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Counts {
    /// Excludes cache reads and writes. Reasoning is a subset of output.
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub reasoning: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub key: Key,
    pub timestamp_ms: u64,
    pub model: String,
    pub counts: Counts,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Change {
    Insert,
    Replay,
    Replace,
}

impl Entry {
    /// The caller supplies the entry already stored under this key. The parser
    /// never needs an unbounded history of message identifiers.
    pub fn change_from(&self, previous: Option<&Self>) -> Change {
        match previous {
            Some(old) if old == self => Change::Replay,
            Some(old) if old.key == self.key => Change::Replace,
            _ => Change::Insert,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Totals {
    pub input: u64,
    pub cached: u64,
    pub output: u64,
    pub reasoning: u64,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub totals: Totals,
    pub epoch: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Cursor {
    pub tool: Tool,
    pub source: Key,
    pub offset: u64,
    /// True only after the worker or backfill reached a complete record boundary at EOF.
    #[serde(default)]
    pub(crate) at_end: bool,
    pub(crate) parser: String,
    pub(crate) model: Option<String>,
    pub(crate) previous: Snapshot,
    pub(crate) current: Snapshot,
    pub(crate) last_ordinal: Option<u64>,
    pub(crate) last_key: Option<Key>,
}

impl Cursor {
    pub fn new(tool: Tool, session: &str) -> Option<Self> {
        if session.trim().is_empty() || matches!(session, "unknown" | "undefined" | "null") {
            return None;
        }
        Some(Self {
            tool,
            source: Self::source_key(tool, session),
            offset: 0,
            at_end: false,
            parser: tool.parser().to_owned(),
            model: None,
            previous: Snapshot::default(),
            current: Snapshot::default(),
            last_key: None,
            last_ordinal: None,
        })
    }

    pub(crate) fn source_key(tool: Tool, session: &str) -> Key {
        hash(&[
            b"git-ai/token-source",
            tool.parser().as_bytes(),
            session.as_bytes(),
        ])
    }

    pub(crate) fn entry_key(&self, kind: &[u8], id: &[u8]) -> Key {
        hash(&[b"git-ai/token-entry", &self.source, kind, id])
    }

    /// The ingestion and reporting paths must agree on the same logical ID.
    pub(crate) fn logical_key(&self, event: &serde_json::Value) -> Option<Key> {
        fn stable_id(value: &serde_json::Value) -> Option<&[u8]> {
            value
                .as_str()
                .filter(|id| {
                    !id.trim().is_empty() && !matches!(*id, "unknown" | "null" | "undefined")
                })
                .map(str::as_bytes)
        }

        match self.tool {
            Tool::Claude => {
                stable_id(&event["message"]["id"]).map(|id| self.entry_key(b"assistant", id))
            }
            Tool::Codex => stable_id(&event["id"])
                .or_else(|| stable_id(&event["payload"]["id"]))
                .map(|id| self.entry_key(b"report", id))
                // Only a provider-supplied ordinal can substitute for an ID.
                .or_else(|| {
                    event["ordinal"]
                        .as_u64()
                        .map(|n| self.entry_key(b"ordinal", &n.to_be_bytes()))
                }),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.current.epoch
    }

    pub(crate) fn rewind(&mut self) {
        self.offset = 0;
        self.at_end = false;
        self.model = None;
        self.current = Snapshot::default();
        self.previous = Snapshot::default();
        self.last_key = None;
        self.last_ordinal = None;
    }
}
