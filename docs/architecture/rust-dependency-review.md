# Rust dependency qualification

The current unconditional library graph has **37 strongly connected components** spanning **134 files**. The largest contains 11 files. The two largest cover observability and daemon analysis. One is a diagnostic feedback risk. The other is mostly collaboration among implementations of command classification. They merit different review decisions.

Run the [locked analyzer](../../tools/module-graph/README.md) against the two immutable revisions below. These measurements use rustc 1.100.1, Python 3.15.3 and the standalone Cargo lockfile. Each result was generated twice and compared byte for byte.

```sh
out=$(mktemp -d)
for revision in 129d4984333f99331924ab841f3d62f84c5e28b0 403379a2b03c22cac37ea7910de406ef1f97fef8
do
  mkdir "$out/$revision"
  git archive "$revision" src | tar -xf - -C "$out/$revision"
  python3 -B tools/module-graph/analyze.py "$out/$revision/src" > "$out/$revision.json"
  python3 -B tools/module-graph/analyze.py "$out/$revision/src" | cmp "$out/$revision.json" -
done
```

## Reconciling the historical comparison

| Scope | Files | Pairs | Cyclic files | Components | Largest | Peak fan-in | Cross-boundary |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Prior lexical summary | 508 | 2,125 | 203 | 23 | 44 | 209 | 33.0% |
| Historical, every resolved lane | 508 | 1,985 | 108 | 22 | 24 | 212 | 1,071 / 1,985 (54.0%) |
| Historical, production | 445 | 1,628 | 88 | 20 | 24 | 206 | 945 / 1,628 (58.0%) |
| Current, every resolved lane | 949 | 3,147 | 201 | 49 | 12 | 257 | 1,499 / 3,147 (47.6%) |
| Current, production | 652 | 2,231 | 134 | 37 | 11 | 249 | 1,204 / 2,231 (54.0%) |

The old lexical tool and raw edges were discarded. Exact edge-by-edge reconciliation is unavailable. These controls separate the changes we can measure from those we can only hypothesize.

- All 508 historical files attach to the module tree. Removing 53 test files, eight guarded files and two binaries leaves 445. Today those exclusions are 229, 66 and two. File growth alone cannot explain the size of the largest cycle.
- At the old revision 1,985 resolved pairs leave a gap of 140 to the lexical figure. The scanner reports 730 unresolved names, 313 globs, eight ambiguous references and 11,162 opaque macro sites. A text match, a module declaration or a prefix without a target symbol cannot prove an edge. Those site counts overlap at the pair level and cannot be added to the resolved count.
- Removing conditional code, binaries, tests and re-exports from the historical union removes 357 distinct pairs. It takes cyclic membership from 108 to 88 and the component count from 22 to 20. Neither lane selection reproduces the old 203 cyclic files or the 44-file component. A single unresolved return edge can join multiple components. The old 23 components do not justify assigning the missing 95 cyclic files to any specific cluster.
- Distinct incoming production references peak at 206 in `src/error/mod.rs` historically and 249 today. Including every resolved lane raised the old peak to 212, bracketing the reported 209. The previous inclusion and duplicate rules cannot be recovered.
- The boundary percentage depends on the ownership map. Collapsing all operations subsystems into one top-level directory yields 744 / 1,628 (45.7%) historically. The 33.0% figure has no surviving boundary map. Use the explicit same-rule comparison of 58.0% and 54.0% for these two snapshots.

The current run leaves 1,230 names, 513 globs, 25 ambiguous references and two out-of-tree test modules unresolved. It records one generated declaration and 13,856 macro sites separately. Every Rust file under `src` attached. Missing evidence can hide cycles, and configuration-specific edges can form cycles absent here.

## Review policy

Keep CLI dispatch above operations, orchestration above pure classification, and storage codecs below effect owners. Model values should reach adapters through explicit inputs. Surface domain failures at application boundaries. Diagnostic sinks must avoid recursive emission. In particular, a source dependency cannot authorize a synchronous Git wrapper, additional trace listener work or a per-file, per-commit or per-ref Git query. Require delayed trace replay, denied collection and unchanged command output for changes touching attribution. Preserve ordering, durable receipts and backend authority before considering an edge removable.

## Independent review scopes

Each entry names all member files under the indicated directory. The example uses source line numbers on the outgoing edges. The JSON contains source and target locations for every edge, including edges outside the example. The suggested cut is a starting point for investigation. These are proposals only. No production code moves in this qualification.

### 01 · `src/`

API, persistence and application errors convert both ways. Move conversions to the application boundary while preserving retry classification and exact messages.

- The member files are `clients/api/error.rs`, `error/mod.rs`, `model/repository/error.rs`.
- The example follows `clients/api/error.rs:12` → `error/mod.rs:43` → `clients/api/error.rs`.
- Review `crate::clients::api::error::ApiError` in `error/mod.rs:43` against `clients/api/error.rs:22`. The component spans `clients`, `error`, `model`.

### 02 · `src/`

Diagnostic sinks can feed their own exporter. Pass sink failures back as data and send them through a nonrecursive local reporter. Verify blocked upload isolation.

- The member files are `clients/api/logs.rs`, `clients/api/metrics.rs`, `model/repository/internal_db.rs`, `observability/mod.rs`, `operations/daemon/telemetry_worker/cas_flush.rs`, `operations/daemon/telemetry_worker/daemon_log_upload.rs`, `operations/daemon/telemetry_worker/metrics_flush.rs`, `operations/daemon/telemetry_worker/mod.rs`, `operations/daemon/telemetry_worker/notes_flush.rs`, `operations/daemon/telemetry_worker/posthog.rs`, `operations/daemon/telemetry_worker/sentry.rs`.
- The example follows `clients/api/logs.rs:4` → `clients/api/metrics.rs:8` → `observability/mod.rs:17` → `operations/daemon/telemetry_worker/mod.rs:27` → `operations/daemon/telemetry_worker/daemon_log_upload.rs:4` → `clients/api/logs.rs`.
- Review `crate::observability::log_error` in `clients/api/metrics.rs:8` against `observability/mod.rs:22`. The component spans `clients`, `model`, `observability`, `operations/daemon`.

### 03 · `src/config/`

Defaults and file discovery call back into Config. Pass parsed settings and environment values into the budget and path resolvers.

- The member files are `budgets.rs`, `file.rs`, `file/git_path.rs`, `mod.rs`.
- The example follows `budgets.rs:1` → `mod.rs:415` → `file.rs:331` → `budgets.rs`.
- Review `super::Config` in `budgets.rs:1` against `mod.rs:54`. This stays within `config`.

### 04 · `src/metrics/local_stats/`

MCP record ordering borrows the event kind from the reader. Give the ordering routine its own input record and test equal timestamps.

- The member files are `mcp.rs`, `mcp/observed_order.rs`.
- The example follows `mcp.rs:8` → `mcp/observed_order.rs:1` → `mcp.rs`.
- Review `observed_order::CodexReads` in `mcp.rs:8` against `mcp/observed_order.rs:77`. This stays within `metrics`.

### 05 · `src/metrics/local_stats/`

Repository summaries call activity aggregation in the parent module. Separate the pure aggregation kernel and compare serialized totals.

- The member files are `mod.rs`, `repo_summaries.rs`, `tokens.rs`.
- The example follows `mod.rs:38` → `repo_summaries.rs:3` → `mod.rs`.
- Review `repo_summaries::repo_summaries_from_records` in `mod.rs:38` against `repo_summaries.rs:9`. This stays within `metrics`.

### 06 · `src/model/`

Log records import their serializer. Move the wire conversion to serialization and prove byte identity across existing versions.

- The member files are `authorship_log.rs`, `authorship_log_serialization.rs`, `working_log.rs`.
- The example follows `authorship_log.rs:1` → `authorship_log_serialization.rs:1` → `authorship_log.rs`.
- Review `crate::model::authorship_log_serialization::AuthorshipLog` in `authorship_log.rs:1` against `authorship_log_serialization.rs:112`. This stays within `model`.

### 07 · `src/model/`

The encoder imports its size ceiling from the entry point. Put the checked bound beside message construction and test exact-limit payloads.

- The member files are `checkpoint_capnp.rs`, `checkpoint_capnp/encode.rs`.
- The example follows `checkpoint_capnp.rs:16` → `checkpoint_capnp/encode.rs:148` → `checkpoint_capnp.rs`.
- Review `encode::build_message` in `checkpoint_capnp.rs:16` against `checkpoint_capnp/encode.rs:9`. This stays within `model`.

### 08 · `src/model/repository/checkpoint_outbox/`

Checkpoint publication depends on outbox errors. Give the publication primitive its own error and translate at the durable outbox boundary.

- The member files are `mod.rs`, `publication.rs`.
- The example follows `mod.rs:180` → `publication.rs:1` → `mod.rs`.
- Review `publication::DEFAULT_MAX_ENCODED_RECORD_BYTES` in `mod.rs:180` against `publication.rs:20`. This stays within `model`.

### 09 · `src/model/repository/jj_observation_journal/`

The journal codec and schema call back into admission. Isolate the stored row and schema error types, then replay duplicate and interrupted registrations.

- The member files are `codec.rs`, `mod.rs`, `records.rs`, `schema.rs`, `schema/admission.rs`, `schema/indexes.rs`, `schema/metadata.rs`, `schema/native.rs`, `schema/registration.rs`.
- The example follows `codec.rs:1` → `mod.rs:338` → `codec.rs`.
- Review `super::JournalError` in `codec.rs:1` against `mod.rs:36`. This stays within `model`.

### 10 · `src/model/repository/jj_observation_journal/native_baseline/`

Bounded JJ decoding imports its own limits from model types. Give the decoder ownership of the limit contract and test overflow.

- The member files are `bounded.rs`, `types.rs`.
- The example follows `bounded.rs:56` → `types.rs:2` → `bounded.rs`.
- Review `super::bounded` in `types.rs:2` against `bounded.rs:1`. This stays within `model`.

### 11 · `src/model/repository/jj_observation_journal/native_baseline/`

Reading the native JJ baseline depends on its owning snapshot type. Separate the snapshot value from the reader and verify closed operation bounds.

- The member files are `mod.rs`, `read.rs`.
- The example follows `mod.rs:42` → `read.rs:2` → `mod.rs`.
- Review `super::NativeBaselineSnapshot` in `read.rs:2` against `mod.rs:17`. This stays within `model`.

### 12 · `src/model/repository/jj_observation_journal/registration_records/`

Reading registrations depends on storage records. Separate the persisted record from lookup and verify stale registration refusal.

- The member files are `mod.rs`, `read.rs`.
- The example follows `mod.rs:43` → `read.rs:2` → `mod.rs`.
- Review `super::StoredRecord` in `read.rs:2` against `mod.rs:11`. This stays within `model`.

### 13 · `src/operations/authorship/attribution_recovery/`

Recovery providers call back into the coordinator for evidence and metrics. Pass immutable time and identity inputs to one provider and compare recovery order.

- The member files are `bash_recovery.rs`, `commit_metadata_recovery.rs`, `mod.rs`, `session_event_recovery.rs`, `timestamp_collection.rs`.
- The example follows `bash_recovery.rs:14` → `mod.rs:52` → `bash_recovery.rs`.
- Review `bash_recovery::recover_bash_mtime` in `mod.rs:52` against `bash_recovery.rs:56`. This stays within `operations/authorship`.

### 14 · `src/operations/authorship/rewrite/`

Squash handling imports rewrite metric state. Return a metric description to the coordinator after note persistence and verify acknowledgement order.

- The member files are `mod.rs`, `squash_merge.rs`.
- The example follows `mod.rs:207` → `squash_merge.rs:9` → `mod.rs`.
- Review `squash_merge::handle_squash_merge` in `mod.rs:207` against `squash_merge.rs:11`. This stays within `operations/authorship`.

### 15 · `src/operations/authorship/virtual_attribution/`

Carryover types depend on snapshot and diff helpers. Split the immutable file value from batch loading without adding Git invocations.

- The member files are `carryover_snapshot.rs`, `commit_renames.rs`, `diff_utils.rs`, `types.rs`.
- The example follows `carryover_snapshot.rs:3` → `diff_utils.rs:2` → `carryover_snapshot.rs`.
- Review `super::diff_utils::batch_file_contents` in `carryover_snapshot.rs:3` against `diff_utils.rs:221`. This stays within `operations/authorship`.

### 16 · `src/operations/commands/analyze/`

Session analysis imports argument parsing from its parent. Share an input parser and assert unchanged invalid-option exits.

- The member files are `mod.rs`, `sessions/mod.rs`.
- The example follows `mod.rs:35` → `sessions/mod.rs:23` → `mod.rs`.
- Review `sessions::handle_sessions` in `mod.rs:35` against `sessions/mod.rs:42`. This stays within `operations/commands`.

### 17 · `src/operations/commands/checkpoint_agent/presets/github_copilot/`

Copilot adapters depend on the parent session extractor. Isolate session identity parsing and keep missing or conflicting identity unclaimed.

- The member files are `cli.rs`, `enrichment.rs`, `ide.rs`, `mod.rs`.
- The example follows `cli.rs:18` → `mod.rs:39` → `cli.rs`.
- Review `cli::parse_cli_hooks` in `mod.rs:39` against `cli.rs:10`. This stays within `operations/commands`.

### 18 · `src/operations/commands/`

Debug configuration and self-checks share rendering state. Return structured diagnostics to one renderer and compare redacted output.

- The member files are `debug.rs`, `debug/configuration.rs`, `debug/help.rs`, `debug/self_checks.rs`.
- The example follows `debug.rs:21` → `debug/configuration.rs:1` → `debug.rs`.
- Review `super::append_indented_block` in `debug/configuration.rs:1` against `debug.rs:386`. This stays within `operations/commands`.

### 19 · `src/operations/commands/debug/jj/`

JJ argument parsing depends on command errors. Give the parser a local error type and map it at dispatch.

- The member files are `args.rs`, `mod.rs`, `observer_args.rs`.
- The example follows `args.rs:1` → `mod.rs:50` → `args.rs`.
- Review `super::Error` in `args.rs:1` against `mod.rs:28`. This stays within `operations/commands`.

### 20 · `src/operations/commands/`

Installation and trace configuration share a nesting key. Centralize the configuration contract and verify idempotent installation.

- The member files are `install_hooks.rs`, `install_hooks/trace2_config.rs`.
- The example follows `install_hooks.rs:6` → `install_hooks/trace2_config.rs:3` → `install_hooks.rs`.
- Review `trace2_config::configure_daemon_trace2` in `install_hooks.rs:6` against `install_hooks/trace2_config.rs:18`. This stays within `operations/commands`.

### 21 · `src/operations/commands/`

Package-manager detection imports daemon update results. Return a discovery value and let the caller choose the update decision.

- The member files are `upgrade.rs`, `upgrade/package_manager.rs`.
- The example follows `upgrade.rs:178` → `upgrade/package_manager.rs:1` → `upgrade.rs`.
- Review `super::DaemonUpdateCheckResult` in `upgrade/package_manager.rs:1` against `upgrade.rs:223`. This stays within `operations/commands`.

### 22 · `src/operations/commands/`

Skill reporting reads a default from command dispatch. Pass a resolved period and keep command defaults and sparse output fixed.

- The member files are `usage.rs`, `usage/skills.rs`.
- The example follows `usage.rs:45` → `usage/skills.rs:1` → `usage.rs`.
- Review `skills::run` in `usage.rs:45` against `usage/skills.rs:39`. This stays within `operations/commands`.

### 23 · `src/operations/daemon/`

Queue completion depends on the coordinator and error policy. Review a completion receipt carrying the persisted outcome and prove shutdown ordering.

- The member files are `actor_types.rs`, `error_log_policy.rs`, `notes_push_queue/completion.rs`, `notes_push_queue/mod.rs`.
- The example follows `actor_types.rs:261` → `error_log_policy.rs:1` → `actor_types.rs`.
- Review `super::error_log_policy::ErrorLogPolicy` in `actor_types.rs:261` against `error_log_policy.rs:29`. This stays within `operations/daemon`.

### 24 · `src/operations/daemon/analyzers/`

Analyzer dispatch and implementation helpers call each other. Extract one pure workspace classification rule and prove identical events on recorded traces.

- The member files are `checkout_discard.rs`, `generic.rs`, `history.rs`, `mod.rs`, `mv_carryover.rs`, `orphan_checkout.rs`, `removal.rs`, `restore_discard.rs`, `transport.rs`, `workspace.rs`, `worktree_add.rs`.
- The example follows `checkout_discard.rs:1` → `restore_discard.rs:24` → `mod.rs:79` → `workspace.rs:49` → `checkout_discard.rs`.
- Review `super::restore_discard::head_path_discard_event` in `checkout_discard.rs:1` against `restore_discard.rs:10`. This stays within `operations/daemon`.

### 25 · `src/operations/daemon/`

Prior file state asks the checkpoint owner to classify identities. Share a pure classifier and verify known-human and untracked boundaries.

- The member files are `checkpoint.rs`, `checkpoint/previous_file_state.rs`.
- The example follows `checkpoint.rs:40` → `checkpoint/previous_file_state.rs:3` → `checkpoint.rs`.
- Review `super::is_ai_author_id` in `checkpoint/previous_file_state.rs:3` against `checkpoint.rs:398`. This stays within `operations/daemon`.

### 26 · `src/operations/daemon/trace_normalizer/`

Trace frame helpers depend on pending command state. Pass a borrowed frame view and reject any added allocation or IO on ingestion.

- The member files are `bisect.rs`, `frame_helpers.rs`, `index_write.rs`, `mod.rs`.
- The example follows `bisect.rs:23` → `frame_helpers.rs:11` → `mod.rs:40` → `bisect.rs`.
- Review `super::frame_helpers::canonical_invocation` in `bisect.rs:23` against `frame_helpers.rs:94`. This stays within `operations/daemon`.

### 27 · `src/operations/daemon/trace_normalizer/`

SSH decoding calls back into transport path parsing. Separate parsing from target selection and preserve exact destination validation.

- The member files are `transport_targets.rs`, `transport_targets/ssh.rs`.
- The example follows `transport_targets.rs:78` → `transport_targets/ssh.rs:1` → `transport_targets.rs`.
- Review `ssh::destination` in `transport_targets.rs:78` against `transport_targets/ssh.rs:5`. This stays within `operations/daemon`.

### 28 · `src/operations/git/`

Notes tip lookup imports its ref constant from the caller. Share the ref definition and preserve backend authority.

- The member files are `refs.rs`, `refs/notes_tip.rs`.
- The example follows `refs.rs:113` → `refs/notes_tip.rs:6` → `refs.rs`.
- Review `notes_tip::notes_ref_tip` in `refs.rs:113` against `refs/notes_tip.rs:13`. This stays within `operations/git`.

### 29 · `src/operations/git/repo_storage/`

Journal readers and both wire formats import coordinator errors. Separate format errors and test corrupt tails, cache parity and interrupted writes.

- The member files are `checkpoint_journal.rs`, `checkpoint_journal/cache.rs`, `checkpoint_journal/reader.rs`, `checkpoint_journal/wire_v1.rs`, `checkpoint_journal/wire_v2.rs`.
- The example follows `checkpoint_journal.rs:286` → `checkpoint_journal/cache.rs:4` → `checkpoint_journal.rs`.
- Review `cache::read_cached` in `checkpoint_journal.rs:286` against `checkpoint_journal/cache.rs:233`. This stays within `operations/git`.

### 30 · `src/operations/git/repository/`

Repository methods depend on commit and discovery types that import Repository. First isolate a read-only descriptor and assert fixed subprocess counts.

- The member files are `commits.rs`, `core.rs`, `diff.rs`, `discovery_no_exec.rs`, `git_objects.rs`, `policy.rs`.
- The example follows `commits.rs:5` → `core.rs:6` → `commits.rs`.
- Review `super::core::Repository` in `commits.rs:5` against `core.rs:24`. This stays within `operations/git`.

### 31 · `src/operations/jj/ancestry/`

JJ preflight and ancestry depend on graph internals. Expose an immutable topology input and retain divergent operation branches.

- The member files are `graph.rs`, `mod.rs`, `preflight.rs`.
- The example follows `graph.rs:1` → `mod.rs:158` → `graph.rs`.
- Review `super::JjAncestryError` in `graph.rs:1` against `mod.rs:69`. This stays within `operations/jj`.

### 32 · `src/operations/jj/operation/`

JJ hashing imports raw operations from the decoder. Pass canonical operation bytes across one boundary and compare fixture identities.

- The member files are `hash.rs`, `metadata.rs`, `mod.rs`.
- The example follows `hash.rs:2` → `mod.rs:83` → `hash.rs`.
- Review `super::RawOperation` in `hash.rs:2` against `mod.rs:58`. This stays within `operations/jj`.

### 33 · `src/operations/jj/view/`

JJ view decoding shares parse errors and ref values across helpers. Isolate the decoded ref value and fail closed on unknown variants.

- The member files are `entries.rs`, `hash.rs`, `mod.rs`, `parse.rs`, `refs.rs`, `types.rs`.
- The example follows `entries.rs:2` → `mod.rs:72` → `parse.rs:3` → `entries.rs`.
- Review `super::JjViewDecodeError` in `entries.rs:2` against `mod.rs:38`. This stays within `operations/jj`.

### 34 · `src/operations/mdm/`

Sandbox ownership and wire formats depend on agent state. Share an explicit owner value and verify access denial before any socket use.

- The member files are `sandbox_socket.rs`, `sandbox_socket/formats.rs`, `sandbox_socket/ownership.rs`.
- The example follows `sandbox_socket.rs:43` → `sandbox_socket/ownership.rs:1` → `sandbox_socket.rs`.
- Review `super::Agent` in `sandbox_socket/ownership.rs:1` against `sandbox_socket.rs:13`. This stays within `operations/mdm`.

### 35 · `src/operations/streams/agents/`

Copilot ingestion budgeting depends on database error mapping. Return the row budget separately from query execution and preserve retry watermarks.

- The member files are `copilot_otel.rs`, `copilot_otel/budget.rs`, `copilot_otel/rows.rs`.
- The example follows `copilot_otel.rs:52` → `copilot_otel/budget.rs:1` → `copilot_otel.rs`.
- Review `budget::plan_count` in `copilot_otel.rs:52` against `copilot_otel/budget.rs:7`. This stays within `operations/streams`.

### 36 · `src/operations/streams/`

Provider model extractors call back into normalization. Normalize at the dispatcher after extraction and compare unknown model behavior.

- The member files are `model_extraction.rs`, `model_extraction/codex_model.rs`, `model_extraction/copilot_model.rs`.
- The example follows `model_extraction.rs:7` → `model_extraction/codex_model.rs:11` → `model_extraction.rs`.
- Review `codex_model::extract_model_from_codex_jsonl` in `model_extraction.rs:7` against `model_extraction/codex_model.rs:18`. This stays within `operations/streams`.

### 37 · `src/`

Timeout output collection imports process result types. Give the collector an output value and preserve drain, timeout and exit ordering.

- The member files are `process_timeout.rs`, `process_timeout/output.rs`.
- The example follows `process_timeout.rs:10` → `process_timeout/output.rs:1` → `process_timeout.rs`.
- Review `super::TimedCommandOutput` in `process_timeout/output.rs:1` against `process_timeout.rs:20`. This stays within `process_timeout`.
