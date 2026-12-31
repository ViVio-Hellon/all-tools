"""日ごとの集計CSV を Rust に作らせる(v4.56.0 `reporting/csv_rust`)

ここでは exe の代わりに決まった答えを返す。本物の exe との比べは、入口の `tests/test_exe_csv_check.py`。
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests._web import HAS_FLASK, SKIP_REASON, WebTestCase

DAY, LINE = "2026年8月26日", "L-1"
GOOD = {"core": "9", "aggregate": "\ufeffa\r\n1\r\n", "detail": '\ufeffb\r\n"1\n\u2028",\r\n2\r\n', "stop": "\ufeffc\r\n",
        "legend": "\ufeff読み方\r\n", "guide": "\ufeff計算\r\n"}


@unittest.skipUnless(HAS_FLASK, SKIP_REASON)
class CsvRustTests(WebTestCase):
    def setUp(self) -> None:
        super().setUp()
        global csv_export, csv_rust
        from nippou.db.models import DetailRecord, HeaderRecord
        from nippou.reporting import csv_export, csv_rust
        from nippou.services import summary
        for one in (mock.patch.dict(os.environ, {csv_rust.EXE_ENV: str(self.tmp / "ない.exe")}),
                    mock.patch.object(csv_rust.subprocess, "run", self.run_exe)):
            one.start()
            self.addCleanup(one.stop)
        self.asked: list = []
        self.reply = (0, json.dumps(GOOD).encode())
        self.db = self.repo()
        self.db.save(HeaderRecord(DAY, LINE, "1直", 1, worker="ひみつの人"),
                     [DetailRecord(DAY, LINE, "1直", 1, 1, lot="ひみつ", con="10", wei="0.1", s="0", th="30")])
        summary.refresh_shift(self.db, DAY, LINE, "1直", {"0": "休憩"})

    def run_exe(self, args, **more):
        self.asked.append((args[1:], json.loads(more["input"])))
        if isinstance(self.reply, Exception):
            raise self.reply
        return subprocess.CompletedProcess(args, self.reply[0], self.reply[1], b"")

    def write(self):
        return csv_export.write_daily_set(self.db, DAY, LINE, self.tmp / "出力")

    def by_python(self) -> bool:
        path, _ = self.write().files["aggregate"]
        return path.read_text(encoding="utf-8-sig").startswith("日付,")

    def test_答えのバイト列をそのまま置く(self) -> None:
        done = self.write()
        for kind, (path, count) in done.files.items():
            self.assertEqual(path.read_bytes(), GOOD[kind].encode())
        self.assertEqual({k: v for k, (_, v) in done.files.items()}, {"aggregate": 1, "detail": 2, "stop": 0})
        self.assertEqual(done.legend.read_bytes(), GOOD["legend"].encode())
        self.assertEqual(done.guide.read_bytes(), GOOD["guide"].encode())
        self.assertEqual(len(done.placed), 2)
        self.assertEqual(self.write().placed, (), "同じ説明は置き直さない")
        args, given = self.asked[0]
        self.assertEqual(args, ["--csv-day"])
        self.assertEqual(given["shifts"][0]["lots"][0]["numbers"][5], "0.1", "数は repr の字で渡す")

    def test_設定で前の作り方に戻せる(self) -> None:
        self.assertEqual(self.post("/api/settings/csv-maker", {"maker": "python"}).status_code, 403)
        from nippou.config import SETTINGS
        self.post("/api/settings/admin", {"enable": True, "password": SETTINGS.admin_password})
        self.assertEqual(self.post("/api/settings/csv-maker", {"maker": "x"}).status_code, 400)
        self.assertEqual(self.post("/api/settings/csv-maker", {"maker": "python"}).get_json()["maker"], "python")
        self.assertTrue(self.by_python())
        self.assertEqual(self.asked, [])
        self.assertIn('id="csv-maker-now">前の作り方(Python)<', self.get("/settings").get_data(as_text=True))
        self.post("/api/settings/csv-maker", {"maker": "rust"})
        self.assertFalse(self.by_python())

    def test_exeが動かなければ前の作り方で書きしばらく頼まない(self) -> None:
        for reply in (OSError("ひみつ"), subprocess.TimeoutExpired("x", 1), (0, b"?"), (0, b"{}"), (0, b"[]")):
            with self.subTest(type(reply)):
                csv_rust.forget_failure()
                self.asked.clear()
                self.reply = reply
                self.assertTrue(self.by_python())
                self.assertTrue(self.by_python())
                self.assertEqual(len(self.asked), 1)
                self.assertNotIn("ひみつ", csv_rust.status()["why"])
        self.assertIn("csv-maker-why", self.get("/settings").get_data(as_text=True))

    def test_断られた日だけ前の作り方で書く(self) -> None:
        self.reply = (1, json.dumps({"error": "知らない停止の分類です"}).encode())
        self.assertTrue(self.by_python())
        self.reply = (0, json.dumps(GOOD).encode())
        self.assertFalse(self.by_python())

    def test_exeから起こしていなければ前の作り方(self) -> None:
        with mock.patch.dict(os.environ, {csv_rust.EXE_ENV: ""}):
            self.assertTrue(self.by_python())
        self.assertEqual(self.asked, [])

    def test_書けないときの例外は前と同じ(self) -> None:
        (self.tmp / "出力").write_text("フォルダの名前のファイル", encoding="utf-8")
        with self.assertRaises(OSError):
            self.write()


if __name__ == "__main__":
    unittest.main()
