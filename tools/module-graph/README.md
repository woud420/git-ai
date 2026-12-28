# Rust module dependency report

Run this from the repository root with Python 3.10+ and Rust 1.100 or later.

```sh
python3 -B tools/module-graph/test_graph.py
python3 -B tools/module-graph/analyze.py src > graph.json
```

The command builds a standalone parser with its own locked dependencies. It reads the supplied directory without starting Git, building the application or modifying the input files. The first build needs the locked crates. Set `CARGO_NET_OFFLINE=true` when the crates are cached. Use an unchanging source tree. A parse or scanner failure exits unsuccessfully. Results for two pinned revisions and proposed review scopes are in [the qualification report](../../docs/architecture/rust-dependency-review.md).

## Scope and interpretation

- One module node represents one regular Rust file under `src/`. Inline modules contribute lexical scopes to the enclosing file. A directory declaration alone creates no dependency. The scanner skips symlinks. It starts at `lib.rs`, `main.rs` and top-level `bin/*.rs`, follows module declarations and literal path overrides, and reports unmounted files. Integration projects, build scripts, vendored code and generated sources outside this tree stay outside the graph.
- The parser uses syn with source spans. A reference is a grouped or simple import or a qualified syntax path resolved through the source declarations. Paths beginning with `crate`, `super`, `self`, `git_ai` or a locally declared module are candidates. Associated references can establish an edge to a declared type. The tool does not resolve the method implementation. Alias imports count at the import site. The tool does not expand aliases or glob imports at use sites.
- The source of each edge is a file, line and path. Its target is a declaration file and line. A file-module import points to line one of that file. Repeated references retain independent evidence. Fan-in counts distinct importing files. Pair counts collapse all references in the same direction. Edges within one file are excluded.
- Production means unconditional library code with an unconditional target. Test attributes and test guards are recorded separately. Other guards, including negative test guards, platform selectors, features and conditional attributes, remain conditional. This is a conservative syntax classification across platforms with no feature or target evaluation. Mixed guards retain their original tokens. Binary roots have their own lane. Public and restricted re-exports keep their kind and unconditional ones have their own lane.
- Macro invocations are listed without expanding tokens. A macro-only dependency cannot justify a production edge. Includes, generated code, procedural attributes, local bindings, traits, conflicting names, path indirection and conditional module mounts can all require manual checking. This report cannot prove reachability or runtime ordering. A uniquely named source declaration is evidence of a possible static dependency. Compiler binding still needs confirmation.
- A boundary is the first directory or root module under `src`. Under `operations`, use its first subsystem as well. Thus `operations/git` and `operations/daemon` are different owners. The rule is explicit so boundary percentages can be compared between revisions.

## JSON contract

Schema 1 emits sorted keys and uses repository-relative paths. The source digest hashes each sorted UTF-8 path, a zero byte and the SHA-256 digest of that file's bytes. The parser, feature set and crate versions are pinned in `Cargo.toml` and `Cargo.lock`.

| Field | Meaning |
| --- | --- |
| `modules`, `coverage` | Namespace, lane, guards, parsed and attached files, skipped self references and unqualified or external references |
| `edges` | Every resolved inter-file reference, declaration, guard, lane and boundary |
| `unresolved` | Incomplete or ambiguous local evidence, including glob imports and missing modules |
| `generated`, `macros` | Out-of-tree generated declarations and opaque macro sites |
| `fan_in`, `summary` | Per-file incoming count and totals for the production graph |
| `all_lanes` | Sensitivity check pooling resolved references across all lanes, even mutually exclusive configurations |
| `cycles` | Each nontrivial production strongly connected component, its members, areas, a closed path and possible cuts |

The traversal uses iterative Kosaraju passes over unique directed pairs. Each example is a shortest return path from the alphabetically first member, with neighbors visited in sorted order. Cut suggestions prioritize boundary crossings, then fewer references, then path order. A cut can break the example while leaving a different cycle intact. Validate ownership and effect ordering before splitting any code.
