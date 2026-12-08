# Codex skill capture on macOS, December 8, 2026

Codex CLI 0.171.0 emitted skill-use evidence that joined to the initiating prompt in all six positive single-prompt cases. Use **distinct turns with observed skill use** as the comparable frequency metric for this release. Preserve explicit and implicit as flags. One turn may have both.

The CLI, skills loader, shell tools, rollout writer and OTLP exporter ran normally against a fresh disposable repository. A scripted loopback Responses endpoint chose deterministic tool calls. This measures client recording behavior given a tool choice. Model selection quality and desktop multi-prompt steering are untested. Eight CLI runs used a disposable Codex home, a repo-scoped skill, JSON OTLP logs, a workspace-write sandbox, and disabled prompt-text telemetry. Setup committed the initial skill. Seven turns made no file changes. Git-ai runtime ingestion was outside this experiment.

| Case | Rollout evidence | Skill telemetry |
| --- | --- | --- |
| Catalog only | Skill available in instructions | None |
| Explicit prompt | One injected skill message with resolved path and definition | One explicit |
| Explicit name twice in one prompt | One injected skill message | One explicit |
| Model-directed read | One successful exec call and output | One implicit |
| Two reads in same turn | Two successful exec calls, distinct call IDs | One implicit |
| Explicit plus read | Injected skill and one successful exec call | One explicit and one implicit |
| Review wording | Successful read, review-only prompt | One implicit |
| Edit wording | Successful edit through the tracked source directory | None |

## Source contract

Import skill invocation records from a locally configured OTLP logs export. Join conversation.id and turn.id to rollout event_msg/item_completed carrying thread_id, turn_id and an item of type UserMessage. The fixture preserves the independent user item ID. Associate a specific prompt only when the evidence uniquely identifies it. If multiple user inputs share a turn, retain turn scope pending finer correlation. A session reference alone gives insufficient precision.

Observed skill attributes include name, scope and invocation type. The sanitized fixture retains all invocation log attributes from these runs. The client also supplied time, model, app version and originator. Neither an occurrence ID nor a skill revision or file path appeared in these events. An implicit event establishes recognized access and can include inspection. A repeated mention can yield one injection. Distinct shell call IDs distinguish reads in the rollout, but downstream tool calls cannot reliably reconstruct all skill invocations.

Use the joined turn context to resolve the worktree, apply git-ai's existing repository eligibility check in stream_worker/process_session.rs, and skip unresolved/disallowed contexts before persisting. An exporter receives events across projects, so configuring it alone grants no repository eligibility. Import only approved fields. A rollout-only mode can expose explicit injected-skill evidence with its coverage labeled. It cannot claim the coverage of native telemetry for implicit use.

For replay use agent, conversation, turn and resolved skill identity for turn-level counts, plus invocation type for per-type presence. One turn appears once in the combined report. If name/scope collisions cannot be resolved, retain the observed label and mark definition identity unresolved. Timestamps and tool IDs are insufficient to guarantee an exact count of all activations. Replaying the eight fixture projections twice gives six distinct positive turn/skill pairs across seven telemetry records.

## Version evidence

An explicit rollout embedded the resolved source path and the complete synthetic SKILL.md including metadata.version = "1.2.0". For this UTF-8 fixture extracting the wrapped bytes reproduced raw SHA-256 89a5d265061bdc31654529ba72c2964230433bc0379fa69160387dc37603c1a7 and the committed Git SHA-1 blob 9a148cf5bc256dd799271e7400461f7508a343e6. The edit control left both the repository commit and declared label unchanged and changed the working file's blob to 9acf2974ee03bdb1c123e1c9c42465437a49f89e.

For SQLite retain an optional declared version, exact content digest and its basis, and optional Git object format/blob ID. For repository revision links, store the skill source repo, commit and repo-relative path only with evidence that its tree entry matches the observed blob. Symlinks can lead outside the consuming project. Dirty/untracked content can have a calculable blob ID without a corresponding stored object or committed version. A current checkout cannot prove an earlier invocation's revision. Missing, partial, normalized or truncated historical bytes leave the exact file revision unknown. A digest of rendered text can be labeled separately. The entrypoint hash covers SKILL.md only. Use background processing and batching for any optional Git enrichment.

## Reproduce

Run python3 verify.py from this directory to check the saved normalized projections. To regenerate on macOS with the same CLI, run python3 capture.py, then python3 verify.py <printed-temporary-directory>. The latter verifies and rewrites observations.json for that run. Raw loopback logs and rollouts stay in the printed temporary directory. IDs in the fixture belong only to synthetic sessions.

[Codex telemetry contract](https://github.com/openai/codex/blob/main/codex-rs/otel/README.md) · [Agent Skills frontmatter specification](https://agentskills.io/specification)
