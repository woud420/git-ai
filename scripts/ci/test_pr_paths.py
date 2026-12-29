import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

from pr_paths import can_skip, changed_paths

ROOT = Path(__file__).resolve().parents[2]


class PullRequestChecks(unittest.TestCase):
    def test_required_checks_are_always_scheduled(self):
        for workflow in ["lint-format", "test"]:
            yaml = (ROOT / f".github/workflows/{workflow}.yml").read_text()
            self.assertIn("\n  pull_request:\n  push:\n", yaml)
            self.assertIn("\n  merge_group:\n    branches: [main]", yaml)
            self.assertIn("\n  push:\n    branches: [main]\n    paths:\n", yaml)
            self.assertIn("python3 scripts/ci/pr_paths.py", yaml)
            self.assertNotIn("steps.changes", yaml.split("jobs:", 1)[0])
            if workflow == "test":
                self.assertIn("    name: Test on ubuntu-latest", yaml)
                self.assertEqual(yaml.count("    needs: [compute-matrix, test]"), 3)
                self.assertEqual(yaml.count("needs.compute-matrix.result != 'success' ||"), 3)
            else:
                self.assertEqual(yaml.count("id: changes"), 3)

    def test_only_irrelevant_paths_allow_skipping(self):
        cases = [
            ("docs/guide.md", True, True),
            ("notes.md\nsrc/fake.rs", True, True),
            ("src/nested/a.rs", False, False),
            ("tests/example.rs", False, False),
            ("Cargo.toml", False, False),
            ("Cargo.lock", False, False),
            ("flake.lock", False, False),
            ("flake.nix", False, False),
            ("Makefile", False, False),
            (".github/actions/setup-rust/resolve.sh", False, False),
            (".github/actions/setup-gnu-make/action.yml", False, False),
            (".github/workflows/lint-format.yml", False, True),
            (".github/workflows/test.yml", True, False),
            ("tools/checkpoint-schema/Cargo.lock", False, True),
            ("tools/module-graph/src/main.rs", False, True),
            ("scripts/release.sh", True, False),
            ("scripts/ci/pr_paths.py", False, False),
        ]
        for path, lint, test in cases:
            with self.subTest(path=path):
                self.assertEqual(can_skip("lint", [path]), lint)
                self.assertEqual(can_skip("test", [path]), test)

    def test_a_rename_out_of_source_and_late_changes_still_run(self):
        paths = ["src/removed.rs", "docs/moved.md"]
        self.assertFalse(can_skip("lint", paths))
        self.assertFalse(can_skip("test", ["docs/info.md"] * 3200 + paths))

    @patch("pr_paths.subprocess.check_output")
    def test_diff_uses_both_parents_and_includes_both_rename_paths(self, read):
        read.side_effect = [b"base\nhead\n", b"src/file\0docs/file\0"]
        self.assertEqual(changed_paths("base", "head"), ["src/file", "docs/file"])
        self.assertIn("--no-renames", read.call_args.args[0])
        self.assertIn("-z", read.call_args.args[0])

    @patch("pr_paths.subprocess.check_output")
    def test_unexpected_checkout_or_failed_diff_runs_everything(self, read):
        read.side_effect = [
            b"old\nhead\n", b"base\nother\n", b"base\nhead\n",
            subprocess.CalledProcessError(128, "git diff"),
        ]
        for _ in range(3):
            self.assertIsNone(changed_paths("base", "head"))
        self.assertFalse(can_skip("lint", None))
        self.assertFalse(can_skip("test", None))
