"""部品(Rust)の出力を、正解データと比べる試験

    cd crates/nippou-core
    python -m unittest tests.test_rust

cargo が要ります。無いPCでは飛ばしますが、**CI では飛ばさずに落とします**。
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

CRATE = Path(__file__).resolve().parent.parent
CASES = CRATE / "golden" / "cases"
sys.path.insert(0, str(CRATE / "golden"))
sys.dont_write_bytecode = True

import compare                                                     # noqa: E402

#: 移し終えた段。名前がこれで始まるものを比べる
STAGES = ("1_cells", "2_pages", "3_summary", "4_stops")


def tool(*args) -> subprocess.CompletedProcess:
    return subprocess.run(["cargo", "run", "--quiet", "--locked", "--example", "golden", "--", *map(str, args)],
                          cwd=CRATE, capture_output=True, text=True, encoding="utf-8")


@unittest.skipUnless(shutil.which("cargo") or os.environ.get("CI"), "cargo がありません")
class 部品と正解(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(folder.cleanup)
        cls.out = Path(folder.name).resolve() / "out"
        done = tool("--cases", CASES, "--out", cls.out)
        if done.returncode:
            raise AssertionError(done.stdout + done.stderr)

    def test_全部の見本が正解と同じ(self) -> None:
        names = sorted(p.name for p in CASES.iterdir())
        self.assertEqual(sorted(p.name for p in self.out.iterdir()), names)
        for name in names:
            for stage in STAGES:
                with self.subTest(f"{name} {stage}"):
                    found = compare.trees(CASES / name / "expected", self.out / name, stage=stage, show=True)
                    self.assertEqual(found, [])


if __name__ == "__main__":
    unittest.main()
