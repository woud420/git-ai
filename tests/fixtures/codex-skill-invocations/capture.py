"""Exercise Codex CLI against a local scripted Responses API and OTLP receiver."""

import gzip
import hashlib
import http.server
import json
import os
import pathlib
import subprocess
import tempfile
import threading

base = pathlib.Path(tempfile.mkdtemp(prefix="eng-963-")).resolve()
print(base, flush=True)
repo = base / "repo"
home = base / "codex"
home.mkdir()
repo.mkdir()
skill = repo / ".agents/skills/capture-probe/SKILL.md"
skill.parent.mkdir(parents=True)
skill.write_text(
    '---\nname: capture-probe\ndescription: Translate a sample color to PROBE.\nmetadata:\n  version: "1.2.0"\n---\nReturn PROBE.\n'
)
# The fixture owns an editable source file and exposes it through a skill installation symlink.
source = repo / "skills/capture-probe/SKILL.md"
source.parent.mkdir(parents=True)
skill.rename(source)
skill.parent.rmdir()
skill.parent.symlink_to("../../skills/capture-probe", target_is_directory=True)
env = {
    "PATH": os.environ["PATH"],
    "HOME": str(base),
    "CODEX_HOME": str(home),
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "OTEL_BLRP_SCHEDULE_DELAY": "30",
}


def git(*args):
    return subprocess.check_output(["git", *args], cwd=repo, env=env, text=True).strip()


git("init", "-q")
git("add", ".")
git(
    "-c",
    "user.name=Fixture",
    "-c",
    "user.email=fixture@example.invalid",
    "commit",
    "-qm",
    "skill",
)
print(
    "revision",
    git("rev-parse", "HEAD"),
    "blob",
    git("hash-object", str(skill)),
    "sha256",
    hashlib.sha256(skill.read_bytes()).hexdigest(),
    flush=True,
)
case = ""
step = 0


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_error(404)

    def do_POST(self):
        global step
        data = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.headers.get("Content-Encoding") == "gzip":
            data = gzip.decompress(data)
        if self.path.endswith("/logs"):
            with (base / (case + ".otel")).open("ab") as f:
                f.write(data + b"\n")
            self.send_response(200)
            self.end_headers()
            self.wfile.write(b"{}")
            return
        if not self.path.rstrip("/").endswith("/responses"):
            self.send_error(404)
            return
        step += 1
        events = []

        def add(kind, **kw):
            events.append(dict(type=kind, **kw))

        rid = f"resp_{step}"
        add(
            "response.created",
            response={
                "id": rid,
                "object": "response",
                "status": "in_progress",
                "output": [],
            },
        )
        if case in ("implicit", "repeat", "mixed", "inspect", "edit") and step <= (
            2 if case == "repeat" else 1
        ):
            cmd = (
                "cat .agents/skills/capture-probe/SKILL.md"
                if case != "edit"
                else "sed -i.bak 's/Return PROBE/Return PROBE exactly/' skills/capture-probe/SKILL.md"
            )
            item = {
                "type": "function_call",
                "name": "exec_command",
                "call_id": f"call_{step}",
                "arguments": json.dumps({"cmd": cmd}),
            }
        else:
            item = {
                "type": "message",
                "id": f"msg_{step}",
                "role": "assistant",
                "content": [{"type": "output_text", "text": "PROBE"}],
            }
        add("response.output_item.done", output_index=0, item=item)
        add(
            "response.completed",
            response={
                "id": rid,
                "object": "response",
                "status": "completed",
                "output": [],
                "usage": {"input_tokens": 10, "output_tokens": 2, "total_tokens": 12},
            },
        )
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        self.wfile.write(
            "".join("data: " + json.dumps(e) + "\n\n" for e in events).encode()
        )


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
url = "http://127.0.0.1:" + str(server.server_port)
threading.Thread(target=server.serve_forever, daemon=True).start()
(home / "config.toml").write_text(f'''model = "gpt-5"
model_provider = "fixture"
approval_policy = "never"
[projects."{repo}"]
trust_level = "trusted"
[model_providers.fixture]
name = "fixture"
base_url = "{url}/v1"
wire_api = "responses"
requires_openai_auth = false
request_max_retries = 0
stream_max_retries = 0
[otel]
exporter = {{ otlp-http = {{ endpoint = "{url}/v1/logs", protocol = "json" }} }}
log_user_prompt = false
''')
for case, prompt in [
    ("catalog", "Reply OK."),
    ("explicit", "Use $capture-probe to translate blue."),
    ("double", "Use $capture-probe then use $capture-probe again."),
    ("implicit", "Translate blue using the appropriate skill."),
    (
        "repeat",
        "Translate blue twice, loading the matching skill for each translation.",
    ),
    ("mixed", "Use $capture-probe, then load it again."),
    ("inspect", "Read the skill file to review its wording."),
    ("edit", "Edit the capture-probe instructions for clarity."),
]:
    step = 0
    res = subprocess.run(
        ["codex", "exec", "--json", "-C", str(repo), "-s", "workspace-write", prompt],
        env=env,
        check=False,
        capture_output=True,
        text=True,
        timeout=45,
    )
    (base / (case + ".out")).write_text(res.stdout)
    (base / (case + ".err")).write_text(res.stderr)
    print(case, res.returncode, "requests", step, res.stderr[-800:], flush=True)
    if res.returncode:
        raise SystemExit(res.returncode)
server.shutdown()
