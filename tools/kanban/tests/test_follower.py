"""exe(Rust)に計算を頼むところと、内側の口(``kanban/follower.py``)"""

from __future__ import annotations

import os
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

from kanban import follower
from tests.test_web_app import RouteTestBase


class FollowerTests(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.settings = Path(folder.name) / "user_settings.json"
        env = mock.patch.dict(os.environ, {follower.ENV: "合言葉", "ALLTOOLS_SETTINGS_PATH": str(self.settings)})
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(follower.stop)
        self.told: list = []
        self.answer: dict = {"value": {"status": 200}}

    def exe(self, name: str, **values) -> None:
        self.told.append((name, values["do"], values["given"]))
        if self.answer:
            threading.Thread(target=follower.take, args=({"call": values["call"], **self.answer},)).start()

    def test_頼んだ答えが返る(self) -> None:
        self.assertTrue(follower.start(self.exe))
        self.assertEqual(follower.ask("stats", args={}), {"status": 200})
        self.assertEqual(self.told, [("ask", "stats", {"args": {}})])

    def test_頼まないとき(self) -> None:
        self.assertIsNone(follower.ask("stats"), "つながる前")
        with mock.patch.dict(os.environ):
            del os.environ[follower.ENV]
            self.assertFalse(follower.start(self.exe), "ブラウザ版の単体")
            self.assertIsNone(follower.ask("stats"))
        self.settings.write_text('{"python_tools": ["kanban"]}', encoding="utf-8")
        self.assertFalse(follower.start(self.exe), "大設定で前の処理に戻してある")
        self.assertIsNone(follower.ask("stats"))
        self.assertEqual(self.told, [])
        for text in ('{"python_tools": ["calendar"]}', '{"python_tools": "kanban"}', "壊れた"):
            with self.subTest(text=text):
                self.settings.write_text(text, encoding="utf-8")
                self.assertTrue(follower.start(self.exe))

    def test_答えられなければPythonが計算する(self) -> None:
        follower.start(self.exe)
        self.answer = {"error": "途中で止まりました"}
        with self.assertLogs("kanban", "WARNING") as logs:
            self.assertIsNone(follower.ask("stats"))
        self.assertIn("Python で計算します(stats): 途中で止まりました", "".join(logs.output))
        self.answer = {}
        with mock.patch.object(follower, "CALL_LIMIT_SEC", 0.1), self.assertLogs("kanban", "WARNING"):
            self.assertIsNone(follower.ask("stats"))
        self.assertEqual(follower._waiting, {})

    def test_外枠が終わるところなら待たない(self) -> None:
        follower.start(self.exe, lambda: True)
        self.assertIsNone(follower.ask("stats"))
        self.assertEqual(self.told, [])


class InnerRouteTests(RouteTestBase):
    def test_合言葉が違えば無い所と同じ(self) -> None:
        with mock.patch.dict(os.environ, {follower.ENV: "aikotoba"}):
            for given, status in (("", 404), ("chigau", 404), ("aikotoba", 200)):
                with self.subTest(given=given):
                    got = self.client.post("/api/inner/reply", json={"call": 1}, headers={follower.HEADER: given})
                    self.assertEqual(got.status_code, status)
        got = self.client.post("/api/inner/reply", json={"call": 1}, headers={follower.HEADER: ""})
        self.assertEqual(got.status_code, 404, "合言葉が渡されていないときは、いつも断る")


if __name__ == "__main__":
    unittest.main()
