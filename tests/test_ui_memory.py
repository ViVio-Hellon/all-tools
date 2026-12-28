"""画面が覚えておく値の置き場(`portal/ui_memory.py`)と、フォルダーへ書く口の同じ中身の見張り"""
from __future__ import annotations

import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from flask import Flask, render_template_string

from portal import ui_memory

ROOT = Path(__file__).resolve().parent.parent
TOOLS = ("nippou", "kanban", "calendar", "inspection")


class ParityTests(unittest.TestCase):
    def test_5か所の中身は同じ(self) -> None:
        base = (ROOT / "portal/ui_memory.py").read_bytes()
        for tool in TOOLS:
            with self.subTest(tool=tool):
                self.assertEqual((ROOT / "tools" / tool / "ui_memory.py").read_bytes(), base)

    def test_4ツールと入口の画面に載っている(self) -> None:
        for path in [ROOT / "portal/templates/shell.html",
                     *(ROOT / "tools" / t / "app/templates/base.html" for t in TOOLS)]:
            with self.subTest(path=path):
                self.assertIn("{{ ui_memory_tag() }}", path.read_text(encoding="utf-8"))


class MemoryTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name) / "data"
        self.memory = ui_memory.Memory(lambda: self.dir, ("t.theme",), ("t.draft/",), theme_key="t.theme_default")

    def test_置いて_読んで_消す(self) -> None:
        self.assertEqual(self.memory.values(), {})
        self.memory.apply({"set": {"t.theme": "dark", "t.draft/A": "朝の分"}})
        self.assertEqual(self.memory.values(), {"t.theme": "dark", "t.draft/A": "朝の分"})
        self.memory.apply({"remove": ["t.draft/A"]})
        self.assertEqual(self.memory.values(), {"t.theme": "dark"})

    def test_引き取りは_サーバにある値を上書きしない(self) -> None:
        self.memory.apply({"set": {"t.theme": "dark"}})
        got = self.memory.apply({"take": {"t.theme": "light", "t.draft/B": "前の書きかけ"}})
        self.assertEqual(got, {"t.theme": "dark", "t.draft/B": "前の書きかけ"})

    def test_知らない名前と大きすぎる値は置かない(self) -> None:
        for body in ({"set": {"x": "1"}}, {"set": {"t.theme": 1}}, {"set": {"t.theme": "あ" * 60_001}}, [], {"set": [1]}):
            with self.subTest(body=str(body)[:30]), self.assertRaises(ui_memory.Refused):
                self.memory.apply(body)
        self.assertEqual(self.memory.values(), {})

    def test_壊れていたら脇へよけて空から始める(self) -> None:
        self.dir.mkdir()
        (self.dir / "ui_memory.json").write_text("{こわれた", encoding="utf-8")
        self.assertEqual(self.memory.values(), {})
        self.assertEqual(len(list(self.dir.glob("ui_memory.壊れていた.*.json"))), 1)

    def test_読めないときは空とみなして上書きしない(self) -> None:
        self.memory.apply({"set": {"t.draft/A": "消えては困る"}})
        with mock.patch.object(Path, "read_text", side_effect=PermissionError("使用中")):
            self.assertEqual(self.memory.values(), {})
            with self.assertRaises(OSError):
                self.memory.apply({"set": {"t.theme": "dark"}})
        self.assertEqual(self.memory.values(), {"t.draft/A": "消えては困る"})


class RouteTests(MemoryTests):
    def setUp(self) -> None:
        super().setUp()
        app = Flask(__name__)
        app.config["TOKEN"] = "合言葉"
        self.memory.install(app)
        app.get("/")(lambda: render_template_string("{{ ui_memory_tag() }}"))
        self.client = app.test_client()

    def test_受け口(self) -> None:
        res = self.client.post("/api/ui-memory", json={"set": {"t.theme": "dark"}})
        self.assertEqual((res.status_code, res.json["values"]), (200, {"t.theme": "dark"}))
        self.assertEqual(self.client.post("/api/ui-memory", json={"set": {"x": "1"}}).status_code, 400)
        with mock.patch.object(self.memory, "_write", side_effect=PermissionError("だめ")):
            res = self.client.post("/api/ui-memory", json={"set": {"t.theme": "light"}})
        self.assertEqual(res.status_code, 500, "書けないのに書けたと答えた")

    def test_値は台本を抜け出せない(self) -> None:
        self.memory.apply({"set": {"t.draft/A": "</script><script>alert(1)</script>"}})
        html = self.client.get("/").get_data(as_text=True)
        self.assertEqual(html.count("</script>"), 1)
        self.assertEqual(html.count("<script>"), 1)


class ShellThemeTests(unittest.TestCase):
    def test_大設定の既定は_日報複合ツールの中だけ(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "s.json"
            path.write_text(json.dumps({"theme_default": "dark"}), encoding="utf-8")
            env = {"ALLTOOLS_SETTINGS_PATH": str(path), "ALLTOOLS_PORTAL": "", "ALLTOOLS_SHELL": ""}
            with mock.patch.dict(os.environ, env):
                self.assertEqual(ui_memory.shell_theme(), "")
                os.environ["ALLTOOLS_SHELL"] = "1"
                self.assertEqual(ui_memory.shell_theme(), "dark")


if __name__ == "__main__":
    unittest.main()
