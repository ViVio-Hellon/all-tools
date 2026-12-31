"""exe(Rust)に受け持ってもらう頼み方と、内側の口(``calendar_app/follower.py``)"""

from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from ._web import auth, make_client

from calendar_app import follower


class FollowerTests(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.settings = Path(folder.name) / "user_settings.json"
        env = mock.patch.dict(os.environ, {follower.ENV: "合言葉", "ALLTOOLS_SETTINGS_PATH": str(self.settings)})
        env.start()
        self.addCleanup(env.stop)
        self.told: list = []
        follower.set_teller(lambda name, **values: self.told.append((name, values)))
        self.addCleanup(follower.set_teller, None)

    def test_外枠の中では置き場所を渡して頼む(self) -> None:
        self.assertTrue(follower.start())
        (name, values), = self.told
        self.assertEqual(name, "ask")
        self.assertEqual(set(values), {"homes", "app_dir", "home", "data_dir", "master_dir", "login", "pc", "version"})
        json.dumps(values)

    def test_頼まないとき(self) -> None:
        with mock.patch.dict(os.environ):
            del os.environ[follower.ENV]
            self.assertFalse(follower.start(), "ブラウザ版の単体")
        self.settings.write_text('{"python_tools": ["calendar"]}', encoding="utf-8")
        self.assertFalse(follower.start(), "大設定で前の処理に戻してある")
        self.assertEqual(self.told, [])
        for text in ('{"python_tools": ["inspection"]}', '{"python_tools": "calendar"}', "壊れた"):
            with self.subTest(text=text):
                self.settings.write_text(text, encoding="utf-8")
                self.assertTrue(follower.start())

    def test_ストア版のPythonは控えの場所を先に渡す(self) -> None:
        base = Path(tempfile.gettempdir()) / "Local"
        store = r"C:\Program Files\WindowsApps\PythonSoftwareFoundation.Python.3.11_3.11.9_x64__qbz5n2kfra8p0\python.exe"
        with mock.patch.dict(os.environ, {"LOCALAPPDATA": str(base)}), \
                mock.patch.object(follower.config, "app_home", return_value=base / "LineCalendar" / "data"), \
                mock.patch.object(follower.sys, "executable", store):
            first, second = follower.homes()
        self.assertEqual(Path(first), base / "Packages" / "PythonSoftwareFoundation.Python.3.11_qbz5n2kfra8p0"
                         / "LocalCache" / "Local" / "LineCalendar" / "data")
        self.assertEqual(Path(second), base / "LineCalendar" / "data")

    def test_内側の口は合言葉が無ければ無いことにする(self) -> None:
        client = make_client()
        body = {"log": "routes.calendar", "level": "INFO", "text": "exe からの記録"}
        self.assertEqual(client.post("/api/inner/record", json=body).status_code, 403, "画面の合言葉も要る")
        for headers in ({}, {follower.HEADER: "wrong"}):
            self.assertEqual(client.post("/api/inner/record", json=body, headers={**auth(), **headers}).status_code, 404)
        # 見出しの文字は Latin-1 で届くので、合言葉は英数字で試す
        with mock.patch.dict(os.environ, {follower.ENV: "abc"}), self.assertLogs(follower.get_logger("routes.calendar"), "INFO") as seen:
            res = client.post("/api/inner/record", json=body, headers={**auth(), follower.HEADER: "abc"})
        self.assertEqual(res.get_json(), {"ok": True})
        self.assertTrue(any("exe からの記録" in line for line in seen.output))
        with mock.patch.dict(os.environ):
            del os.environ[follower.ENV]
            self.assertEqual(client.post("/api/inner/record", json=body, headers={**auth(), follower.HEADER: ""}).status_code, 404)


if __name__ == "__main__":
    unittest.main()
