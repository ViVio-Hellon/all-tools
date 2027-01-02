"""入口(台帳の 入1〜入3)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    大設定・タブ表示権限・案内表示・配布設定(4ツールの分も)・管理者以外停止 → 画面の HTML・応答の本文・書いたファイル・共有DB が同じ
    共有DB  2台が同時に足す・同じ直しを2回送る・共有が使われている最中 → 失われない・二重にならない・途中まで書かない
    起動     Python を1つも起こさない・Python の処理に戻す設定 → Python が動かす
"""
from __future__ import annotations

import base64
import hashlib
import json
import re
import shutil
import sqlite3
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                              # noqa: E402

NATIVE = "(exe の中)"
KEY = "試験-かぎ"
HASH = "pbkdf2$10$c2FsdA==$" + base64.b64encode(hashlib.pbkdf2_hmac("sha256", KEY.encode(), b"salt", 10)).decode()
SHARED = "梱包資材マスタ.sqlite3"
ROW = {"login_id": "", "pc_name": "", "tab_ids": ["nippou", "kanban"], "default_tab": "kanban", "enabled": True, "note": ""}


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class PortalTests(_exe.ExeCase):
    maxDiff = 6000

    @classmethod
    def setUpClass(cls) -> None:
        # 書き出しは一式の中に書くので、写しで動かす
        cls.kept = Path(tempfile.mkdtemp(prefix="alltools_portal_"))
        cls.addClassCleanup(shutil.rmtree, cls.kept, ignore_errors=True)
        skip = shutil.ignore_patterns("tests", "__pycache__", "docs", "配布設定", "*.md")
        for name in ("portal", "tools", "config"):
            shutil.copytree(_exe.ROOT / name, cls.kept / name, ignore=skip)
        for path in _exe.ROOT.glob("*.py"):
            shutil.copy(path, cls.kept / path.name)

    def open(self, name: str, python: bool, **env: str) -> None:
        """1台の PC を開く。共有のフォルダは、どの PC も同じ。"""
        self.place = self.dir / name
        (self.place / "AllTools" / "data").mkdir(parents=True)
        self.conf = self.place / "AllTools" / "data" / "user_settings.json"
        if not self.conf.exists():
            tools = ["portal"] if python else []
            self.conf.write_text(json.dumps({"python_tools": tools, "admin_password": HASH}), encoding="utf-8")
        self.env = {**self.env, "ALLTOOLS_ROOT": str(self.kept), "ALLTOOLS_LOCAL_DIR": str(self.place / "AllTools"), "ALLTOOLS_SETTINGS_PATH": str(self.conf), "LOCALAPPDATA": str(self.place), "XDG_DATA_HOME": str(self.place),
                    "HOME": str(self.place), "APPDATA": str(self.place), "ALLTOOLS_LOGIN_ID": "user1", "ALLTOOLS_PC_NAME": "PC-1", "KANBAN_CONFIG": str(self.place / "看板.json"),
                    "ALLTOOLS_REMOTE_STOP_TIMES": "", "PYTHONIOENCODING": "utf-8", **env}
        self.launch()

    def launch(self) -> None:
        self.run_ = self.start()
        self.url = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        self.token = re.search(r'"token": "([^"]+)"', _exe.http(self.url + "/")[2].decode("utf-8")).group(1)

    def send(self, method: str, path: str, body=None, url: str = "", token: str = "") -> tuple:
        raw = None if body is None else json.dumps(body, ensure_ascii=False).encode("utf-8")
        return _exe.http((url or self.url) + path, method=method, headers={"X-Tool-Token": token or self.token, "Content-Type": "application/json"}, body=raw, timeout=90)       # 握られた共有DB は 10秒×3回待つ

    def ask(self, method: str, path: str, body=None) -> dict:
        status, _, data = self.send(method, path, body)
        self.assertLess(status, 300, data.decode("utf-8", "replace")[:600])
        return json.loads(data)

    def log(self) -> str:
        return "".join(p.read_text(encoding="utf-8", errors="replace") for p in sorted((self.place / "AllTools" / "logs").glob("*.log")))

    def plain(self, text: str) -> str:
        for real, name in ((self.place, "<この PC>"), (self.dir, "<場所>"), (self.kept, "<一式>")):
            for form in {str(real.resolve()), str(real)}:           # Windows の一時フォルダは、短い名前(RUNNER~1)と長い名前の両方で書かれる
                for shown in (json.dumps(form, ensure_ascii=False)[1:-1], form):
                    text = text.replace(shown, name)
        text = text.replace(self.token, "<合言葉>")
        text = re.sub(r"\d{4}([-/])\d\d\1\d\d[ T]\d\d:\d\d(:\d\d)?", "<日時>", text)
        text = re.sub(r"127\.0\.0\.1:\d+", "127.0.0.1:<口>", text)
        text = re.sub(r"\b1[78]\d{8}(\.\d+)?\b", "1", text)
        return re.sub(r'pbkdf2\$\d+\$[^"\\]+', "<撹拌した値>", text)

    def left(self, files: dict) -> dict:
        text = re.sub(r"\b1[78]\d{17}\b", "1", self.plain(json.dumps(files, ensure_ascii=False)))
        return json.loads(re.sub(r'\\n  \\"python_tools\\": \[(\\n    \\"portal\\"\\n  )?\],?', "", text))        # どちらで動かすかだけは、わざと違えてある

    def timeless(self, value):
        """「大設定の書き出しより古い」は、書き出しの途中で秒をまたいだかどうかで出る(判定そのものは見本 `入_入口.json` で比べる)。"""
        if isinstance(value, dict):
            return {k: [n for n in v if "より古いものです" not in n] if k == "notes" and isinstance(v, list) else self.timeless(v) for k, v in value.items()}
        return [self.timeless(v) for v in value] if isinstance(value, list) else value

    def shown(self, method: str, path: str, body=None) -> list:
        status, heads, data = self.send(method, path, body)
        text = self.plain(data.decode("utf-8", "replace"))
        sent = json.loads(self.plain(json.dumps(body, ensure_ascii=False)))
        kept = {k: heads.get(k) for k in ("content-type", "cache-control", "content-security-policy", "x-content-type-options", "referrer-policy")}
        if "json" in heads.get("content-type", ""):
            value = json.loads(text)
            for engine in value.get("engines", []) if isinstance(value, dict) else []:
                if engine["id"] == "portal":
                    engine["python"] = None                         # ここだけは、わざと違えてある
            return [method, path, sent, status, kept, self.timeless(value)]
        return [method, path, sent, status, kept, text]

    def book(self, path: Path) -> dict:
        conn = sqlite3.connect(path)
        try:
            names = conn.execute("SELECT name, sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").fetchall()
            return {name: [sql, conn.execute(f'SELECT * FROM "{name}"').fetchall()] for name, sql in names}
        finally:
            conn.close()

    # ---------------------------------------------------------------- Python と同じか
    def scene(self, name: str, python: bool) -> list:
        shared = self.dir / name / "共有"
        shared.mkdir(parents=True)
        with sqlite3.connect(shared / SHARED) as conn:
            conn.execute('CREATE TABLE "アクセス権限" ("UserName" TEXT, "端末" TEXT, "権限" TEXT)')
            conn.execute("INSERT INTO アクセス権限 VALUES ('user1', 'PC-1', 'L-1')")
        conn.close()
        for tool in ("nippou", "kanban", "calendar", "inspection"):
            shutil.rmtree(self.kept / "tools" / tool / "配布設定", ignore_errors=True)
        shutil.rmtree(self.kept / "配布設定", ignore_errors=True)
        mine = self.dir / name
        (mine / "看板.json").write_text(json.dumps({"import_interval_sec": 45, "line": "L-1"}), encoding="utf-8")
        self.env["ALLTOOLS_SHARED_DB_DIR"] = str(shared)
        self.open(name, python)
        out = []

        def do(method, path, body=None):
            out.append(self.shown(method, path, body))
            return out[-1][-1]
        try:
            self.assertEqual(NATIVE in self.log(), not python, self.log()[-2000:])
            for path in ("/", "/api/tabs", "/api/control", "/api/settings", "/api/notice/settings", "/api/notice/due?page=a", "/api/notice/checks?days=3", "/api/remote-stop", "/api/tools/status",
                         "/api/close-ask", "/api/無い", "/無い", "/static/css/無い.css", "/api/ui-memory"):
                do("GET", path.replace("無い", "%E7%84%A1%E3%81%84"))
            do("POST", "/api/tabs", {})
            for body in ({"password": "ちがう"}, {"password": KEY}):
                do("POST", "/api/settings/auth", body)
            do("POST", "/api/rights/add", {**ROW, "login_id": "user1"})     # 表がまだ無い
            do("POST", "/api/rights/create-table", {})
            for row in ({**ROW, "login_id": "user1"}, ROW, {**ROW, "pc_name": "PC-9", "tab_ids": ["calendar"], "default_tab": "なぞ", "note": "ほか"}):
                seen = do("POST", "/api/rights/add", row)
            first = seen["rules"][0] if seen.get("rules") else self.ask("GET", "/api/settings")["rules"][0]
            for body in ({"key": first["key"], "was": first, **ROW, "login_id": "user1", "note": "直した"}, {"key": first["key"], "was": first, **ROW, "login_id": "user1", "note": "もう1度"}, {"key": "x", "was": {}, **ROW}):
                do("POST", "/api/rights/save", body)
            do("GET", "/api/tabs")
            do("GET", "/api/control")
            for body in ({"values": {"ID": "点検", "表示文": "計量器の点検", "ライン": "L-1", "タイミング": "直の始まり", "有効": 1}}, {"values": {"ID": "", "表示文": ""}}, {"values": {"ID": "掃除", "表示文": "床を掃く", "曜日": "なぞ"}}):
                do("POST", "/api/notice/add", body)
            do("GET", "/api/notice/settings")
            do("POST", "/api/notice/import-old", {})
            for line in ("機側", "なぞ", ""):
                do("POST", "/api/notice/line", {"line": line})
            for theme in ("dark", "青"):
                do("POST", "/api/settings/theme", {"theme": theme})
            for minutes in (7, "x", 0):
                do("POST", "/api/settings/first-contact", {"minutes": minutes})
            for body in ({"tool": "calendar", "python": True}, {"tool": "なぞ", "python": True}, {"tool": "calendar", "python": False}):
                do("POST", "/api/settings/engine", body)
            do("POST", "/api/distribution/export", {})
            do("POST", "/api/distribution/export-all", {})
            out.append({p.relative_to(self.kept).as_posix(): self.plain(p.read_text(encoding="utf-8-sig")) for p in sorted(self.kept.rglob("配布設定/*")) if p.is_file()})
            do("POST", "/api/distribution/reapply", {})
            do("POST", "/api/distribution/remove", {})
            do("POST", "/api/settings/location", {"folder": str(self.dir / name / "無い所"), "name": ""})
            do("POST", "/api/settings/location", {"folder": "", "name": ""})
            for body in ({"current": "ちがう", "new": "あたらしい", "confirm": "あたらしい"}, {"current": KEY, "new": "あたらしい", "confirm": "x"}, {"current": KEY, "new": "あたらしい", "confirm": "あたらしい"}):
                do("POST", "/api/settings/password", body)
            for body in ({"password": KEY}, {"password": "あたらしい", "reason": "試験"}):
                do("POST", "/api/remote-stop/start", body)
            do("POST", "/api/log/client", {"level": "error", "message": "こわれた\n2行目", "where": "a.js:3"})
            do("POST", "/api/alive", {"page": "p1"})
            do("POST", "/api/close-answer", {"state": "なぞ"})
            do("POST", "/api/shutdown", {"check": True})
            self._end(self.run_)
            out.append(self.left({p.relative_to(mine).as_posix(): (self.book(p) if p.suffix == ".sqlite3" else self.plain(p.read_text(encoding="utf-8", errors="replace"))) for top in ("AllTools/data", "看板.json") for p in
                        ([mine / top] if (mine / top).is_file() else sorted((mine / top).rglob("*"))) if p.is_file() and p.name != "ui_memory.json"}))
            out.append(json.loads(self.plain(json.dumps({p.name: self.book(p) for p in sorted(shared.glob("*.sqlite3"))}, ensure_ascii=False))))
            lines = [re.sub(r"^\S+ \S+ ", "", self.plain(x)) for x in self.log().splitlines() if "[portal.web]" in x or "[portal.distribution]" in x]
            out.append(lines)
            return out
        finally:
            self._end(self.run_)

    def test_画面の道が_Python_と同じ(self) -> None:
        by_python, by_rust = self.scene("zp", True), self.scene("zr", False)
        self.assertEqual(len(by_python), len(by_rust))
        for number, (want, got) in enumerate(zip(by_python, by_rust)):
            with self.subTest(number=number, what=str(want[:3] if isinstance(want, list) else "残ったもの")[:200]):
                self.assertEqual(want, got)

    # ---------------------------------------------------------------- 共有DB
    def second(self) -> tuple:
        """2台目の PC(別の手元の領域)を開く。

        Windows の二重起動よけの錠は PC に1つなので、1台の中で2台のつもりをするには、2台目の一式の app_id を変える(試しの一式と同じ)。
        """
        keep = (self.place, self.conf, self.env, self.url, self.token, self.run_)
        self.root2 = self.dir / "二台目の一式"
        shutil.copytree(self.kept, self.root2)
        for path in (self.root2 / "config/app.json", *self.root2.glob("tools/*/config/app.json")):
            conf = json.loads(path.read_text(encoding="utf-8"))
            path.write_text(json.dumps({**conf, "app_id": conf["app_id"] + ".pc2"}, ensure_ascii=False), encoding="utf-8")
        self.open("二台目", False, ALLTOOLS_PC_NAME="PC-2", ALLTOOLS_ROOT=str(self.root2))
        other = (self.url, self.token, self.run_)
        self.place, self.conf, self.env, self.url, self.token, self.run_ = keep
        return other

    def rights(self) -> list:
        return self.book(self.dir / "shared" / SHARED).get("タブ表示権限", ["", []])[1]

    def test_2台が同時に足しても失われない(self) -> None:
        sqlite3.connect(self.dir / "shared" / SHARED).close()
        self.open("一台目", False)
        env = dict(self.env)
        url, token, other = self.second()
        try:
            for where in ({}, {"url": url, "token": token}):
                self.assertEqual(self.send("POST", "/api/settings/auth", {"password": KEY}, **where)[0], 200)
            self.assertEqual(self.send("POST", "/api/rights/create-table", {})[0], 200)
            codes: list = []

            def add(mark: str, **where) -> None:
                for n in range(12):
                    codes.append(self.send("POST", "/api/rights/add", {**ROW, "login_id": f"{mark}{n}"}, **where)[0])
            work = [threading.Thread(target=add, args=("a",)), threading.Thread(target=add, args=("b",), kwargs={"url": url, "token": token})]
            [t.start() for t in work], [t.join() for t in work]
            self.assertEqual(set(codes), {200})
            self.assertEqual(sorted(r[1] for r in self.rights()), sorted(f"{m}{n}" for m in "ab" for n in range(12)))
            # 2台が同じ行を直す: あとの PC は、前の中身のままなので断る
            row = self.ask("GET", "/api/settings")["rules"][0]
            change = {"key": row["key"], "was": row, **ROW, "login_id": row["login_id"]}
            self.assertEqual(self.send("POST", "/api/rights/save", {**change, "note": "先"})[0], 200)
            status, _, data = self.send("POST", "/api/rights/save", {**change, "note": "後"}, url, token)
            self.assertEqual((status, json.loads(data)["error"]["code"]), (409, "stale_row"))
            self.assertEqual([r[6] for r in self.rights() if r[0] == row["key"]], ["先"])
        finally:
            self.env = {**env, "ALLTOOLS_ROOT": str(self.root2), "ALLTOOLS_LOCAL_DIR": str(self.dir / "二台目" / "AllTools")}
            self._end(other)
            self.env = env
            self._end(self.run_)

    def test_同じ直しを2回送っても_使われている最中でも壊れない(self) -> None:
        sqlite3.connect(self.dir / "shared" / SHARED).close()
        self.open("一台目", False)
        try:
            self.assertEqual(self.send("POST", "/api/settings/auth", {"password": KEY})[0], 200)
            self.assertEqual(self.send("POST", "/api/rights/create-table", {})[0], 200)
            self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "a"})[0], 200)
            row = self.ask("GET", "/api/settings")["rules"][0]
            gone = {"key": row["key"], "was": row}
            self.assertEqual([self.send("POST", "/api/rights/delete", gone)[0] for _ in range(2)], [200, 200])      # もう無い行は「済み」
            self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "b"})[0], 200)
            self.assertEqual(self.send("POST", "/api/rights/delete", gone)[0], 200)          # 遅れて届いた古い指示で、ほかの行を消さない
            self.assertEqual([r[1] for r in self.rights()], ["b"])
            before = self.rights()
            # ほかの PC が握ったまま: 書けないと答え、中身は変えない。放したら書ける
            held = sqlite3.connect(self.dir / "shared" / SHARED, isolation_level=None)
            held.execute("BEGIN IMMEDIATE")
            held.execute("INSERT INTO タブ表示権限 (ログインID) VALUES ('途中')")
            try:
                self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "c"})[0], 422)
            finally:
                held.execute("ROLLBACK")
                held.close()
            self.assertEqual(self.rights(), before)
            self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "c"})[0], 200)
            # 共有が見えなくなった: 前に読んだ権限で動き続け、書くのは断る。戻れば書ける
            away = self.dir / "shared_away"
            (self.dir / "shared").rename(away)
            try:
                self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "d"})[0], 422)
                self.assertTrue(self.ask("GET", "/api/tabs")["ok"])
            finally:
                away.rename(self.dir / "shared")
            self.assertEqual(self.send("POST", "/api/rights/add", {**ROW, "login_id": "d"})[0], 200)
            self.assertEqual([r[1] for r in self.rights()], ["b", "c", "d"])
        finally:
            self._end(self.run_)

    # ---------------------------------------------------------------- 起動
    def test_Pythonを1つも起こさない(self) -> None:
        """Python が動かない PC でも、入口と4ツールの画面が出て、終えられる。"""
        for name in ("ALLTOOLS", "NIPPOU", "KANBAN", "CALENDAR", "INSPECTION"):
            self.env[f"{name}_PYTHON"] = str(self.dir / "無い-python")
        self.open("alone", False)
        for tool in ("nippou", "kanban", "calendar", "inspection"):
            page = self.ask("POST", f"/api/tools/{tool}/open", {})["url"]
            end = time.monotonic() + 60
            while (status := _exe.http(page)[0]) != 200 and time.monotonic() < end:
                time.sleep(0.2)
            self.assertEqual(status, 200, tool)
        self.assertEqual(self.ask("GET", "/api/health")["app_id"], "nlm.all-tools")
        code, text = self.when_idle(lambda: self.call("--stop"))
        self.assertEqual(code, 0, text)
        self._end(self.run_)
        self.assertIn(NATIVE, self.log())
        self.assertIn("外枠が閉じました", self.log())
        self.assertNotIn("Traceback", self.log())

    def test_画面で_Python_に戻せる(self) -> None:
        self.open("back", False)
        for python in (True, False):
            self.assertEqual(self.send("POST", "/api/settings/auth", {"password": KEY})[0], 200)
            self.assertEqual(self.send("POST", "/api/settings/engine", {"tool": "portal", "python": python})[0], 200)
            self._end(self.run_)
            before = self.log().count(NATIVE)
            self.launch()
            self.assertEqual(self.log().count(NATIVE) - before, 0 if python else 1)
            self.assertEqual(self.ask("GET", "/api/settings")["engines"][-1]["python"], python)
        self._end(self.run_)


if __name__ == "__main__":
    unittest.main()
