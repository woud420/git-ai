# Persistence Model

Each fact below names its durable owner, derived copies and implementation.
A new writer or store must update this contract; process mutexes and family
sequencing do not imply cross-store atomicity. See
[state-ownership.md](../architecture/state-ownership.md) for execution ordering.

## Facts and authorities

| Fact | Durable owner / derived copies | Implementation and recovery |
|---|---|---|
| Authorship notes (sqlite backend, default) | `notes-db` local-primary rows; Git copy at `refs/notes/ai` (only if exported/migrated); existing legacy refs remain a read fallback that can populate cache rows | `operations/git/notes_api.rs`, `operations/git/notes_store.rs` (`SqliteNoteStore`); local rows are never cache-evicted. |
| Authorship notes (git_notes backend, opt-in) | Repository `refs/notes/ai`; this backend's reads/writes do not use notes-db | `operations/git/notes_store.rs` (`GitNotesStore`) delegates to `operations/git/refs.rs`. |
| Authorship notes (http backend, opt-in) | Remote service; notes-db queues pending writes and caches reads | `operations/git/notes_store.rs` (`HttpNoteStore`), `daemon/telemetry_worker/notes_flush.rs`; successful upload retains local rows. |
| Working checkpoints | Repository storage `working_logs/<base_commit>/`, checkpoint index journal and referenced content/initial-attribution files | `operations/git/repo_storage.rs`, `operations/git/repo_storage/checkpoint_journal/`; bounded decoded cache is derived and revision-checked. Rewrite/post-commit paths migrate or archive logs. |
| Pending checkpoint delivery | Versioned ready records in selected outbox root; applied delivery ID retained in a working-log checkpoint | `model/repository/checkpoint_outbox/`, `daemon/checkpoint_outbox_worker.rs`, `daemon/checkpoint.rs` (`execute_resolved_checkpoint`); replay re-enters family sequencing, checks recorded IDs/durability, and quarantines repeated failures. |
| Ref/worktree facts | Git refs/reflogs; daemon `FamilyState` and `RefCursor` are process-local projections | `daemon/ref_cursor/enrichment.rs`, `daemon/family_actor.rs`; asynchronous ingress offsets are hints, not universally exact start snapshots. |
| Transcript positions/session records | Streams DB | `model/repository/streams_db.rs`, `daemon/stream_worker.rs`; stream-specific watermark strategies track consumed input. |
| Transcript source/content | Agent transcript files are source inputs; redacted session events become derived metrics rows | `operations/streams/`, `daemon/stream_worker.rs`; checkpoint stream paths are validated in `daemon/checkpoint_stream_authority.rs`. |
| Metrics events/retry state | Metrics DB | `model/repository/metrics_db/`; retained history, age pruning and bounded upload retry queue. |
| Bash tool-use provenance | Bash-history DB | `model/repository/bash_history_db.rs`; control writers in `daemon/actor_coordinator_control_requests.rs`. |
| Legacy prompts/CAS queue | Internal DB | `model/repository/internal_db.rs`, `daemon/telemetry_worker/cas_flush.rs`; retained compatibility store. |
| Native jj evidence/registration/admission | Explicitly selected jj journal; immutable receipts and staged/current native records | `model/repository/jj_observation_journal/`, `operations/jj/`; evidence capture is separate from Git attribution. |
| jj observer intent | Daemon-owned observer-intent DB; runtime worker/job state is derived | `model/repository/jj_observer_intent/`, `daemon/jj_observer/`; persisted target/revision/enabled/blocked state. |
| User config and credentials | `~/.git-ai/config.json`, auth storage selected by configuration, and environment overrides | `config/`, `clients/auth/`; `CONFIG` is a per-process snapshot, while `Config::fresh()` reloads. API keys are persisted config fields, so not all serialization is redacted. |

Source paths beginning `model/`, `operations/`, `config/` or `clients/` are
relative to `src/`; `daemon/` abbreviates `src/operations/daemon/`.

## SQLite owners

Default internal paths may be overridden by the corresponding test/runtime
configuration. Exact resolution belongs to each owner's constructor.

| Store | Default path / schema | Access and writers |
|---|---|---|
| Notes | `~/.git-ai/internal/notes-db`, v2 | `NotesDatabase::global()` mutex; notes-store local/queue writes, cache imports and notes flush. |
| Metrics | `~/.git-ai/internal/metrics-db`, v11 | `MetricsDatabase::global()` mutex for event writers, telemetry, recovery and reingestion. Blame opens a read-only connection. |
| Pending metrics | `~/.git-ai/internal/metrics-db.pending`, created on contention | The daemon stages accepted batches with FULL synchronous writes. One replay worker transfers the oldest batch and its receipt together into the metrics DB before retiring that batch. |
| Internal | `~/.git-ai/internal/db`, v3 | `InternalDatabase::global()` mutex; compatibility prompt/CAS paths. |
| [Session links](../operations/commit-links.md) | `~/.git-ai/internal/commit-links.db`, v1 | Per-operation WAL connections with full synchronous writes. Capture follows note success. An independent worker persists prepared events and delivery outcomes. |
| Bash history | `~/.git-ai/internal/bash-history-db`, v2 | `BashHistoryDatabase::global()` mutex; Bash control recording. |
| Streams | `~/.git-ai/internal/transcripts-db`, v4 | Injected `StreamsDatabase`, `Arc<Mutex<Connection>>`; stream worker. |
| jj observation journal | Caller-selected path, v4 | Explicit `JjObservationJournal` connection; schema/registration/admission transactions. |
| jj observer intent | Observer-selected daemon path, v1 | Per-operation connections; exact-schema verification and revision-checked transactions in `model/repository/jj_observer_intent/mod.rs` (`{load,replace}`). |

The metrics inbox follows the canonical metrics file path. Keep both files
together during backup and recovery. A failed inbox write is a refusal.
Shutdown closes admission and waits for in-flight writes. It leaves queued
batches for startup replay so a blocked retirement cannot stall exit.
The daemon retries an interrupted transfer on startup. The destination's
single last-batch receipt relies on FIFO retirement under an immediate
inbox transaction. Never skip a failed head or drain batches in parallel.

## Local token accounting

Token accounting began in metrics schema 7. Schema 11 adds retention.
The following tables stay on this machine. Metric delivery, retries and
`git-ai reingest --all` never enqueue or upload these rows.

- `token_usage_sources` stores a hashed source ID, tool and parser version,
  the committed byte offset and cumulative parser state in a serialized
  cursor, observation time and retry state. The cursor records whether the
  last read reached EOF at a complete record boundary. Older cursors default
  to incomplete until the next successful read.
- `token_usage_entries` has one row per stable hashed logical identity. A
  foreign key requires a source. A correction reverses the saved contribution
  before updating the entry and incrementing its revision. For cumulative
  Codex reports, the hashed preceding report ID guards against computing
  a delta from a different predecessor across batch boundaries.
- `token_usage_buckets` sums counts, messages and cost by UTC five-minute
  interval, tool, model and embedded pricing snapshot hash. Empty buckets
  retain their revision. Queries should select positive message counts.
- `token_usage_retired` keeps only an opaque key and its bucket time. It has
  no link to a source and carries no counts, model or cost.

Parsing takes at most 256 records and 4 MiB before taking the write lock.
Preparation validates normalized entries, calculates prices and serializes
the next cursor. An immediate transaction checks the starting cursor, writes
the source, entries and bucket deltas, then advances the cursor. Failed
writes and integer overflows roll back the whole batch. A retry after a lost
acknowledgement must match the saved cursor and the final value of every
entry. Stale writes fail.

The embedded catalog quotes USD per million tokens. Numerically this is
micro-USD per token. Preserve six decimal places in the rates and round the
sum once per entry to the nearest whole micro-USD, rounding halves up.
Reasoning is already in output. An unknown price is NULL. Replay of an
unchanged entry preserves its initial estimate. No raw records, provider IDs
or source paths are required.

### Retention and privacy

Keep detailed entries for 90 days from the message timestamp and totals
for 365 days from the start of each five-minute UTC bucket. After 90 days
the aggregate is fixed. Removing detail saves the opaque key atomically so
that replay, copying a transcript or losing a cursor cannot count that entry
again. A first backfill of older history can still contribute once within
365 days. Older buckets and their keys expire together. The same age
limits apply when reading an old transcript.

The daemon checks daily and on startup when due. A separate connection
removes at most 256 rows per transaction and yields between batches. A
failed batch rolls back and retries after one minute. The completion time
is saved only after cleanup finishes. History can expire with transcript
streaming disabled.

With a registry available, the daemon checks 32 registrations at a time.
It checks collection policy before looking for a file. An inaccessible or
excluded path is never opened to establish absence. Any remaining copy
keeps a source active. After the first complete scan that finds a source
missing, its cursor stays for 90 days and until its last detailed entry
expires. A returning file reuses that cursor even if its size is unchanged.

Token tables exclude prompts, responses, tool arguments, paths, raw
transcript JSON and unmodified provider identifiers. These limits are
independent of the retention settings for ordinary metric events.

### Backfill local token history

Run `git-ai backfill-tokens` to read older registered Claude and Codex
transcripts. The command and the daemon share one token cursor per source.
Each batch checks current repository permission before opening a transcript.
Unregistered files and sources with no verified repository are skipped.
The command leaves session watermarks and metric upload state unchanged.

Progress reports source numbers and committed byte offsets. Press Ctrl+C to
stop or use `--max-batches N` to pause after N nonempty batches. Run the
command again without options to resume after a pause or crash. If a source
is shorter than its saved offset, check the file first. Use `--restart` to
replay sources from byte zero and apply corrections. Existing contributions
stay in place until a replacement batch commits. Replaying identical records
leaves totals unchanged.

### Read local token history

`git-ai usage` takes a single SQLite snapshot for activity and spend. Its
1, 3, 7 and 30 day reports use the stored five-minute totals once contributing
sources reach EOF and every usage event in the window maps to a saved
logical entry. A missing identity, partial read or gap keeps the whole report
on the previous raw-event calculation. Completed backfills can supply totals
even if no session events were saved.

The report uses saved entries for buckets split by the requested start time
or a weekly boundary. It counts distinct sources per displayed model and
uses session events to associate stored prices with repositories. A price
without a matching repository contributes to the overall total only.
Costs are summed as whole micro-USD before conversion to display dollars.

In a debug build, run `GIT_AI_USAGE_COMPARE_TOKENS=1 git-ai usage --json`
to check the old counts and per-entry rounded estimates against the saved
report. Standard error reports `matched`, `mismatch` or `incomplete`.
The comparison leaves the JSON output unchanged.

## Local Codex turn context

Metrics schema 8 pairs applied `codex_checkpoints` with `codex_completed_items`
in the `codex_checkpoint_turns` view. The worktree, common Git directory,
session and trace select the checkpoint. Conversation and tool-use ID select
the completion. `codex_turn_scopes` invalidates inconsistent worktree evidence.
Schema 9 also checks a supplied post-hook turn ID. A missing side never
triggers a session-wide or time-based guess.

Schema 10 adds skill context. The stream writer commits each completion
and `codex_skill_catalog` entry with its source metric. Deleting a source
removes its projection. The catalog and read operands use SHA-256 path
digests so joins survive redaction without
adding commands, paths or file contents to the projection. `codex_tool_exports`
records matching tool results for finished turns without observed native
skills. The importer retains one `skill_turns` row per scoped skill and turn.
Old rows lack the last observation time and cannot establish a strict order.
An undated native event leaves the end of the span NULL, including on replay.
The first dated event still supplies the time for frequency reports. Without
one, a skill is visible only by its turn and absent from period totals.

[Blame](../operations/README.md#show-codex-skills-for-a-line) checks current
collection policy, uses one read transaction and batches up to 128 keys per
query. It applies the retention cutoff even before cleanup. The checkpoint
and export tables expire by observation time. These projections are local,
outside the upload queue and independent of note persistence.

## Notes write/fallback contract

`operations/git/notes_api.rs` composes backend selection and fallback; its
`export_notes_to_git_refs` is called by `operations/commands/notes_migrate.rs`
when exporting SQLite local-primary notes to Git Notes.
`operations/git/notes_store.rs` provides concrete backend primitives. Existing asymmetries are
intentional compatibility behavior:

- **SQLite:** DB-first reads, then legacy refs fallback with best-effort cache
  backfill. `read_notes_batch` propagates refs errors; `read_note` and
  `read_authorship` use `Option` and suppress read errors.
- **HTTP:** writes queue locally and call `daemon/telemetry_handle.rs` (`submit_notes`) to
  wake uploads. Batch misses can fetch remotely before refs fallback. A refs
  fallback does not backfill the HTTP cache. This is an explicit store-to-daemon
  notification dependency.
- **Git notes:** `GitNotesStore` reads/writes only `refs/notes/ai` via the Git
  primitives. `refs/notes/ai-display` is disposable display materialization
  (`operations/git/notes_api.rs`, `materialize_notes_for_display`), not another authority.

`model/repository/notes_db.rs` (`upsert_local_notes_batch`) replaces local-primary content.
`cache_synced_notes` skips existing local rows. HTTP queue `UPSERT_NOTE_SQL`
updates content on conflict; unchanged content preserves synced/retry state,
changed content resets it. The cache predicate is not a universal priority rule
for every writer. Backend migrations use `operations/commands/notes_migrate.rs`; independent CLI
and daemon processes have no shared family-order guarantee.

### Refreshing a native note in the SQLite cache

After a native change to `refs/notes/ai`, run
`git-ai notes reconcile <full-commit-oid>` in an authorized repository to
refresh that single fallback entry. Native Git commands retain their ordinary
output and status. A warm hit can remain stale until the explicit refresh.
The command reads the committed notes tree at a pinned tip and checks it again
before writing. It accepts a single regular blob up to 8 MiB with v3 metadata
for the named commit and canonical attestation lines. The cache records a
digest of the common Git directory so linked worktrees share provenance.
A missing entry in a readable notes tree evicts only the matching fallback.
A missing ref is inconclusive. Repeating the refresh makes no further change.

Local-primary, unscoped legacy, remote, queued, leased and other-repository
rows are protected. Concurrent content changes abort the refresh. There is
no atomic transaction across a Git ref and SQLite, so a subsequent change
requires another refresh. No backend migration, HTTP request or deletion
tombstone is implied. The command refuses the HTTP and Git notes backends.
Git notes users already read the ref directly.

Notes and metrics retry queues allow up to six failed attempts before stopping
automatic upload
(`model/repository/notes_db.rs` (`dequeue_pending`), `model/repository/metrics_db/upload_queue.rs`); metadata
and retry times persist; terminal metric errors can stop retries earlier. Outbox application retries use process-local counters,
poll backoff and quarantine after five failures (`daemon/checkpoint_outbox_worker.rs`).
Daemon diagnostic logs have no durable retry queue and are best-effort after
dispatch (`daemon/telemetry_worker/daemon_log_upload.rs`). These guarantees do not make
arbitrary command effects or repeated content checkpoints exactly-once.
