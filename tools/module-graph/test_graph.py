"""Contract checks for the source graph. Run with python3 -B tools/module-graph/test_graph.py."""
import tempfile
import unittest
from pathlib import Path

from analyze import analyze


class DependencyGraph(unittest.TestCase):
    def test_only_evidenced_edges_enter_the_production_cycle(self):
        fixture = {
            "lib.rs": 'mod a; mod b; mod c; mod r#await; #[cfg(test)] mod extra;\n'
                      '#[path = "../generated/code.rs"] mod generated;',
            "a.rs": 'use crate::b::{Beta as Label, missing};\n'
                    'fn run() { crate::b::work(); println!("{}", crate::c::VALUE); }\n'
                    '#[cfg(unix)] fn platform() { crate::c::call(); }\n'
                    '#[cfg(feature = "demo")] fn demo() { crate::c::call(); }\n'
                    'pub struct Alpha;\n'
                    '// crate::c::call();\n',
            "b.rs": 'pub struct Beta; pub fn work() { super::a::run(); }\n'
                    'pub use crate::c::VALUE;\n'
                    '#[cfg(test)] mod tests { fn check() { crate::c::call() } }',
            "c.rs": 'pub const VALUE: u8 = 1; pub fn call() {}',
            "extra.rs": 'use crate::b::Beta;',
            "await.rs": 'fn check() { crate::b::work::absent(); }',
            "orphan.rs": 'use crate::c::VALUE;',
        }
        with tempfile.TemporaryDirectory() as root:
            src = Path(root) / "src"
            src.mkdir()
            for name, body in fixture.items():
                (src / name).write_text(body)
            first = analyze(src)
            self.assertEqual(first, analyze(src))
        self.assertEqual(first["coverage"]["rust_files"], len(fixture))
        self.assertEqual(first["coverage"]["unattached"], ["src/orphan.rs"])
        self.assertEqual(len(first["cycles"]), 1)
        cycle = first["cycles"][0]
        self.assertEqual(cycle["members"], ["src/a.rs", "src/b.rs"])
        self.assertEqual(cycle["path"], ["src/a.rs", "src/b.rs", "src/a.rs"])
        self.assertTrue(cycle["cut_candidates"])
        self.assertEqual(first["fan_in"]["src/b.rs"], 1)
        lanes = {edge["lane"] for edge in first["edges"]}
        self.assertTrue({"production", "test", "conditional", "reexport"} <= lanes)
        self.assertTrue(any(e["path"].endswith("missing") for e in first["unresolved"]))
        self.assertTrue(any(e["path"].endswith("absent") for e in first["unresolved"]))
        self.assertTrue(first["macros"])
        self.assertTrue(first["generated"])
        self.assertGreater(first["all_lanes"]["unique_pairs"], first["summary"]["unique_pairs"])
        self.assertEqual(len(first["source_sha256"]), 64)
        for edge in first["edges"]:
            self.assertGreater(edge["line"], 0)
            self.assertGreater(edge["target_line"], 0)
            if edge["lane"] == "production":
                self.assertNotEqual(edge["target"], "src/c.rs")


if __name__ == "__main__":
    unittest.main()
