"""Skip expensive PR steps only on a verified, irrelevant merge diff."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

COMMON = ("src/", "tests/", ".github/actions/setup-gnu-make/", ".github/actions/setup-rust/")
FILES = {"Cargo.toml", "Cargo.lock", "Makefile", "flake.nix", "flake.lock"}


def changed_paths(base: str, head: str) -> list[str] | None:
    try:
        parents = subprocess.check_output(["git", "rev-parse", "HEAD^1", "HEAD^2"])
        if parents.decode("ascii").splitlines() != [base, head]:
            return None
        # Compare the actual merge tree to its base. Disabling rename detection
        # includes deleted paths. NUL delimiters preserve arbitrary Git names.
        paths = subprocess.check_output(
            ["git", "diff", "--name-only", "--no-renames", "-z", "HEAD^1", "HEAD", "--"]
        )
    except (OSError, subprocess.CalledProcessError):
        return None
    return [os.fsdecode(path) for path in paths.split(b"\0") if path]


def can_skip(suite: str, paths: list[str] | None) -> bool:
    if paths is None or suite not in {"lint", "test"}:
        return False
    workflow = "lint-format" if suite == "lint" else "test"
    lint_roots = ("scripts/ci/", "tools/checkpoint-schema/", "tools/module-graph/")
    roots = COMMON + (lint_roots if suite == "lint" else ("scripts/",))
    return not any(
        path.startswith(roots)
        or path in FILES
        or path == f".github/workflows/{workflow}.yml"
        for path in paths
    )


if __name__ == "__main__":
    if os.environ["GITHUB_EVENT_NAME"] == "pull_request":
        pr = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_bytes())["pull_request"]
        if can_skip(sys.argv[1], changed_paths(pr["base"]["sha"], pr["head"]["sha"])):
            print("No relevant files changed. Skipping expensive steps.")
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
                print("skip=true", file=output)
