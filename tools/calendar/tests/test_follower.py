"""exe(Rust)に受け持ってもらう頼み方と、内側の口(``calendar_app/follower.py``)"""

from __future__ import annotations

import json
import os
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

from ._web import auth, make_client

from calendar_app import follower, logging_utils, sync_service


class FollowerTests(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.settings = Path(folder.name) / "user_settings.json"
        env = mock.patch.dict(os.environ, {follower.ENV: "合言葉", "ALLTOOLS_SETTINGS_PATH": str(self.settings)})
        env.start()
        self.addCleanup(env.stop)
        self.told: list = []
        self.answers: dict = {"start": None}
        self.problem = ""
        follower.set_teller(self.exe)
        self.addCleanup(follower.set_teller, None)
        self.addCleanup(follower.set_gone, lambda: False)
        self.addCleanup(sync_service.use, sync_service.current())

    def exe(self, name: str, **values) -> None:
        """外枠(exe)の代わり。別の手から返事を届ける。"""
        self.told.append((name, values))
        if "homes" in values:
            data = {"first": True, "problem": self.problem}
        elif values.get("do") in self.answers:
            data = {"call": values["call"], "value": self.answers[values["do"]]}
        elif values.get("do") == "落ちる":
            data = {"call": values["call"], "error": "処理が途中で止まりました"}
        else:
            return                                            # 答えない
        threading.Thread(target=follower.take, args=(data,)).start()

    def test_外枠の中では置き場所を渡して頼む(self) -> None:
        self.assertTrue(follower.start())
        (name, values), (_, second) = self.told
        self.assertEqual(name, "ask")
        self.assertEqual(second["do"], "start", "同期も exe が始める")
        self.assertIsInstance(sync_service.get_service(), follower.RemoteService)
        self.assertEqual(set(values), {"homes", "backups", "operator", "app_dir", "home", "data_dir", "master_dir", "login", "pc", "version", "facts"})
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

    def test_用意できなければ退いてもらってPythonが受け持つ(self) -> None:
        self.problem = "版が合いません"
        with self.assertRaisesRegex(follower.ExeFailed, "版が合いません"):
            follower.start()
        self.assertEqual(self.told[-1], ("ask", {"release": True}))
        self.assertIsNone(follower.owner())

    def test_持ち主が決まるまで業務の要求を待たせる(self) -> None:
        """始まりの遅い PC で、exe が受け持つ直前の登録を Python が自分で書かない(持ち主を2つにしない)。"""
        client = make_client()
        self.assertEqual(client.get("/api/health").status_code, 200, "起動の様子は待たずに答える")
        done = threading.Event()
        self.answers["workers"] = {"status": 200, "body": {}}
        ask = threading.Thread(target=lambda: (client.get("/api/workers", headers=auth()), done.set()))
        ask.start()
        self.assertFalse(done.wait(0.3), "決まる前に答えた")
        self.assertTrue(follower.start())
        self.assertTrue(done.wait(10))
        ask.join()

    def test_返事が来ないときも退いてもらう(self) -> None:
        with mock.patch.object(follower, "START_LIMIT_SEC", 0.1):
            follower.set_teller(lambda name, **values: self.told.append((name, values)))
            with self.assertRaises(follower.ExeFailed):
                follower.start()
        self.assertEqual(self.told[-1], ("ask", {"release": True}))

    def test_仕事を頼んで答えを受け取る(self) -> None:
        self.assertTrue(follower.start())
        owner = follower.owner()
        self.answers.update(rest={"status": 409, "body": {"error": "x"}}, busy=True, before_exit=3,
                            sync={"state": "OFFLINE", "pending": 1, "message": "m", "sent_at": "a", "received_at": "b", "busy": False,
                                  "configured": True, "reachable": False, "enabled": True})
        self.assertEqual(owner.screen("rest", {"code": "1"}), (409, {"error": "x"}))
        self.assertEqual(self.told[-1][1]["given"], {"body": {"code": "1"}})
        self.assertEqual((owner.busy_labels(), sync_service.send_before_exit(1)), ([sync_service.BUSY_LABEL], 3))
        status = owner.status()
        self.assertEqual((status.state.name, status.pending, status.last_sent_at, owner.reachable), ("OFFLINE", 1, "a", False))

    def test_設定とマスタの変更はまとめてexeへ回す(self) -> None:
        self.assertTrue(follower.start())
        client = make_client()
        self.answers["sync"] = {"state": "OFFLINE", "pending": 0, "message": "", "sent_at": "", "received_at": "", "busy": False, "configured": True, "reachable": True, "enabled": True}
        self.answers["busy"] = False
        for path in ("settings/line", "settings/distribution/export", "sync/now", "sync/skipped/ack", "import/csv", "master/save"):
            self.answers[path] = {"status": 422, "body": {"path": path}}
            with self.subTest(path=path):
                res = client.post(f"/api/{path}", json={"a": 1}, headers=auth())
                self.assertEqual((res.status_code, res.get_json()), (422, {"path": path}))
                self.assertEqual(self.told[-1][1]["given"], {"body": {"a": 1}})
        client.post("/api/settings/line", json=[1], headers=auth())
        self.assertEqual(self.told[-1][1]["given"], {"body": {}})
        count = len(self.told)
        self.assertEqual(client.get("/settings").status_code, 200, "見るだけの口は回さない")
        self.assertEqual([t for t in self.told[count:] if t[1].get("do") not in ("sync", "busy")], [])

    def test_始めるのに失敗しても持ち主は2つにならない(self) -> None:
        del self.answers["start"]
        with mock.patch.object(follower.RemoteService, "start", side_effect=follower.ExeFailed("止まった")), self.assertLogs(follower.log, "WARNING"):
            self.assertTrue(follower.start())
        self.assertIsNotNone(follower.owner())

    def test_パスワードを記録に出さない(self) -> None:
        from calendar_app import config
        with mock.patch.object(follower.log, "info") as seen:
            follower.start()
        self.assertNotIn(config.ADMIN_PASSWORD, str(seen.call_args_list))

    def test_ログの書き先を答える(self) -> None:
        client, headers = make_client(), {**auth(), follower.HEADER: "abc"}
        with mock.patch.dict(os.environ, {follower.ENV: "abc"}), mock.patch.object(logging_utils, "reconfigure", return_value={"folder": "あと"}):
            self.assertEqual(client.post("/api/inner/logs", json={"again": True}, headers=headers).get_json(), {"folder": "あと"})
            self.assertEqual(client.post("/api/inner/logs", json={"again": False}, headers=headers).get_json(), logging_utils.status())

    def test_答えが無いときに待ち続けない(self) -> None:
        self.assertTrue(follower.start())
        with self.assertRaisesRegex(follower.ExeFailed, "途中で止まりました"):
            follower.call("落ちる")
        with self.assertRaisesRegex(follower.ExeFailed, "答えが届きません"):
            follower.call("だまる", 0.3)
        follower.set_gone(lambda: True)
        with self.assertRaises(follower.ExeFailed):
            follower.call("busy")
        self.assertEqual(follower.owner().send_before_exit(1), 0, "外枠が先に閉じたら exe に任せる")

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
