"""Offline evidence checks for the two captures. No Codex, Git or private logs needed."""

import json
from hashlib import sha256
from pathlib import Path

HERE = Path(__file__).resolve().parent
TYPES = {"file_edit": "FileChange", "bash": "CommandExecution"}


def session_id(thread):
    return "s_" + sha256(f"codex:{thread}".encode()).hexdigest()[:14]


def bounds(event):
    start, end = event.get("started_at_ms"), event.get("completed_at_ms")
    if type(start) is int and type(end) is int and 0 < start <= end:
        return start, end
    return None


def order(read, edit):
    if read and edit:
        if read[1] < edit[0]:
            return "before"
        if edit[1] < read[0]:
            return "after"
    return "undetermined"


def resolve(rows, items, *, child=None, hook=None):
    """One repository, worktree and session::trace. Unknown is represented by None."""
    identities = {
        tuple(
            row.get(k)
            for k in (
                "session_id",
                "trace_id",
                "external_session_id",
                "external_tool_use_id",
                "edit_kind",
            )
        )
        for row in rows
    }
    if len(identities) != 1:
        return None
    (identity,) = identities
    if not all(isinstance(v, str) and v.strip() for v in identity):
        return None
    session, _, thread, call, kind = identity
    if session != session_id(thread) or call == "bash" or kind not in TYPES:
        return None
    if hook is not None and (
        hook.get("session_id") != thread or hook.get("tool_use_id") != call
    ):
        return None
    # Only a validated stream bound to this checkpoint can override the hook thread.
    if child is not None:
        if (
            child.get("thread_source") != "subagent"
            or child.get("forked_from_id") != thread
            or not child.get("id")
            or child["id"] == thread
            or child["id"] != child.get("stream_id")
        ):
            return None
        thread = child["id"]

    matches = [
        p
        for p in items
        if p.get("type") == "item_completed"
        and p.get("thread_id") == thread
        and p.get("item", {}).get("id") == call
    ]
    turns = {p.get("turn_id") for p in matches}
    if len(turns) != 1:
        return None
    (turn,) = turns
    if not isinstance(turn, str) or not turn.strip():
        return None
    if hook is not None and "turn_id" in hook and hook["turn_id"] != turn:
        return None
    for p in matches:
        item = p["item"]
        if item.get("type") != TYPES[kind] or item.get("status") != "completed":
            return None
        if kind == "bash" and item.get("exit_code") != 0:
            return None
    intervals = {bounds(p) for p in matches}
    return thread, turn, intervals.pop() if len(intervals) == 1 else None


def replay(rows, items):
    groups = {}
    for row in rows:
        session, trace = row.get("session_id"), row.get("trace_id")
        if session and trace:
            groups.setdefault(f"{session}::{trace}", []).append(row)
    return {key: resolve(group, items) for key, group in groups.items()}


def check_capture(data):
    thread, session = data["thread_id"], data["session_id"]
    assert session == session_id(thread)
    first, second = data["turns"]
    assert first["turn_id"] != second["turn_id"]
    assert first["user_item_id"] != second["user_item_id"]
    assert all(t["thread_id"] == thread and t["user_item_id"] for t in data["turns"])
    assert [t["skill_telemetry"] for t in data["turns"]] == ["enabled", "unavailable"]
    rows, items = data["checkpoints"], data["items"]
    assert len(rows) == 4 and len(items) == 6
    assert all(p["thread_id"] == thread and bounds(p) for p in items)
    links = replay(rows, items)
    assert len(links) == 3 and all(links.values())
    assert links == replay(rows * 2, items * 2) == replay(rows[::-1], items[::-1])
    assert replay([], items) == {}
    assert replay(rows, []) == dict.fromkeys(links)
    late = items[-1]
    partial = replay(rows, items[:-1])
    assert list(partial.values()).count(None) == 1
    assert replay(rows, [late, *items[:-1], late]) == links

    expected = {
        "call_first": ("apply_patch", first, [("pair.txt", 1), ("story.txt", 2)]),
        "call_shell": ("Bash", first, [("story.txt", 3)]),
        "call_last": ("apply_patch", second, [("story.txt", 4)]),
    }
    assert len(data["hooks"]) == len(expected)
    assert len(data["ranges"]) == 4
    observed = {}
    for call, (tool, turn, lines) in expected.items():
        (hook,) = [h for h in data["hooks"] if h["tool_use_id"] == call]
        assert hook["session_id"] == thread and hook["tool_name"] == tool
        assert hook["turn_id"] == turn["turn_id"]
        group = [r for r in rows if r["external_tool_use_id"] == call]
        assert sorted(r["file"] for r in group) == [f for f, _ in lines]
        assert all(
            r["external_session_id"] == thread and r["session_id"] == session
            for r in group
        )
        (trace,) = {r["trace_id"] for r in group}
        key = session + "::" + trace
        assert (
            sorted((r["file"], r["line"]) for r in data["ranges"] if r["hash"] == key)
            == lines
        )
        (item,) = [p for p in items if p["item"]["id"] == call]
        assert (
            links[key]
            == resolve(group, items, hook=hook)
            == (thread, turn["turn_id"], bounds(item))
        )
        observed[call] = links[key]

    reads = {p["item"]["read_skill"]: p for p in items if "read_skill" in p["item"]}
    assert set(reads) == {"alpha", "beta", "gamma"}
    for p in reads.values():
        assert (
            p["item"]["type"] == "CommandExecution"
            and p["item"]["status"] == "completed"
        )
        assert p["item"]["exit_code"] == 0 and p["turn_id"] == first["turn_id"]
    signals = data["invocations"]
    assert all(
        (s["conversation_id"], s["turn_id"]) == (thread, first["turn_id"])
        for s in signals
    )
    assert sorted((s["name"], s["invocation_type"]) for s in signals) == [
        ("alpha", "explicit"),
        ("alpha", "implicit"),
        ("beta", "implicit"),
        ("gamma", "implicit"),
    ]
    for call, expected_order in [
        ("call_first", {"alpha": "before", "beta": "after", "gamma": "after"}),
        ("call_shell", {"alpha": "before", "beta": "before", "gamma": "after"}),
    ]:
        _, _, edit = observed[call]
        assert {s: order(bounds(p), edit) for s, p in reads.items()} == expected_order
        for signal in signals:
            stamp = signal["at_ms"]
            assert order((stamp, stamp), edit) == expected_order[signal["name"]]
    # The resumed turn has no exporter. An empty list here cannot establish zero use.
    assert observed["call_last"][1] == second["turn_id"]
    return observed


def check_variants(data, foreign):
    """Perturb the captured evidence, never the CLI or the user's data."""
    rows = [r for r in data["checkpoints"] if r["external_tool_use_id"] == "call_first"]
    row = rows[0]
    (edit,) = [p for p in data["items"] if p["item"]["id"] == "call_first"]
    item = edit["item"]
    result = resolve(rows, [edit])
    assert result and resolve(rows, foreign["items"]) is None
    assert resolve(rows, [edit, *foreign["items"]]) == result
    hook = {"session_id": data["thread_id"], "tool_use_id": item["id"]}
    assert resolve(rows, [edit], hook=hook) == result
    for key in ("session_id", "tool_use_id", "turn_id"):
        assert resolve(rows, [edit], hook={**hook, key: "other"}) is None
    for key in (
        "session_id",
        "trace_id",
        "external_session_id",
        "external_tool_use_id",
    ):
        assert resolve([{**row, key: None}], [edit]) is None
    shell = next(r for r in data["checkpoints"] if r["edit_kind"] == "bash")
    command = next(
        p for p in data["items"] if p["item"]["id"] == shell["external_tool_use_id"]
    )
    placeholder = {**command, "item": {**command["item"], "id": "bash"}}
    assert resolve([{**shell, "external_tool_use_id": "bash"}], [placeholder]) is None
    failed = {**command, "item": {**command["item"], "exit_code": 1}}
    assert resolve([shell], [failed]) is None
    assert resolve([row, {**row, "external_tool_use_id": "other"}], [edit]) is None
    for invalid in [
        {"thread_id": None},
        {"turn_id": None},
        {"type": "item_started"},
        {"item": {**item, "id": None}},
        {"item": {**item, "status": "failed"}},
        {"item": {**item, "type": "CommandExecution", "exit_code": 0}},
    ]:
        assert resolve(rows, [{**edit, **invalid}]) is None
    # A later contradictory delivery invalidates the first unique answer in either order.
    other = {**edit, "turn_id": "other"}
    assert resolve(rows, [edit, edit, other]) is None
    assert resolve(rows, [other, edit]) is None
    child = {
        "thread_source": "subagent",
        "forked_from_id": data["thread_id"],
        "id": "child",
        "stream_id": "child",
    }
    child_edit = {**other, "thread_id": "child"}
    assert resolve(rows, [child_edit]) is None
    assert resolve(rows, [edit], child=child) is None
    assert resolve(rows, [edit, child_edit], child=child) == (
        "child",
        "other",
        bounds(edit),
    )
    for bad in [
        {"forked_from_id": "sibling"},
        {"stream_id": "other"},
        {"thread_source": "user"},
    ]:
        assert resolve(rows, [child_edit], child={**child, **bad}) is None

    start, end = bounds(edit)
    for read in [(start - 1, start), (start, end), (end, end + 1), None]:
        assert order(read, (start, end)) == "undetermined"
    for bad in [
        {"started_at_ms": None},
        {"completed_at_ms": start - 1},
        {"started_at_ms": 0},
    ]:
        assert resolve(rows, [{**edit, **bad}]) == (*result[:2], None)
    conflict = {**edit, "completed_at_ms": end + 1}
    assert resolve(rows, [edit, conflict]) == (*result[:2], None)
    assert order((1, 2), None) == "undetermined"


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("Replay requires Python assertions. Run without -O.")
    stable, preview = [
        json.loads((HERE / name).read_text())
        for name in ("stable.json", "preview.json")
    ]
    assert [stable["cli"], preview["cli"]] == ["0.180.0", "0.180.0-alpha.5.1"]
    assert stable["thread_id"] != preview["thread_id"]
    for capture, other in [(stable, preview), (preview, stable)]:
        check_capture(capture)
        check_variants(capture, other)
        print(
            f"Codex {capture['cli']}: 4 ranges, 3 traces, 2 turns. Replay and ambiguity checks passed."
        )
