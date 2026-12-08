"""Verify the sanitized capture, or project a fresh capture.py run to JSON."""

import hashlib
import json
import pathlib
import re
import sys

expected = {
    "catalog": [],
    "explicit": ["explicit"],
    "double": ["explicit"],
    "implicit": ["implicit"],
    "repeat": ["implicit"],
    "mixed": ["explicit", "implicit"],
    "inspect": ["implicit"],
    "edit": [],
}
fixture = pathlib.Path(__file__).with_name("observations.json")


def project(base):
    result = {}
    for case in expected:
        sid = json.loads((base / (case + ".out")).read_text().splitlines()[0])[
            "thread_id"
        ]
        records = [
            json.loads(line)
            for line in next(base.rglob("*" + sid + ".jsonl")).read_text().splitlines()
        ]
        (prompt,) = [
            r["payload"]
            for r in records
            if r["payload"].get("item", {}).get("type") == "UserMessage"
        ]
        turn = prompt["turn_id"]
        assert prompt["thread_id"] == sid
        row = {
            "prompt": prompt["item"]["content"][0]["text"],
            "session": sid,
            "turn": turn,
            "user_item": prompt["item"]["id"],
            "skill_events": [],
            "tool_calls": [],
            "injections": [],
        }
        raw = (base / (case + ".otel")).read_text().strip()
        while raw:
            doc, end = json.JSONDecoder().raw_decode(raw)
            raw = raw[end:].strip()
            for resource in doc["resourceLogs"]:
                for scope in resource["scopeLogs"]:
                    for log in scope["logRecords"]:
                        attrs = {
                            a["key"]: next(iter(a["value"].values()))
                            for a in log["attributes"]
                        }
                        if attrs.get("event.name") == "codex.skill_invocation":
                            fields = (
                                "event.name",
                                "event.timestamp",
                                "conversation.id",
                                "turn.id",
                                "skill.name",
                                "skill.scope",
                                "skill.invocation_type",
                                "model",
                                "app.version",
                                "originator",
                            )
                            row["skill_events"].append(
                                {key: attrs[key] for key in fields}
                            )
        for rec in records:
            item = rec["payload"]
            if item.get("type") == "function_call":
                row["tool_calls"].append(
                    [item["call_id"], json.loads(item["arguments"])["cmd"]]
                )
            if item.get("type") == "function_call_output":
                assert "Process exited with code 0" in item["output"]
            for block in item.get("content", []) if item.get("role") == "user" else []:
                text = block.get("text", "")
                if text.startswith("<skill>"):
                    row["injections"].append(text.replace(str(base / "repo"), "<REPO>"))
        result[case] = row
    return result


def verify(rows):
    assert rows.keys() == expected.keys()
    observed = set()
    for case, row in rows.items():
        events = row["skill_events"]
        assert [e["skill.invocation_type"] for e in events] == expected[case]
        for event in events:
            assert (event["conversation.id"], event["turn.id"]) == (
                row["session"],
                row["turn"],
            )
            observed.add((row["session"], row["turn"], event["skill.name"]))
    assert len(rows["repeat"]["tool_calls"]) == 2
    assert len({call[0] for call in rows["repeat"]["tool_calls"]}) == 2
    assert len(observed) == 6
    before = observed.copy()
    for row in rows.values():
        for event in row["skill_events"]:
            observed.add(
                (event["conversation.id"], event["turn.id"], event["skill.name"])
            )
    assert observed == before
    (text,) = rows["explicit"]["injections"]
    body = re.search(r"</path>\n(.*)\n</skill>$", text, re.DOTALL)[1].encode()
    assert b'version: "1.2.0"' in body
    assert (
        hashlib.sha256(body).hexdigest()
        == "89a5d265061bdc31654529ba72c2964230433bc0379fa69160387dc37603c1a7"
    )
    assert (
        hashlib.sha1(b"blob " + str(len(body)).encode() + b"\0" + body).hexdigest()
        == "9a148cf5bc256dd799271e7400461f7508a343e6"
    )


if __name__ == "__main__":
    rows = (
        project(pathlib.Path(sys.argv[1]))
        if len(sys.argv) > 1
        else json.loads(fixture.read_text())
    )
    verify(rows)
    if len(sys.argv) > 1:
        fixture.write_text(json.dumps(rows, indent=2) + "\n")
    print(
        "Verified eight scenarios, prompt joins, replay-safe turn counts and fixture hashes."
    )
