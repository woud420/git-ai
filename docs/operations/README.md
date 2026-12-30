# Operations

Local development, validation, and release notes for git-ai.

For explicit offline authorship exchange, see [companion notes bundles](notes-bundle.md).

See [optional OTLP session links](commit-links.md) for consent, event fields,
delivery failures and queue diagnostics.

## Local development

- `make dev` — build a debug binary, install it system-wide (same location as
  release builds), run `git-ai install`, and restart the daemon. This is the
  only supported way to run local changes.
- `make check` — run lint, format checking, and tests sequentially.
- `make test TEST_FILTER=foo` / `NO_CAPTURE=true` / `EXTRA_TEST_BINARY_ARGS`,
  `CARGO_TEST_ARGS` — test-suite knobs (see the root `Makefile`).
- Coverage: `make coverage` (see `../COVERAGE.md`).

## Daemon

The daemon starts on demand (no launchd/systemd registration). Sockets, locks,
and internal databases live under `~/.git-ai/internal/`; `GIT_AI_HOME` moves the
databases but not the sockets (see [install layout](install-layout.md)). `git-ai daemon`
subcommands and `git-ai status` cover inspection; `GIT_AI_DEBUG=1` enables
debug logging, `GIT_AI_DEBUG_PERFORMANCE=1` timing output.

For opt-in agent sandbox access to the trace socket, see
[sandbox socket permissions](sandbox-socket-permissions.md).
See [socket health checks](socket-health.md) for liveness warnings and limits.

Whole-file JSON transcripts (Amp, Continue, and Copilot) have a 64 MiB read
limit. Oversized files remain pending without advancing their transcript
cursor. To admit a larger file, set a positive byte limit with
`git-ai config set max_transcript_file_bytes 134217728` and run
`git-ai bg restart`. `GIT_AI_MAX_TRANSCRIPT_FILE_BYTES` overrides the file
setting. The limit also applies to transcript model probes; it bounds input
bytes, not the memory used by parsed JSON or the daemon as a whole.

Metrics flushes claim at most `max_metrics_flush_chunk_bytes` of queued JSON
per batch (8 MiB by default), before parsing or uploading. This applies to
both the daemon and `git-ai flush-metrics-db`. A single record above the limit
stays pending without a processing lock or failed-upload attempt; it can
block later records and cause `git-ai await` to time out. Increase the positive
limit with `git-ai config set max_metrics_flush_chunk_bytes 16777216` and run
`git-ai bg restart` to resume. `GIT_AI_MAX_METRICS_FLUSH_CHUNK_BYTES` overrides
the file setting. This bounds stored JSON bytes per read, not total RSS or the
serialized HTTP envelope size.

OpenCode and Copilot OTEL SQLite readers plan their batches from stored TEXT
byte lengths before loading payloads. `max_transcript_line_bytes` limits one
logical event, including its parts or attributes, and
`max_transcript_batch_bytes` limits the combined payload (both default to
8 MiB). OpenCode keeps messages with the same timestamp together; a group
that exceeds the batch limit remains pending. Oversized events remain
retryable without advancing the cursor. Raise the relevant positive limit
with `git-ai config set` and restart the daemon to resume ingestion.

## Local Codex skill counts

To import a completed Codex session, place a local OTLP JSON logs export next
to its rollout under the Codex sessions or archived sessions directory. Give
the export the same basename and the extension `.otel`. For example, pair
`rollout-…-<conversation-id>.jsonl` with `rollout-…-<conversation-id>.otel`.
A local collector can publish the completed export by renaming a temporary
file into place. Git-ai reads this pair during normal background transcript
discovery. Each file is subject to `max_transcript_file_bytes`. Codex needs a
configured logs exporter to produce the native skill events.

In `~/.git-ai/internal/metrics-db`, `skill_turns` contains one row per Codex
conversation, turn, observed skill scope and name. Use `count(*)` for distinct
turns per skill. Both `explicit` and `implicit` can be set. The workspace is
the allowed worktree root and the project is its common Git directory, shared
across linked worktrees. A unique user item in a finished turn supplies the prompt ID. A complete
skill injection with Codex provenance supplies the observed location, SHA-256
of the embedded entrypoint and optional YAML `metadata.version`. Missing
evidence leaves those columns null. These rows stay in local SQLite.

Run the frequency report for the current checkout, or combine all worktrees
of its repository for the last week. Omit the scope flags to include all
recorded projects in the selected period. Periods are 1, 3, 7 or 30 days
(default 30).

```sh
git-ai usage skills --workspace .
git-ai usage skills --project . --period 7d --json
git-ai usage skills turn <conversation-id> <turn-id> --json
```

Frequency groups by the observed scope and skill name across revisions. A
turn using two skills contributes two uses and, if both link to the same user
item, one distinct prompt. An unlinked turn still contributes to frequency.
Last use is the newest stored turn/skill timestamp. The turn lookup spans all
recorded history and returns location, full SHA-256 and declared version when
available. JSON timestamps are Unix milliseconds. Empty results have zero
counts or an empty skill list.

## Local Codex checkpoint links

Turn links are off by default. To collect new links for repositories in
`allowed_repositories`, enable the feature before editing with Codex.
Keep transcript streaming enabled and let the hooks register the local rollout.

```sh
git-ai config set feature_flags.codex_checkpoint_turns true
git-ai await
```

The local metrics database keeps the applied checkpoint and the completed
rollout item separately. The `codex_checkpoint_turns` view matches the
worktree, project, conversation and tool-use ID. A successful edit of the
expected kind supplies the turn and, when consistent, its interval in Unix
milliseconds. The [capture fixtures](../../tests/fixtures/codex-checkpoint-turns/README.md)
show two turns committed together, including one patch spanning two files.

When the post-tool hook also supplies a turn ID, it must agree with the
completion. The projection adds no upload events or note fields.
Old metrics lack the required scope and delivery evidence,
so enabling collection does not backfill them. A missed checkpoint notification,
missing rollout or conflicting evidence leaves the turn unresolved. Authorship
does not depend on these links.

Use `git-ai config set feature_flags.codex_checkpoint_turns false` to disable
collection and lookup. Removing a repository from the allowlist also denies
access. Neither action erases existing rows. Links expire with the earlier
source under `metrics_retention_days` (365 by default). Reads apply the cutoff
even before the next cleanup.

## Show Codex skills for a line

After enabling [local checkpoint links](#local-codex-checkpoint-links), use
`--show-skills` with a line range. Separate an optional revision from the
file with `--`. Use the path as it existed at that revision.

```sh
git-ai blame --show-skills -L 2,3 HEAD -- story.txt
git-ai blame --json --show-skills -L 3,3 HEAD -- story.txt
```

In the [two-turn example](../../tests/fixtures/codex-checkpoint-turns/README.md),
Codex read beta between a patch on line 2 and a shell edit on line 3. The
terminal shows `Read beta (after)` for line 2 and `Read beta (before)` for
line 3. The resumed turn on line 4 is outside the selection. Shared context
does not establish that a skill wrote a line.

Without a revision the terminal uses the working copy and JSON uses HEAD.
Ordinary blame stays unchanged. With the flag, JSON adds `codex_context`
keyed by the full `session_id::trace_id` values in `lines`. Each key refers
to one surviving checkpoint, even after a rename or rewrite. Human, untracked
and legacy lines without a Codex trace have no entry.

- `verified` gives the conversation, turn, edit tool ID, recorded interval
  and prompt ID when the observed user item is unique. `missing` means a
  local link is incomplete or expired. `ambiguous` means the evidence cannot
  establish one valid match. `unavailable` covers disabled collection, denied
  access and unreadable stores. A gap leaves the blame result intact.
- `native` lists [exported invocations](#local-codex-skill-counts) by scope
  and name with the captured version and SHA-256 when present. `reads` lists
  successful literal shell `cat` reads of a unique advertised `SKILL.md` in
  that conversation. Reads use the recorded path and command directory.
  A catalog listing alone is insufficient. A read does not imply invocation.
- `order` is `before` or `after` only when the observation is strictly outside
  the edit interval. Native repeats use the span from first to last observation
  for that skill. Ties, overlaps and uncertain timing are `undetermined`.
  With turn capture enabled, a skill with no dated event is visible on the
  turn but contributes to no time-based frequency report.

`skill_coverage` describes the native exporter. `observed` means at least one
native skill event matched. `covered` means the exporter recorded a matching
successful tool result for the finished turn and no native skills were observed.
It cannot guarantee a complete export. `unknown` means there is no positive
coverage evidence, even if a file read is visible. A resumed turn needs its
own evidence. A final export may arrive after the last checkpoint. `git-ai await`
drains queued work, so check again after the next import.

## Local MCP usage

`git-ai usage --mcp --period 7d` reports observed Codex and Claude Code tool
calls by agent, server and tool. Each session-scoped call ID counts once.
A Claude result joins by tool-use ID. Codex completion records carry the
outcome. Calls without an observed outcome appear as unknown.

Use `--tool get_issue` to select Claude's Linear tool and Codex connectors that
advertise `get_issue` as their action name. An exact native tool name such as
`linear.get_issue` also works. Use `--skill linear-issue` for relationships
involving a skill. In the aggregate report, the skill filter shows relationships
only. Both filters work together and with `--json`.

| Relationship in JSON | Counting unit |
| --- | --- |
| `skill_attributed_call` | Claude MCP calls carrying the named skill in `attributionSkill`. |
| `mcp_attributed_skill_invocation` | Claude invocations of `Skill` carrying the source MCP server and tool. The source identifies a tool by name. |
| `same_turn` | Distinct turns containing both the tool and the skill, counted once per session, turn, tool and skill identity for either agent. |
| `skill_read_before_mcp` | Turns where the skill read finished before the MCP call began. |
| `mcp_before_skill_read` | Turns where the MCP result arrived before the skill read began. |
| `undetermined` | Turns with both successful operations where repeated matches, overlapping intervals, tied boundaries or incomplete timing prevent a unique order. |

These three rows carry `"evidence": "observed_order"` in JSON. Each counts a
session, turn, skill and tool pair once. Stock Codex supplies completion times
and the command used to read the manifest. Git AI recognizes a successful,
literal POSIX-shell `cat` of an absolute `SKILL.md` path listed in the
session's developer skill catalog, including reads with multiple file operands.
Claude supplies timestamps on the `Skill` and MCP tool-use messages and their
successful results. Both agents need the relevant records in the reporting
window. Missing endpoints produce no order row. No additional hook is needed.

Use `git-ai usage --mcp --per-call <session-id> --tool get_issue` to see each
lookup alongside the successful skill reads in its turn, in chronological order.
Each read is compared with that individual call, even when the same tool or
skill appears several times. Overlaps, tied boundaries, conflicting timings
and missing timings yield `undetermined` for the affected comparison.
Claude's explicit skill attribution appears separately. Calls without a
verified interval appear last. Add `--json` for call, turn and read IDs and
intervals in Unix milliseconds. `--skill` keeps matching reads and calls
with either a matching read or matching explicit attribution.

Codex joins a completion's turn ID to the local skill import described above.
Claude joins each tool use to its result by ID, then groups uses with the same
`promptId` in that session. An acknowledged skill load or an explicit skill
attribution on an MCP call supplies skill evidence. Missing or conflicting
prompt IDs leave that use out of the turn count. Claude's evidence comes from
the selected reporting window. A turn can include several skills.

Observed order establishes chronology. The two attributed relationship kinds
require explicit client attribution. Their counts can overlap with the order
and same-turn counts. Server and tool names in the output
retain the spelling supplied by each client.

## Git transport

[Standalone send-pack notes export](send-pack-notes.md) documents the opt-in,
bounded metadata profile and its unsupported forms.

## Release

Release automation is configured in `.github/workflows/release.yml`. It can
build Linux x64/arm64 binaries, Windows x64/arm64 binaries and MSI packages,
macOS Intel and macOS Apple Silicon binaries and PKGs, and a macOS universal
PKG. Production signing and notarization depend on the configured release
environment and secrets.

This fork has version tags but has not yet published GitHub Release artifacts.
Build and install from source using the root README in the meantime. A successful
non-dry-run workflow can publish version-pinned `install.sh` / `install.ps1`
assets and the platform packages to this fork's GitHub Releases. The Nix flake
can be consumed directly from this repository. The repository also provides a
source Homebrew tap; stable release builds generate a binary Homebrew formula
and an embedded Chocolatey package. See [package-manager distribution](../../packaging/package-managers.md)
for installation, user setup, lifecycle, and release promotion.

[Retired IDE extensions: inventory and upgrade](retired-ide-extensions.md)
