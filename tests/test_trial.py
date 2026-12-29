"""「試しに起動.bat」の中身(`scripts/make_trial.py`・`scripts/trial/trial.py`)

ふだんの設定と共有がある PC の代わりを作り、試しの一式を本当に動かす。**ふだんの設定・手元のデータ・
共有は1バイトも変わらない**こと、試しの設定がどこも外を指していないことを確かめる。
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

import tests  # noqa: F401  (一時フォルダへ向ける)
from tests._exe import ExeCase, find, http

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import make_trial  # noqa: E402

PREFIXES = ("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_")


def digest(root: Path) -> dict:
    return {str(p.relative_to(root)): (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns)
            for p in root.rglob("*") if p.is_file()}


def write(path: Path, data) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")


class TrialTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="業務 (試し)_")).resolve()      # 短い形の道(RUNNER~1)を戻す
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        exe = self.tmp / "AllTools.exe"
        exe.write_bytes(b"MZ-fake")
        self.top = self.tmp / "展開した所"
        make_trial.build(Path(find() or exe), self.top)
        self.usual, self.share = self.tmp / "ふだん", self.tmp / "共有"
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(PREFIXES)}
        self.env.update(LOCALAPPDATA=str(self.usual / "Local"), APPDATA=str(self.usual / "Roaming"),
                        ALLTOOLS_QUIET="1", PYTHONIOENCODING="utf-8", PYTHONDONTWRITEBYTECODE="1")
        if find():
            self.env["ALLTOOLS_TEST_EXE"] = find()

    def make_usual(self) -> None:
        """ふだん使っている PC: 5つの設定と手元の DB、共有のファイル。"""
        make_trial.make_samples(self.share / "看板")
        for name in ("SIKALOT.sqlite3", "日報データ.sqlite3"):
            (self.share / "日報").mkdir(exist_ok=True)
            db = sqlite3.connect(str(self.share / "日報" / name))
            db.execute("CREATE TABLE t (a TEXT)")
            db.commit()
            db.close()
        (self.share / "日報" / "集計").mkdir()
        (self.share / "日報" / "集計" / "写さない.csv").write_text("x", encoding="utf-8")
        local, roaming = self.usual / "Local", self.usual / "Roaming"
        write(local / "AllTools/data/user_settings.json", {"shared_db_dir": str(self.share / "看板")})
        write(local / "NippouTool/runtime/user_config.json", {
            "terminal_line": "L3", "access_dir": str(self.share / "日報"), "wip_master_dir": str(self.share / "日報"),
            "report_output_dir": str(self.share / "集計の出力"), "log_dir": str(self.share / "記録")})
        (local / "NippouTool/runtime/instance.lock").write_text("{}", encoding="utf-8")
        write(local / "LineCalendar/data/settings.json", {
            "PCライン": "L-1", "保存用DBフォルダ": str(self.share / "日報"), "ログフォルダ": str(self.share / "記録")})
        write(local / "InspectionSheetPrint/data/user_settings.json", {"root_folder": str(self.share / "看板/点検表")})
        write(roaming / "KanbanSystem/config.json", {"shared_db_path": str(self.share / "看板/看板マスタ.sqlite3"),
                                                     "line": "L1", "sqlite_path": str(self.share / "手元.sqlite3")})
        (local / "KanbanSystem").mkdir()
        self.live = sqlite3.connect(str(local / "KanbanSystem/kanban.sqlite3"))       # ふだんの看板が開いたまま
        self.addCleanup(self.live.close)
        self.live.execute("PRAGMA journal_mode=WAL")
        self.live.execute("CREATE TABLE mine (a TEXT)")
        self.live.execute("INSERT INTO mine VALUES ('手元')")
        self.live.commit()

    def run_trial(self, *args: str, timeout: float = 100) -> tuple:
        done = subprocess.run([sys.executable, str(self.top / "中身" / "trial.py"), *args], env=self.env,
                              cwd=str(self.top), capture_output=True, timeout=timeout, stdin=subprocess.DEVNULL)
        return done.returncode, (done.stdout + done.stderr).decode("utf-8", "replace")

    def settings(self) -> dict:
        local = self.top / "試し用データ" / "手元の写し"
        return {p.relative_to(local).as_posix(): json.loads(p.read_text(encoding="utf-8-sig"))
                for p in local.rglob("*.json") if p.name in ("user_settings.json", "user_config.json",
                                                             "config.json", "settings.json")}

    def test_設定の道は全部写しの中を指し_ふだんのものは変わらない(self) -> None:
        self.make_usual()
        before = (digest(self.usual), digest(self.share))
        code, said = self.run_trial("--prepare")
        self.assertEqual(code, 0, said)
        self.assertEqual((digest(self.usual), digest(self.share)), before)
        now = self.settings()
        self.assertEqual(len(now), 5, now.keys())
        for name, data in now.items():
            for key, value in data.items():
                if isinstance(value, str) and re.search(r"[\\/]", value):
                    self.assertTrue(value.startswith(str(self.top / "試し用データ")), f"{name} {key}: {value}")
        nippou = now["NippouTool/runtime/user_config.json"]
        self.assertEqual(nippou["terminal_line"], "L3")
        self.assertEqual(nippou["access_dir"], nippou["wip_master_dir"], "同じ共有は同じ写しになる")
        self.assertTrue((Path(nippou["access_dir"]) / "SIKALOT.sqlite3").is_file())
        self.assertFalse((Path(nippou["access_dir"]) / "集計").exists(), "使わないフォルダーまで写さない")
        self.assertEqual(os.listdir(nippou["report_output_dir"]), [], "書き出し先は空のフォルダー")
        local = self.top / "試し用データ" / "手元の写し"
        self.assertFalse((local / "NippouTool/runtime/instance.lock").exists(), "動いている印は写さない")
        db = sqlite3.connect(str(local / "KanbanSystem/kanban.sqlite3"))
        self.addCleanup(db.close)
        self.assertEqual(db.execute("SELECT a FROM mine").fetchall(), [("手元",)], "開いたままの DB も写る")
        self.assertIn("前に写したものを使います", self.run_trial("--prepare")[1])

    def test_アプリIDはふだんのものと違う(self) -> None:
        tool = self.top / "日報複合ツール"
        for path in [tool / "config/app.json", *tool.glob("tools/*/config/app.json")]:
            self.assertTrue(json.loads(path.read_text(encoding="utf-8"))["app_id"].endswith(".trial"), path)

    def test_何も無いPCでは見本で始まる(self) -> None:
        self.env["LOCALAPPDATA"] = str(self.tmp / "無い")
        self.env["ALLTOOLS_SHARED_DB_DIR"] = str(self.tmp / "届かない")
        code, said = self.run_trial("--prepare")
        self.assertEqual(code, 0, said)
        self.assertIn("見本を使います: 看板マスタ", said)
        self.assertIn("見本を使います: 点検表", said)

    def test_ブラウザ版で動かして止める(self) -> None:
        if not find():
            self.skipTest("外枠がありません")
        self.make_usual()
        before = (digest(self.usual), digest(self.share))
        code, said = self.run_trial("--browser", "--no-browser")
        self.addCleanup(self.run_trial, "--stop", "--force")
        self.assertEqual(code, 0, said)
        end = time.monotonic() + 90
        while self.run_trial("--status")[0] != 0 and time.monotonic() < end:
            time.sleep(0.3)
        status = json.loads(self.run_trial("--status")[1])
        self.assertEqual(status["state"], "ready", status)
        page = http(status["url"])[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        for tool in ("nippou", "kanban", "calendar", "inspection"):
            code, _, body = http(f"{status['url']}api/tools/{tool}/open", method="POST", headers=mine, body=b"{}")
            url = json.loads(body)["url"]
            while http(f"{url}api/health")[0] != 200 and time.monotonic() < end:
                time.sleep(0.2)
            health = json.loads(http(f"{url}api/health")[2])
            self.assertTrue(health["app_id"].endswith(".trial"), health)
        code, said = ExeCase.when_idle(lambda: self.run_trial("--stop"))
        self.assertEqual(code, 0, said)
        self.assertEqual((digest(self.usual), digest(self.share)), before)


if __name__ == "__main__":
    unittest.main()
