# Which Codex turn edited this line?

Both tested Codex CLI builds exposed a top-level `turn_id` on the pre- and
post-tool hooks for direct patches and shell commands. Git AI kept the tool-use
ID and checkpoint trace, but the checkpoint metadata omitted the native turn.
For existing records, the matching completed rollout item supplies the turn
and its recorded edit interval.

## Observed result

Each run created one conversation, resumed it for a second turn, then committed
the edits together. The baseline at `story.txt:1` stayed unattested.
The two builds used the same scripted tool IDs in **different** conversations.

| Surviving lines | Tool-use ID | Rollout item | Turn | Recorded interval in ms, stable / preview |
| --- | --- | --- | --- | --- |
| `story.txt:2`, `pair.txt:1` | `call_first` | FileChange | 1 | 1287–1326 / 1295–1332 |
| `story.txt:3` | `call_shell` | CommandExecution | 1 | 1737–1737 / 1740–1740 |
| `story.txt:4` | `call_last` | FileChange | 2 | 2493–2511 / 2597–2615 |

For example, in [stable.json](stable.json) the note on `story.txt:3` names
`s_22ea8fdf5ecc63::t_51756e431fcb27`. Its checkpoint row names `call_shell`.
The matching completion and post-hook agree on turn 1. The first patch
has two file rows and one trace. All three edit traces are distinct.

## How to follow the evidence

1. Start with the original repository, worktree, path and line at the revision
   of interest. Preserve the full `session_id::trace_id` from the attestation.
   The session alone spans both turns. Group the AI checkpoint's file rows
   by that scoped key and require a consistent external session, tool-use ID
   and edit kind.
2. In the corresponding Codex stream, match `external_session_id` to
   `payload.thread_id` and `external_tool_use_id` to `payload.item.id` on
   `event_msg` → `item_completed`. Both captures had a null indexed tool-use
   ID on these **session events**. Read the payload in `event_json.v["0"]`.
   The presentation IDs printed by `codex exec --json` are different.
3. Require a successful item of the expected type. A `file_edit` maps to
   `FileChange`. The `exec_command` edit produced a `Bash` hook, edit kind
   `bash` and `CommandExecution` with exit code 0. Require one distinct
   nonempty `turn_id`. Cross-check the native hook ID when retained. The
   `UserMessage` item in that thread and turn provides a prompt reference
   in these single-prompt turns. Multiple prompts per turn were not tested.
4. Collapse duplicate evidence. A missing completion stays unknown until it
   arrives. A conflicting turn invalidates a previously unique match. Missing
   identities, the preset's fallback tool ID `bash`, a failed edit or an
   incompatible item leave the link unknown. Never choose by timestamp,
   file proximity, session alone or the last active turn.

For a child session, a parent hook may supply the session in the note. Use the
child thread only with an explicit binding from that checkpoint to a validated
rollout. Require matching stream and child IDs, `thread_source = subagent`
and `forked_from_id` equal to the parent. Never search siblings for the
nearest edit. The child collision in [verify.py](verify.py) is simulated.
[The stream registration test](../../integration/streams_e2e.rs) exercises the
parent/child split with two child rollouts. Neither CLI run spawned a child.

## Skill evidence

Turn 1 had four native `codex.skill_invocation` observations for three repo
skills. Alpha appeared as explicit and implicit. Each skill also had one
successful literal read of its catalogued `SKILL.md`. The native events carry
conversation and turn IDs without a tool-call ID. Keep their timestamps
separate from read intervals.

| Edit | Reads before | Reads after |
| --- | --- | --- |
| First patch | alpha | beta, gamma |
| Shell append | alpha, beta | gamma |
| Resumed patch | Skill telemetry unavailable | Skill telemetry unavailable |

Compare within the same conversation and turn. A read is before only when
its end is strictly earlier than the edit start, and after only when its
start is strictly later than the edit end. A native event is a point in time.
Equal endpoints, overlap, missing or reversed bounds and contradictory
timings give undetermined order. A unique turn can survive missing timing.
The shell intervals were recorded as points, so elapsed execution time
cannot be inferred. Turn 2 had its exporter disabled. Missing coverage
cannot establish zero skill use. Neither co-use nor ordering proves a skill
wrote a line.

## Capture and replay

Captured on macOS on 2026-12-29 UTC with [Codex CLI 0.180.0](stable.json)
and [0.180.0-alpha.5.1](preview.json), using Git AI `15aecf6fc` with
`test-support`. Each disposable TestRepo had an isolated daemon, metrics
database, Git-notes backend and fresh Codex profile shared with the daemon.
The underlying Codex process, tool execution, hooks, transcript writer,
OTLP exporter, checkpoint processing and commit were real. A scripted local
Responses endpoint selected the calls, following the
[skill capture approach](../codex-skill-invocations/README.md). These runs
measure recording behavior given those calls. They do not test model selection.

- Configure a local provider with a fixture model supporting freeform
  `apply_patch` and unified exec, `workspace-write`, approvals disabled,
  and trusted PreToolUse and PostToolUse hooks forwarding stdin to
  `git-ai checkpoint codex --hook-input stdin`. Use JSON OTLP over loopback
  with prompt logging disabled on the first turn only.
- Commit `story.txt` with `baseline` and three synthetic repo skills.
  Run `codex exec --json` with an explicit alpha mention. Interleave the
  three skill reads with the first two edits in [edits.json](edits.json).
  Resume the thread for the last patch and commit once. Compare the working
  log, checkpoint metrics, streamed completions, raw hooks and committed note.
- The captures keep only the disposable identifiers, event fields, shifted
  timing and synthetic data. The first telemetry event is at 1000 ms in each
  file. `hooks` projects matching pre/post fields once, `items` contains
  reduced completion payloads and `ranges` projects the note. `read_skill`
  and `skill_telemetry` are capture annotations. The edit commands are inert
  fixture inputs. No personal transcript, prompt body or skill content is needed.

Run from the repository root with Python 3 and no network or Codex install.

```sh
python3 tests/fixtures/codex-checkpoint-turns/verify.py
```

The verifier checks the captured IDs and intervals, double delivery,
out-of-order events and synthetic counterexamples. To exercise Git AI itself
with the normal Rust test dependencies available, run the following on macOS.

```sh
gmake test CARGO_TEST_ARGS='--test integration' TEST_FILTER=codex_checkpoint_turns
```

The [integration test](../../integration/codex_checkpoint_turns.rs) replays both
completed transcripts, applies the file states between hooks and checks the
persisted events, committed ranges and [local checkpoint links](../../../docs/operations/README.md#local-codex-checkpoint-links)
using fresh trace IDs. The SQLite tests also replay opposite arrival orders
across restarts and invalidate conflicting matches.

The [blame tests](../../integration/codex_checkpoint_turns/blame.rs) restore
synthetic catalog, command and exporter envelopes around the captured IDs
and relative times. They check [line context](../../../docs/operations/README.md#show-codex-skills-for-a-line)
across partial staging, amend, rename and revert. The production reader never
treats the fixture annotations as evidence.
