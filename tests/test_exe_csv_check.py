"""集計CSV の裏の照合を、本物の exe で通す(日報 v4.55.0 `services/csv_check`)

    日報の手元DB に作り物の日を入れて集計CSV を書く → 裏で exe が同じ3本を作る → 1バイトずつ比べる
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

ROOT = Path(__file__).resolve().parent.parent


@unittest.skipUnless(_exe.find(), "exe がありません(cd src-tauri && cargo build -p alltools-core)")
class CsvCheckTests(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory(ignore_cleanup_errors=True)
        self.addCleanup(folder.cleanup)
        self.tmp = Path(folder.name).resolve()

    def test_日報が書いた集計CSVと1バイトも違わない(self) -> None:
        """4直・5直・作業停止④⑤・除く人・直ごとに違う停止の名前を含む。"""
        done = subprocess.run([sys.executable, str(ROOT / "tests" / "_csv_check_days.py"), str(self.tmp), _exe.find(), "40", "7"],
                              capture_output=True, text=True, encoding="utf-8", timeout=300,
                              env={**os.environ, "PYTHONIOENCODING": "utf-8"})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        found = json.loads(done.stdout.splitlines()[-1])
        self.assertEqual((found["days"], found["differences"], found["skipped"]), (40, 0, 0), found)
        self.assertTrue(found["ready"])
        # 新しい作り方(--csv-day)と前の作り方。3本と、年月ごとの説明2つ
        self.assertEqual((found["by_rust"], found["unlike"]), (40, []), found)
        self.assertGreater(found["files"], 120)
        self.assertLess(found["made_in"], 5, "集計CSV を1日ぶん作るのに掛かった時間(秒)")
        record = Path(found["path"]).read_text(encoding="utf-8")
        for word in ("甲", "A000001", "休憩"):                     # 作業者・ロット・停止の名前は書かない
            self.assertNotIn(word, record)

    def test_何も開かず何も残さずに答える(self) -> None:
        env = {**os.environ, "ALLTOOLS_LOCAL_DIR": str(self.tmp / "local"), "LOCALAPPDATA": str(self.tmp)}
        for flag, given, code in (
                ("--csv-check", '{"date": "2026年8月1日", "line": "HVC", "stops": {}, "pages": []}', 0),
                ("--csv-check", "壊れた形", 1), ("--csv-check", "", 1),
                ("--csv-day", '{"date": "2026年8月1日", "line": "HVC", "shifts": []}', 0), ("--csv-day", "", 1)):
            with self.subTest(f"{flag} {given[:5]}"):
                done = subprocess.run([_exe.find(), flag], input=given.encode("utf-8"), capture_output=True,
                                      timeout=60, env=env)
                self.assertEqual(done.returncode, code)
                self.assertEqual("error" in json.loads(done.stdout.decode("utf-8")), bool(code))
        self.assertEqual(list(self.tmp.iterdir()), [], "手元の領域に何か作った")


if __name__ == "__main__":
    unittest.main()
