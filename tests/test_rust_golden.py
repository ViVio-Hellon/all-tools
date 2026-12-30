"""Rust の土台が比べる「見本」が、いまの Python の答えと同じか(`scripts/rust_golden.py`)

Python の計算を直して見本を作り直し忘れると、Rust は古い答えと比べ続けてしまう。直したら
`python scripts/rust_golden.py` で作り直し、`cargo test -p alltools-biz` で Rust の側も直す。
"""
import os
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


class RustGoldenTest(unittest.TestCase):
    @unittest.skipIf(os.name == "nt", "見本は Linux で固める(道の書き方・大文字小文字の扱いが違う)。Windows では Rust の側を同じ見本と比べる")
    def test_見本はいまのPythonの答えと同じ(self):
        done = subprocess.run([sys.executable, str(ROOT / "scripts" / "rust_golden.py"), "--check"],
                              capture_output=True, encoding="utf-8", timeout=300, env=dict(os.environ, PYTHONIOENCODING="utf-8"))
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)


if __name__ == "__main__":
    unittest.main()
