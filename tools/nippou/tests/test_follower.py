"""exe(Rust)に仕事を頼むところ(``nippou/follower.py``)と、月ごとの書き出しの頼み方"""
from __future__ import annotations

import os
import sqlite3
import sys
import threading
import unittest
from datetime import date
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests.test_month_roll import AUG, RepoCase  # noqa: E402

DUE = {"due": True, "year": 2026, "month": 8, "label": "2026年8月", "reason": "まだ"}
DONE = {"due": False, "year": 2026, "month": 9, "label": "2026年9月", "reason": "途中"}


class ExeCase(RepoCase):
    """答えは、作り物の exe(``answers`` に並べた順)。"""

    def setUp(self) -> None:
        super().setUp()
        # 画面の試験が `nippou` を読み直すので、ここでも読み直して、全部を同じ組にそろえる
        for name in [m for m in sys.modules if m.startswith(("nippou", "app"))]:
            del sys.modules[name]
        global exe_backend, exe_desk, exe_paper, exe_view, follower, month_rollover, push_flow
        from nippou import follower
        from nippou.access_bridge import exe_backend
        from nippou.services import exe_desk, exe_paper, exe_view, month_rollover, push_flow
        follower.START_LIMIT_SEC = 0.1
        self.settings = self.tmp / "user_settings.json"
        env = mock.patch.dict(os.environ, {follower.ENV: "合言葉", "ALLTOOLS_SETTINGS_PATH": str(self.settings)})
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(follower.stop)
        self.told: list = []
        self.answers: list = []
        repo = type(self.repo)
        self.by_exe = repo.by_exe
        plain = mock.patch.object(repo, "by_exe", lambda _self: self.writes)      # 手元DB へ書くのまで頼むのは、その試験だけ
        plain.start()
        self.addCleanup(plain.stop)
        self.writes = False

    def exe(self, name: str, **values) -> None:
        self.told.append((values["do"], values["given"]))
        if self.answers:
            threading.Thread(target=follower.take, args=({"call": values["call"], **self.answers.pop(0)},)).start()


class FollowerTests(ExeCase):
    def test_頼んだ答えが返る(self) -> None:
        self.assertTrue(follower.start(self.exe))
        self.answers = [{"value": DONE}]
        self.assertEqual(month_rollover.check(self.repo).reason, "途中")
        (what, given), = self.told
        self.assertEqual(what, "month_check")
        # Windows では、同じ場所に短い名前(RUNNER~1)と長い名前がある
        self.assertTrue(Path(given["places"][-1]).samefile(self.tmp / "local.sqlite3"), given["places"])

    def test_見るだけの画面(self) -> None:
        span = (date(2026, 10, 1), date(2026, 10, 31))
        follower.start(self.exe)
        self.answers = [{"value": {"view": {"line": "HVC"}}}, {"value": {"missing": True}}, {"value": {"lacking": True}}, {"value": {"view": {"line": "機側"}}}]
        self.assertEqual(exe_view.agg(self.repo, "HVC", "HVC", *span), {"line": "HVC"})
        self.assertIsNone(exe_view.agg(self.repo, "中板", "HVC", *span), "控えが無いときの断りは Python が出す")
        self.assertEqual(exe_view.agg(self.repo, "機側", "HVC", *span), {"line": "機側"})
        asked = [given for _, given in self.told]
        self.assertEqual([g["copied"] for g in asked], [False, True, True, True])
        self.assertEqual(["fill" in g for g in asked], [False, False, False, True], "停止の名前と除く人は、要るときだけ渡す")

    def test_共有を読む画面(self) -> None:
        """場所と条件を渡す。控えの場所は、読んでよい PC のときだけ。"""
        self.assertIsNone(exe_view.guide(), "外枠につながっていない")
        follower.start(self.exe)
        self.answers = [{"value": {"view": {"n": n}}} for n in range(4)] + [{"value": {"refused": {"message": "断り"}}}]
        payload = {"lot": "A1", "line": "*"}
        self.assertEqual(exe_view.lots(self.repo, payload, "HVC", True), {"n": 0})
        self.assertEqual(exe_view.lots(self.repo, payload, "HVC", False), {"n": 1})
        self.assertEqual(exe_view.push_log(self.repo, None, date(2026, 10, 1), date(2026, 10, 31)), {"n": 2})
        self.assertEqual(exe_view.timed("standard", {"group": "team"}, None, staff=False), {"n": 3})
        self.assertIsNone(exe_view.timed("works", {}, "HVC", staff=False), "断りの文は Python が出す")
        asked = [given for _, given in self.told]
        self.assertEqual([(what, g["payload"]) for what, g in self.told[:2]], [("lots", payload)] * 2)
        self.assertEqual((len(asked[0]["backups"]), "HVC" in asked[0]["backups"], asked[1]["backups"]), (8, False, {}))
        self.assertEqual((asked[2]["line"], asked[3]["line"], asked[3]["staff"]), ("", "", []))

    def test_日報の紙と一覧(self) -> None:
        """控えの場所は読んでよいときだけ渡す。残す先は、残すときだけ渡す。"""
        from nippou.services import paper_files

        key = ("2026年10月1日", "HVC", "1直")
        self.assertIsNone(exe_paper.recent(self.repo, "HVC", 20), "外枠につながっていない")
        follower.start(self.exe)
        self.answers = [{"value": {"view": {"html": str(n)}}} for n in range(2)] + [{"error": "途中で止まりました"}, {"value": {"view": {"files": [], "errors": []}}}, {"value": {"view": []}}, {"value": {"view": [1]}}]
        self.assertEqual(exe_paper.report(self.repo, *key, 1, at="いま", save=False, readable=False), {"html": "0"})
        self.assertEqual(exe_paper.report(self.repo, *key, None, at="いま", save=True, readable=True), {"html": "1"})
        with self.assertLogs("nippou", "WARNING"):
            self.assertIsNone(exe_paper.preview(self.repo, *key, 1, readable=True), "答えが無ければ Python")
        self.assertEqual(paper_files.save_shift(self.repo, *key), {"files": [], "errors": []}, "残すだけの頼み")
        self.assertEqual((exe_paper.recent(self.repo, "HVC", 20), exe_paper.shelf(self.repo, "HVC")), ([], [1]))
        asked = [given for _, given in self.told]
        self.assertEqual([g["act"] for g in asked], ["report", "report", "preview", "keep", "recent", "shelf"])
        self.assertEqual([bool(g.get("backup")) for g in asked], [False, True, True, False, False, True])
        self.assertEqual([bool(g.get("save")) for g in asked], [False, True, False, True, False, False])
        self.assertEqual([g["page"] for g in asked[:3]], [1, None, 1])

    def test_VC計算とGW計算(self) -> None:
        from nippou.services import gw_record
        from nippou.vc import db, masters

        follower.start(self.exe)
        self.answers = [{"value": {"status": 200, "body": {"n": n}}} for n in range(2)]
        self.assertEqual(exe_desk.vc("state", {})["body"], {"n": 0})
        masters.invalidate()
        self.assertEqual(exe_desk.vc("state", {})["body"], {"n": 1})
        first, second = (given for _, given in self.told)
        self.assertEqual(second["edits"] - first["edits"], 1, "マスタを直したら、待たずに読み直してもらう")
        # 書く頼みは、終わったか分からなければ呼んだ側に知らせる(Python で書き直さない)。書いている最中にも数える
        self.answers = [{"error": "途中で止まりました"}]
        seen: list = []
        with mock.patch.object(follower, "_teller", lambda name, **v: (seen.append(db.writing_now()), self.exe(name, **v))), self.assertRaises(follower.ExeFailed):
            exe_desk.vc("quick-grid", {}, write=True)
        self.assertEqual((seen, db.writing_now()), ([True], False))
        # 引くだけの頼みは、答えが無ければ Python
        self.answers = [{"error": "途中で止まりました"}, {"value": {"status": 200, "body": {}, "problems": {"local": "", "shared": "書けない"}}}]
        with self.assertLogs("nippou", "WARNING"):
            self.assertIsNone(exe_desk.gw("order", {"order_no": "J1"}))
        given = self.told[-1][1]
        self.assertTrue(given["rules"] and given["pet_customers"] and given["pet_specs"], "取引先の決まりは、いつもここから渡す")
        exe_desk.gw("calculate", {}, line="HVC")
        self.assertEqual(gw_record.status()["sharedProblem"], "書けない", "記録を書けなかったわけは、画面に出す")
        self.assertEqual(self.told[-1][1]["record"]["line"], "HVC")
        told = len(self.told)
        self.assertIsNone(exe_desk.gw("calculate", ["x"]), "形の違う入力は、いままでどおり Python が断る")
        with mock.patch.object(exe_desk, "SETTINGS") as settings:
            settings.access_backend, settings.gw_material_master_path = "odbc", Path("x.accdb")
            self.assertIsNone(exe_desk.gw("names", {}), "ODBC に切り替えた PC")
        self.assertEqual(len(self.told), told)

    def test_手元DB_へ書く(self) -> None:
        """書くのは exe だけ。答えが届かなければ書けなかったことにして、Python では書かない。"""
        from nippou.db import models
        from nippou.services import local_backup, summary

        self.save("2026年8月1日")
        follower.start(self.exe)
        self.assertTrue(self.by_exe(self.repo))
        self.writes = True
        key = ("2026年8月1日", "L-1", "1直", 1)
        before = list(self.repo.conn.iterdump())
        head = models.HeaderRecord(*key, worker="人2")
        self.answers = [{"value": {"saved_at": "いま", "dirty": True, "test": False}}, {"error": "途中で止まりました"}, {"value": [False]}, {"error": "途中で止まりました"}]
        self.repo.save(head, [])
        self.assertEqual((head.saved_at, head.dirty), ("いま", True))
        with self.assertRaisesRegex(sqlite3.OperationalError, "途中で止まりました"):
            self.repo.save(head, [])
        self.assertIsNone(summary.refresh_shift(self.repo, *key[:3]))
        with self.assertRaises(sqlite3.OperationalError):
            self.repo.delete_page(*key)
        self.assertEqual([(what, given["act"]) for what, given in self.told], [("hand", "save"), ("hand", "save"), ("hand", "refresh"), ("hand", "delete_page")])
        self.assertEqual(list(self.repo.conn.iterdump()), before)
        self.told.clear()
        done = {n: 0 for n in ("written", "removed", "pulled", "adopted", "pending")} | {"error": "", "shifts": [], "lost": [], "replaced": [], "first": False}
        self.answers = [{"value": {**done, "pulled": 1, "shifts": [list(key[:3])]}}]
        with mock.patch.object(local_backup, "reachable", lambda: True), mock.patch.object(local_backup, "_settle_pulled") as settled:
            self.assertEqual(local_backup.pull(self.repo, "L-1").pulled, 1)
        self.assertEqual((self.told[0][0], self.told[0][1]["line"]), ("backup_pull", "L-1"))
        self.assertEqual(settled.call_args.args[1], {key[:3]})
        # メモリーの中の写しは、頼まない
        memory = type(self.repo)(sqlite3.connect(":memory:"))
        self.assertFalse(self.by_exe(memory))
        memory.conn.close()

    def test_日ごとの集計CSV(self) -> None:
        """置くのは exe。答えが届かなければ失敗にして、Python では書かない(覚えておいて、あとで書き直す)。"""
        from nippou.reporting import csv_export
        from nippou.services import day_csv

        self.save("2026年8月1日")
        base, line = self.tmp / "出力", "L-1"
        follower.start(self.exe)
        day = base / line / "集計" / "2026.08" / "01"
        self.answers = [{"value": {"files": {"aggregate": [str(day / "集計.csv"), 2]}, "folder": str(day), "legend": str(day.parent / "読み方"), "guide": str(day.parent / "計算"), "placed": []}},
                        {"value": {"failed": "書けません"}}, {"error": "途中で止まりました"}]
        got = csv_export.write_daily_set(self.repo, "2026年8月1日", line, base)
        self.assertEqual((got.counts(), got.folder, got.legend_reissued), ({"aggregate": 2}, day, False))
        self.assertEqual({k: self.told[0][1][k] for k in ("line", "copied", "date", "base")}, {"line": line, "copied": False, "date": "2026年8月1日", "base": str(base)})
        for why in ("書けません", "途中で止まりました"):
            with self.assertRaisesRegex(Exception, why):
                day_csv.write_day(self.repo, "2026年8月1日", line, base)
            self.assertIn(why, day_csv.owed(self.repo)[0][3])
        self.assertFalse(base.exists())

    def test_共有へ送る(self) -> None:
        """送れた印は、送れたと答えが来たページだけ。答えが届かなければ残りも送らず、Python でも書かない。"""
        from nippou.access_bridge import pusher, sqlite_backend
        from nippou.services import push_history, shift_removal, standard_time

        shared = self.tmp / "共有" / "日報データ.sqlite3"
        for day in range(1, 31):
            self.save(f"2026年8月{day}日")
        self.assertFalse(exe_backend.wanted(shared), "外枠につながっていない")
        follower.start(self.exe)
        keys = [h.key() for h in self.repo.pending_sync_headers()]
        self.answers = [{"value": {"ok": False, "locked": True, "message": "database is locked", "sent": keys[:25]}},
                        {"value": {"ok": True, "rows": 1, "sent": keys[:1]}},
                        {"value": {"ok": False, "locked": False, "message": "この1枚だけ悪い", "sent": keys[1:2]}},
                        {"error": "途中で止まりました"}]
        with mock.patch.object(sqlite_backend, "_connect", side_effect=AssertionError("Python で書いた")), self.assertLogs("nippou", "ERROR"):
            got = pusher.push_pending(self.repo, shared)
        self.assertEqual([len(g["keys"]) for _, g in self.told], [25, 1, 1, 1], "束で送れなければ1ページずつ。止まったら残りは頼まない")
        self.assertEqual(len({g["turn"] for _, g in self.told}), 1)
        self.assertEqual((got.succeeded, len(got.failed), got.summaries), (keys[:1], 29, 0))
        self.assertEqual([str(o.error) for o in got.failed][0], "[UNKNOWN] None: この1枚だけ悪い")
        self.assertIn("途中で止まりました", str(got.failed[-1].error))
        self.assertEqual(len(self.repo.pending_sync_headers()), 29, "未送信のまま")
        self.assertFalse(shared.parent.exists())
        # Access で、④⑤の列が無い・わざと送らない
        self.answers = [{"value": {"ok": True, "dropped": True, "sent": keys[1:2]}}, {"value": {"ok": False, "held": "列が無い", "dropped": False, "sent": keys[2:3]}}]
        got = pusher.push_pending(self.repo, self.tmp / "日報.accdb", keys=[k[:3] for k in keys[1:3]])
        self.assertEqual((got.succeeded, got.no_stops45, [str(o.error) for o in got.failed]), (keys[1:2], keys[1:2], ["[UNKNOWN] None: 列が無い"]))
        # 履歴・標準作業時間・共有から消す
        self.repo.add_push_history([{"id": n, "pressed_at": "2026-08-01T10:00:00", "report_date": "2026年8月1日", "line": "L-1", "shift": "1直", "pages": 1, "worker": "", "result": "送れた", "failed_pages": 0, "detail": "",
                                     "pressed_key": "", "pressed_by": "", "via": "", "terminal": "PC-1"} for n in ("一", "二")])
        self.answers = [{"value": {"shared": ["一"]}}, {"error": "途中で止まりました"}]
        self.assertEqual(push_history.share(self.repo, shared), 1)
        with self.assertLogs("nippou", "WARNING"):
            self.assertEqual(push_history.share(self.repo, shared), 0)
        self.assertEqual([r["id"] for r in self.repo.push_history(unshared_only=True)], ["二"])
        self.repo.queue_standard_time([keys[0][:3]])
        self.answers = [{"value": {"error": "書けませんでした"}}, {"value": {"error": "", "rows": 3, "standards": 2, "kept_teams": 0, "lines": ["L-1"]}}]
        with self.assertLogs("nippou", "WARNING"):
            self.assertEqual(standard_time.flush(self.repo, shared).error, "書けませんでした")
        self.assertEqual(len(self.repo.standard_time_pending()), 1)
        got = standard_time.flush(self.repo, shared)
        self.assertEqual((got.shifts, got.rows, got.standards, got.pending, self.repo.standard_time_pending()), (1, 3, 2, 0, []))
        item = next(p for p in shift_removal.find(self.repo)["pages"] if p["report_date"] == keys[0][0])
        ids = shift_removal.remove(self.repo, [item]).ids
        self.answers = [{"error": "途中で止まりました"}, {"value": {"ok": True, "missing": False, "error": "", "header_rows": 1, "detail_rows": 2, "summary_rows": 3}}, {"value": {"error": "", "rows": 0, "standards": 0, "kept_teams": 0, "lines": ["L-1"]}}]
        with self.assertLogs("nippou", "WARNING"):
            self.assertIn("途中で止まりました", shift_removal.remove_shared(self.repo, ids, db_path=shared).error)
            done = shift_removal.remove_shared(self.repo, ids, db_path=shared)
        self.assertEqual((done.rows, len(done.done), done.error), (6, 1, ""))
        self.assertEqual(self.told[-2][1]["shifts"], [list(keys[0][:3])])

    def test_頼まないとき(self) -> None:
        with mock.patch.dict(os.environ):
            del os.environ[follower.ENV]
            self.assertFalse(follower.start(self.exe), "ブラウザ版の単体")
            self.assertFalse(follower.wanted())
        self.settings.write_text('{"python_tools": ["nippou"]}', encoding="utf-8")
        self.assertFalse(follower.start(self.exe), "大設定で前の処理に戻してある")
        self.assertIn("データがありません", month_rollover.check(self.repo).reason)
        self.assertEqual(self.told, [])
        for text in ('{"python_tools": ["kanban"]}', '{"python_tools": "nippou"}', "壊れた"):
            with self.subTest(text=text):
                self.settings.write_text(text, encoding="utf-8")
                self.assertTrue(follower.start(self.exe))

    def test_月替わりかだけは_答えが無ければPythonが確かめる(self) -> None:
        follower.start(self.exe)
        self.answers = [{"error": "途中で止まりました"}]
        with self.assertLogs("nippou", "WARNING") as logs:
            self.assertFalse(month_rollover.check(self.repo).due)
        self.assertIn("Python で確かめます(month_check): 途中で止まりました", "".join(logs.output))

    def test_合言葉が違うものは受け取らない(self) -> None:
        for given, status in (("", 404), ("違う", 404), ("合言葉", 200)):
            with self.subTest(given=given):
                self.assertEqual(follower.receive("/api/inner/reply", given, {"call": 1}), status)
        self.assertEqual(follower.receive("/api/inner/x", "合言葉", {}), 404)
        with self.assertLogs("nippou.services.month_rollover", "WARNING") as logs:
            follower.receive("/api/inner/record", "合言葉", {"level": "WARNING", "log": "nippou.services.month_rollover", "text": "100% の字"})
        self.assertIn("100% の字", logs.output[0])


class RolloverTests(ExeCase):
    def result(self, **put) -> dict:
        folder = self.tmp / "月別" / "L-1" / "2026.08"
        export = {"year": 2026, "month": 8, "line": "L-1", "folder": str(folder), "files": [str(folder / "a.csv")], "shifts": 1, "rows": 1, "label": "2026年8月 L-1"}
        return {"decision": DUE, "ran": True, "exports": [export], "failed": False, "pending": False, "held": False, "skipped": {}, "unverified": {}, "message": "exe の文", **put}

    def test_集計を作ってから頼み_済んだ月の次へ進む(self) -> None:
        """書き出しは exe だけがする。ここでは CSV も「済んだ」の覚えも作らない。"""
        self.save("2026年8月20日")
        follower.start(self.exe)
        second = {"copies": [{"dir": "/二", "where": "/二/自動集計", "ok": True, "error": ""}], "held": [], "ok": True}
        self.answers = [{"value": {"decision": DUE, "lines": ["L-1"]}}, {"value": {"result": self.result(), "second": second, "settled": True}},
                        {"value": {"decision": DONE, "lines": []}}, {"value": {"result": {**self.result(), "decision": DONE, "exports": []}, "second": {"copies": [], "held": [], "ok": True}, "settled": False}}]
        rolls = month_rollover.catch_up(self.repo, self.tmp / "月別", hold_pending=True)
        self.assertEqual([t[0] for t in self.told], ["month_plan", "month_run"] * 2)
        self.assertTrue(self.told[1][1]["hold"])
        self.assertEqual(self.told[1][1]["base"], str(self.tmp / "月別"))
        (result, extra), = rolls
        self.assertEqual((result.message, result.ran, extra.ok, extra.copies[0].where), ("exe の文", True, True, "/二/自動集計"))
        self.assertEqual(push_flow.roll_lines(rolls)[0][0], "exe の文")
        self.assertEqual(self.conn.execute("SELECT COUNT(*) FROM packing_report").fetchone()[0], 1, "足りない集計は、頼む前に作る")
        self.assertFalse((self.tmp / "月別").exists())
        self.assertEqual(self.repo.settled_months(), set())

    def test_書けなければ_Python_でも代わりに書かない(self) -> None:
        self.save("2026年8月20日")
        follower.start(self.exe)
        plan = {"value": {"decision": DUE, "lines": ["L-1"]}}
        for answer in ({"value": {"failed": "書けません"}}, {"error": "途中で止まりました"}):
            with self.subTest(answer=answer):
                self.answers = [plan, answer]
                with self.assertRaises(RuntimeError):
                    month_rollover.catch_up(self.repo, self.tmp / "月別")
                self.answers = [{"value": DUE}, plan, answer]
                with self.assertLogs("nippou", "ERROR"):
                    self.assertEqual(push_flow.catch_up_months(self.repo), [], "保存は成功のまま")
        self.assertFalse((self.tmp / "月別").exists())
        self.assertEqual(self.repo.settled_months(), set())

    def test_日を渡した確かめは_Python_のまま(self) -> None:
        self.save("2026年8月20日")
        follower.start(self.exe)
        self.assertEqual(month_rollover.check(self.repo, date(2026, 9, 1)).month, AUG[1])
        self.assertEqual(self.told, [])


if __name__ == "__main__":
    unittest.main()
