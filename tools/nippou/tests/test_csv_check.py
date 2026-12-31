"""集計CSV を裏で比べる(v4.55.0 `services/csv_check`)

ここでは部品(exe)の代わりに、書いた CSV をそのまま(または少し変えて)返す。本物の exe で通すのは
入口の `tests/test_exe_csv_check.py`。

    ・日報を待たせない・失敗しても影響しない・止められる
    ・記録に値を書かない(ファイル名・行・列名だけ)
    ・設定画面に、何日分を比べて違いが何件かが出る
"""
from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests._web import HAS_FLASK, SKIP_REASON, WebTestCase

DAY, LINE = "2026年8月26日", "L-1"


@unittest.skipUnless(HAS_FLASK, SKIP_REASON)
class CsvCheckTests(WebTestCase):
    def setUp(self) -> None:
        super().setUp()
        # `WebTestCase` が1件ごとにモジュールを読み直すので、ここで取り直す
        global DetailRecord, HeaderRecord, csv_check, day_csv, summary
        from nippou.db.models import DetailRecord, HeaderRecord
        from nippou.services import csv_check, day_csv, summary
        for one in (mock.patch.dict(os.environ, {csv_check.EXE_ENV: str(self.tmp / "ない.exe")}),
                    mock.patch.object(csv_check, "SETTLE_SECONDS", 0.0),
                    mock.patch.object(csv_check, "_ask", self.answer)):
            one.start()
            self.addCleanup(one.stop)
        self.addCleanup(csv_check.wait_idle, 10)
        self.change = {}
        self.asked: list = []
        self.db = self.repo()

    def answer(self, job) -> dict:
        self.asked.append(job)
        made = {kind: job.files[kind][0].read_bytes().decode("utf-8") for kind in csv_check.KINDS}
        for kind, (old, new) in self.change.items():
            assert old in made[kind]
            made[kind] = made[kind].replace(old, new)
        return {"core": "9.9.9", **made}

    def admin(self) -> None:
        from nippou.config import SETTINGS
        self.assertEqual(self.post("/api/settings/admin", {"enable": True, "password": SETTINGS.admin_password}).status_code, 200)

    def page(self) -> str:
        return self.get("/settings").get_data(as_text=True)

    def save_choice(self, wanted: bool):
        done = self.post("/api/settings/csv-check", {"enabled": wanted})
        return done.status_code, done.get_json()

    def write(self, day: str = DAY, lot: str = "ひみつロット", **more) -> None:
        self.db.save(HeaderRecord(day, LINE, "1直", 1, worker="ひみつの人"),
                     [DetailRecord(day, LINE, "1直", 1, 1, lot=lot, con="10", wei="100", s="0", th="30", **more)])
        summary.refresh_shift(self.db, day, LINE, "1直", {"0": "休憩"})
        day_csv.write_day(self.db, day, LINE)
        self.assertTrue(csv_check.wait_idle(20))

    def test_同じなら日数だけが増える(self) -> None:
        self.write()
        self.write(lot="直した")                                   # 同じ日の書き直しは1日のまま
        self.write("2026年8月27日")
        found = csv_check.status()
        self.assertEqual((found["days"], found["differences"], found["skipped"], found["core"]), (2, 0, 0, "9.9.9"))
        self.assertFalse(found["ready"])

    def test_違いは場所だけを残し値を残さない(self) -> None:
        self.change = {"detail": ("ひみつロット", "ちがうロット")}
        self.write()
        raw = csv_check.record_path().read_text(encoding="utf-8")
        self.assertNotIn("ひみつ", raw)
        self.assertNotIn("ちがう", raw)
        record = json.loads(raw)
        self.assertEqual((record["result"], record["count"]), (csv_check.DIFFERENT, 1))
        self.assertEqual(record["diffs"], [{"file": f"集計明細_2026-08-26_{LINE}.csv", "row": 2, "column": "ロット№"}])
        self.assertEqual(csv_check.status()["differences"], 1)

    def test_行の数と書き方の違いも言う(self) -> None:
        def places(want, got):
            return [(d["row"], d["column"]) for d in csv_check.differences("f", want.encode(), got.encode())]
        self.assertEqual(places("a,b\r\n1,2\r\n", "a,b\r\n1,2\r\n"), [])
        self.assertEqual(places("a,b\r\n1,2\r\n", "a,b\r\n"), [(2, "(行の数)")])
        self.assertEqual(places("a,b\r\n1,2\r\n", "a,b\r\n1\r\n"), [(2, "(列の数)")])
        self.assertEqual(places("a,b\r\n1,2\r\n", 'a,b\r\n"1",2\r\n'), [(0, "(引用符・改行などの書き方)")])
        self.assertEqual(places("a,b\r\n1,2\r\n", "a,b\r\n1,3\r\n"), [(2, "b")])

    def test_20日分で違いが無ければ候補になり部品の版が変われば数え直す(self) -> None:
        for number in range(1, 21):
            csv_check._write_record({"at": "2026-08-01T00:00:00", "date": f"2026年8月{number}日", "line": LINE,
                                     "result": csv_check.SAME, "core": "1", "diffs": [], "count": 0})
        self.assertTrue(csv_check.status()["ready"])
        self.assertIn("日分以上を比べて、違いは0件です", self.page())
        csv_check._write_record({"at": "", "date": DAY, "line": LINE, "result": csv_check.DIFFERENT, "core": "1",
                                 "diffs": [{"file": "f.csv", "row": 3, "column": "直"}], "count": 5})
        found = csv_check.status()
        self.assertEqual((found["days"], found["differences"], found["ready"]), (21, 1, False))
        self.assertEqual(found["recent"][0]["text"], "f.csv 3行目「直」 ほか4か所")
        self.write()                                                # 新しい部品(9.9.9)
        self.assertEqual((csv_check.status()["days"], csv_check.status()["differences"]), (1, 0))

    def test_集計より後で明細が変わった日は違いに数えない(self) -> None:
        self.db.save(HeaderRecord(DAY, LINE, "1直", 1, worker="甲"),
                     [DetailRecord(DAY, LINE, "1直", 1, 1, lot="A", con="10")])
        summary.refresh_shift(self.db, DAY, LINE, "1直", {})
        self.db.save(HeaderRecord(DAY, LINE, "1直", 1, worker="甲"),
                     [DetailRecord(DAY, LINE, "1直", 1, 1, lot="A", con="11")])
        day_csv.write_day(self.db, DAY, LINE)
        self.assertTrue(csv_check.wait_idle(20))
        found = csv_check.status()
        self.assertEqual((found["days"], found["differences"], found["skipped"]), (0, 0, 1))
        self.assertIn("集計を作り直す", found["skipped_why"])
        self.assertEqual(self.asked, [])

    def test_部品が動かなくても集計CSVは書け理由だけが残る(self) -> None:
        with mock.patch.object(csv_check, "_ask", side_effect=ValueError("ひみつの人")):
            self.write()
        raw = csv_check.record_path().read_text(encoding="utf-8")
        self.assertIn("ValueError", raw)
        self.assertNotIn("ひみつ", raw)
        self.assertEqual(csv_check.status()["skipped"], 1)

    def test_写し取りに失敗しても集計CSVは書ける(self) -> None:
        with mock.patch.object(csv_check, "_copy", side_effect=RuntimeError("x")):
            self.write()
        self.assertFalse(csv_check.record_path().exists())

    def test_止めていれば何もしない(self) -> None:
        self.assertEqual(self.save_choice(False)[0], 403)
        self.admin()
        status, body = self.save_choice(False)
        self.assertEqual((status, body["enabled"]), (200, False))
        self.write()
        self.assertEqual(self.asked, [])
        self.assertIn('id="csv-check-now">比べない<', self.page())
        self.save_choice(True)
        self.write()
        self.assertEqual(len(self.asked), 1)
        self.assertIn("比べた日: <b>1日分</b> / 違い: <b>0件</b>", self.page())

    def test_exeから起こしていなければ何もしない(self) -> None:
        with mock.patch.dict(os.environ, {csv_check.EXE_ENV: ""}):
            self.write()
            self.assertIn('id="csv-check-off"', self.page())
        self.assertEqual(self.asked, [])

    def test_記録は古い方から捨てる(self) -> None:
        with mock.patch.object(csv_check, "MAX_RECORDS", 10):
            for number in range(25):
                csv_check._write_record({"result": csv_check.SAME, "at": str(number)})
        found = csv_check.records()
        self.assertLessEqual(len(found), 10)
        self.assertEqual(found[-1]["at"], "24")


if __name__ == "__main__":
    unittest.main()
