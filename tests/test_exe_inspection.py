"""点検表の「探す・一覧・設定・配布設定」(台帳の 点1)を、本物の exe で Rust と Python の両方に答えさせて比べる

    同じ中身のフォルダ・同じ順の操作 → 応答の本文、設定ファイル、控え、配布設定、出来事の記録が同じ
    (時刻・問い合わせ番号・置き場所の名前だけ、そろえてから比べる)
"""
from __future__ import annotations

import json
import os
import re
import shutil
import sys
import time
import unittest
from pathlib import Path
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
TOOL = ROOT / "tools" / "inspection"
PASSWORD = "試験-いま"
NEXT = "試験-つぎ"
#: 動かすたびに変わる値(応答・記録・ファイル)
MOVING = {"ref", "scanned_at", "started_at", "scan_ms", "elapsed_ms", "applied_at", "created_at", "at", "ts", "pid",
          "admin_password", "related_ref"}


def sheets(folder: Path) -> None:
    """点検表の見本。名前の決まりから外れたもの・一時ファイル・空のフォルダ・大文字小文字を含む。"""
    for name in ("梱包/日常点検/梱包_日常点検_コンベア.xlsx", "梱包/日常点検/梱包_日常点検_リフト.XLSM", "梱包/日常点検/別の名前.xls",
                 "梱包/日常点検/~$梱包_日常点検_コンベア.xlsx", "梱包/日常点検/読んで.txt", "梱包/月次/梱包_月次_秤.v2.docx",
                 "Line A/Daily/line a_DAILY_Press.xlsx", "Line A/Daily/Line A_Daily_.xlsx", "ﾗｲﾝB/始業/ﾗｲﾝB_始業_①ロール.doc",
                 "ßtraße/Ä/ßtraße_Ä_x.xlsx", "空/空/.keep", "直下.xlsx"):
        path = folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(name.encode("utf-8"))
        os.utime(path, (1_790_000_000, 1_790_000_000.25))


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class InspectionTests(_exe.ExeCase):
    maxDiff = None

    # ---- 1台ぶん ------------------------------------------------------
    def open(self, name: str, python: bool, before=None) -> None:
        """手元の領域・点検表フォルダ・配布設定を分けて、1台を起こす。"""
        self.place = self.dir / name
        self.sheets = self.place / "点検表"
        sheets(self.sheets)
        shutil.copytree(self.sheets, self.place / "別の点検表")
        shutil.rmtree(self.place / "別の点検表" / "梱包")
        self.tool_local = self.place / "InspectionSheetPrint"
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.parent.mkdir(parents=True)
        portal.write_text(json.dumps({"python_tools": ["inspection"] if python else []}), encoding="utf-8")
        config = json.loads((TOOL / "config" / "inspection.json").read_text(encoding="utf-8"))
        config["root_folder"] = str(self.sheets)
        config["excel"]["backend"] = "dummy"
        (self.place / "inspection.json").write_text(json.dumps(config, ensure_ascii=False), encoding="utf-8")
        if before:
            before()
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal),
                        ALLTOOLS_DISTRIBUTION_DIR=str(self.place / "まとめた配布設定"), LOCALAPPDATA=str(self.place),
                        XDG_DATA_HOME=str(self.place), INSPECTION_BUSINESS_CONFIG=str(self.place / "inspection.json"),
                        INSPECTION_DISTRIBUTION_DIR=str(self.place / "配布設定"), INSPECTION_ADMIN_PASSWORD=PASSWORD)
        self.run_ = self.start()
        ready = self.run_.wait_for("ready")
        portal_url = ready["url"].split("?")[0].rstrip("/")
        page = _exe.http(portal_url + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        opened = _exe.http(f"{portal_url}/api/tools/inspection/open", method="POST", headers=mine, body=b"{}")[2]
        self.url = json.loads(opened)["url"].rstrip("/")
        end = time.monotonic() + 60
        while time.monotonic() < end:
            text = _exe.http(self.url + "/")[2].decode("utf-8")
            if 'id="btn-print"' in text:
                self.token = re.search(r'token: "([^"]+)"', text).group(1)
                return
            time.sleep(0.2)
        self.fail("点検表の画面が出ない: " + text[:2000])

    def close(self) -> None:
        self._end(self.run_)

    def ask(self, method: str, path: str, body=None, **headers: str) -> tuple:
        given = {"X-Tool-Token": self.token, "X-Screen-Id": "試験".encode().hex(), **headers}
        data = None
        if body is not None:
            given.setdefault("Content-Type", "application/json")
            data = body if isinstance(body, bytes) else json.dumps(body, ensure_ascii=False).encode("utf-8")
        status, found, raw = _exe.http(self.url + path, method=method, headers=given, body=data)
        return status, found, raw

    def settled(self) -> None:
        end = time.monotonic() + 30
        while time.monotonic() < end:
            if json.loads(self.ask("GET", "/api/inventory/status")[2])["scan"]["state"] in ("done", "error"):
                return
            time.sleep(0.05)
        self.fail("検索が終わらない")

    # ---- そろえる ------------------------------------------------------
    def level(self, value, key: str = ""):
        if isinstance(value, dict):
            return {k: self.level(v, k) for k, v in value.items()}
        if isinstance(value, list):
            return [self.level(v) for v in value]
        if key in MOVING and value not in ("", None):
            return "<動く値>"
        if isinstance(value, str):
            value = value.replace(str(self.place), "<場所>")
            value = re.sub(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", "<時刻>", value)
            return re.sub(r"\b\d+ ms", "<長さ>", value)
        return value

    def steps(self) -> list:
        """操作の並び。1つごとに (名前, 状態, 見出し, そろえた本文)。"""
        out = []

        def do(name, method, path, body=None, settle=False, **headers):
            status, head, raw = self.ask(method, path, body, **headers)
            value = json.loads(raw)
            # 本文の書き方(鍵の順・空白・終わりの改行)も同じか
            plain = json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")) + "\n"
            self.assertEqual(raw.decode("utf-8"), plain, name)
            kept = {k: head.get(k) for k in ("content-type", "cache-control", "pragma", "expires", "referrer-policy",
                                             "x-content-type-options")}
            self.assertRegex(head["x-request-ref"], r"^\d{4}-\d{4}-[2-9A-HJ-NP-Z]{4}$")
            if status >= 400:
                self.assertEqual(value["error"]["ref"], head["x-request-ref"], name)
            if "scan" in value:                                      # 検索の途中かどうかは、そのときの速さで変わる
                value["scan"] = {k: v for k, v in value["scan"].items() if k in ("message", "reason")}
            out.append((name, status, kept, self.level(value)))
            if settle:
                self.settled()

        here, other = str(self.sheets), str(self.place / "別の点検表")
        do("一覧", "GET", "/api/inventory?wait=5")
        do("設定", "GET", "/api/settings")
        do("フォルダ参照", "GET", "/api/fs/list")
        for path in ("梱包", "梱包/日常点検", "梱包/日常点検/別の名前.xls", "無い"):
            do(f"フォルダ参照 {path}", "GET", "/api/fs/list?path=" + quote(str(self.sheets / path)))
        do("フォルダ参照 引用符", "GET", "/api/fs/list?path=" + quote(f'  "{here}"  '))
        do("空のフォルダ", "POST", "/api/settings", {"root_folder": " \"\" "})
        do("無いフォルダ", "POST", "/api/settings", {"root_folder": other + "x"})
        do("フォルダを変える", "POST", "/api/settings", {"root_folder": f'"{other}{os.sep}{os.sep}"'}, settle=True)
        do("変えたあとの一覧", "GET", "/api/inventory")
        for theme in ("dark", "おかしい", "default", "light"):
            do(f"明るさ {theme}", "POST", "/api/settings", {"theme": theme})
        do("前の版の明るさ", "POST", "/api/settings", {"dark_mode": 1})
        do("JSON でない", "POST", "/api/settings", b"{", **{"Content-Type": "application/json"})
        do("種類が違う", "POST", "/api/settings", b'{"theme":"light"}', **{"Content-Type": "text/plain"})
        for name, body in (("違う", {"current": "x", "new": NEXT, "confirm": NEXT}), ("短い", {"current": PASSWORD, "new": "あいう", "confirm": "あいう"}),
                           ("確認が違う", {"current": PASSWORD, "new": NEXT, "confirm": "x"}),
                           ("同じ", {"current": PASSWORD, "new": PASSWORD, "confirm": PASSWORD}),
                           ("変える", {"current": PASSWORD, "new": NEXT, "confirm": NEXT}), ("戻せない", {"current": PASSWORD, "reset": True})):
            do(f"パスワード {name}", "POST", "/api/settings/admin-password", body)
        do("ログ 空", "POST", "/api/settings/logs", {"log_dir": ""})
        do("ログ 日数", "POST", "/api/settings/logs", {"keep_days": 3})
        status, _, raw = self.ask("POST", "/api/settings/logs", {"log_dir": str(self.place / "記録"), "keep_days": 60})
        value = json.loads(raw)
        out.append(("ログ 保存", status, value["message"], self.level({k: value["logs"][k] for k in ("requested", "keep_days")})))
        both = ["root_folder", "admin_password", "log_dir", "log_keep_days", "theme_choice"]
        do("書き出し 断り", "POST", "/api/settings/distribution/export", {"password": PASSWORD, "items": both})
        do("書き出し 形", "POST", "/api/settings/distribution/export", {"password": NEXT, "items": "x"})
        do("書き出し 空", "POST", "/api/settings/distribution/export", {"password": NEXT, "items": []})
        do("書き出し 知らない", "POST", "/api/settings/distribution/export", {"password": NEXT, "items": ["x", "log_dir"]})
        do("書き出し", "POST", "/api/settings/distribution/export", {"password": NEXT, "items": both})
        out.append(("配布設定", self.level(json.loads((self.place / "配布設定" / "設定.json").read_text(encoding="utf-8"))),
                    re.sub(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", "<時刻>", (self.place / "配布設定" / "はじめに読む.txt").read_bytes().decode("utf-8")
                           .replace(str(self.place), "<場所>"))))
        do("既定に戻す", "POST", "/api/settings", {"reset_root_folder": True}, settle=True)
        do("読み込み直す", "POST", "/api/settings/distribution/reapply", {"password": NEXT}, settle=True)
        do("読み込んだあと", "GET", "/api/inventory")
        do("消す", "POST", "/api/settings/distribution/remove", {"password": NEXT})
        do("無いのに読み込む", "POST", "/api/settings/distribution/reapply", {"password": NEXT})
        do("パスワードを戻す", "POST", "/api/settings/admin-password", {"current": NEXT, "reset": 1})
        do("書き出すものが無い", "POST", "/api/settings/distribution/export", {"password": PASSWORD, "items": ["admin_password"]})
        do("既定に戻す2", "POST", "/api/settings", {"reset_root_folder": True}, settle=True)
        shutil.rmtree(self.sheets)
        do("再読込", "POST", "/api/inventory/refresh", {}, settle=True)
        do("無くなった一覧", "GET", "/api/inventory")
        do("合言葉なし", "GET", "/api/settings", **{"X-Tool-Token": "x"})
        do("別のページから", "POST", "/api/settings", {"theme": "dark"}, **{"Sec-Fetch-Site": "cross-site"})
        return out

    def left(self) -> dict:
        """残ったもの: 設定、控え、出来事の記録。"""
        data = self.tool_local / "data"
        settings = json.loads((data / "user_settings.json").read_text(encoding="utf-8"))
        events = []
        for path in sorted(self.place.rglob("inspection_events_*.jsonl")):
            for line in path.read_text(encoding="utf-8").splitlines():
                e = json.loads(line)
                if e["op"] == "scan" or e["op"].startswith("settings"):
                    events.append(self.level(e))
        return {"設定の並び": list(settings), "設定": self.level(settings),
                "控え": self.level(json.loads((data / "inventory_cache.json").read_text(encoding="utf-8"))),
                "写しの数": len(list((self.tool_local / "backup").glob("user_settings_*.json"))), "記録": events}

    def one(self, name: str, python: bool) -> tuple:
        self.open(name, python)
        log = "".join(p.read_text(encoding="utf-8", errors="replace") for p in self.tool_local.rglob("inspection_2*.log"))
        self.assertEqual("exe(Rust)が受け持ちます" in log, not python, "受け持ちが違う")
        try:
            return self.steps(), self.left()
        finally:
            self.close()

    def test_RustとPythonの答えと残るものが同じ(self) -> None:
        by_python, left_python = self.one("p", True)
        by_rust, left_rust = self.one("r", False)
        for want, got in zip(by_python, by_rust):
            with self.subTest(want[0]):
                self.assertEqual(want, got)
        self.assertEqual(len(by_python), len(by_rust))
        for name in left_python:
            with self.subTest(name):
                self.assertEqual(left_python[name], left_rust[name])

    def before(self) -> None:
        """前の版の設定・前回の一覧の控え・新しいほうがまとめたファイルの配布設定がある端末。"""
        data = self.tool_local / "data"
        data.mkdir(parents=True)
        (data / "user_settings.json").write_text(json.dumps(
            {"dark_mode": True, "log_keep_days": 90, "distribution_values": {"log_keep_days": 90}}), encoding="utf-8")
        (data / "inventory_cache.json").write_text("{こわれた", encoding="utf-8")
        kept = {"format": 1, "app_id": "nlm.inspection-sheet-print", "app_version": "2.0.0", "created_on": "PC"}
        for path, value in (
                ("配布設定/設定.json", {**kept, "created_at": "2026-01-02 00:00:00", "settings": {"log_keep_days": 30}}),
                ("まとめた配布設定/日報複合ツール.json", {"tools": {"inspection": {
                    **kept, "created_at": "2026-03-02 00:00:00", "settings": {
                        "root_folder": str(self.place / "別の点検表"), "log_keep_days": 45, "theme_choice": "light",
                        "log_dir": 5, "知らない": 1}}}})):
            (self.place / path).parent.mkdir(exist_ok=True)
            (self.place / path).write_text(json.dumps(value, ensure_ascii=False), encoding="utf-8-sig")

    def test_起動のときに読むものも同じ(self) -> None:
        found = []
        for name, python in (("p", True), ("r", False)):
            self.open(name, python, before=self.before)
            self.settled()
            seen = [self.level(json.loads(self.ask("GET", path)[2])) for path in ("/api/settings", "/api/inventory")]
            logs = json.loads(self.ask("GET", "/api/logs")[2])["logs"]
            found.append((seen, self.left(), logs["keep_days"]))
            self.close()
        self.assertEqual(found[0], found[1])
        self.assertEqual(found[1][2], 45)
        self.assertEqual(found[1][0][0]["settings"]["theme"], "dark", "自分で選んだものは替えない")

    def test_起こし直すと受け持ち直す(self) -> None:
        self.open("r", False)
        self.ask("POST", "/api/settings", {"theme": "dark"})
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        for tools in (["inspection"], []):                            # Python の処理に戻す → また exe に
            portal.write_text(json.dumps({"python_tools": tools}), encoding="utf-8")
            self.assertEqual(self.ask("POST", "/__alltools__/restart")[0], 200)
            end = time.monotonic() + 60
            while time.monotonic() < end and 'id="btn-print"' not in _exe.http(self.url + "/")[2].decode("utf-8"):
                time.sleep(0.2)
            status, _, raw = self.ask("GET", "/api/settings")
            self.assertEqual((status, json.loads(raw)["settings"]["theme"]), (200, "dark"))
            self.assertEqual(self.ask("POST", "/api/%73ettings", {"theme": "dark"})[0], 200 if tools else 503)
        self.close()

    def test_写しで動くPythonがプレビューできて_内側の口は外から使えない(self) -> None:
        self.open("r", False)
        inventory = json.loads(self.ask("GET", "/api/inventory?wait=5")[2])["inventory"]
        self.settled()
        item = inventory["categories"][-1]["subcategories"][0]["items"][0]
        status, _, raw = self.ask("POST", "/api/preview", {"id": item["id"]})
        self.assertEqual(status, 200, raw.decode("utf-8"))
        for path in ("follow", "record"):
            status, _, _ = self.ask("POST", f"/api/inner/{path}", {"settings": {"values": {}, "load_error": ""}})
            self.assertEqual(status, 404)
        # 道の字を変えて Python に届いても、設定は書かない
        self.assertEqual(self.ask("POST", "/api/%73ettings", {"theme": "dark"})[0], 503)
        self.assertEqual(json.loads(self.ask("GET", "/api/settings")[2])["settings"]["theme"], "default")
        self.close()


if __name__ == "__main__":
    unittest.main()
