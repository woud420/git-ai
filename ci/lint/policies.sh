#!/usr/bin/env bash
set -euo pipefail

# Run just the source policy modules. A missing or renamed filter must fail.
report=$(mktemp)
trap 'rm -f "$report"' EXIT
spawn=internal_spawn_safety::ref_cursor_does_not_spawn_git_on_trace_ingestion_path
cargo test --locked --test integration -- layer_import_policy:: "$spawn" \
  --format pretty --color never --test-threads 1 | tee "$report"
grep -Fq "test $spawn ... ok" "$report"
grep -Fq 'test layer_import_policy::src_layers_respect_import_direction ... ok' "$report"
