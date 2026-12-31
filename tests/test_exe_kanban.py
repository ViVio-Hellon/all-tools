"""看板(台帳の 看2)を、本物の exe で Rust と Python の両方に計算させて比べる

    看板集計・CSV・記録の検索・帳票 → 応答の本文と見出し、保存した CSV の中身が同じ
    Python の処理に戻す設定 → exe に頼まない
"""
from __future__ import annotations

import json
import re
import sqlite3
import sys
import time
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

KEPT = ("content-type", "content-disposition", "cache-control", "pragma", "expires", "referrer-policy", "x-content-type-options")
TAKEN = "看板集計・記録の検索・帳票は exe(Rust)が受け持ちます"
STAMP = "%Y/%m/%d %H:%M:%S"


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class KanbanTests(_exe.ExeCase):
    maxDiff = 3000
    now = datetime.now().replace(microsecond=0)                     # 2回とも同じ共有DBにする

    def shared(self, share: Path) -> None:
        """共有の作り物。2ライン・注文中・発送・非常設品・コメント・看板履歴。"""
        names = ("管理番号", "資材", "サイズ", "欲", "不", "更新日", "発送", "倉庫確認日時", "常設品", "保留", "注文中日時")
        now = self.now
        conn = sqlite3.connect(share / "看板マスタ.sqlite3")
        for code in ("LVC", "LS"):
            conn.execute(f'CREATE TABLE "看板_{code}" ({", ".join(chr(34) + n + chr(34) + " TEXT" for n in names)})')
            for i in range(1, 13):
                red, green, hold = i % 2 == 0, i % 4 == 0, i % 6 == 0
                at = (now - timedelta(days=i)).strftime(STAMP) if red else ""
                conn.execute(f'INSERT INTO "看板_{code}" VALUES ({",".join("?" * len(names))})', (
                    str(i), f"資材{i // 5} <&'\">", f"{i * 100} × 50M : {i}本", "〇" if red else "", "" if red else "〇", at, "〇" if green else "", at if green else "",
                    "×" if i % 3 == 0 else "", "〇" if hold else "", at if hold else ""))
        conn.execute('CREATE TABLE "Form状態管理" ("ライン名" TEXT, "状態" TEXT, "更新日時" TEXT, "ホスト名" TEXT)')
        conn.commit()
        conn.close()
        conn = sqlite3.connect(share / "看板履歴.sqlite3")
        conn.execute('CREATE TABLE "看板履歴" ("ID" TEXT, "日時" TEXT, "ライン" TEXT, "管理番号" TEXT, "出来事" TEXT, "資材" TEXT, "サイズ" TEXT, "出した日時" TEXT, "端末" TEXT)')
        for n in range(120):
            start = now.replace(hour=8, minute=n % 60, second=0) - timedelta(days=200 - n)
            for step, kind in enumerate(("出した", "倉庫に表示", "注文中", "注文中解除", "発送", "届いた")[:6 if n % 5 else 3]):
                conn.execute('INSERT INTO "看板履歴" VALUES (?,?,?,?,?,?,?,?,?)', (
                    f"{n}-{step}", (start + timedelta(hours=step * 7)).strftime(STAMP), ("LVC", "LS")[n % 2], str(n % 12 + 1), kind, "紙, 白", f"x : {n % 4}.5本", start.strftime(STAMP), "PC-9"))
        conn.commit()
        conn.close()

    def open(self, name: str, python: bool) -> None:
        self.place = self.dir / name
        share, self.out, self.logs = self.place / "共有", self.place / "書き出し", self.place / "記録"
        for folder in (share, self.out, self.logs, self.place / "AllTools" / "data"):
            folder.mkdir(parents=True)
        self.shared(share)
        settings = self.place / "config.json"
        settings.write_text(json.dumps({"_形式": 2, "shared_db_path": str(share / "看板マスタ.sqlite3"), "line": "LVC", "csv_dir": str(self.out), "log_dir": str(self.logs)}, ensure_ascii=False), encoding="utf-8")
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.write_text(json.dumps({"python_tools": ["kanban"] if python else []}), encoding="utf-8")
        # 前から残っている記録(その端末のほかの日・ほかの PC)
        for pc in ("PC-1", "PC-7"):
            day = datetime.now() - timedelta(days=2)
            old = self.logs / "kanban" / "記録" / f"{day:%Y%m}" / f"kanban_記録_{pc}_{day:%Y%m%d}.jsonl"
            old.parent.mkdir(parents=True, exist_ok=True)
            old.write_text("".join(json.dumps({"ref": f"E-{day:%m%d}-00000{i}-abcd", "at": f"{day:%Y/%m/%d} 0{i}:00:00.000", "level": "ERROR", "kind": ("operation", "error", "refused")[i % 3], "what": f"見本{i}", "pc": pc,
                                               "pid": 1, "where": "見本", "request": {"method": "POST", "path": "/api/x", "body": {"line": "LVC"}}, "state": {"未反映": i},
                                               "exception": {"chain": [{"type": "OSError", "message": "届かない", "at": "a.py:1 f"}]}}, ensure_ascii=False) + "\n" for i in range(6)), encoding="utf-8")
        self.ref = f"E-{day:%m%d}-000004-abcd"
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal), ALLTOOLS_DISTRIBUTION_DIR=str(self.place / "無い配布設定"),
                        LOCALAPPDATA=str(self.place), XDG_DATA_HOME=str(self.place), KANBAN_CONFIG=str(settings), KANBAN_DISTRIBUTION_DIR=str(self.place / "無い配布設定"),
                        KANBAN_PC_NAME="PC-1", KANBAN_LOGIN_ID="user1")
        self.run_ = self.start()
        base = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        page = _exe.http(base + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        self.url = json.loads(_exe.http(f"{base}/api/tools/kanban/open", method="POST", headers=mine, body=b"{}")[2])["url"].rstrip("/")
        self.token = self.waited(self.token_of, "看板の画面が出ない")
        self.waited(lambda: len(json.loads(self.get("/api/report/available?line=LVC")[2]).get("reports", [])) > 0, "取り込みが終わらない")

    def waited(self, look, why: str):
        end = time.monotonic() + 60
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}")

    def token_of(self):
        text = _exe.http(self.url + "/")[2].decode("utf-8")
        found = re.search(r'token["\']?\s*(?:[:=]|content=)\s*["\']([^"\']{20,})["\']', text)
        return found and found.group(1)

    def log(self) -> str:
        return "".join(p.read_text(encoding="utf-8", errors="replace") for p in self.place.rglob("kanban_DebugLog_*.txt"))

    def get(self, path: str, method: str = "GET", body=None) -> list:
        status, head, data = _exe.http(self.url + quote(path, safe="/?&=%"), method=method, body=None if body is None else json.dumps(body).encode(),
                                       headers={"X-Tool-Token": self.token, "Content-Type": "application/json"})
        text = data.decode("utf-8")
        for shown in (json.dumps(str(self.place), ensure_ascii=False)[1:-1], json.dumps(str(self.place))[1:-1], str(self.place)):
            text = text.replace(shown, "<場所>")
        text = re.sub(r"R-\d{4}-\d{6}-[0-9a-f]{4}", "<番号>", text)
        return [status, {k: head.get(k) for k in KEPT}, re.sub(r"\d{4}/\d\d/\d\d \d\d:\d\d(?= ?作成|</)", "<いま>", text)]

    def one(self, name: str, python: bool) -> tuple:
        self.open(name, python)
        try:
            self.assertEqual(TAKEN in self.log(), not python, self.log()[-2000:])
            paths = ["/api/stats", "/api/stats?line=LVC&from=2020-01", "/api/stats?line=x&from=x"]
            paths += [f"/api/stats/csv?kind={k}" for k in ("cycles", "weekly", "monthly", "rate", "lead", "summary", "history", "holds", "usage", "x")]
            paths += [f"/api/trace?{q}" for q in ("pc=PC-7", "pc=PC-7&kinds=error&q=見本1", "pc=PC-7&limit=2", "pc=PC-7&limit=x")]
            paths += ["/api/trace/csv?pc=PC-7", f"/api/trace/item?ref={self.ref}", "/api/trace/item?ref=無い"]
            paths += ["/api/report/available?line=LVC", "/api/report/available?line=x", "/report/site?line=LVC", "/report/site?line=LS", "/report/warehouse?line=LVC", "/report/x?line=LVC"]
            out = [[p, *self.get(p)] for p in paths]
            for kind in ("history", "usage", "usage", "x"):
                out.append([kind, *self.get("/api/stats/csv/save", "POST", {"kind": kind, "line": "LVC"})])
            files = {p.name: p.read_bytes() for p in sorted(self.out.iterdir())}
            records = [json.loads(line) for p in (self.logs / "kanban" / "記録").rglob("*PC-1_*.jsonl") for line in p.read_text(encoding="utf-8").splitlines()]
            kept = [(r["kind"], r["where"], r["what"]) for r in records if "/api/stats" in r["where"] or "/api/report" in r["where"]]
            # limit が数でない要求だけは、Python と同じ失敗にするため Python へ戻る
            self.assertLessEqual(self.log().count("Python で計算します"), 1, self.log()[-2000:])
            return out, files, kept
        finally:
            self._end(self.run_)

    def test_集計も記録も帳票も_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.one("p", True), self.one("r", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=want[0]):
                self.assertEqual(want, got)
        self.assertEqual(len(by_python[1]), 3, "CSV が3つ保存される(同じ名前には番号)")
        self.assertEqual(by_python[1:], by_rust[1:])


if __name__ == "__main__":
    unittest.main()
