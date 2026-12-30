import unittest

from trace_io import check_entries, loop_calls


class TracePolicy(unittest.TestCase):
    def test_check_only_runs_in_named_entry_points(self):
        source = b'fn ingest() { let _ = "exec_git()"; /* fs::read(p) */ } fn later() { fs::read(p); }'
        self.assertEqual(check_entries(source, {"ingest"}), [])
        self.assertTrue(check_entries(source, {"renamed"}))

    def test_qualified_and_method_calls(self):
        for call in (
            "std::fs::read(p)",
            "repo.exec_git_allow_nonzero(cmd)",
            "file.is_file()",
            "Command::new(cmd)",
        ):
            with self.subTest(call=call):
                self.assertTrue(check_entries(f"fn ingest() {{ {call}; }}".encode(), {"ingest"}))

    def test_loop_advisory_excludes_constant_work_before_loop(self):
        source = b"fn run() { repo.exec_git(cmd);\nfor item in items { repo.exec_git_stdin(item); } }"
        self.assertEqual(loop_calls(source), {2})
