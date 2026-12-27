# Optional OTLP session links

A link means a successful canonical authorship-note write associated a native
session with an exact commit. One commit can name several sessions, and the
same session can appear on several commits. Use session events for activity,
blame for surviving lines and the existing usage reports for cost. Counting
links measures none of those quantities.

This adopts the [September 29 link event](https://github.com/acunniffe-oai/git-ai/blob/5f96094f648a6178da84dc1ff87c95053ca6888b/docs/otel-commit-links.md).
This fork adds SQLite notes, independent consent, a separate bearer token and
a narrower payload. The existing stream, metrics, notes and retention paths
keep their own responsibilities.

## Configuration and consent

Export starts disabled. Enable the master `telemetry` setting only after
reviewing [all network destinations](../../data-privacy.md). Authorize each
repository with `allowed_repositories`. Supply these environment variables
to the daemon and any CLI process that writes notes directly.

| Variable | Required value |
| --- | --- |
| `GIT_AI_COMMIT_LINKS` | Exactly `1` |
| `GIT_AI_COMMIT_LINKS_ENDPOINT` | Complete HTTPS collector URL ending in `/v1/logs`. Numeric loopback also permits HTTP for local testing. Omit user info, query, fragment and secret path segments. |
| `GIT_AI_COMMIT_LINKS_TOKEN` | Dedicated bearer credential from your secret manager. Missing credentials leave eligible links queued. |

Restart the daemon with its new environment after changes. A login, API key,
notes URL or telemetry setting alone cannot select this collector. Unset the
opt-in and restart to stop capture and transmission. Existing rows stay local.
The active endpoint is checked again before delivery. A different destination
cannot drain old rows. The original worktree must still resolve to the same
authorized repository. If permission is withdrawn or identity changes, attempts
back off until the original authorization and identity are available.

## Event schema version 1

Each OTLP/JSON log record has `eventName`, string body and `event.name` equal to
`git_ai.session.linked_commit`. The scope name is `git-ai`. The decimal
`timeUnixNano` is the originating trace command's completion time, falling back
to capture time for writes outside that context. These are the only additional
string attributes.

| Attribute | Meaning |
| --- | --- |
| `git_ai.schema_version` | `1` |
| `git_ai.agent` | `claude-code`, `codex` or `devin` |
| `session.id` | Native ID from a session or prompt record. Reject empty, unsupported and placeholder IDs. |
| `git_ai.commit.sha` | Exact nonzero commit OID from the write |
| `session.parent_id` | Optional unique parent from the same repository's matching tracked transcript. A parent alone cannot identify its child. |
| `git_ai.repository.sha256` | Optional SHA-256 digest of the normalized origin or fallback remote. Local-only identities stay local. |
| `git_ai.commit.patch_id` | Optional stable patch ID of the original commit, ignoring Git replacement views. Empty or unavailable patches can still have a session association. |

Treat IDs and digests as linkable data. This payload excludes the remote URL,
worktree path, branch, author, email, commit message, prompts, tool data,
transcripts, source, patches, custom fields and usage totals.

## Storage and recovery

After a successful single or batch write through the notes API, the writer
inserts associations into a separate SQLite WAL transaction. HTTP backend
success follows the existing durable notes contract. The two stores cannot
commit atomically. A crash during the gap or an outbox write failure can
lose a link while leaving the note intact. Capture errors emit a warning and
increment a process-lifetime counter. Repair storage and repeat the original
note write if possible. Restart clears the counter without backfilling history.

Rows retain the worktree path for authorization, repository identity, endpoint,
native IDs, SHA, event time, prepared event and delivery state. A blocked row
stores a digest of the rejected credential. Successful rows remain for
deduplication. Protect this database and its WAL like other local history.
Uniqueness covers endpoint, repository, agent, session and SHA. Rewrites add
new SHAs even if the patch ID stays the same.

An independent daemon worker polls every five seconds. Each pass selects up
to 16 batches of up to 64 associations each, grouped by repository. The
existing batched Git log and stable patch-ID helper runs outside trace
ingestion. Prepared records are saved before sending. Retries preserve event
time and contents. A crash after collector acceptance can repeat delivery.
Collectors should deduplicate by association.

## Diagnostics

`git-ai status --json` includes `commit_links` when configured. Status uses the
daemon's destination when reachable. `git-ai await` requests a bounded flush.
Active remaining rows include failures and credential blocks. They, an
unavailable outbox or observed capture failures prevent successful completion.
Inactive rows belong to other endpoints and do not block the active one.

- Network errors, 429 and 5xx retry after two seconds with exponential backoff
  capped at 15 minutes.
- HTTP 401 pauses that destination, including new captures. Correct the
  credential and restart. Unrelated destinations keep their own queues.
- HTTP 413 splits a batch. An oversized single record remains failed.
- Redirects, other unsuccessful responses and partial rejections stay failed
  for investigation. There is no automatic retry for terminal failures.
