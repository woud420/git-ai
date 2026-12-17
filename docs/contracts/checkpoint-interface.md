# Agent Checkpoint Interface

The compatibility surface between AI coding agents and evidence-providing integrations and
git-ai. Agents integrate by invoking the checkpoint command around edits;
everything else (attribution, notes, stats) derives from these calls.

## Invocation

```
git-ai checkpoint <preset> [--hook-input <json>] [file …]
```

- `<preset>` selects a registered adapter under
  `src/operations/commands/checkpoint_agent/presets/`. The categories are:
  - **Production agent presets**: `claude`, `cline`, `codex`, `gemini`,
    `windsurf`, `continue-cli`, `cursor`, `cursor-background`,
    `github-copilot`, `amp`, `firebender`, `agent-v1`, `droid`,
    `opencode`, and `pi`.
  - **Compatibility and human-evidence presets**: `human` records an untracked
    pre-edit boundary; `known_human` records editor-evidenced human input and is
    not an AI-agent adapter.
  - **Test-only presets**: `mock_ai` and `mock_known_human` support deterministic
    integration tests and are not production agent integrations.
- Hook input arrives via `--hook-input` or stdin; UTF-8 and UTF-16 LE/BE are
  accepted (BOM/heuristic detection in `src/cli/git_ai_handlers.rs`).
  Each preset parses its agent's native hook JSON.
- Positional file paths scope the checkpoint; absent paths mean the preset
  decides (typically from the hook payload).

## Semantics agents rely on

- **Pre/post pairing**: presets fire an untracked (`human`) checkpoint before
  the agent edit and an `ai_agent` checkpoint after; the delta between them
  is what gets attributed to the agent/session/model in the hook input.
- **Missing pre-edit checkpoint**: an IDE can record the agent's edit as
  `known_human` before the agent reports it. An `agent-v1` `ai_agent` report
  takes that edit back when it names the file, its content is identical, the
  file's latest checkpoint is that `known_human` one, the two reports were made
  at most 3 seconds apart, and no pre-edit checkpoint for the request's files
  is pending. Earlier credit is kept. Within those limits the daemon trusts the
  agent's claim that it changed the file, so integrations should send the
  pre-edit checkpoint.
- Parsed hook events (preset output): `PreFileEdit`, `PostFileEdit`,
  `PreBashCall`, `PostBashCall`, `KnownHumanEdit`, `UntrackedEdit`
  (`src/operations/commands/checkpoint_agent/presets/mod.rs`).
- The orchestrator builds `CheckpointRequest{trace_id, checkpoint_kind,
  agent_id{tool,id,model}, files, stream_source, metadata}` and delivers via
  the daemon control socket (`ControlRequest::CheckpointRun`); the daemon
  applies it inside the per-repo-family serialized flow.
- Exit code 0 even when skipped (unknown repo, repository not in
  `allowed_repositories`) — agents must never fail a user's edit because
  attribution was declined. Skips print a one-line reason to stderr.

## Authorship format (downstream surface)

Checkpoint attribution eventually lands in a committed authorship record
through the configured storage backend. The record uses the
`authorship/3.0.0` serialization format
(`specs/git_ai_standard_v3.0.0.md`; serializer
`src/model/authorship_log_serialization.rs`): an attestation section (file
path, then `hash line-ranges` lines) + `---` + JSON metadata (prompts / humans /
sessions maps). Hash forms: bare 16-hex = prompt, `h_` + 14 hex = known human,
`s_…::t_…` = session/trace. Old-format records remain readable through the
sessions-cutover compatibility paths.

Known-human attribution is an evidence claim, not a fallback category. A
terminal recovery pass must not turn residual lines into `h_` attestations;
lines left uncovered after evidence-backed recovery remain unattested and are
reported as unknown or untracked. The rationale and schema implications are
recorded in
[`2026-09-04-preserve-unattributed-lines.md`](../decisions/2026-09-04-preserve-unattributed-lines.md).

## Stability rules

Preset names, the checkpoint CLI form, hook-input tolerance (encodings,
unknown fields ignored), the pre/post pairing contract, and exit-code
semantics are stable. New presets and new optional hook fields are additive.
Changes to retained presets or pairing semantics require compatibility review.
The extension-only `ai_tab` preset has been retired explicitly; see the
[upgrade guide](../operations/retired-ide-extensions.md). Stored legacy
checkpoint kinds remain readable.
