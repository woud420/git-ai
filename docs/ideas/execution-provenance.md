# Who asked for a change, who ran it, and what survived?

Status: proposed — 2026-12-26

A reviewer looking at a line should be able to ask three independent questions.
Which evidence supports its attribution? Which execution produced the edit? What
request, if any, was that execution serving? Answer each to the depth the evidence
allows. A commit can have a known author, an associated session, no surviving AI
lines and an unknown requester.

## Evidence available today

Inspected at `403379a2b03c22cac37ea7910de406ef1f97fef8`. The
[checkpoint contract](../contracts/checkpoint-interface.md), [storage contract](../contracts/persistence-model.md)
and [telemetry contract](../contracts/telemetry-streams-summary.md) remain authoritative.

| Source | Reuse | Limit |
| --- | --- | --- |
| [Checkpoint request](../../src/model/checkpoint_request.rs) and [delivery](../../src/model/checkpoint_delivery.rs) | Trace, kind, scoped files, base, agent and optional stream source. Use the existing delivery identity for replay. | Delivery proves receipt according to its contract. It carries no authenticated requester. |
| [Working log](../../src/model/working_log.rs) | Agent tool, native ID and model, checkpoint time, author, trace and attributed ranges | A model label may be requested or unknown. The agent tool alone identifies no build. |
| [Authorship metadata](../../src/model/authorship_log.rs) and [serialization](../../src/model/authorship_log_serialization.rs) | Session and legacy prompt maps, human records, attestations, base, schema and Git AI version. Use `referenced_session_ids`, `generate_session_id` and existing composite keys. | A metadata entry can survive with zero lines. Git AI version describes the recorder. Neither a human author field nor Git identity proves who asked. |
| [Note writes](../../src/operations/git/notes_api.rs) | Successful single or batch writes for the configured SQLite, Git notes or HTTP backend | Rewrites can supersede an association. A failed write supplies no new durable association. |
| [Stream state](../../src/model/repository/streams_db.rs), [worker](../../src/operations/daemon/stream_worker/process_session.rs) and [attributes](../../src/model/metrics/attrs.rs) | Internal and external session and parent IDs, stream kind, path-scoped progress, session events, event times and trace fields | Stream watermarks track reading. A generated event trace need not identify an edit. Shared sources may omit identity. |
| [Git identity](../../src/operations/git/repository/identity.rs) | Existing author and committer resolution where applicable | A configured default can change. Prefer recorded commit fields for historical facts. |
| [MCP and skills](../../src/metrics/local_stats/mcp.rs) | Explicit client-supplied skill relationships, where present | A skill load or a call in the same turn cannot establish which lines it produced. |

### Integration coverage

* [Codex](../../src/operations/streams/agents/codex.rs) can distinguish a child
  rollout from the session supplied to a hook. Use the external child identity
  and the explicit subagent parent. A fork without delegation has a different
  relationship. Read a reported client version or turn model only from its
  own event. [Identifier times](../decisions/2026-12-26-codex-identifier-times.md)
  are unsuitable for assigning a turn.
* [Claude](../../src/operations/streams/agents/claude.rs) can provide native
  message, parent and tool-use evidence. Retain response model and version
  only when a record identifies what each value describes.
* A [Copilot telemetry row](../../src/operations/streams/agents/copilot_otel/rows.rs)
  distinguishes conversation, requested model, response model and tool call.
  Require an explicit mapping to a hook session. A conversation, editor window,
  machine and account are separate namespaces.
* For Cursor, OpenCode, other adapters and generic hooks, use only fields the
  adapter actually exposes. Default every optional version, human and linkage
  field to unavailable. Introduce mappings with versioned fixture tests before
  using a new source. No current adapter above authenticates the person at
  the keyboard through a session identifier alone.

## Recommended model

Adding requester and harness fields to each note is small and portable, but
loses changing turns and multiple contributors, repeats personal data across
rewrites and requires changes to every reader. Prefer **local relationships**
with optional lookup from existing records. This costs indexed storage, joins
and reconciliation. It leaves old notes readable, bounds disclosure and lets
evidence expire independently. First ship a request reference and an explicit
execution-to-checkpoint join. Defer manifests, portability and remote export.

Each v1 fact has a local ID, repository authorization scope, subject, relation,
object, source namespace and stable source key, evidence kind, observed time,
optional occurrence time and precision, and an optional superseded fact ID.
Use typed columns and versioned payloads. A missing field has a reason such as
unavailable, withheld, expired or conflicting. Unknown versions remain unread.
The following keys are conceptual, with opaque, scoped identifiers.

| Entity | Key and meaning |
| --- | --- |
| Principal | Issuer, tenant and stable subject. A local assertion also includes workspace namespace. Display names and email are mutable labels. |
| Request | Issuer and request reference, or a random local ID. May cite a ticket, parent request, schedule or automation trigger. Keep a protected prompt reference only with separate consent. |
| Session | Tool, native authority, instance or account scope and external ID. Preserve the existing internal key for local joins. Never equate truncated keys across scopes. |
| Execution | Session, producer-supplied run or turn ID and evidence revision. If absent, assign a local ID tied to a durable event and leave other events unjoined. Split on explicit context changes. |
| Edit | Repository family, worktree identity, checkpoint trace and delivery identity. Bind from a captured invocation or tool-use correlation. |
| Record | Repository identity, object format, exact commit OID and written record revision. Ranges come from the current record at that revision. |

A request can initiate several executions. An execution can serve multiple
requests only with explicit edges. A session can continue, fork or delegate.
Retain distinct typed relationships for each. Resuming a session keeps its key
and starts a new execution. A fork gets its own key and can cite a parent
without inheriting requests or credit. Separate machines can correlate only
with an explicit common authority and consent. Otherwise preserve local IDs.

### Human roles and evidence

| Role | Acceptable evidence | Interpretation |
| --- | --- | --- |
| Requester | Authenticated request event with subject and creation time, signed delegation with scope and validity, or explicit local user assertion | Record the trust class. An agent's self-report alone leaves requester unknown. |
| Prompt contributor | Per-turn authenticated actor or explicit local assertion with event time | Multiple people may contribute. A later actor does not replace the originator. |
| Reviewer or approver | Review event for an exact revision with actor, decision and time | Approval covers that revision only. |
| Git author and committer | Separate fields and dates on the recorded commit | Self-asserted by default. Store independent verification evidence separately if available. |
| Publisher | Authenticated publish receipt identifying actor, destination, revision and time | A service can publish for a person. Keep both principals only with delegation evidence. |

Preserve authenticated, delegated, locally asserted and unavailable states.
Keep competing sources and display conflicts with provenance. A local claim
cannot override an authenticated claim. Even two authenticated claims can
conflict. Retain both and withhold a unique answer until explicitly resolved.
Never infer people from the OS account, configured email, calendar proximity,
repository owner or agent name. A scheduled job can have only a trigger.

### Capture and queries

On each consented turn or change, retain the integration, harness distribution,
observed version and build, model provider, requested model, observed model
and snapshot, and the observation source for each. Preserve a new revision
when model, harness, person, permission profile or configuration changes.
If a source reports a version after an edit with no explicit association, leave
the earlier execution unknown. Never query the installed binary for past versions.
Only versioned, allowlisted public component names, versions and sanitized
manifest fingerprints are eligible. Never fingerprint a raw environment,
instruction body, private path, secret or low-entropy prompt.

Deduplicate by scope, source, source event ID and revision. Exact replay is a
no-op. Conflicting payloads under one key enter conflict state. Out-of-order
edges wait for their endpoints within a bounded retention period. A correction
supersedes a fact and leaves the earlier observation time intact. No timeline
join based on nearest event time is permitted.

To answer “what survived from request R at revision C?”, follow explicit
request → execution → checkpoint edges and resolve their existing attestation
keys in C. Return separate sections for session activity, associated commits,
surviving paths and ranges, and missing evidence. Count each range in a given
revision once, even when two requests share an execution. Reverse the same
joins for “why is this line here?” Never expand a session-only association to
all of its lines.

Partial staging contributes only committed ranges. Pending edits stay in the
working log. A revert can leave historical links while eliminating every live
range. Amend, rebase, cherry-pick and squash retain links to their original
commits and add new ones only through proven rewrite mappings and successful
writes. Re-evaluate ranges from the resulting notes. Aggregate a revision set
only with explicit deduplication rules. A patch ID alone cannot establish
ownership. Keep known-human evidence separate from untracked boundaries.

## Persistence, privacy and failure

1. Keep versioned, indexed facts in a local, opt-in extension of the existing
   metrics store, excluded from generic upload and queried under the same
   repository authorization as the source. Reuse stream watermarks and the
   existing session history. An old installation starts with empty tables.
   No old commit or event requires rewriting.
2. An asynchronous worker consumes existing checkpoint and stream evidence.
   After successful note writes it processes only confirmed entries for the
   active backend. Snapshot the operation identity and completion time from
   existing evidence. Never sample a later HEAD. Add no work to critical trace2
   ingestion, synchronous Git wrapper, checkpoint acknowledgment or ref discovery.
   Bound batches by rows, bytes and time. Use indexed lookups and existing
   batch readers with a fixed Git call budget and no per-item Git operations.
3. A note and an optional local projection have separate failure boundaries.
   Append facts and advance their own progress atomically. Retry bounded work
   from durable inputs on restart. If a crash loses the notification, reconcile
   only captured keys from durable evidence. Mark gaps unknown if none remains.
   Never roll back authorship, advance stream consumption on behalf of another
   consumer, or acknowledge side effects early. A failed HTTP batch with
   uncertain partial success produces no inferred successes.
4. Require repository allowlisting and independent consent for these new
   relationships. Default off. Deny on missing scope or revoked permission,
   including reads and queued sends. Keep request references opaque and local,
   protected by store access controls. Exclude text, prompt URLs, credentials,
   tool arguments and full environment dumps. Personal identifiers need
   separate consent. A protected prompt reference inherits source access and
   expiration, with no automatic fetch.
5. Expire each link at the earlier of source expiration and the configured
   local limit. Remove dependent references, pending exports and indexes on
   deletion. Use a scoped deletion watermark to prevent replay resurrection.
   Existing notes and statistics retain their own contracts. Disclose that
   remote copies require separate deletion. Portable export would require an
   explicit, redacted, versioned bundle and a reviewed sharing policy.

### Optional telemetry

Treat an [OTLP commit link](https://github.com/acunniffe-oai/git-ai/blob/5f96094f648a6178da84dc1ff87c95053ca6888b/docs/otel-commit-links.md)
as a projection. The initial event can link a supported native agent session to
a written commit at operation time. A separate exporter would require explicit
repository, destination, authentication and identity consent. No automatic
activation from a stored key or modification of agent telemetry. Exclude
subjects, bodies, email, raw paths and arbitrary attributes. Export failure
must leave the local query intact.

Map local `claude` to `claude-code` only in the collector schema. Preserve
Codex and Devin names where supported. Join on the native external ID in the
proper tool and authority namespace with a documented vendor mapping. Retain
parent identity separately. Reject placeholders. The internal `s_` session
key, Git AI `t_` checkpoint trace, vendor chat/window IDs and OpenTelemetry
trace/span IDs are distinct. A missing mapping produces an unlinked record.
A turn's cost belongs to its unique usage event. A session linked to four
commits contributes its total once. Without an evidenced allocation show
session cost separately and leave per-commit cost unknown.

## Worked examples and regression plan

| Test first | Facts the result must preserve | Claims to reject |
| --- | --- | --- |
| Unit, two humans in one session | An authenticated requester opens R. A locally asserted contributor changes the prompt on turn two. A reviewer approves C only. | Replacing the requester or applying the approval to an amend |
| Unit, scheduled task, missing or conflicting actors | A scheduler triggers work without a requester. Two inconsistent assertions remain visible. | Selecting the OS user or last writer |
| Unit, delegation and resume | A parent delegates one request to a child. The child resumes on a new model and build. A separate fork starts with unknown intent. | Backfilling versions, transferring intent through lineage alone |
| TestRepo, two sessions, two commits | One execution edits two files, only one staged. Another execution also contributes to C. D later receives the pending file. | Counting unstaged lines on C, multiplying costs, converting untracked edits to human |
| TestRepo, rewrite then revert | Check amend, rebase, cherry-pick and squash mappings, then remove the only surviving range. Preserve the historical association. | Counting a removed range or attributing solely from session activity |
| TestRepo, each backend and offline restart | Delay stream evidence, duplicate a delivery, fail a note write, crash after a successful write and replay. Compare exact notes and existing metrics. | Synthesizing missing facts, losing attribution, blocking other families |
| Unit and TestRepo, privacy | Disable export, fail the collector, revoke access, delete and replay. Check zero prohibited sends, bounded retries and absence of sensitive fields. | Uploading credentials or re-creating a deleted identity |

## Reviewable implementation sequence

These are proposal slices. Adoption requires a separate decision record.

1. **Version local evidence and consent.** No dependencies. Migrate an empty
   and an existing database, reject unsupported versions and prove default-deny
   behavior, local-only access, deletion and replay protection.
2. **Link one request to an observed execution.** Depends on 1. Accept one
   explicit typed request source, record trust and conflicts, test empty,
   scheduled and multi-person turns. Leave unavailable fields absent.
3. **Relate execution to captured checkpoints.** Depends on 2. Verify exact
   edit joins, version changes, late events, child sessions, resume and fork
   without changing trace2 ingestion or checkpoint acknowledgment.
4. **Query survival at a revision.** Depends on 3. Check all backends, partial
   staging, rewrite/revert, bounded replay, deduplicated ranges and unchanged
   human/untracked attribution. Show gaps to the caller.
5. **Qualify a separate export projection.** Depends on 4 and approval of the
   collector and cost contracts. Use a local mock collector to prove opt-in,
   redaction, retry limits, deduplication and no double counting. Keep the
   minimal local implementation usable without an exporter.
