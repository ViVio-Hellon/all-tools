"""部品(Rust)の出力を、正解データと比べる試験

    cd crates/nippou-core
    python -m unittest tests.test_rust

cargo が要ります。無いPCでは飛ばしますが、**CI では飛ばさずに落とします**。
"""
from __future__ import annotations

import os
import shutil
import sqlite3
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
            with self.subTest(name):
                self.assertEqual(compare.trees(CASES / name / "expected", self.out / name, show=True), [])

    def test_でたらめなブックでも日報と同じ(self) -> None:
        """見本に無い組み合わせ。種を決めてあるので、いつも同じブックになる。"""
        done = subprocess.run([sys.executable, str(CRATE / "golden" / "random_books.py"), "--count", "60"],
                              capture_output=True, text=True, encoding="utf-8",
                              env={**os.environ, "PYTHONIOENCODING": "utf-8"})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("一致しました", done.stdout)


@unittest.skipUnless(shutil.which("cargo") or os.environ.get("CI"), "cargo がありません")
class 手元のブックで比べる(unittest.TestCase):
    """README の手順をそのまま通す。実物の代わりに、作り物を外のフォルダへ置く。"""

    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = Path(folder.name).resolve()
        self.books = self.tmp / "ブック"
        for number, name in enumerate(("01_basic", "05_stop_codes", "10_refuse", "03_next_shift"), start=1):
            shutil.copytree(CASES / name / "input", self.books / f"{number}月", ignore=shutil.ignore_patterns("*.json", "*.csv"))
        (self.books / "~$1.xlsx").write_bytes(b"x")
        self.csv = shutil.copy(CASES / "05_stop_codes/input/停止内訳.csv", self.tmp / "停止内訳.csv")
        self.master = self.tmp / "伝送用ファイル.sqlite3"
        conn = sqlite3.connect(self.master)
        for number in (1, 2, 3):
            conn.execute(f'CREATE TABLE "作業停止時間内訳_{number}" ("内訳" TEXT, "内訳番号" TEXT)')
            conn.execute(f'INSERT INTO "作業停止時間内訳_{number}" VALUES (?, ?)', (f"表の名前{number}", "1タG"[number - 1]))
        conn.commit()
        conn.close()

    def test_手順のとおりで一致し画面に中身が出ない(self) -> None:
        want, got = self.tmp / "日報", self.tmp / "部品"
        steps = (
            subprocess.run([sys.executable, str(CRATE / "golden/make.py"), "--books", str(self.books), "--out", str(want),
                            "--stop-csv", str(self.csv), "--stop-master", str(self.master)],
                           capture_output=True, text=True, encoding="utf-8", env={**os.environ, "PYTHONIOENCODING": "utf-8"}),
            tool("--books", self.books, "--out", got, "--stop-csv", self.csv, "--stop-master", want / "4_stops.json"))
        for done in steps:
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            self.assertIn("冊を読みました", done.stdout)
            for word in ("作業者", "納入先", "A000001"):
                self.assertNotIn(word, done.stdout + done.stderr)
        self.assertEqual(compare.trees(want, got, show=True), [])
        self.assertIn("マスタ", (want / "4_stops.json").read_text(encoding="utf-8"))

    def test_リポジトリの中と使用中の出力先は断る(self) -> None:
        inside, used = CRATE / "target" / "手元", self.tmp / "使用中"
        used.mkdir()
        (used / "前の.txt").write_text("x", encoding="utf-8")
        for books, out in ((self.books, inside), (CASES, self.tmp / "a"), (self.books, self.books / "b"),
                           (self.books, used)):
            with self.subTest(out=str(out)):
                self.assertEqual(tool("--books", books, "--out", out).returncode, 2)
        self.assertEqual([p.name for p in used.iterdir()], ["前の.txt"])
        self.assertFalse(inside.exists())


if __name__ == "__main__":
    unittest.main()
