# Rewrite Operations Attribution Spec

Status: authoritative spec for how git-ai migrates authorship attribution
across history-rewriting git operations. Companion docs:

- `docs/architecture/daemon-trace2-ingestion-spec.md` — how the daemon learns *which*
  operation ran and its exact ref transitions.
- `docs/attribution-fuzzer-spec.md` — how correctness is pressured beyond the
  deterministic suite.

## The problem

Authorship attribution lives in two logical stores:

1. **Committed authorship records** (one serialized `authorship/3.0.0` record
   per commit): per-file attestation ranges proven by checkpoints, plus prompt
   metadata. A record is addressed by the commit it describes, so any operation
   that *replaces* a commit (rebase, amend, cherry-pick, squash, restack)
   strands the record on the dead commit.
2. **Working logs** (`.git/ai/working_logs/<base_commit>/`): uncommitted
   attribution keyed by the HEAD commit at checkpoint time. Any operation that
   *moves HEAD without committing the work* (reset, stash, checkout/switch with
   dirty tree) strands the working log under the wrong base.

Rewrite handling is the machinery that moves this data so attribution follows
the code. It must never *invent* attribution and must never *lose* attribution
for content that verifiably survived.

## Invariants (first principles)

**I1 — Evidence rule.** A line is attributed to an actor only on checkpoint
evidence (a working-log checkpoint) or on prior committed evidence (an
authorship record) connected to the new location by immutable git object data.
No inference from similarity, timestamps, or "probably the same line".

**I2 — Conservation rule.** If a line's content survives a rewrite unchanged
*as established by git's own tree diff*, its attribution survives with it
(including across file renames). If git's diff says a region changed, the old
attribution there is dropped — new content needs new evidence (I1).

**I3 — Immutability rule.** Every input to a rewrite decision must be
immutable at decision time: commit SHAs, tree SHAs, blob contents, authorship
records, persisted working-log snapshots, and exact command-owned ref
transitions. The live worktree is a valid input only inside checkpoint
processing, at checkpoint time. A daemon side effect that runs after git exits
must never read `workdir/path` and treat it as the state from the earlier
command — the user may already have changed it. (This rule killed the
historical mtime-guarded snapshot and live-worktree stash-restore races.)

**I4 — Fail-closed rule.** When the facts required by I1–I3 are not available
(e.g. the exact old/new tips of a delayed rewrite cannot be established), the
correct output is *no migration* — attribution gaps are acceptable;
misattribution is not.

## Lite-mode disposition

This fork intentionally does not support a mode that skips authorship-record
migration for otherwise recoverable rewrites. Rewrite attribution remains
unconditional when the immutable evidence required by I1–I4 is available;
performance work must preserve that contract through bounded batching,
scheduling, or persistence improvements. See
[`2026-09-04-reject-lite-mode.md`](../decisions/2026-09-04-reject-lite-mode.md)
for the options, consequences, and reconsideration trigger.

## Architecture

```
daemon (trace2 ingestion, see companion doc)
  └─ exact ref transitions + operation classification
       ├─ RewriteEvent (src/model/domain.rs)
       │    ├─ entry: handle_rewrite_event()
       │    │         src/operations/authorship/rewrite/mod.rs
       │    ├─ NonFastForward { old_tip, new_tip, onto }   rebase, amend, restack, branch -f
       │    ├─ CherryPickComplete { sources, new_commits }
       │    └─ SquashMerge { source_head, squash_commit, onto }
       └─ non-event paths (same module family):
             ├─ backward reset  → rewrite_reset.rs   (working-log reconstruction)
             ├─ stash save/apply/pop → rewrite_stash.rs
             └─ revert → rewrite_revert.rs
```

One event type, one entry point. The daemon normalizes every flavor of
history rewrite (rebase, `pull --rebase`, amend, `commit-tree`+`update-ref`
restacks, squashes) into these events with *exact* commit SHAs. The rewrite
core never guesses what operation happened; that is the ingestion layer's job.

## Storage abstraction

Every committed-record read and write in this spec goes through `notes_api`
using a fresh `notes_backend.kind` selection:

- `sqlite` (production default) stores local-primary records in the notes DB;
- `git_notes` stores records in `refs/notes/ai` for explicit Git transport;
- `http` stores records in the configured remote service, with the local notes
  DB acting as queue and cache.

The rewrite algorithm must not bypass that abstraction with direct `git notes`
commands or assume that `refs/notes/ai` contains the authoritative record. The
backend-specific authority and fallback rules are defined in
[`persistence-model.md`](../contracts/persistence-model.md).

## Core authorship-record shift algorithm

Given a set of `(source_commit, destination_commit)` mappings:

1. Batch-read all source and destination records (`notes_api::read_notes_batch`).
2. Resolve every unique commit SHA to its tree SHA in one `git rev-parse`.
3. Run one `git diff-tree --stdin -p -U0 -M -r` over all tree pairs.
4. Parse hunks and renames per pair.
5. Compute preserved segments (regions outside all hunks) with cumulative
   line-number offsets (`hunk_shift.rs::build_preserved_segments`).
6. Shift attestation ranges that fall in preserved segments; renames carry
   attribution to the new path; ranges overlapping any hunk are dropped (I2).
7. Merge with any existing destination record (conflict-resolution checkpoints
   may have already written attribution there); attestations dedupe by
   `(file_path, hash)` with range union; metadata merges first-wins.
8. Update `metadata.base_commit_sha` to the destination commit.
9. Batch-write destination records (`notes_api::write_notes_batch`).

Performance contract: the number of spawned git processes per rewrite batch is
O(1), not O(commits) or O(files). Work proportional to history size happens
*inside* single git invocations (`diff-tree --stdin`, `range-diff`,
`rev-list`, `log --stdin` + `patch-id --stable`), which is the floor git
itself imposes.

Known, intentional limitation: the algorithm is line-based. Content rewritten
inside a hunk loses old attribution even if a human would call it "the same
line, reworded". Fuzzy matching is a heuristic layer banned by I1.

## Per-operation semantics

### Non-fast-forward (rebase, amend, interactive restack, branch -f)

Input: exact `old_tip`, `new_tip`, optional `onto`.

1. `merge_base(old_tip, new_tip)`:
   - `base == old_tip` → fast-forward; nothing to migrate.
   - `base == new_tip` → backward reset; go to the reset path below.
   - otherwise → genuine rewrite.
2. `git range-diff` over `base..old_tip` vs `base..new_tip` yields
   old→new commit mappings, representing reorders, edits, drops, and squashes
   (multiple old → one new).
3. Merge commits are mapped by parent-list correspondence.
4. Run the core authorship-record shift over the mappings.

Conflict resolution during rebase:

- Lines preserved from either side keep that side's attribution (I2 over the
  appropriate source).
- Rewritten conflict-region lines are attributed only via resolution
  checkpoints: AI checkpoint → AI; known-human checkpoint → known human; no
  checkpoint → unattributed (I1). The destination-record merge in step 7 above
  is where checkpoint-derived resolution attribution and migrated source
  attribution combine.
- `rebase --continue` resolution is handled by the same path: the daemon
  reports the final exact transition; resolution checkpoints recorded during
  the stopped rebase supply the new-content evidence.

> **Note (intentional, not a regression).** When a conflict region's *content
> changes* during resolution and no resolution checkpoint covers it, those
> lines are left **unattributed** — even if a pre-conflict source record had AI
> attestation for the old content. This is the fail-closed reading of I1/I4:
> changed content needs fresh evidence. It is a deliberate tightening over the
> legacy `#1079` behavior, which remapped the old source attestation onto the
> rewritten lines by position; that remap violated I1 (similarity/position
> inference) and I2 (git's diff says the region changed), so it was removed.
> Surfacing an attribution gap here is correct; resurrecting stale attribution
> would be misattribution.

### Cherry-pick

Input: exact source commit list, exact created commit list.

Pairing: compute `git patch-id --stable` for both sides in batch; pair equal
patch-ids first; pair the remainder positionally in order. Positional
gap-fill is sound only because both sequences are exact and ordered
(ownership was established upstream); it must never compensate for unknown
ownership. Skipped sources pair with nothing.

`--no-commit` creates no commits; there is nothing to migrate at the commit
layer, and the index/worktree changes only become attributable via
checkpoints or the eventual commit.

### Reset (soft / mixed, backward)

A backward reset un-commits work. The relevant uncommitted content after
`reset --soft|--mixed` is the *old tip's tree*, not the live worktree at
daemon processing time (I3).

1. List undone commits `new_tip..old_tip`; batch-read their authorship records.
2. Shift each record's attributions into old-tip coordinate space (core
   algorithm), merging chronologically.
3. Batch-read file contents at `old_tip` and `new_tip` trees; keep files whose
   content differs.
4. Write the result as INITIAL working-log data under `new_tip`.
5. Never clear `checkpoints.jsonl` — checkpoints appended between the reset
   and daemon processing are real evidence and must survive.

`reset --hard` discards the work; discarded content gets no reconstruction.
For a successful `git --no-replace-objects reset --hard` with unchanged HEAD,
a cursor-owned identity reflog entry and root-owned Trace2 index receipts can
establish an ordered discard boundary. The explicit global option establishes
that the command used the canonical object view; commands without it retain
their prior attribution boundary.
The receipts must show a version-2 index read and write to this worktree's
default `index.lock`, without shared-index or filesystem-monitor evidence.
Version 2 cannot encode `skip-worktree`; filesystem-monitor evidence is excluded
because Git can also retain edits that its monitor reports as clean.
The async family worker checks recorded
paths against that immutable HEAD tree with one metadata-only `cat-file` batch,
then removes their old checkpoints and INITIAL attribution. It does not inspect
the later index or worktree, delete surviving untracked-path evidence, or change
committed notes. The existing sequencer places later checkpoints after this
boundary. The reducer preserves the remembered branch for this identity record.

This is best-effort coverage of paths in the canonical HEAD tree, bounded to
4,096 distinct recorded paths and 1 MiB of query input. Missing or conflicting
receipts, alternate indexes, extended index versions, shared indexes, monitor
evidence, query budget/encoding failures, and failed commands do not infer a
discard. Index-only additions, untracked obstructions, replacement-object views,
and recursive submodule effects are outside this profile. Those cases require
additional operation-time evidence before broader support can be claimed.

Pathspec reset (`git reset -- path`) only unstages; it does not move HEAD and
needs no committed-record migration.

### Branch moved from another worktree

`git update-ref` in one worktree can move a branch that another worktree has
checked out. The pending working log of that other worktree then stays under the
old tip. Handling of `update-ref` does not look for such worktrees, because that
work would grow with their number.

Instead, the affected worktree repairs its own log just before it applies a
checkpoint, commit, amend, stash push, branch creation with `git switch -c`,
or a soft or mixed reset to HEAD. It only repairs a missing or empty log at
the starting commit.

Stash push, switch and reset can leave a same-tip row in the HEAD log. Only
the operation that owns the row can look behind it. The daemon checks the
command, transition, time window and available cursor boundary. Stash uses
the stash commit's first parent. Switch uses the branch named on the source
side of the checkout record. Ambiguous rows, discard operations and other
commands do not get that exception.

On a cold cursor, a reset or switch can finish before its starting offset
is sampled. When that offset is the end of the HEAD log, one bounded tail
read (64 KiB) can identify a unique matching same-tip row immediately after
a gap. Begin there to avoid selecting the reset from worktree creation.
The branch and ancestry checks below still apply.

1. Read the end (64 KiB) of the worktree's HEAD log and of its branch's log.
   Git logs the move only for the branch, so the HEAD log shows a gap.
2. Follow the branch log back, without a break, to the HEAD tip before the gap.
3. Take the newest of those tips that has pending attribution, at most four
   moves back, and require each move since then to be a fast-forward. This needs
   at most four `merge-base --is-ancestor` calls.
4. Move that working log to the current base.

If any step fails, nothing moves (I4). Disabled reflogs, a rewrite, or more than
four moves since the last checkpoint therefore leave the edits unattributed.

### Orphan branches with pending checkpoints

Successful `git checkout --orphan <branch>` and `git switch --orphan <branch>`
move pending working-log evidence from the ordered worktree HEAD to the
`initial` base. The reducer records the new unborn branch and clears the old
HEAD; a later root commit consumes the migrated evidence. Returning to an
existing branch maps a captured zero old HEAD to `initial`, so pending evidence
follows that transition back. Later checkpoints are merged through the
existing working-log storage helper.

Plain checkout preserves the index/worktree. Plain switch removes paths from
the old HEAD, preserves untracked and newly staged additions, and refuses to
remove modified tracked files. Before a switch migration, one metadata-only
Git batch verifies the old commit still exists, identifies recorded paths in
its immutable tree, and retires those paths' evidence. A 4,096-path/1 MiB query budget and complete response
validation keep incomplete evidence from being migrated. No current index,
worktree contents, or mutable HEAD is used.

Admission requires ordered worktree evidence, only `-C` globals, exactly
`--orphan <branch>`, and no observed ref changes or child commands. Force,
explicit start-point, and cold-actor forms remain outside this contract. The
migration preserves pending checkpoints; it does not synthesize full
historical blame for the new root.

### Explicit file removal

A successful `git rm [-f|--force] [-q|--quiet] -- :(top,literal)path ...`
retires the named files' uncommitted attribution from the ordered worktree
HEAD's working log. `:(literal,top)` is equivalent. The family actor supplies
that worktree's previously observed full HEAD OID; a cold actor, missing HEAD,
or overlapping command timestamps leave the operation opaque. Another
worktree's family-level HEAD is never substituted.

The side effect runs in family order and reuses the checkpoint/INITIAL
filtering kernel. Exact file names are filtered, preserving other paths,
committed notes, and checkpoints sequenced after the removal. No current
index, file content, or HEAD lookup is used, and no Git process is spawned.

This intentionally excludes recursive removal, relative or glob pathspecs,
pathspec files, `--cached`, dry runs, `--ignore-unmatch`, failed commands, and
repository/configuration globals other than `-C`. Git's Trace2 stream does not
capture the invocation subdirectory or an immutable index snapshot: a
relative path can name different files, and recursive removal must preserve
untracked files beneath a directory. Likewise, default-index `git restore`
cannot safely discard all prior evidence because the restored index can
already contain the AI edit. These forms require additional authoritative
operation-time evidence before their attribution can be changed.

### Stash

Stash is a working-log migration, not a committed-record rewrite.

- **Save**: persist stash metadata keyed by the stash commit SHA (base commit,
  pathspecs); copy the relevant working-log data into `.git/ai/stashes`;
  remove stashed paths from the live working log.
- **Apply/pop onto the same base**: restore the saved working-log data under
  the target head.
- **Apply/pop onto a different base**: reconstruct the applied content from
  the stash commit's trees plus the target head using
  `VirtualAttributions` and content mapping over immutable blobs
  (`batch_read_paths_at_treeishes`) — never the user's live worktree (I3).
- Stash identity is the stash *commit SHA*. `stash@{N}` is mutable and may
  only be resolved inside a cursor-bounded command boundary (ingestion doc).

### Fast-forward merge

Any successful `git merge` that Git completes as a fast-forward migrates pending
working-log evidence through the existing pull fast-forward handler. The HEAD
reflog row that ref enrichment already reads decides this, not the arguments:
Git ends its message with `: Fast-forward`. Ancestry alone is not enough,
because a new merge commit also descends from the old HEAD.

An "Already up to date" merge writes no row, so an older fast-forward row must
not be claimed for it. A row written after the captured reflog start offset
belongs to the command. When the offset was captured late, the row must also
fall in the command's time window, and HEAD must not have been back at the
row's old commit at the capture.

The handler verifies ancestry with the recorded OIDs and reuses
`RepoStorage::rename_working_log`. Existing destination checkpoints are
preserved after old-base checkpoints. No live HEAD, index, or worktree contents
are used to infer the transition, and ingestion is unchanged. The Git process
budget is constant per command, independent of pending files.

Merge commits, squash merges, failed commands and no-op merges do not enter
this path. A custom `GIT_REFLOG_ACTION` that changes the reflog message is not
recognized, and pending attribution then stays at the old base.

### Reused conflict resolutions

A recorded resolution can appear in a merge before an agent edits the file.
On ordinary multi-parent commits, the last untracked before-edit checkpoint
on a path establishes which text was already present. For paths with
checkpointed claims and a committed snapshot, restrict timestamp and
adjacent-line recovery to changes after that boundary. Explicit claims,
including known-human edits, keep their normal projection. This applies
equally to manual and reused resolutions. Integration hooks should include
the edited path explicitly. An unscoped checkpoint can miss a file already
staged by Git's automatic update.

A fresh edit does not establish who wrote a cached resolution. Neither a
matching tree nor an index write identifies a specific reuse. On Git 2.98.0
and 2.54.0, a merge that reused a resolution and one followed by a manual
copy produced the same final tree and the same command, region and exit
signatures. Reapplying an old author's claim requires an operation-bound
record linking the original checkpoint, conflict preimage, postimage and
replay. The daemon never scans the live resolution cache or assumes it
survived `rerere forget`, `clear` or `gc`.

### Squash merge

Input: exact `source_head`, created `squash_commit`, exact `onto`.

1. `merge_base(source_head, onto)` → list source commits.
2. Batch-read all source records; shift intermediate records into source-head
   coordinates; merge into one log (many-to-one).
3. Shift the merged log from `source_head` to `squash_commit`.
4. Merge with any existing squash-commit record (conflict-resolution
   checkpoints), and with the working log on `onto` if one exists (the squash
   commit also commits any locally checkpointed resolution work).

`merge --squash <immutable-oid>` is exactly recoverable even cold. `merge
--squash <branch>` delayed-and-cold is recoverable only with a cursor (I4
otherwise).

### Revert

A revert can resurrect previously deleted lines. Restored lines recover the
attribution they had when they last existed: shift the reverted commit's
parent-side attribution through the diff onto the revert commit, clipped to
lines the revert actually re-introduced. Uncheckpointed *novel* lines in a
conflicted revert remain unattributed (I1).

### Amend

Amend is a 1→1 non-fast-forward: `old_tip = HEAD@{1}`, `new_tip = HEAD`,
mapped directly (range-diff degenerates to one pair). The amended commit's
authorship record merges migrated attribution with the working log's new
checkpoint evidence via the normal post-commit path.

### commit-tree / update-ref restacks

Stacking tools and manual automation can rewrite history with plumbing:
`git commit-tree` + `git update-ref refs/heads/X <new>`. There are no porcelain
hooks to observe; the ingestion layer recognizes the update-ref transition
(old tip → new tip on a branch ref) and emits `NonFastForward`. `git merge-tree`
is read-only tree arithmetic and never triggers migration by itself; only the
subsequent `update-ref`/`commit` does.

The fork intentionally does not infer one-old-to-many-new mappings from tree
topology. If automation decomposes one source commit into an extracted parent
and a rewritten child, range-diff's matched destination may retain the migrated
record but additional sibling commits are not completed heuristically.

### git filter-branch

For a single explicit `--msg-filter … -- refs/heads/<branch>` invocation,
verify the successful rewrite and backup children in the same temporary
checkout. Both must agree on the original tip. Compare the two immutable
commit ranges in parent order and require a one-to-one correspondence of
trees and parent links, including the two tips. A supplied `--state-branch`
also requires its successful publication and an agreeing `filter.map` at
that exact commit. The worker bounds each side and the map to 4,096 rows,
then reuses the existing batch note migration. It never reruns the filter.

Leave original notes in place. Missing receipts, ambiguous replacements,
changes to trees or topology, other filter forms and partial operations do
not establish a migration. Native ref changes and exit codes are unaffected.

### git history

`git history` (experimental in Git) moves HEAD and every rewritten branch in
one ref transaction. The cursor owns the command's rows by their shared
reflog message (`reword: updating <commit>`, `fixup: updating <commit>`,
`drop: dropping <commit>`); a dry run writes no row and migrates nothing.

- `reword` changes one message and keeps every tree. With two `rev-list`
  calls over all moved tips, each replaced commit pairs with the one new
  commit that has its tree and its parents after replacement. Paired records
  move unchanged; an ambiguous or missing pair keeps its old record only. This
  covers the root commit and every `--update-refs` mode.
- `fixup` and `drop` change trees, so no record migrates yet. Matching them
  needs range-diff, which compares one branch at a time.
- `split` is interactive and maps one commit to two; it is not handled.

Every handled form moves the working log from the old HEAD to the new one when
HEAD moved, so pending edits survive.

## What was removed (and must stay removed)

The legacy machinery is deleted, not deprecated:

- `src/operations/authorship/rebase_authorship.rs` (monolithic per-op rewriter)
- `src/operations/git/rewrite_log.rs` and `.git/ai/rewrite_log` (pre/post-hook event journal)
- `src/operations/commands/hooks/{rebase,stash,push}_hooks.rs` (wrapper pre/post hooks for
  rewrite ops — superseded by daemon trace2 ownership)
- `src/operations/commands/squash_authorship.rs`
- `src/operations/git/diff_tree_to_tree.rs` (per-pair diff spawning)
- mtime-guarded worktree snapshots and any live-worktree read in rewrite or
  post-commit side effects

Any reappearance of these patterns — per-commit git spawns in a rewrite loop,
live-worktree reads in delayed side effects, mutable `.git/rebase-*` reads for
completed commands — is a regression against this spec.

## Test obligations

- Deterministic coverage per operation family lives in
  `tests/integration/rewrite_ops_attribution.rs`, `tests/integration/reset.rs`,
  `tests/integration/stash_attribution.rs`, `tests/integration/squash_merge.rs`,
  `tests/integration/pull_rebase_ff.rs`, `tests/integration/rebase*.rs`,
  `tests/commit_tree_update_ref.rs`, plus unit tests under
  `src/operations/authorship/rewrite/`, `src/operations/authorship/diff_tree/`
  and in `src/model/hunk_shift.rs`.
- Every conflict-resolution mode (keep-ours, keep-theirs, keep-both in both
  orders, AI rewrite, known-human rewrite, uncheckpointed rewrite, delete-both)
  must have a deterministic test asserting all three attribution classes.
- Line-level attribution is asserted after every commit in every test
  (`assert_committed_lines` / `assert_lines_and_blame`).
- The attribution fuzzer (companion doc) pressures the composition of these
  operations; every fuzzer find becomes a minimized deterministic regression.

### Single-commit merge and revert continuation

Successful exact `merge --continue` and `revert --continue` commands can use
pending checkpoint evidence for their newly created commit. Their HEAD reflog
entries differ from ordinary merge/revert entries: Git records a merge commit
as `commit (merge):` and a resumed revert as `commit:`. Async enrichment admits
one matching, unconsumed entry within the command time window and an existing
cursor boundary, with the expected old HEAD. Missing, ambiguous, failed or
multi-commit continuations remain opaque in this path.

The admitted commit uses the ordinary post-commit working-log processor against
captured old/new OIDs, including when later Git work has moved HEAD. Revert
continuation does not guess the reverted source from the current first parent;
restoring historical provenance across an interrupted multi-source revert still
requires explicit persisted source identities. This change does not implement
abort/skip cleanup: discarding resolution evidence must be distinguished from
unrelated checkpointed edits that survive the control operation.

### In-place three-way file merges

A native `git merge-file` overwrites its first file on a clean merge and
can write conflict markers on exit 1 through 127. For an absolute path in the
checkout or a plain path with an explicit absolute `-C` at its root, the
worker restricts the next ordinary commit to exact surviving checkpoint lines
on that path. The commit supplies the immutable result. The worker never
rereads the merge inputs to infer who wrote a resolution.

Stdout and object-ID mode, binary rejection, ambiguous working directories,
unknown options and outside paths provide no overwrite evidence. The receipt
is held in memory per worktree. A restart loses it. Repeated text uses the
existing ordered checkpoint diff and cannot multiply one claim to cover new
copies. Later edits require their own evidence.

### Three-way helpers that stage a result

A traced `merge-index` or `merge-one-file` can identify a regular-file
three-way merge when all three object names and modes are present. The
standard helper must stage the same path through `update-index`. A custom
merge program must run `git add -- <absolute-output>` in that checkout.
For `mergetool` the supported shape names one plain path after `--` and
stages it through `git add`. Tool names, temporary files, backups, conflict
markers and stage IDs never supply an author.

The worker checks the repository and default index lock before restricting
the next ordinary commit to existing checkpoint evidence on those paths.
Git's ordered helper wait can confirm success when the direct writer's
exit is still in transit. A reported failure vetoes the result. With
`merge-index -o`, successful paths can survive another helper's failure.
A dashed helper yields the Unix listener at launch so its children can
connect. If the last writer arrives after its parent, the worker can still
recognize its own successful invocation inside the launch and wait times.
It requires the same worktree, an exact lock, and a complete direct writer.
The parent never runs twice. At most 64 unresolved last targets are kept,
and the next observed commit in the family invalidates pending matches.

At most 128 named results are kept per command. Missing receipts, mixed
repositories, alternate indexes, absent stages, mode changes and ambiguous
writers are outside this guarantee. No index or tool result is reread.
This in-memory restriction does not reconstruct provenance of input blobs
or persist across restart.

### Directory difftool edits

A single literal worktree path in `git difftool --dir-diff --extcmd=...
HEAD -- <path>` can reach an external program as a symlink or a temporary
copy. The root must report launching the selected program with the paired
left and right directories. The path must be absolute inside the worktree
or relative to an explicit absolute root `-C`. The worker never opens the
temporary files. Tool failures and concurrent edits can leave changed
content even when Git returns an error.

The trace shows exposure, not who edited the file or whether Git copied
it back. At the next ordinary commit, retain exact checkpoint evidence on
that path if the committed bytes differ from the latest checkpoint. An
unchanged file, a comparison that never started and unrelated paths keep
their ordinary treatment. A later uncheckpointed change on the exposed
path cannot be distinguished from a tool edit. Capture a fresh checkpoint
for new work. Other modes, ranges, directory pathspecs, globs, multiple
paths and configured tools without a direct executable receipt remain
outside this in-memory guard.
