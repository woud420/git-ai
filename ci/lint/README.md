# Lint checks

Run `make lint-tools` once and after pin changes. Run `make lint-all` from the repository root.
Stage new files before checking locally so Git can see them.
The Lint job uses the pull request base or the previous push commit.
Local runs use the remote default branch when available, then the first parent.
Use `LINT_BASE=HEAD^ make lint-all` to replay a single commit. Fetch the base first in shallow clones.

## New code

Base and working-tree Clippy runs use separate build directories. Sharing a
target directory can replay diagnostics for a different revision. The first
comparison on a Rust change can take longer to compile.

- jscpd compares production clones with the merge base at five lines and 50 tokens.
  Test trees, fixture directories, dependencies and build output are excluded.
- `cycles.allow` lists existing module groups by name. Remove resolved entries. Review any proposed addition separately.
- `new_code.py` matches diagnostics by path, rule and source line text, keeping repeated occurrences. A moved line keeps its allowance. Editing that line can require fixing an existing finding.
- arch-lint checks `ALD001 generic-error`, `ALD003`, `ALD004`.
- Clippy checks `clippy::allow_attributes_without_reason`, `clippy::cognitive_complexity`, `clippy::unused_result_ok`.
- complexipy fails new or more complex Python functions above 15.
- ESLint checks `@typescript-eslint/no-unsafe-assignment`, `@typescript-eslint/no-unsafe-call`, `@typescript-eslint/no-unsafe-member-access`, `@typescript-eslint/no-unsafe-return`, `@typescript-eslint/no-unsafe-type-assertion`, `complexity`.
- mypy checks `explicit-any`.
- Ruff checks `B904`, `B905`, `C901`, `DTZ005`, `PGH003`, `PLW1510`, `BLE001`, `ANN401`, `PLW1514`, `S110`.
- ShellCheck checks `SC2086`.

## Trace ingestion

`trace_io.py` checks the coordinator entry points, normalizer worker and trace normalizer
for direct filesystem, process and Git calls. A missing entry point fails the check.
It inspects syntax. Review aliases, macros and indirect calls separately.
Git calls in loops are advisory because some loops have a fixed bound.
Run `python3 -m unittest discover -s ci/lint -p test_trace_io.py` with the lint tools on PATH.

## Updating tools

Update every platform row in `tools.lock` from the same upstream release.
Verify each archive against upstream checksums before changing the recorded SHA-256.
`python3 ci/lint/pins.py` checks coverage and release consistency.
`make lint-tools` verifies the downloaded archive for this machine.
Keep package versions exact, then run `make lint-all` and test a known violation before merging.
