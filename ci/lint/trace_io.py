"""Check direct I/O in trace ingestion and flag Git calls nested in loops."""

import sys
from pathlib import Path

import tree_sitter_rust
from tree_sitter import Language, Node, Parser

ROOT = Path("src/operations/daemon")
ENTRY_POINTS = {
    "actor_coordinator_query.rs": {"ingest_trace_payload_fast", "apply_trace_payload_to_state"},
    "normalizer_worker.rs": {"ingest_payload"},
    "trace_normalizer/mod.rs": {"ingest_payload"},
}
PARSER = Parser(Language(tree_sitter_rust.language()))
LOOPS = {"for_expression", "while_expression", "loop_expression"}


def nodes(node: Node):
    yield node
    for child in node.named_children:
        yield from nodes(child)


def name(node: Node) -> str:
    return node.text.decode("utf-8").replace(" ", "")


def is_git(call: str) -> bool:
    leaf = call.rsplit("::", 1)[-1].rsplit(".", 1)[-1]
    return (
        leaf == "exec_git"
        or leaf.startswith("exec_git_")
        or leaf
        in {
            "find_commit",
            "find_object",
            "find_reference",
            "revparse_single",
            "resolve_ref",
        }
    )


def direct_io(call: str) -> bool:
    return (
        is_git(call)
        or "fs" in call.split("::")[:-1]
        or "::".join(call.split("::")[-2:])
        in {"Command::new", "File::open", "File::create", "OpenOptions::new"}
        or call.endswith((".exists", ".is_file", ".is_dir", ".try_exists", ".canonicalize"))
    )


def check_entries(source: bytes, required: set[str]) -> list[str]:
    tree = PARSER.parse(source)
    if tree.root_node.has_error:
        return ["cannot parse the trace ingestion module"]
    missing = required.copy()
    errors = []
    for function in nodes(tree.root_node):
        if function.type != "function_item":
            continue
        entry = name(function.child_by_field_name("name"))
        if entry not in required:
            continue
        missing.discard(entry)
        for call in nodes(function.child_by_field_name("body")):
            if call.type == "call_expression" and direct_io(name(call.child_by_field_name("function"))):
                errors.append(f"{call.start_point.row + 1}: {entry} performs direct I/O")
    return errors + [f"missing trace entry point {entry}" for entry in sorted(missing)]


def loop_calls(source: bytes) -> set[int]:
    if not any(
        token in source
        for token in (
            b"exec_git",
            b"find_commit",
            b"find_object",
            b"find_reference",
            b"revparse_single",
            b"resolve_ref",
        )
    ):
        return set()
    tree = PARSER.parse(source)
    return {
        call.start_point.row + 1
        for block in nodes(tree.root_node)
        if block.type in LOOPS
        for call in nodes(block)
        if call.type == "call_expression" and is_git(name(call.child_by_field_name("function")))
    }


def main() -> None:
    errors = []
    for module, entries in ENTRY_POINTS.items():
        path = ROOT / module
        errors.extend(f"{path}:{msg}" for msg in check_entries(path.read_bytes(), entries))
    if errors:
        raise SystemExit("\n".join(errors))
    # Loop syntax alone cannot prove work grows with input size. Keep this advisory.
    for path in sorted(Path("src").rglob("*.rs")):
        if "tests" in path.parts or path.stem.startswith("test"):
            continue
        for line in sorted(loop_calls(path.read_bytes())):
            print(f"{path}:{line}: review Git work inside this loop", file=sys.stderr)


if __name__ == "__main__":
    main()
