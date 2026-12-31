# Daemon Trace2 Ingestion Spec

Status: authoritative spec for how the git-ai daemon establishes exact
ownership of git ref transitions from trace2 event streams. Companion docs:

- `docs/architecture/rewrite-ops-spec.md` — what happens once exact transitions are known.
- `docs/attribution-fuzzer-spec.md` — correctness pressure.

## The problem: exact command ownership

The daemon learns about git commands asynchronously: git writes trace2 events
to a socket, the daemon reads them later. Git mutates refs synchronously
inside the git process. By the time the daemon processes a command, the repo
may have moved on — more commands, user edits, other worktrees.

Stock trace2 does not include created commit SHAs or complete ref-update OIDs
for most commands. A delayed trace2 root saying "git commit ran in repo X
with argv Y, exit 0" identifies *that a command ran*, not *which reflog
entries it produced*. Attribution requires the latter.

**Ownership rule.** A ref-moving command's transitions are exact if and only
if at least one of:

1. **Pre-command cursor** — the daemon held a reflog cursor (byte offset +
   anchor) for the relevant ref from *before* the command; entries appended
   after the cursor, matching the command's expected transition shape, belong
   to it.
2. **Immutable argv OIDs** — the command line itself contains full OIDs
   sufficient to identify the operation (e.g. `merge --squash <sha>`,
   `update-ref ref <new> <old>`, `cherry-pick <sha1> <sha2>`).

Otherwise the command is **not exact**: the daemon must fail closed for
attribution (no guessed authorship, no note migration) and may only use the
command as a *future baseline* — observe the current reflog ends so the *next*
command is exact.

Banned as ownership proof (each was tried and failed; see Postmortem):
reflog timestamps (seconds-resolution, not causally tied to a trace2 root),
commit/reflog message matching (messages collide), latest-HEAD guessing, and
daemon-ingress "start" offsets captured after the fact.

## Data path

```
real Git process (direct or via src/cli/git_handlers.rs; trace2 socket target)
  → socket listener (src/operations/daemon/socket_listeners.rs)
  → ingress coordinator (src/operations/daemon/actor_coordinator_ingest.rs)
      prepare_trace_payload_for_ingest: filters definitely-read-only roots,
      enqueues mutating roots with sequence numbers
  → TraceNormalizer (src/operations/daemon/trace_normalizer/mod.rs)
      groups frames by root sid; terminal event → NormalizedCommand
  → coordinator (src/operations/daemon/coordinator.rs)
      → family actor (src/operations/daemon/family_actor.rs;
        one actor per repo family = common git dir)
      owns ordered state for the family, including the RefCursor
  → RefCursor::enrich_command (src/operations/daemon/ref_cursor/enrichment.rs)
      consumes cursor-bounded reflog entries → cmd.ref_changes
  → analyzers (src/operations/daemon/analyzers/history.rs)
      classified semantic events → rewrite/post-commit side effects
```

Separation of concerns:

- The **normalizer** parses trace2/argv facts only. It never reads mutable
  repo state to synthesize missing command facts.
- The **family actor** owns all ordered, stateful reasoning: the ref cursor,
  the stash stack, pending operation state. Commands and checkpoints for one
  repo family are processed in arrival order.
- **Side effects** run only after enrichment, on exact data.

### NormalizedCommand

Facts: family/scope, worktree, root sid, raw argv, primary command, observed
child commands, exit code, trace start/finish timestamps, optional
`reflog_start_offsets`, operation-specific immutable OIDs from argv
(stash target, cherry-pick sources, revert sources), `ref_changes` (output of
enrichment), confidence.

`reflog_start_offsets` carries *claimed* command-start reflog positions.
Trust is decided at the cursor, not at ingress (see below).

## Ref cursor model

Per family, the cursor stores per-ref-key:

- byte offset into the reflog file (always at a line boundary)
- anchor: the full reflog record ending at that offset (old/new OIDs,
  message) proving the offset still belongs to the same reflog generation
- consumed offsets/anchors (entries already owned by earlier commands)
- in-memory stash stack and pending cherry-pick source OIDs

Ref keys distinguish `worktree:<git_dir>:HEAD` (per-worktree HEAD reflogs)
from `common:<ref>` (shared refs like `refs/heads/main`, `refs/stash`).

Robustness requirements (all implemented and tested):

- incomplete trailing reflog lines are ignored (a writer may be mid-append)
- a saved offset is honored only if it lands on a newline and its anchor
  matches the record ending there; otherwise the cursor is cleared
- offset beyond file length (pruned/truncated reflog) clears the cursor
- branch delete/recreate clears the stale cursor
- expiry/`reflog expire` invalidates via anchor mismatch

### Consumption

`enrich_command` consumes reflog entries appended after the cursor that match
the command's *expected transition shape* — per-command message-prefix
families (`commit`, `commit (amend):`, `rebase`, `reset:`, `checkout:`, ...)
and expected old/new OID constraints derived from family state and argv.
Matched entries move into the consumed set so the next command cannot claim
them. Multi-entry operations (rebase, multi-pick) consume contiguous spans
where each entry's `old` equals the previous entry's `new`. Message prefixes
and timestamps may *narrow* an already-exact candidate set; they are never
the proof of ownership by themselves.

If nothing matches: `ref_changes` stays empty, confidence stays low, side
effects skip attribution (fail closed), and the cursor advances to the
current reflog end as a baseline for future commands only.

### Seeding

Cursors come into existence at trusted observation points:

1. **Trace ingress capture** (best-effort): when the daemon sees a *live*,
   non-terminal trace2 frame for a mutating command, it captures current
   reflog ends and attaches them to the root as claimed start offsets. Because
   delivery is asynchronous, these claims may already be post-append;
   `command_start_offset_is_authoritative` only accepts a claimed offset if
   records exist after it and it does not move an existing cursor backward.
   An accepted-but-late offset can only shrink the window a command may claim
   (it can lose attribution, never steal another command's entries) — late
   capture is *conservative*, satisfying fail-closed.
   For a `commit` without a cursor, an offset rejected because no record
   follows it means that Git had already written the commit's entry. The offset
   then never seeds a cursor, but it selects the latest matching entry before it
   instead of an older commit with the same message. `commit --dry-run` and the
   options that imply it write no entry and never claim one.
2. **Checkpoints**: a checkpoint arriving at the family actor is a real,
   ordered causal observation; processing it establishes family state (and
   hence expected-transition inputs) for subsequent commands.
3. **Command completion**: after any command is processed — resolved or not —
   the cursor observes the current reflog ends as the baseline for the next
   command.

### Cold start

"Cold" = the repo was set up without trace2 (or before the daemon existed),
so no cursor predates the first traced command.

- The first traced command must process without crash, deadlock, or state
  poisoning.
- If it lacks immutable argv OIDs and no cursor existed, attribution may still
  recover when the command's own operation-specific reflog transition becomes
  visible during the bounded enrichment window. Matching remains exact: the
  daemon must find the command's own transition and never guesses from the
  live HEAD. If that exact transition remains unavailable, it fails closed for
  attribution and seeds the baseline.
- Subsequent commands are exact.
- Special case: first traced command whose argv contains sufficient immutable
  OIDs (e.g. `merge --squash <sha>`) is exact even cold.

## Operation-specific ownership notes

- **commit / amend**: expected HEAD transition with `commit`/`commit (amend):`
  message family; branch ref entry consumed alongside HEAD when they describe
  the same transition.
- **rebase**: consumes the contiguous HEAD span from original tip through
  final tip; `rebase --continue` of an in-progress rebase relies on
  family-actor pending state from the failed command's consumed prefix, never
  on reading `.git/rebase-merge` after the fact.
- **cherry-pick / revert**: source OIDs from argv when immutable; symbolic
  sources resolved only at a cursor-bounded boundary; pending source state
  carries across conflicted stop/continue.
- **stash**: the in-memory stash stack mirrors `refs/stash` mutations observed
  through consumed entries; `stash@{N}` resolves against that stack, not
  against the live ref at processing time. If a later operation already
  removed a push's log row, Git's cleanup after storing the stash proves
  that it occupied a slot. The normalizer also recognizes the direct
  `reset --hard` or reverse `apply` launch on the stash connection in case
  the child's own trace arrives late. The slot has no inferred object ID.
  A push with nothing to save runs no cleanup and adds no slot.
- **reset**: `reset:` message family, old-OID constraint relaxed (reset can
  move from any state); backward-reset detection happens downstream from the
  exact transition.
- **update-ref**: argv carries ref name and usually both OIDs (immutable);
  used by plumbing-based restacks (`commit-tree` + `update-ref`). Multiple
  same-command ref updates are correlated by OID first, with the command's
  time window only narrowing candidates.
  With `--stdin`, trace2 omits the transaction body. For a worktree, consider
  only the first unconsumed row per ref, adjacent to the recorded offset,
  inside the command window and with the exact reflog reason. Publishing HEAD
  requires one matching branch row. A target already owned by another ref
  may be a symbolic switch. Leave that evidence alone, as well as unpaired
  HEAD writes and partial batches whose accepted subset Git does not report.
  These checks narrow the existing best effort. They cannot recover the
  missing stdin or distinguish identical adjacent transactions, manufacture
  reflogs for unborn refs, or prove a rewrite from reflog maintenance.
- **pull**: decomposes into fetch + merge/rebase; ownership follows the
  underlying HEAD/branch transitions.
- **history** (`reword`, `fixup`, `drop`): one ref transaction writes the same
  subcommand message to HEAD and every moved branch; the command owns each
  unconsumed row with that message after the cursor. `--dry-run` writes no row
  and owns none.
- **merge-tree / commit-tree alone**: create objects, move no refs — no
  transition to own; nothing happens until a ref moves.
- **push / fetch / clone**: authorship sync side effects are keyed off argv
  remotes. Git Notes sync serves the `git_notes` backend and SQLite's
  compatibility fallback; a missing `refs/notes/ai` ref is a no-op, not an
  error. The `http` backend skips ref pushes and warms its remote-backed cache
  after pulls and clones. Successful `git fetch <remote>` calls reuse that
  backend-aware synchronization asynchronously, without changing `FETCH_HEAD`.
  This fetch support is best effort and requires repository collection opt-in:
  metadata errors are logged without failing Git or daemon completion.
  Only one explicit repository argument is supported;
  options, refspecs, implicit remotes, dry runs, and multi-remote forms do not
  trigger synchronization. Global options other than `-C` also skip sync,
  because command-scoped configuration can redirect the original transport.
  The HTTP warmer retains its existing bounded remote-HEAD/local-HEAD behavior,
  so it does not promise to cache every fetched
  commit. All other authorship reads and writes go through the configured notes
  backend.

### Bounded explicit path checkout

Successful `git checkout <full-oid> -- <path>` retires the selected file's
pending attribution when the source equals that worktree's prior sequenced
HEAD. A plain absolute path inside the recorded worktree qualifies; a plain
relative path requires an absolute `-C` that exactly matches the worktree.
Special filenames require explicit global `--literal-pathspecs`. Other global
options, ambiguous paths, multiple paths, and paths over 4096 bytes are skipped.

The normalizer records one bounded root-owned default-index write receipt from
existing Trace2 frames. Missing, invalid, conflicting, alternate-index, and
filesystem-monitor receipts skip the new cleanup. Monitor receipts can omit a
repository id and can describe a successful checkout that retains an edit.
No new ingestion IO or Git queries are added. The reducer uses only this
worktree's prior HEAD for the explicit form; other commands keep their existing
ref view. Another worktree's HEAD cannot supply a missing anchor.

The asynchronous worker requires one exact immutable source blob using a
metadata-only `cat-file --batch-check`, then reuses the working-log filter for
that exact path. It never reconstructs the command from later index/worktree
contents. The family sequencer preserves later checkpoints. Branch switching,
force/patch/ours/theirs forms, omitted sources or separators, pathspec files,
directories, and recovery from arbitrary sources retain their existing paths.
Native Git execution, output, and exit status remain unchanged.

### Index-only publication and explicit blob replacement

A successful root `read-tree` or `update-index --cacheinfo` /
`--index-info` can stage bytes that never existed in the worktree. The
normalizer uses the existing index-write receipt. In the ordered worker,
a matching default `index.lock` and repository consent mark the next
ordinary post-commit projection for stricter reconciliation. This adds no
Git calls or ingestion reads. The marker alone cannot grant attribution or
write a note.

For named cache entries Git supplies repository-relative paths. Repeated
writes accumulate up to 4,096 paths per worktree. Beyond that bound, for
opaque stdin, or after a tree read, the same guard applies to all projected
paths whose checkpoint and committed contents differ. The existing batched
tree read and historical checkpoint matcher determine which added lines still
have evidence. Unmatched committed additions stay out of adjacent recovery.
Working-log carryover and known-human boundaries retain their existing roles.

The marker lives in memory and is consumed by the next ordinary projection.
It cannot reconstruct inputs lost across a restart. No source-tree attribution
is inferred from stdin, sparse entries, conflict stages, alternate index files
or a later view of the index. Alternate-index publication, commands without a
root-owned default receipt and exact tree provenance remain outside this
profile. Flag and stat changes leave projection alone. Native Git still
decides whether a read, merge or removal succeeds.

### Bounded explicit restore discard

Successful `git restore --source <full-oid> --staged --worktree -- <path>`
(also `--source=<full-oid>`) retires the selected file's pending attribution
when the source equals this worktree's prior sequenced HEAD. The path must be
an absolute plain path within the recorded worktree, or a plain relative path
after an absolute `-C` that exactly matches that worktree. Special filenames
require the explicit global `--literal-pathspecs` option. Pathspec magic,
other global options, ambiguous syntax, paths over 4096 bytes, and multiple
paths are skipped. Magic cannot establish literal identity because inherited
`GIT_LITERAL_PATHSPECS` can make the same argument name a different file.

Restore participates in mutation fences so later checkpoints cannot be erased
by delayed processing. It captures no reflog offsets and adds no ingestion IO.
The normalizer retains one bounded index-write path from the root command's
existing Trace2 `index/do_write_index` region. Child/secondary-repository writes
cannot supply it; missing, invalid, or conflicting receipts fail closed. The
worker requires that receipt to name this worktree's default `index.lock`.
An alternate-index restore therefore cannot erase default-index evidence.
Root filesystem-monitor receipts also invalidate the discard proof, including
extension tokens emitted without a repository id: native Git can retain an edit
that the monitor reports as clean despite a successful index write.
The reducer uses only this worktree's prior HEAD; another linked worktree's HEAD
or a later live lookup cannot supply a missing anchor. The asynchronous effect
uses one metadata-only `cat-file --batch-check` to require an immutable source
blob, then removes only the exact file from existing working-log records.
The index and worktree are never read to reconstruct command-time state.

Both destinations are required: a worktree-only restore may leave attributed
content staged for the next commit. Index-only and worktree-only commands keep
their existing behavior. This profile does not recover attribution from older
sources or cover default/index sources, patches, directories, deletions absent
from the source tree, submodules, pathspec files, or sparse paths that Git skips.
Failed commands and commands without an exact source/worktree/index anchor leave
pending evidence untouched. Native Git output, index updates, and exit status
remain Git's responsibility.

### Aliased pulls

A plain Git alias such as `up = pull` launches a pull that runs its own fetch.
The daemon can read the fetch connection first. For a single non-shell
`git_alias` launch of `git pull` on the root connection, the normalizer keeps
the expanded arguments from that launch, even when the list is empty. A real
root command still takes precedence. The ref cursor still needs the matching
pull reflog span before attribution can move.

### Commands that `git submodule` runs in a submodule

Git gives each process it spawns a session id under its parent's, so the
checkout of `git submodule update` or the commit of `git submodule foreach`
shares the superproject command's root sid. Each child writes its frames on its
own connection, and the daemon can read them after the root has finished: on
Linux, `git submodule` often exits before the listener accepts any of its
children's connections. Grouping them under the root would then drop them.

So the trace connection rewrites the sid of such a child before any other
bookkeeping. When a descendant of a `git submodule` root starts with an argv
that names `checkout`, `commit`, `merge` or `rebase`, its sid, with `|` in
place of `/`, becomes a root sid. Its descendants follow it. From then on,
ingestion, the normalizer and the family actor treat it as a command run in
the submodule, processed once by the family of the repository it reports. The
root never sees its frames. The routing state is in memory, bounded, and
outlives the root. The daemon often reads a routed child's whole connection,
`atexit` included, before the ingest worker reaches its frames, so closing that
connection always queues a close marker, and checkpoint fences wait for it.

Ingestion captures no command-start reflog offsets for such a command, so it
adds no reads there. It is therefore enriched only when its family already
holds a HEAD cursor for that worktree, set up by a command run directly in the
submodule. Otherwise it fails closed and seeds no cursor. Collection policy is
the submodule's own, and a superproject gitlink change is not line-level
evidence for the submodule.

Other roots that run Git in submodules (`--recurse-submodules` options,
aliases of `git submodule`) and other child commands keep their existing
behavior.

## Reads must not sync

Production read commands (`show`, `blame`, `status`, ...) must not trigger a
hidden daemon sync or barrier. Tests use explicit sync immediately before
assertions; a barrier in production would hide races instead of fixing them
and cannot create missing command-start data anyway.

## Postmortem: rejected approaches

These were implemented, found unsound, and removed. Do not reintroduce.

1. **mtime-guarded worktree snapshots** (post-commit carryover): read the live
   worktree after git exited, guarded by `mtime <= git_finish_time`.
   Filesystem clocks are coarse; later writes land in the same quantum; the
   snapshot can capture the *next* operation's content. Replaced by persisted
   working logs + committed tree data.
2. **Live-worktree stash restore**: same race, same fix — reconstruct from
   stash objects + target head in isolation.
3. **Daemon-ingress offsets as proof**: a captured "start" offset may actually
   be post-command. Demoted from proof to conservative, validated hint (see
   Seeding); never primary evidence.
4. **Trace2 barrier / hidden read sync**: hides races; doesn't create data.
5. **Reflog timestamp matching as proof**: seconds-resolution, collides;
   allowed only to narrow already-exact candidate sets.
6. **Message matching without a cursor**: duplicate commit messages are
   ubiquitous. A cold commit uses its captured offset to choose between them.

## Bounded pending-attribution carryover for `mv`

The initial profile is `git -C <recorded-worktree-root> mv -- <nested-relative-path> .`.
The source may be a file or directory; its destination is the source basename
under that root. The final absolute `-C` must exactly match the recorded worktree.
Plain path components are required; special literal filenames additionally need
the explicit global `--literal-pathspecs` flag. No later filesystem lookup repairs
an ambiguous argument or a path alias. Git can interpret other destinations as
either a new name or an existing directory, so they are outside this profile.

The command must succeed and carry a root-owned Trace2 index-write receipt for
this worktree's default index. An alternate index can retain source-path staged
content in the default index, so its evidence is left untouched. The base comes
from this worktree's prior sequenced HEAD, never a family-wide or later HEAD.
Older serialized commands without the receipt remain ineligible.

The asynchronous handler rechecks collection opt-in before accessing the journal.
Processing renames the source prefix in pending checkpoint entries, preserving
their immutable blobs, attribution ranges, delivery identities, and session
metadata. Older destination-path entries are removed only when source entries
are present: a successful move without force proves that destination was absent.
Unrelated entries remain unchanged. Commit reconciliation still checks captured
content against the committed tree; equal-content copies receive no move evidence.

The mutation uses the existing durable, atomic checkpoint-journal rewrite. Any
`INITIAL` file makes the operation ineligible because it would require updating
two independent files. It also skips journals exceeding 4096 path entries or
1 MiB of path bytes. This first profile excludes force, dry-run, skip-error,
sparse overrides, multiple sources, other destinations, and ambiguous globals.

`mv` joins the family mutation sequence without collecting reflog offsets.
Receipt collection performs no IO; asynchronous migration adds no Git object or
ref queries. `tests/mv_carryover.rs` covers attribution, preservation, delayed
processing, linked worktrees, backends, and a constant subprocess budget.

Every other move, including a plain filesystem move, leaves the journal as it is
and is resolved when the commit is processed. `CommitRenames` reads the renames
Git detects in that commit with one `diff-tree` and re-keys the pending evidence
in memory. Evidence follows a rename only when its recorded content still shares
at least half its lines with the committed file. Destination evidence older than
the source's last claim is dropped, because the move overwrote it. Swaps, copies
and renames below Git's similarity threshold are not renames to Git, so they
gain no credit.

## Linked worktree recreation

A linked worktree's pending attribution is stored under the name of its
administrative directory, `<common-dir>/worktrees/<name>`. Git derives the name
from the last component of the worktree path and reuses it once the worktree is
removed or pruned. A new worktree at the same path, or at another path ending in
the same component, therefore receives the old name. State that Git writes does
not separate the two lifetimes: the directory is recreated with the same name,
its `gitdir` file is the same for the same path, HEAD can be equal, and the first
HEAD log entry has only a seconds-resolution timestamp.

The boundary is the checkout of a `git worktree add`. Git creates the
administrative directory with an exclusive `mkdir`, then checks the new worktree
out with a `git reset --hard` child that writes
`<common-dir>/worktrees/<name>/index.lock`. The daemon can read that child's
frames after the add has finished, so the trace connection routes it like the
commands of `git submodule`: a `reset` started under a `worktree` root becomes a
root of its own. For that routed checkout only, the normalizer keeps the
absolute `do_read_index` path as independent evidence of the administrative
directory if the `do_write_index` frame is missing. The two paths must agree
when both are present. A read never proves an index write for other effects.
This requires no new ingestion IO. When the checkout succeeded and the
receipt's common directory belongs to its family, the side effect archives every
pending working log still stored under `<name>`, using the `old-<base>` archive
that commits already use. Once the daemon has read the checkout's Trace2, the
family sequence orders the new worktree's checkpoints after the checkout, so a
delayed effect cannot archive them, and the removed worktree's earlier commands have
already been processed. Stash attribution under the name is kept, because it is
keyed by the stash commit.

A checkpoint can still reach the daemon before the checkout's Trace2 does: the
checkout may have exited while its connection waits to be accepted. That
checkpoint is sequenced before the checkout, and the checkout's effect archives
it with the stale logs, so its AI lines commit unattested. This fails closed. Nothing Git writes
separates the checkpoint from one the removed worktree made, and timestamps
cannot assign it. The integration harness therefore waits for each
`git worktree add` before the test continues, and a test that replays the add's
Trace2 after a checkpoint records the loss.

`worktree move`, `repair`, `lock` and failed checkouts keep the directory and
its attribution. A failing `post-checkout` hook fails the add after the
checkout, and the new worktree remains, so the archive stands. These forms keep
the old behaviour: `--no-checkout`, which runs no checkout; aliases, whose root
does not name `worktree`; loss of both index paths or conflicting receipts, including
filesystem-monitor and split-index receipts; a checkout whose `start` frame the
daemon reads before the add's; and a checkout whose Trace2 never reached the
daemon. An add run from a bare repository's root is not covered by tests.

## Test obligations

Deterministic tests must cover, at minimum:

1. a delayed first commit without a cursor claims its own entry, never an
   older commit with the same message
2. checkpoint-then-commit attributes exactly
3. cold first traced commit does not guess; seeds baseline only
4. partial trailing reflog line ignored; partial and full prune clear cursor
5. branch delete/recreate clears cursor state
6. symbolic ref movement after a delayed command does not corrupt attribution
7. immutable argv OIDs work cold (squash, cherry-pick, update-ref)
8. live worktree edits after commit/stash-pop do not leak into attribution
9. symlink/canonical path variants map to one repo family
10. no hidden sync before `show`/`blame`
11. daemon survives partial trace roots, socket close ordering, child trace
    traffic, and never deadlocks checkpoints behind unidentified sockets

Primary suites: `tests/daemon_mode.rs`, `tests/commit_tree_update_ref.rs`,
`tests/integration/rewrite_ops_attribution.rs`, ref-cursor unit tests in
`src/operations/daemon/ref_cursor/`.

## Bottom line

Exactness is structural, not heuristic: cursor, or immutable argv OIDs, or
fail closed. The unavoidable consequence — git-ai cannot attribute the very
first delayed write command in a cold repo from stock trace2 alone — is
missing information, not a bug. Every mechanism that tried to paper over that
gap (timestamps, messages, latest-state guesses, post-hoc offsets) produced
misattribution and was removed.


### Captured destinations for automatic notes pushes

Trace2 root transport frames, or the direct push child of a simple Git alias,
carry the actual destinations of a successful
user push, including every configured push URL. The normalizer records at most
eight distinct destinations of at most 32 KiB each; duplicates do not consume
additional slots. An unsupported, malformed or oversized transport invalidates
the entire captured set. This parsing runs inside the existing normalization
worker and adds no listener I/O, Git invocation or repository lookup.

Automatic notes delivery uses these captured destinations, so a later remote
configuration change cannot redirect the completed push's notes. Supported
frames are Git's quoted file receive-pack service, matching HTTP/HTTPS helpers,
and standard OpenSSH receive-pack arguments. Relative file paths retain parent
components and use the captured primary worktree root. Custom receive-pack or
SSH commands/options, unknown helpers, native transports without destination
frames, aliases with extra global options, and an explicit SSH port with a
relative remote path remain unsupported.
An incomplete capture reports an error through the existing command completion
path; it never falls back to later remote configuration. Explicit notes commands
retain their existing destination resolution.

Delivery retains the existing bounded transport timeout and retry policy and
attempts the other captured destinations if one fails. Network delivery runs
on the daemon's bounded blocking pool outside the family execution lock; only
the local notes merge takes that lock to serialize with post-commit writers.

The scheduler admits at most 128 requests (including active work), runs at most
four repository families concurrently, and allows eight distinct pending
destinations per family. Pending requests with the same worktree context
coalesce their destinations; different worktree contexts remain separate to
preserve worktree-specific Git transport configuration. Requests arriving
during an active delivery require a subsequent pass. Each admitted command
retains its own completion record, limited to 64 KiB of metadata; destination
strings retain the capture limit above. Overflow fails the new command through
the existing error/completion path without dropping earlier admitted requests.

Family-effect fences cover the full delivery lifetime, including queueing,
transport errors and worker panics. Checkpoints and subsequent commits may
proceed while transport is blocked, but family sync, global await, idle restart
and graceful shutdown still wait for delivery and its completion record.
