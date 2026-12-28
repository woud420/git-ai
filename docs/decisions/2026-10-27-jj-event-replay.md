# Native jj event delivery prerequisite (ENG-416)

Status: proposed — bounded delivery of observed native operations

The delivery API covers part of ENG-416. Shared ordering of Git commands, jj
operations and checkpoints remains pending. Native attribution stays disabled.

## Boundary

`JjAdmissionReplay` pins one registered source/workspace and its exact saved
admission frontier. It verifies all admissions from generation one through that
frontier, then delivers them in a second bounded pass. Each `next` call returns
`Verifying`, one `Admission`, or `Finished`. Each job selects at most one requested
packet beside the bounded latest/registration snapshot. It retains a bounded
per-head ancestry summary rather than all historical operations or receipt IDs.
Snapshots are released before returning.

The first pass checks every generation, including older complete v1 admissions.
Using only the newest complete v1 packet would prove the current native frontier
but could omit earlier observed branches and transitions. Both passes reuse the
existing native hash, original-baseline ancestry, exact generation/head links,
canonical packet and source/workspace checks. Linked v2 packets additionally
require their exact previous receipt. No event is delivered until the first pass
has closed at the pinned final receipt/cursor.

Pure dependency jobs perform zero Git/jj subprocesses or Git object lookups.
Physical source/workspace/policy checks occur at opening, between the passes and
at completed delivery. Each job checks its cooperative deadline and requires
the same repository allowlist and exclusions as at opening. A policy change
requires a fresh replay. A single owned SQLite connection and its snapshot
epoch bind both passes. External commits, moved databases, missing generations,
malformed native evidence, changed targets or cursors and short read budgets
require a new replay. The reader never skips a failed record or adopts
concurrent progress.
This uses the same ordinary SQLite continuity assumptions and limitations as the
[incremental observation contract](2026-10-27-jj-incremental-observation.md).

## Event identity and restart

`ObservedJjSegment::events()` exposes verified native operation evidence in its
deterministic parent-first order. `JjOperationKey` is the typed pair
`(source_id, full_operation_id)`, in a native namespace separate from Git Trace2
identities. Parent operation IDs and multiple integrated heads remain explicit.
The receipt carries reader profile, initialization receipt and original-baseline
scope. Neither arrival time nor current Git HEAD participates in that identity.

Complete v1 packets can repeat previously delivered operations. Reappearing
operations in linked observations also retain the same key. A replacement reader
starts at generation one, so a consumer must durably deduplicate source/operation
keys and record successful application separately. This API does not persist an
application cursor or advance the applied-attribution frontier.

An evidence operation is not proof that an action executed after registration.
A late branch can require old ancestry reaching the virtual root, outside the
original baseline's ancestry. Those dependency records keep their exact native
identities and per-head closures. Their delivery makes no new ownership claim.
Recorded predecessor candidates remain subject to the
[lineage unknown-case boundary](2026-10-27-jj-lineage-qualification.md).

## Remaining integration

The existing family sequencer orders Git commands by captured command start and
ordinal, and inserts checkpoints after its Trace2 drain fence. Its family actor
currently accepts normalized Git commands and checkpoint sequence bumps. Neither
mechanism alone proves where a native JJ checkpoint belongs in an operation DAG.

The next ENG-416 work must attach this delivery boundary to durable application
records and the repository-family consumer, join checkpoints through captured
source/workspace/operation identity, preserve two-workspace concurrency, and
deduplicate cross-source effects only when exact ref/object transitions prove
shared ownership. Git and JJ events with equal content remain independent without
that proof. Partial application and backend writes need their own idempotent
acknowledgment contract before an applied frontier can advance.

ENG-417 then introduces versioned checkpoint identities and immutable JJ workspace
bases. ENG-418 can connect pre/post checkpoints through snapshot/new/commit to
line-level authorship in the existing notes backends. The observer, Trace2
ingestion, installed runtime and attribution-enabled flag are unchanged by this
delivery API. No fake Git events or synchronous command wrappers are introduced.

## Verification

`gmake test CARGO_TEST_ARGS='--test integration' TEST_FILTER=jj_event_replay`
exercises two layouts, 257 native operations in two linked segments, complete v1
duplicate keys, refusal to bypass a missing old v1 generation, 70 linked
generations with no held snapshot at any yield, divergent heads/late-branch parent
edges, partial-consumer restart, native-history GC, short-budget refusal and
external cursor/epoch changes. Tests also assert that durable observation and
applied-attribution state do not change during delivery. The initial regression
run failed because the new replay API and event iterator were absent.

The tests exercise the delivery API on the saved evidence format. The separate
real-jj lane qualifies capture against jj 0.45.1. Replay does not publish
attribution records or change the installed runtime.
