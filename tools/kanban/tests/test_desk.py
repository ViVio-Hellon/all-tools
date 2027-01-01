"""手元DB を exe(Rust)に渡すところと、渡したあとの窓口(``kanban/desk.py``)"""
from __future__ import annotations

import logging
import os
import sqlite3
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

from kanban import desk, follower, presence, trace
from kanban.db.store import Store


class DeskTests(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "kanban.sqlite3"
        env = mock.patch.dict(os.environ, {follower.ENV: "aikotoba", "ALLTOOLS_SETTINGS_PATH": str(Path(folder.name) / "無い.json")})
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(follower.stop)
        self.addCleanup(presence.reset)
        self.told: list = []
        self.answers: dict = {}
        follower.start(self.exe)
        self.handle = desk.Handle(self.opened(), self.opened)
        self.desk = desk.Desk(lambda: ("LVC", False))

    def opened(self) -> Store:
        store = Store(str(self.path), host_name="PC-1")
        store.ensure_schema()
        self.addCleanup(store.close)
        return store

    def exe(self, name: str, **told) -> None:
        if told.get("release"):
            self.told.append("release")
            return
        self.told.append((told["do"], told["given"]))
        answer = self.answers.get(told["do"], {"value": None})
        if answer is not None:
            threading.Thread(target=follower.take, args=({"call": told["call"], **answer},)).start()

    def test_渡すまではPythonで_渡したあとはexe(self) -> None:
        self.handle.set_meta("試し", "1")
        self.assertEqual(self.told, [])
        self.assertIsNone(self.handle.desk)
        self.assertTrue(self.handle.give(self.desk, mode="site"))
        (what, given), = self.told
        self.assertEqual((what, given["host"], given["line"], given["mode"]), ("open", "PC-1", "LVC", "site"))
        self.assertIn(str(self.path), given["places"])
        os.rename(self.path, self.path.with_name("動かせる"))      # Python は開いたままにしない
        self.answers["store"] = {"value": "9"}
        self.assertEqual(self.handle.get_meta("試し"), "9")
        self.answers["store"] = {"value": {"items": 1, "retryable_items": 1, "comments": 0, "events": 0, "recent_events": 0, "marks": 0}}
        self.assertEqual(self.handle.unsent().busy_reason(), "共有DBへ未反映の操作が 1 件あります")
        self.handle.close()

    def test_渡せなければPythonが受け持つ(self) -> None:
        self.handle.set_meta("試し", "1")
        for answer in ({"error": "開けません"}, None):
            with self.subTest(answer=answer), mock.patch.object(desk, "OPEN_LIMIT_SEC", 0.3), self.assertLogs("kanban", "WARNING"):
                self.told.clear()
                self.answers["open"] = answer
                self.assertFalse(self.handle.give(self.desk))
                self.assertEqual(self.told[-1], "release", "遅れて開いても、持ち主は1つ")
                self.assertIsNone(self.handle.desk)
                self.assertEqual(self.handle.get_meta("試し"), "1")
                self.handle.set_meta("試し", "1")
        conn = sqlite3.connect(self.path)
        self.addCleanup(conn.close)
        self.assertEqual(conn.execute("SELECT value FROM meta WHERE key='試し'").fetchone(), ("1",))

    def test_渡したあとに頼めなければ断る(self) -> None:
        self.assertTrue(self.handle.give(self.desk))
        self.answers["store"] = {"error": "途中で止まりました"}
        with self.assertRaisesRegex(follower.ExeFailed, "途中で止まりました"):
            self.handle.pending_count()

    def test_名乗りもexeに任せる(self) -> None:
        asked: list = []
        presence.use(lambda name, moved: asked.append((name, moved)))
        self.assertIsNone(presence.install(None, None, "LVC"))
        self.assertIsNone(presence.set_line("LS"))
        self.assertIsNone(presence.get())
        self.assertEqual(asked, [("LVC", False), ("LS", True)])

    def test_exeの記録は_頼んだ要求のものとして書く(self) -> None:
        asked = {"ref": "R-1", "path": "/api/board/order"}
        seen: list = []
        handler = logging.Handler()
        handler.emit = lambda r: seen.append((r.name, r.levelname, r.getMessage(), getattr(r, "trace_ref", None), trace.current_request()))
        logger = logging.getLogger("kanban")
        logger.addHandler(handler)
        self.addCleanup(logger.removeHandler, handler)
        level = logger.level
        logger.setLevel(logging.DEBUG)
        self.addCleanup(logger.setLevel, level)
        with trace.lent(asked):
            self.desk.order("refresh")
        for level_, ref in (("WARNING", "R-1"), ("INFO", "R-1"), ("ERROR", ""), ("謎", "")):
            self.assertEqual(follower.receive("/api/inner/record", "aikotoba", {"log": "kanban.launcher", "level": level_, "trace": ref, "text": "100% の文"}), 200)
        self.assertEqual(seen, [("kanban.launcher", "WARNING", "100% の文", "R-1", asked), ("kanban.launcher", "INFO", "100% の文", None, asked),
                                ("kanban.launcher", "ERROR", "100% の文", None, None)])
        self.assertEqual(follower.receive("/api/inner/record", "chigau", {}), 404)
        self.assertEqual(follower.receive("/api/inner/x", "aikotoba", {}), 404)


class PanelTests(unittest.TestCase):
    """マスタ管理・アクセス権限の表・表の入れ替えは、受け渡したあと、ぜんぶ exe に頼む。"""

    def test_共有DBに書くのはexeだけ(self) -> None:
        from app import create_app
        from kanban import config
        from kanban.db.shared import SharedDb

        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        store = Store(str(Path(folder.name) / "kanban.sqlite3"), host_name="PC-1")
        store.ensure_schema()
        self.addCleanup(store.close)
        asked: list = []
        edit = {"ok": True, "message": "した", "reason": "", "key": ""}
        plan = {"source": "a", "tables": []}
        answers = {"frame": {}, "entry": {"name": "表"}, "open": {"table": "看板_LVC"}, "table": [True, ""], "plan": plan, "update": edit, "insert": edit, "delete": edit,
                   "refresh": {"ok": True, "message": "", "reason": "", "refreshed": [], "notes": [], "backup": "", "written": "", "written_at": "", "verified": ""}}

        class Exe(desk.Desk):
            def order(self, what, **given):
                asked.append((given.get("do", what), given))
                return answers.get(given.get("do"), 0)

        with mock.patch.dict(os.environ, {config.ADMIN_PASSWORD_ENV: "shiken-yo"}):
            app = create_app(config.MODE_SITE, token="t", port=8741, store=store, line="LVC")
            app.config.update(CONFIG_PATH=str(Path(folder.name) / "config.json"), DESK=Exe(lambda: ("LVC", False)))
            client, head = app.test_client(), {"X-Tool-Token": "t"}
            row = {"table": "看板_LVC", "row_key": 1, "column": "資材", "value": "x", "values": {}, "path": "a", "tables": ["看板_LVC"], "password": "shiken-yo"}
            with mock.patch.object(SharedDb, "execute", side_effect=AssertionError("Python が書いた")), mock.patch.object(SharedDb, "table_names", side_effect=AssertionError("Python が読んだ")):
                for path in ("/api/master", "/api/master/table?table=看板_LVC"):
                    self.assertEqual(client.get(path, headers=head).status_code, 200, path)
                for path in ("/api/master/update", "/api/master/insert", "/api/master/delete", "/api/table-refresh/plan", "/api/table-refresh/run"):
                    before = len(asked)
                    self.assertEqual(client.post(path, headers=head, json={**row, "password": "ちがう"}).status_code, 401, path)
                    self.assertEqual(len(asked), before, "パスワードが違えば、exe にも頼まない")
                    self.assertEqual(client.post(path, headers=head, json=row).status_code, 200, path)
        self.assertEqual([do for do, _ in asked], ["frame", "entry", "open", "update", "insert", "delete", "plan", "refresh", "plan"])
        self.assertNotIn("key", asked[3][1], "画面が送らなかった番号は、空にせず、無いまま渡す")


if __name__ == "__main__":
    unittest.main()
