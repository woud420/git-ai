# Can an identifier supply a missing Codex timestamp?

Status: historical — investigation on 2026-12-26 at `403379a2b03c22cac37ea7910de406ef1f97fef8`

**Defer identifier-based enrichment.** We found no additional dated local session
in the checked-in examples. One plausible ID time falls more than a minute
after its first recorded event. Keep event time and its existing file fallback.
Reject ID time as evidence of a requester, model, edit, credit, join or replay order.

## What reaches the fork

| Object | Evidence and possible clock | Decision |
| --- | --- | --- |
| Local Codex rollout | [CodexAgent](../../src/operations/streams/agents/codex.rs) takes a UUID-shaped suffix from a rollout filename. The parser checks separators and hex, without requiring a particular version. The hook can name a parent. Explicit subagent metadata supplies the parent link. | Preserve the native ID even for unknown formats. A UUIDv7 may describe when an ID was allocated. |
| ChatGPT conversation | The [published investigation](https://hindsig.ht/blog/decoding-chatgpt-ids/) describes a vendor-specific UUIDv8 layout and older random UUIDs. | No typed conversation ID in this adapter. Leave unknown. |
| Shared link | A separate URL can identify a share object or message. | A possible share time establishes no conversation start time. Never resolve a URL to fill the gap. |
| Codex cloud task | The reported task namespace includes prefixed hexadecimal identifiers. | No typed cloud-task input in the local adapter. A task can span executions. |
| API response, completion or other object | Object-specific prefixes and alphabets differ. A compatible server can reuse a prefix. | No typed provider response ID with paired creation evidence at this boundary. Prefer explicit provider metadata when present. |

These last four rows have zero independently timed examples in the examined
local session fixtures. The reverse-engineered clock for some v8 objects uses
leading Unix seconds with a fractional field. Its layout has no portable meaning
under [RFC 9562 §5.8](https://www.rfc-editor.org/rfc/rfc9562.html#section-5.8).
Do not apply it to local IDs. We did not search prompt text, private sessions,
browser histories or vendor services for more inputs.

## Offline check

[UUIDv7](https://www.rfc-editor.org/rfc/rfc9562.html#section-5.7) places Unix
milliseconds in the high 48 bits. The [published test vector](https://www.rfc-editor.org/rfc/rfc9562.html#appendix-A.6)
supplies an independent known value. For repository fixtures, compare with the
separately recorded first `session_meta.timestamp`. That clock measures an
event. It cannot verify the actual allocation time of a vendor ID.

| Fixture | Decoded time minus explicit event (ms) |
| --- | ---: |
| [Simple](../../tests/fixtures/codex-session-simple.jsonl) | −70 |
| [Updated](../../tests/fixtures/codex-session-updated.jsonl), same ID and event | −70 |
| [Adapter](../../src/operations/streams/agents/codex.rs), subagent | −126 |
| Adapter, user thread | +104426 |

Three distinct IDs were eligible by shape. None matched exactly. Two were
within one second. **Zero** lacked an event timestamp. A malformed value,
v4, v8 and a wrong variant were rejected. A fabricated v7 passed when falsely
labeled local, as did a valid non-Codex standards vector. Both demonstrate
false positives if shape substitutes for provenance. These fixtures contain
synthetic data and cannot estimate a population error rate.

Run this block with Python 3 from the repository root. It prints only offsets.
The source fixture reader handles the doubled braces of the two Rust literals.

```python
from datetime import datetime
import json
from pathlib import Path
import re
from uuid import UUID

def candidate(source, value):
    if source != "codex-local":
        return None
    try:
        u = UUID(value)
    except ValueError:
        return None
    if u.version != 7 or str(u) != value.lower():
        return None
    return u.int >> 80

def delta(event):
    declared = datetime.fromisoformat(event["timestamp"].replace("Z", "+00:00"))
    inferred = candidate("codex-local", event["payload"]["id"])
    return None if inferred is None else inferred - round(declared.timestamp() * 1000)

for name in ["simple", "updated"]:
    path = Path("tests/fixtures/codex-session-" + name + ".jsonl")
    with path.open() as stream:
        ev = json.loads(next(stream))
    assert ev["type"] == "session_meta"
    print(name, delta(ev))

source = Path("src/operations/streams/agents/codex.rs").read_text()
for line in source.splitlines():
    if '"type":"session_meta"' not in line or '"timestamp":' not in line:
        continue
    match = re.search(r'r#"(.*?)"#', line)
    if match:
        print("adapter", delta(json.loads(match[1].replace("{{", "{").replace("}}", "}"))))

vector = "017f22e2-79b0-7cc3-98c4-dc0c0c07398f"
assert candidate("codex-local", vector) == 1645557742000
for bad in ["broken", vector.replace("-7cc3", "-4cc3"), vector.replace("-7cc3", "-8cc3"),
            vector.replace("-98c4", "-18c4")]:
    assert candidate("codex-local", bad) is None
fake = vector[:-12] + "000000000000"
assert candidate("other-vendor", fake) is None
assert candidate("codex-local", fake) == 1645557742000
```

## Consequences

The [timestamp resolver](../../src/operations/streams/timestamp.rs) prefers
explicit event time. Missing times use creation time when available for the
first record, otherwise modification time. Copies and restores can change both.
A single ID-derived clock would give an entire resumed session one time and
could hide later edits. Discovery already has a native ID and a file search.
A guessed date must never exclude candidates or select between files.

Revisit only with consented fixtures where event and file times are unusable,
with independently recorded allocation times and a measurable gain in
diagnostic coverage. A future local, opt-in diagnostic could read an existing
typed identifier, retain its source reference and emit a separate nullable
`estimated_object_created_ms`, method `uuid7-ms/v1`, precision, confidence,
and reason for uncertainty. Leave unsupported formats unknown. Retain the
original ID under its existing access and deletion policy. Add no collection,
network lookup, index key, ordering input or inference on the trace path.
