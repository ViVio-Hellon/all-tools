"""選んだフォルダーへ直接書く口(`tools/kanban/save_out.py`。カレンダーも同じ中身)"""
from __future__ import annotations

import importlib.util
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

from flask import Flask

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("alltools_save_out", ROOT / "tools/kanban/save_out.py")
save_out = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(save_out)


class SaveOutTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        app = Flask(__name__)
        save_out.install(app, lambda: (self.dir / "既定", True))
        self.client = app.test_client()

    def write(self, **body):
        return self.client.post("/api/save-out", json={"name": "表.csv", "text": "a,b\r\n1,2\r\n", **body})

    def test_看板とカレンダーで同じ中身(self) -> None:
        for name in ("save_out.py", "app/static/js/save_out.js"):
            with self.subTest(name=name):
                self.assertEqual((ROOT / "tools/kanban" / name).read_bytes(),
                                 (ROOT / "tools/calendar" / name).read_bytes())

    def test_ブラウザのダウンロードは残っていない(self) -> None:
        for path in [*ROOT.glob("tools/*/app/templates/**/*.html"), *ROOT.glob("tools/*/app/static/js/**/*.js"),
                     *ROOT.glob("portal/templates/*.html"), *ROOT.glob("portal/static/js/**/*.js")]:
            text = path.read_text(encoding="utf-8")
            with self.subTest(path=path.name):
                self.assertNotRegex(text, r"<a[^>]*\sdownload[\s>=]|\.download\s*=|createObjectURL")

    def test_書いた場所を返し_同じ名前は番号を付ける(self) -> None:
        (self.dir / "表.csv").write_text("前からある", encoding="utf-8")
        first, second = self.write(folder=str(self.dir)).json, self.write(folder=str(self.dir)).json
        self.assertEqual([Path(r["path"]).name for r in (first, second)], ["表 (2).csv", "表 (3).csv"])
        self.assertEqual((self.dir / "表.csv").read_text(encoding="utf-8"), "前からある")
        self.assertEqual(Path(first["path"]).read_bytes(), b"\xef\xbb\xbfa,b\r\n1,2\r\n")

    def test_既定の場所は作る_選んだ場所は作らない(self) -> None:
        self.assertEqual(Path(self.write().json["path"]).parent, self.dir / "既定")
        res = self.write(folder=str(self.dir / "無い"))
        self.assertEqual(res.json["error"]["code"], "no_folder")
        self.assertFalse((self.dir / "無い").exists())

    def test_書ける名前だけ(self) -> None:
        self.assertEqual(self.write(name="x.bat").status_code, 400)
        self.assertEqual(self.write(name="con.txt").status_code, 400)
        got = Path(self.write(name="..\\..\\/a.csv", folder=str(self.dir)).json["path"])
        self.assertEqual(got.parent, self.dir)

    def test_返事の無い共有は時間で見切る(self) -> None:
        with mock.patch.object(save_out, "REACH_SEC", 0.1), \
                mock.patch.object(Path, "is_dir", side_effect=lambda: time.sleep(1)):
            began = time.monotonic()
            res = self.write(folder=str(self.dir))
        self.assertLess(time.monotonic() - began, 0.9)
        self.assertEqual(res.status_code, 409)
        self.assertIn("返事がありません", res.json["error"]["message"])

    def test_途中で書けなければ_半端なファイルを残さない(self) -> None:
        real = open

        def broken(*args, **kwargs):
            handle = real(*args, **kwargs)
            handle.close()
            fake = mock.MagicMock()
            fake.__enter__.return_value = fake
            fake.__exit__.return_value = False
            fake.write.side_effect = OSError(28, "No space left")
            return fake

        with mock.patch.object(save_out, "open", broken, create=True):
            res = self.write(folder=str(self.dir))
        self.assertIn("空き容量", res.json["error"]["message"])
        self.assertEqual(list(self.dir.glob("*.csv")), [])

    def test_一覧はフォルダーの名前だけ_開けるのは書いた所だけ(self) -> None:
        (self.dir / "下").mkdir()
        (self.dir / "秘密.csv").write_text("x", encoding="utf-8")
        got = self.client.post("/api/save-out/folders", json={"path": str(self.dir)}).json
        self.assertEqual([d["name"] for d in got["dirs"]], ["下"])
        self.assertNotIn("秘密", str(got))
        got = self.client.post("/api/save-out/folders", json={"path": str(self.dir / "無い")}).json
        self.assertIn("届きません", got["message"])
        self.assertEqual(self.client.post("/api/save-out/open", json={"path": "/etc"}).status_code, 403)


if __name__ == "__main__":
    unittest.main()
