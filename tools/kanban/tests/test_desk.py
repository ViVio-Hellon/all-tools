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


class SettingsTests(unittest.TestCase):
    """設定画面の仕事は、受け渡したあと、管理者パスワードの確かめからぜんぶ exe に頼む。"""

    def setUp(self) -> None:
        from app import create_app
        from kanban import config

        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)
        store = Store(str(self.folder / "kanban.sqlite3"), host_name="PC-1")
        store.ensure_schema()
        self.addCleanup(store.close)
        self.asked: list = []
        self.answer = {"status": 200, "body": {"ok": True}, "scene": {"line": "LVC", "view_site": False, "shared": "x"}}

        class Exe(desk.Desk):
            def order(me, what, **given):
                self.asked.append((what, given))
                return self.answer

        self.app = create_app(config.MODE_WAREHOUSE_VIEW, token="t", port=8741, store=store, line="LVC")
        self.app.config.update(CONFIG_PATH=str(self.folder / "config.json"), DESK=Exe(lambda: ("LVC", False)))
        self.client, self.head = self.app.test_client(), {"X-Tool-Token": "t"}

    def test_Pythonは読みも書きもしない(self) -> None:
        from app.routes import settings
        from kanban import admin_lock, config, distribution
        from kanban.db.shared import SharedDb

        here = {"settings." + name for name in settings._HERE}
        refuse = lambda what: mock.Mock(side_effect=AssertionError(f"Python が{what}"))    # noqa: E731
        with mock.patch.object(SharedDb, "execute", refuse("共有に書いた")), mock.patch.object(SharedDb, "select", refuse("共有を読んだ")), mock.patch.object(config, "save_config", refuse("設定を書いた")), \
                mock.patch.object(config, "load_config", refuse("設定を読んだ")), mock.patch.object(distribution, "export", refuse("配布設定を書いた")), mock.patch.object(admin_lock, "get", refuse("鍵を見た")):
            n = 0
            for rule in self.app.url_map.iter_rules():
                if not rule.endpoint.startswith("settings.") or rule.endpoint in here:
                    continue
                for method in rule.methods & {"GET", "POST"}:
                    self.asked.clear()
                    got = self.client.open(rule.rule + "?a=1", method=method, headers=self.head, json={"b": 2} if method == "POST" else None)
                    self.assertEqual((got.status_code, got.get_json()), (200, {"ok": True}), rule.rule)
                    (what, given), = self.asked
                    self.assertEqual((what, given["route"], given["args"], given["body"], given["at"]),
                                     ("settings", rule.endpoint.partition(".")[2], {"a": "1"}, {"b": 2} if method == "POST" else None, f"{method} {rule.rule}"))
                    n += 1
        self.assertGreater(n, 30)

    def test_断りはそのまま_担当ラインは写す(self) -> None:
        self.answer = {"status": 403, "body": {"error": {"code": "x"}}, "scene": {"line": "LS", "view_site": True, "shared": "x"}}
        got = self.client.post("/api/view-site", headers=self.head, json={"line": "LS"})
        self.assertEqual((got.status_code, got.get_json()["error"]["code"]), (403, "x"))
        self.assertEqual((self.app.config["LINE"], self.app.config["VIEW_SITE"]), ("LS", True))

    def test_Pythonに残る仕事も_鍵はexeに聞く(self) -> None:
        self.answer = {"status": 401, "body": {"error": {"code": "locked"}}, "scene": {"line": "LVC", "view_site": False, "shared": "x"}}
        for path in ("/api/distribution/build", "/api/table-refresh/upload?name=a.sqlite3&size=1", "/api/log-dir"):
            self.asked.clear()
            self.assertEqual(self.client.post(path, headers=self.head, json={"path": ""}).status_code, 401, path)
            self.assertEqual([given["route"] for _, given in self.asked], ["set_log_dir" if "log-dir" in path else "check"], path)


if __name__ == "__main__":
    unittest.main()
