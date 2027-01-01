"""Run new-code checks against the pull request or push base."""

import json
import os
import re
import subprocess
import tempfile
import tomllib
from collections import defaultdict
from collections.abc import Iterator
from pathlib import Path

Diagnostic = tuple[str, int, str, str]
Findings = defaultdict[tuple[str, str, str], list[tuple[int, int, str]]]


def git(*args: str) -> str:
    return subprocess.check_output(["git", *args], text=True).rstrip("\n")


def base_commit() -> str:
    ref = os.getenv("LINT_BASE")
    event = os.getenv("GITHUB_EVENT_NAME")
    if not ref and event in {"pull_request", "merge_group", "push"}:
        payload = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
        if event == "pull_request":
            ref = payload["pull_request"]["base"]["sha"]
        elif event == "merge_group":
            ref = payload["merge_group"]["base_sha"]
        else:
            ref = payload["before"]
            if ref == "0" * 40:
                raise SystemExit("Initial push has no baseline. Set LINT_BASE to a known clean commit.")
    if not ref:
        remote = "refs/remotes/origin/main"
        ref = remote if git("for-each-ref", "--format=%(refname)", remote) else "HEAD^"
    return git("merge-base", "--", ref, "HEAD")


def check_clones(base: str) -> None:
    subprocess.run(
        [
            "npx",
            "--yes",
            "jscpd@5.5.0",
            "--baseline-from-ref",
            base,
            "--new-only",
            "--fail-on-new-clones",
            "--min-lines",
            "5",
            "--min-tokens",
            "50",
            "--format",
            "rust,python,javascript,typescript,tsx,jsx,bash",
            "--ignore",
            (
                "**/node_modules/**,**/.tools/**,**/.venv/**,**/dist/**,**/target/**,"
                "**/vendor/**,**/fixtures/**,**/tests/**,**/test/**,**/__tests__/**,"
                "**/tests.rs,**/test_*.py,**/*_test.py,**/*.test.*,**/*.spec.*"
            ),
            "--no-tips",
            ".",
        ],
        check=True,
    )


def output(root: Path, *command: str | Path) -> str:
    result = subprocess.run(command, cwd=root, text=True, stdout=subprocess.PIPE, check=False)
    if result.returncode not in (0, 1) or (result.returncode and not result.stdout.strip()):
        raise SystemExit(f"{command[0]} failed to produce diagnostics ({result.returncode})")
    return result.stdout


def snapshot(base: str, target: Path) -> None:
    # Materialize committed sources without switching branches or running checkout hooks.
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "archive", base], stdout=archive, check=True)
        archive.seek(0)
        subprocess.run(["tar", "-xf", "-"], cwd=target, stdin=archive, check=True)


def findings(root: Path, paths: set[str]) -> Findings:
    # Match occurrences by rule, path and source text. Line numbers are for reporting only.
    grouped: Findings = defaultdict(list)
    for path, line, code, message in diagnostics(root, paths):
        source = (root / path).read_text(encoding="utf-8").splitlines()[line - 1].strip()
        score = re.search(r"(?:complexity (?:of |is )?\(?|too complex \()(\d+)", message, re.I)
        value = int(score[1]) if score else 0
        grouped[path, code, source].append((value, line, message))
    return grouped


def compare(base: str) -> None:
    changed = set(git("diff", "--name-only", "--no-renames", "-z", base).split("\0")) - {""}
    if not any(
        path.endswith((".py", ".ts", ".mjs", ".js", ".rs", "Cargo.toml", "Cargo.lock", ".sh", "install"))
        for path in changed
    ):
        return
    # Rust diagnostics cover whole crates. An addition or deletion must trigger
    # both scans, even when no changed Rust path exists in one revision.
    rust = {p for p in changed if p.endswith((".rs", "Cargo.toml", "Cargo.lock"))}
    with tempfile.TemporaryDirectory() as folder:
        old = Path(folder).resolve()
        snapshot(base, old)
        before = findings(old, rust | {path for path in changed if (old / path).is_file()})
    after = findings(Path.cwd(), rust | {path for path in changed if Path(path).is_file()})
    errors = []
    for key, entries in after.items():
        path, code, _ = key
        prior = sorted(before[key], reverse=True)
        for index, (score, line, message) in enumerate(sorted(entries, reverse=True)):
            if index >= len(prior) or score > prior[index][0]:
                errors.append(f"{path}:{line} [{code}] {message}")
    if errors:
        raise SystemExit("\n".join(sorted(errors)))


def python_checks(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    files = sorted("./" + path for path in paths if path.endswith(".py"))
    if not files:
        return
    result = output(
        root,
        "ruff",
        "check",
        "--isolated",
        "--target-version",
        "py312",
        "--preview",
        "--select",
        "B904,B905,C901,DTZ005,PGH003,PLW1510,BLE001,ANN401,PLW1514,S110",
        "--output-format",
        "json",
        *files,
    )
    for item in json.loads(result):
        yield (
            str(Path(item["filename"]).relative_to(root)),
            item["location"]["row"],
            item["code"],
            item["message"],
        )
    result = output(
        root,
        "mypy",
        "--python-version",
        "3.13",
        "--follow-imports=skip",
        "--explicit-package-bases",
        "--disallow-any-explicit",
        "--output",
        "json",
        *files,
    )
    for row in result.strip().splitlines():
        item = json.loads(row)
        if item["code"] in {"explicit-any", "syntax"}:
            yield str(Path(item["file"])), item["line"], item["code"], item["message"]


def javascript_checks(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    files = sorted("./" + path for path in paths if path.endswith((".ts", ".mjs", ".js")))
    if not files:
        return
    rules = [
        "@typescript-eslint/no-unsafe-assignment",
        "@typescript-eslint/no-unsafe-call",
        "@typescript-eslint/no-unsafe-member-access",
        "@typescript-eslint/no-unsafe-return",
        "@typescript-eslint/no-unsafe-type-assertion",
        "complexity",
    ]
    if root != Path.cwd():
        for folder in ["node_modules", "agent-support/opencode/node_modules"]:
            (root / folder).symlink_to(Path.cwd() / folder, target_is_directory=True)
    for typed in (True, False):
        selected = [f for f in files if f.endswith(".ts") == typed]
        if selected:
            yield from eslint(root, selected, rules if typed else ["complexity"])


def eslint(root: Path, files: list[str], rules: list[str]) -> Iterator[Diagnostic]:
    config = Path.cwd() / "ci/lint/eslint.config.mjs"
    result = output(
        root,
        Path.cwd() / "node_modules/.bin/eslint",
        "--config",
        config,
        "--format",
        "json",
        "--rule",
        json.dumps({rule: "error" for rule in rules}),
        *files,
    )
    for report in json.loads(result):
        path = str(Path(report["filePath"]).relative_to(root))
        for item in report["messages"]:
            if item.get("fatal") or item["ruleId"] is None:
                raise SystemExit(f"{path}: {item['message']}")
            if item["ruleId"] in rules:
                yield path, item["line"], item["ruleId"], item["message"]


def rust_checks(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    if not any(path.endswith((".rs", "Cargo.toml", "Cargo.lock")) for path in paths):
        return
    # Cargo defaults to libraries and binaries, excluding test-only code.
    production = [
        "clippy::unwrap_used",
        "clippy::expect_used",
        "clippy::print_stdout",
        "clippy::exit",
        "clippy::let_underscore_must_use",
    ]
    rules = [
        "clippy::allow_attributes_without_reason",
        "clippy::cognitive_complexity",
        "clippy::unused_result_ok",
    ]
    for manifest in [
        "Cargo.toml",
        "tools/checkpoint-schema/Cargo.toml",
        "tools/module-graph/Cargo.toml",
    ]:
        if not (root / manifest).exists():
            continue
        passes = [(rules, ["--all-targets"]), (production, [])]
        # --all-features also enables test-support and hides production branches.
        if manifest == "Cargo.toml":
            package = tomllib.loads((root / manifest).read_text(encoding="utf-8"))
            if "keyring" in package.get("features", {}):
                passes.append((production, ["--features", "keyring"]))
        for selected, targets in passes:
            command = [
                "cargo",
                "clippy",
                "--locked",
                *targets,
                "--manifest-path",
                manifest,
                "--message-format=json",
                "--target-dir",
                root / Path(manifest).parent / "target",
                "--",
                *(flag for rule in selected for flag in ("-W", rule)),
            ]
            result = subprocess.run(command, cwd=root, text=True, stdout=subprocess.PIPE, check=False)
            yield from clippy_messages(result.stdout, manifest, selected, targets)
            result.check_returncode()


def clippy_messages(
    report: str, manifest: str, rules: list[str], targets: list[str]
) -> Iterator[Diagnostic]:
    suffix = " keyring" if "keyring" in targets else ""
    for row in report.splitlines():
        record = json.loads(row)
        if record["reason"] != "compiler-message":
            continue
        message = record["message"]
        if message["level"] == "error":
            raise SystemExit(message["rendered"])
        rule = (message["code"] or {}).get("code")
        if rule not in rules:
            continue
        span = next(span for span in message["spans"] if span["is_primary"])
        path = str(Path(manifest).parent / span["file_name"])
        if "--all-targets" not in targets and path == "src/bin/git-ai-test-git-shim.rs":
            continue
        yield path, span["line_start"], rule + suffix, message["message"]


def adapters(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    if not any(path.endswith(".rs") for path in paths):
        return
    result = output(
        root, "arch-lint", "-c", Path.cwd() / "ci/lint/arch-lint.toml", "check", "--format", "json", "."
    )
    for item in json.loads(result)["violations"]:
        location = item["location"]
        yield location["file"], location["line"], item["code"], item["message"]


def scripts(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    files = sorted("./" + path for path in paths if path.endswith((".sh", "install")))
    if files:
        for item in json.loads(output(root, "shellcheck", "--include=2086", "-f", "json", *files)):
            yield str(Path(item["file"])), item["line"], "SC2086", item["message"]


def diagnostics(root: Path, paths: set[str]) -> Iterator[Diagnostic]:
    yield from python_checks(root, paths)
    yield from javascript_checks(root, paths)
    yield from rust_checks(root, paths)
    yield from adapters(root, paths)
    yield from scripts(root, paths)


def main() -> None:
    base = base_commit()
    print(f"Lint baseline: {base}", flush=True)
    check_clones(base)
    report = subprocess.run(
        ["complexipy", "--diff", base, "-mx", "15", "--failed", "."],
        text=True,
        stdout=subprocess.PIPE,
        check=False,
    )
    if report.returncode:
        raise SystemExit(report.stdout or "complexipy failed")
    compare(base)


if __name__ == "__main__":
    main()
