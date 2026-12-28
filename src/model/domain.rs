use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FamilyKey(pub String);

impl FamilyKey {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
}

impl std::fmt::Display for FamilyKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandScope {
    Family(FamilyKey),
    Global,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefChange {
    pub reference: String,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IndexWriteEvidence {
    #[default]
    Missing,
    Exact(PathBuf),
    // Only identifies a routed worktree checkout. Never proves an index write.
    CheckoutRead(PathBuf),
    Conflicting,
    Merge(Box<MergedPaths>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergedPaths {
    pub worktree: PathBuf,
    pub lock: PathBuf,
    pub paths: std::collections::BTreeSet<String>,
}

impl IndexWriteEvidence {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterBranchRewrite {
    pub old: String,
    pub new: String,
    pub state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BisectCheckout {
    pub target: String,
    pub started_at_ns: u128,
    pub finished_at_ns: u128,
}

/// Ingestion gives a Git command that another Git command ran a root sid of its
/// own by joining their sids with this in place of `/`.
pub const ROUTED_SID_SEPARATOR: &str = "|";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedCommand {
    pub scope: CommandScope,
    pub family_key: Option<FamilyKey>,
    pub worktree: Option<PathBuf>,
    pub root_sid: String,
    /// Whether this command came from the trace2 normalizer rather than a
    /// synthetic/unit-test fixture.
    #[serde(skip)]
    pub trace_derived: bool,
    /// The root selected Git's single-repository fetch, independent of later config.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fetch_one: bool,
    pub raw_argv: Vec<String>,
    pub primary_command: Option<String>,
    pub invoked_command: Option<String>,
    pub invoked_args: Vec<String>,
    pub observed_child_commands: Vec<String>,
    /// The root launched a direct directory comparison tool. Does not prove an edit.
    #[serde(default, skip_serializing_if = "is_false")]
    pub directory_tool_started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport_targets: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "IndexWriteEvidence::is_missing")]
    pub index_write: IndexWriteEvidence,
    #[serde(default, skip_serializing_if = "is_false")]
    pub index_v2: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bisect_checkout: Option<BisectCheckout>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter_branch: Option<Box<FilterBranchRewrite>>,
    pub exit_code: i32,
    pub started_at_ns: u128,
    pub finished_at_ns: u128,
    #[serde(default)]
    pub reflog_start_offsets: HashMap<String, u64>,
    pub stash_target_oid: Option<String>,
    pub cherry_pick_source_oids: Vec<String>,
    pub revert_source_oids: Vec<String>,
    pub ref_changes: Vec<RefChange>,
    /// Git recorded this merge as a fast-forward in the HEAD reflog.
    #[serde(default, skip_serializing_if = "is_false")]
    pub merge_fast_forward: bool,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandClass {
    HistoryRewrite,
    RefMutation,
    WorkspaceMutation,
    Transport,
    RepoAdmin,
    ReadOnly,
    Opaque,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResetKind {
    Soft,
    Mixed,
    Hard,
    Merge,
    Keep,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PullStrategy {
    Merge,
    Rebase,
    RebaseMerges,
    FastForwardOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StashOpKind {
    Push,
    Apply,
    Pop,
    Drop,
    List,
    Branch,
    Show,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SemanticEvent {
    CommitCreated {
        base: Option<String>,
        new_head: String,
    },
    CommitAmended {
        old_head: String,
        new_head: String,
    },
    Reset {
        kind: ResetKind,
        old_head: String,
        new_head: String,
    },
    RebaseComplete {
        old_head: String,
        new_head: String,
        interactive: bool,
    },
    MergeSquash {
        source_head: String,
        onto: String,
    },
    CherryPickComplete {
        original_head: String,
        new_head: String,
        source_commits: Vec<String>,
        new_commits: Vec<String>,
    },
    CherryPickNoCommit {
        source_commits: Vec<String>,
        head: String,
    },
    RefUpdated {
        reference: String,
        old: String,
        new: String,
    },
    BranchCreated {
        name: String,
        target: String,
    },
    BranchDeleted {
        name: String,
        old: String,
    },
    BranchRenamed {
        old_name: String,
        new_name: String,
        target: Option<String>,
    },
    TagCreated {
        name: String,
        target: String,
    },
    TagDeleted {
        name: String,
        old: String,
    },
    SymbolicRefUpdated {
        reference: String,
        old_target: Option<String>,
        new_target: Option<String>,
    },
    NotesUpdated,
    ReplaceUpdated,
    WorkingTreeFilesRemoved {
        head: String,
        files: Vec<String>,
    },
    OrphanBranchCreated {
        old_head: String,
        branch: String,
        discard_tracked: bool,
    },
    CheckoutPaths,
    RestorePaths,
    WorkingLogPathDiscarded {
        base_commit: String,
        path: String,
    },
    WorkingLogPathMoved {
        base_commit: String,
        source: String,
        destination: String,
    },
    CleanedWorkspace,
    StashOperation {
        kind: StashOpKind,
        head: Option<String>,
    },
    FetchCompleted {
        remote: Option<String>,
    },
    PullCompleted {
        remote: Option<String>,
        strategy: PullStrategy,
    },
    PushCompleted {
        remote: Option<String>,
    },
    SendPackCompleted {
        repository: String,
    },
    CloneCompleted,
    LsRemoteCompleted,
    RepoInitialized {
        path: PathBuf,
    },
    /// A successful `git worktree add` created this administrative directory.
    WorktreeAdded {
        git_dir: PathBuf,
    },
    WorktreeRemoved {
        path: PathBuf,
    },
    RemoteConfigChanged,
    ConfigChanged,
    MaintenanceRun,
    GcRun,
    PackRefsRun,
    ReflogExpireRun,
    ReadOnlyCommand,
    OpaqueCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisResult {
    pub class: CommandClass,
    pub events: Vec<SemanticEvent>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedCommand {
    pub seq: u64,
    pub command: NormalizedCommand,
    pub analysis: AnalysisResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeState {
    pub head: Option<String>,
    pub branch: Option<String>,
    pub detached: bool,
    pub last_updated_ns: u128,
}

/// Watermarks used by the bash tool pre-hook to detect files that changed
/// since the last checkpoint.
///
/// Two levels of granularity:
/// - `per_file`: updated after every scoped checkpoint for the exact files it
///   touched (normalized relative path → mtime_ns).
/// - `per_worktree`: updated after a full (non-scoped) Human checkpoint;
///   serves as a fallback for files with no per-file entry
///   (normalized worktree path → timestamp_ns when last full snapshot ran).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatermarkState {
    pub per_file: HashMap<String, u128>,
    pub per_worktree: HashMap<String, u128>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyState {
    pub family_key: FamilyKey,
    pub refs: HashMap<String, String>,
    pub worktrees: HashMap<PathBuf, WorktreeState>,
    pub last_error: Option<String>,
    pub applied_seq: u64,
    #[serde(default)]
    pub watermarks: WatermarkState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GlobalState {
    pub applied_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyAck {
    pub seq: u64,
    pub applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FamilyStatus {
    pub family_key: FamilyKey,
    pub applied_seq: u64,
    pub last_error: Option<String>,
}

#[derive(Debug)]
pub enum RewriteEvent {
    NonFastForward {
        old_tip: String,
        new_tip: String,
        onto: Option<String>,
    },
    CherryPickComplete {
        sources: Vec<String>,
        new_commits: Vec<String>,
    },
    SquashMerge {
        source_head: String,
        squash_commit: String,
        onto: String,
    },
}
