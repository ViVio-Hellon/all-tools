"""看板(台帳の 看2〜看5)を、本物の exe で Rust と Python の両方に動かさせて比べる

    画面     看板・設定の HTML・見出し・断り方・覚え・画面の錠・終わり方の返事・残す記録が1字も違わない
    起動     Python を起こさない・起こし直すと受け持ち直す・ブラウザ版と同時に動かない・権限とモードの決まり
    看板集計・CSV・記録の検索・帳票 → 応答の本文と見出し、保存した CSV の中身が同じ
    盤の操作・コメント・更新・接続先の変更・終了と開き直し → 応答の本文・手元DB・共有DB の中身が同じ
    Python の処理に戻す設定 → Python が全部を動かす
"""
from __future__ import annotations

import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import time
import unittest
from datetime import datetime, timedelta
from pathlib import Path
from urllib.parse import quote

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
KEPT = ("content-type", "content-disposition", "cache-control", "pragma", "expires", "referrer-policy", "x-content-type-options")
NATIVE = "動かし方: 日報複合ツールの exe の中(Rust)"
PASSWORD = "shiken-yo"
STAMP = "%Y/%m/%d %H:%M:%S"


def differences(want, got, at: str = ""):
    """違う所だけ(盤の答えは大きいので、全部は出さない)。"""
    if type(want) is type(got) and isinstance(want, (dict, list)) and len(want) == len(got):
        for key in (want if isinstance(want, dict) else range(len(want))):
            other = got.get(key, "(無い)") if isinstance(got, dict) else got[key]
            yield from differences(want[key], other, f"{at}/{key}")
    elif isinstance(want, list) and isinstance(got, list):
        yield f"{at}: Python だけ {[w for w in want if w not in got]} / Rust だけ {[g for g in got if g not in want]}"
    elif want != got:
        yield f"{at}: Python {str(want)[:300]} / Rust {str(got)[:300]}"


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class KanbanTests(_exe.ExeCase):
    maxDiff = 3000
    limit = 60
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
        # アクセス権限の表は、まだ無い(開いたときに作られる)
        conn = sqlite3.connect(share / "梱包資材マスタ.sqlite3")
        conn.execute('CREATE TABLE "ほかの表" ("a" TEXT)')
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
                        KANBAN_PC_NAME="PC-1", KANBAN_LOGIN_ID="user1", KANBAN_ADMIN_PASSWORD=PASSWORD)
        self.launch()

    def launch(self) -> None:
        self.run_ = self.start()
        base = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        page = _exe.http(base + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        self.url = json.loads(_exe.http(f"{base}/api/tools/kanban/open", method="POST", headers=mine, body=b"{}")[2])["url"].rstrip("/")
        self.token = self.waited(self.token_of, "看板の画面が出ない")
        self.waited(lambda: json.loads(self.get("/api/board")[2]).get("board"), "取り込みが終わらない")

    def waited(self, look, why: str):
        end = time.monotonic() + self.limit
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}\n{_exe.http(self.url + '/')[2].decode('utf-8', 'replace')[-3000:]}")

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
            self.assertEqual(NATIVE in self.log(), not python, self.log()[-2000:])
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
            return out, files, kept
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_集計も記録も帳票も_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.one("p", True), self.one("r", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=want[0]):
                self.assertEqual(want, got)
        self.assertEqual(len(by_python[1]), 3, "CSV が3つ保存される(同じ名前には番号)")
        self.assertEqual(by_python[1:], by_rust[1:])

    # ---------------------------------------------------------------- 看3
    def rows(self, path: Path, tables=None) -> dict:
        """DB の中身。実行のたびに変わる日時・ID・道は伏せる。"""
        conn = sqlite3.connect(path)
        try:
            names = tables or [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite%' ORDER BY name")]
            text = json.dumps({n: [list(r) for r in conn.execute(f'SELECT * FROM "{n}" ORDER BY rowid')] for n in names}, ensure_ascii=False)
        finally:
            conn.close()
        found = json.loads(self.steady(text))
        if "meta" in found:
            # 「まだ届いていない」の覚えは、書き戻しの最中に次を押したときだけ行ができ、届くと空に戻る。空の行と、行が無いのは同じ
            # コメントの通し番号は、同じコメントを取り込み直すたびに1つ飛ぶ(SQLite の決まり)。比べるのは順番
            order = {row[0]: n for n, row in enumerate(found["kanban_comment"])}
            for row in found["kanban_comment"]:
                row[0] = order[row[0]]
            for row in found["comment_read"]:
                row[2] = order.get(row[2], "(もう無い)")
            # 何回目の書き戻しで届いたかは、何回に分けて送ったかで変わる。比べるのは「届いたか」
            for row in found["kanban_item"]:
                row[20] = bool(row[20])
            for row in found["meta"]:
                if row[0].endswith("_gen"):
                    row[1] = "<回>"
            found["meta"] = [r for r in found["meta"] if r[1] or not r[0].startswith("undelivered_")]
        return found

    def steady(self, text: str) -> str:
        once = json.dumps(str(self.place), ensure_ascii=False)[1:-1]
        for shown in (json.dumps(once, ensure_ascii=False)[1:-1], once, str(self.place)):       # 字の中の JSON にも、場所が入る
            text = text.replace(shown, "<場所>")
        text = re.sub(r"\d{4}/\d\d/\d\d \d\d:\d\d:\d\d", lambda m: m[0] if m[0] <= self.now.strftime(STAMP) else "<いま>", text)
        text = re.sub(r"\b\d\d?/\d\d? \d\d?:\d\d\b(?!:)", "<いま>", text)
        text = re.sub(r"入れ替える前_\d{8}_\d{6}", "入れ替える前_<時刻>", text)
        text = re.sub(r"DebugLog_\d{8}_\d{6}", "DebugLog_<時刻>", text)
        text = re.sub(r"[0-9a-f]{32}\$[0-9a-f]{64}", "<撹拌>", text)
        text = re.sub(r"\b[0-9a-f]{32}\b", "<ID>", text)
        text = re.sub(r'"(import_age_sec|quiet_sec|csrf|uptime_sec|started_at|shared_db_copies|admin_unlock_remaining_sec)": ?[\d.]+', r'"\1":0', text)
        # 押した直後の「まだ届いていない数」は、書き戻しが先に済んだかで変わる(届いたことは共有DBの中身で確かめる)
        text = re.sub(r'"(pending|undelivered|undelivered_comments|undelivered_events)": ?\d+', r'"\1":0', text)
        text = re.sub(r'"(undelivered_since|undelivered_why)": ?"[^"]*"', r'"\1":""', text)
        return re.sub(r'("draft_scope": ?")[0-9a-f]+', r"\1", text)

    def do(self, path: str, body=None) -> dict:
        status, _, text = self.get(path, "GET" if body is None else "POST", body)
        shown = json.loads(self.steady(json.dumps(body, ensure_ascii=False)))
        answer = json.loads(self.steady(json.dumps(json.loads(text), ensure_ascii=False)))
        # 看板の「コメントの数」は、共有へ届いた数と、まだの数(comments_unsent)に分かれる。届く時はまちまちなので、足して比べる
        for group in ((answer.get("board") or {}).get("groups") or []):
            for row in group["rows"]:
                row["comments"] += row.pop("comments_unsent")
        # コメントの「まだ届いていない」の印も同じ。届いたあとに消えていることは、送り終えてから確かめる
        for comment in (answer.get("open") or []) if path.startswith("/api/comments") else []:
            comment.pop("unsent", None)
        self.steps.append([path, shown, status, answer])
        return json.loads(text)

    def item(self, no: str, line: str = "LVC") -> dict:
        """いま手元にある、その看板の版。"""
        conn = sqlite3.connect(self.local())
        try:
            rev, = conn.execute("SELECT rev FROM kanban_item WHERE line=? AND mgmt_no=?", (line, no)).fetchone()
            return {"line": line, "mgmt_no": no, "rev": rev}
        finally:
            conn.close()

    def local(self) -> Path:
        return next(self.place.rglob("kanban.sqlite3"))

    def sent(self, name: str = "看板マスタ.sqlite3") -> None:
        """押したものが共有DBへ届くまで待つ。"""
        self.waited(lambda: json.loads(self.get("/api/status")[2])["undelivered"] == 0 and not self.left(), "共有DBへ届かない")

    def left(self) -> int:
        conn = sqlite3.connect(self.local())
        try:
            return sum(conn.execute(f"SELECT COUNT(*) FROM {t} WHERE sent = 0").fetchone()[0] for t in ("kanban_event", "kanban_comment"))
        finally:
            conn.close()

    def dbs(self) -> list:
        share = self.place / "共有"
        return [self.rows(self.local(), ["meta", "line_source", "kanban_item", "line_status", "kanban_event", "kanban_comment", "comment_read"]),
                *[self.rows(p) for p in sorted(share.glob("*.sqlite3"))]]

    def desk(self, name: str, python: bool) -> tuple:
        self.steps = []
        self.open(name, python)
        try:
            self.assertEqual(NATIVE in self.log(), not python, self.log()[-2000:])
            page = self.get("/board")
            self.steps.append(["/board", page[0], re.sub(re.escape(self.token), "<札>", self.steady(page[2]))])
            for path in ("/api/board", "/api/board?line=LVC", "/api/board?line=x", "/api/status"):
                self.do(path)
            self.do("/api/board/order", self.item("1"))
            old = self.item("3")
            self.do("/api/board/order", old)
            self.do("/api/board/order", old)                                  # 同じ物を2回送る
            self.do("/api/board/order", {**self.item("4"), "delivered": True})
            self.do("/api/board/order", {**self.item("5"), "rev": None})
            self.do("/api/board/ship", self.item("2"))
            self.do("/api/board/hold", self.item("2"))
            self.do("/api/comments", {"line": "LVC", "mgmt_no": "1", "body": "急ぎです\n たのみます"})
            self.do("/api/comments", {"line": "LVC", "mgmt_no": "1", "body": "あ" * 201})
            self.do("/api/comments", {"line": "LVC", "mgmt_no": "5", "body": "出していない看板"})
            self.do("/api/comments?line=LVC&mgmt_no=1")
            self.do("/api/board/batch-reset", {"line": "LVC", "items": [self.item(n) for n in ("8", "12")]})
            self.sent()
            comments = self.do("/api/comments?line=LVC&mgmt_no=1")["open"]
            self.assertEqual([c["unsent"] for c in comments], [False] * len(comments))
            self.assertTrue(comments)
            self.do("/api/refresh?line=LVC", {})
            self.steps.append(["DB", *self.dbs()])
            # 共有DB を見えなくする(通信が切れた)→ 押せる → 戻したら届く
            shared = self.place / "共有" / "看板マスタ.sqlite3"
            hidden = shared.with_name("よけた")
            shared.rename(hidden)
            self.do("/api/refresh", {})
            self.do("/api/board/order", self.item("7"))
            hidden.rename(shared)
            self.sent()
            self.master()
            self.panel()
            found = self.do("/api/master/insert", {"table": "看板_LVC", "values": {"管理番号": "77", "資材": "足した", "サイズ": "1 : 2本"}, "password": PASSWORD})
            self.assertTrue(found.get("ok"), found)
            self.do("/api/board?line=LVC")
            self.do("/api/state")
            # 担当ラインを変える(名乗りも移る)
            self.assertTrue(self.do("/api/line", {"line": "LS", "password": PASSWORD}).get("ok"))
            self.do("/api/board")
            # 接続先を変える
            other = self.place / "共有2"
            other.mkdir()
            self.shared(other)
            self.do("/api/shared-db-path", {"path": str(other / "看板マスタ.sqlite3"), "password": PASSWORD})
            self.do("/api/board/order", self.item("1", "LS"))
            self.sent()
            self.steps.append(["別の接続先", *[self.rows(p) for p in sorted(other.glob("*.sqlite3"))]])
            # 倉庫にして開き直す。押した直後に閉じても、共有DB に届いている
            self.do("/api/mode", {"mode": "warehouse", "password": PASSWORD})
            self.do("/api/board/order", self.item("5", "LS"))
            self._end(self.run_)
            self.steps.append(["閉じたあと", *self.dbs(), *[self.rows(p) for p in sorted(other.glob("*.sqlite3"))]])
            self.launch()
            self.do("/api/board?line=LS")
            self.do("/api/board/ship", self.item("1", "LS"))
            self.do("/api/board/hold", self.item("5", "LS"))
            self.do("/api/board/batch-ship", {"line": "LS", "items": [self.item(n, "LS") for n in ("2", "10")]})
            self.do("/api/comments", {"line": "LS", "mgmt_no": "5", "body": "確かめます"})
            self.sent()
            self.do("/api/dropped/clear", {})
            self._end(self.run_)
            self.steps.append(["おわり", *self.dbs(), *[self.rows(p) for p in sorted(other.glob("*.sqlite3"))]])
            logs = self.log()
            self.assertEqual(logs.count(NATIVE), 0 if python else 2)
            return self.steps, sorted(set(re.sub(r"\s+\[記録 .*", "", line.split(" | ", 3)[-1]) for line in logs.splitlines() if "コメント: " in line or "一括" in line or "名乗り" in line))
        finally:
            # 食い違ったときに、共有DBを読めなかった・写し直した、の記録も見せる
            self.warned = getattr(self, "warned", []) + [line for line in self.log().splitlines(True) if "共有DB" in line and " | DEBUG " not in line]
            self._end(self.run_)

    def panel(self) -> None:
        """設定・配布設定・権限・管理者パスワードの鍵(看4b)。"""
        place, pw = str(self.place), {"password": PASSWORD}
        config, shared = self.place / "config.json", f"{place}/共有/看板マスタ.sqlite3".replace("/", os.sep)

        def kept() -> None:
            files = [config, self.place / "無い配布設定" / "設定.json", self.place / "無い配布設定" / "はじめに読む.txt"]
            self.steps.append(["ファイル", *[json.loads(self.steady(json.dumps(p.read_text(encoding="utf-8"), ensure_ascii=False))) if p.is_file() else None for p in files]])

        self.do("/api/admin/lock", {})
        for path, body in (("/api/behavior", {"values": {}}), ("/api/line", {"line": "LS"}), ("/api/log-dir", {"path": ""}), ("/api/distribution/export", {"items": ["line"]})):
            self.assertIn("error", self.do(path, body), path)                 # 鍵が閉まっている
        self.do("/api/admin/unlock", {"password": "ちがう"})
        self.assertTrue(self.do("/api/admin/unlock", pw).get("admin_unlocked"))
        for path in ("/api/settings", "/api/admin/state", "/api/shared-db-status", "/api/file-places", "/api/history-db-status", "/api/access", "/api/log-dir"):
            self.do(path)
        page = self.get("/settings")
        self.steps.append(["/settings", page[0], re.sub(re.escape(self.token), "<札>", re.sub(r"\d+ 回", "<回>", self.steady(page[2]))).splitlines()])
        out = self.place / "書き出し2"
        out.mkdir(exist_ok=True)
        for path, body in (("/api/behavior", {"values": {"import_interval_sec": "20", "export_interval_sec": 45, "auto_print": True}}), ("/api/behavior", {"values": {"import_interval_sec": "x"}}),
                           ("/api/stats/mistake-minutes", {"minutes": "7"}), ("/api/csv-dir", {"path": str(out)}), ("/api/csv-dir", {"path": str(self.place / "無い")}), ("/api/csv-dir", {"path": str(self.out)}),
                           ("/api/access-db-path", {"path": str(self.place / "共有" / "梱包資材マスタ.sqlite3")}), ("/api/access-db-path", {"path": ""}), ("/api/shared-db-path", {"path": shared}),
                           ("/api/shared-db-path", {"path": shared + "x"}), ("/api/history-db-path", {"path": str(self.place / "看板履歴2.sqlite3")}), ("/api/history-db-path", {"path": ""}), ("/api/log-dir", {"path": str(self.place / "無い")}),
                           ("/api/log-dir", {"path": str(self.logs)}), ("/api/fs/list", {"path": str(self.place / "共有")}), ("/api/mode", {"mode": "warehouse"}), ("/api/mode", {"mode": "site"}), ("/api/view-site", {"line": "LS"}),
                           ("/api/line", {"line": "LS"}), ("/api/line", {"line": "LVC"}), ("/api/sync/retry-failed", {}), ("/api/sync/discard-failed", {}), ("/api/reimport", {}),
                           ("/api/distribution/export", {"items": ["shared_db_path", "import_interval_sec", "auto_print", "log_dir", "line"]})):
            self.do(path, body)
            kept()
        self.assertTrue(self.do("/api/stats").get("empty") is not True)
        # 配布設定を読み込み直す(この端末の値を、配布設定に揃える)
        self.do("/api/behavior", {"values": {"import_interval_sec": 99, "export_interval_sec": 45, "auto_print": False}})
        self.assertTrue(self.do("/api/distribution/reapply", {}).get("ok"))
        kept()
        # 管理者パスワードを変える → 前のものでは開かない → 配布設定に入れる
        self.assertTrue(self.do("/api/admin/password", {"current_password": PASSWORD, "new_password": "atarashii", "new_password_confirm": "atarashii"}).get("ok"))
        self.do("/api/admin/lock", {})
        self.assertIn("error", self.do("/api/admin/verify", pw))
        self.assertTrue(self.do("/api/distribution/export", {"items": ["admin_password_hash", "access_db_path"], "password": "atarashii"}).get("ok"))
        kept()
        self.assertTrue(self.do("/api/admin/password", {"current_password": "atarashii", "new_password": PASSWORD, "new_password_confirm": PASSWORD}).get("ok"))
        self.do("/api/distribution/remove", {})
        # 設定ファイルが壊れた → 保存したら、よけてから書く
        text = config.read_bytes()
        config.write_text("{", encoding="utf-8")
        self.do("/api/settings")
        config.write_bytes(text)
        self.do("/api/settings")
        self.sent()

    def master(self) -> None:
        """マスタ管理・アクセス権限・表の入れ替え(看4a)。"""
        frame = self.do("/api/master")
        self.assertTrue(frame["extra"][0]["available"], frame["extra"])
        for query in ("table=看板_LVC", "table=看板_LVC&sort=管理番号&dir=desc&page=x", "table=無い", "table=アクセス権限&db=access", "table=Form状態管理"):
            self.do(f"/api/master/table?{query}")
        rows = {r["管理番号"]: r for r in json.loads(self.get("/api/master/table?table=看板_LVC")[2])["rows"]}
        pw = {"password": PASSWORD}
        cell = {"table": "看板_LVC", "row_key": rows["9"]["__行"], "key": "9", "column": "サイズ", "before": rows["9"]["サイズ"], "value": "直した : 1本", **pw}
        self.assertTrue(self.do("/api/master/update", cell).get("ok"))
        for body in (cell, {**cell, "password": "ちがう"}, {**cell, "key": "8"}, {**cell, "column": "欲", "value": "〇"}, {**cell, "table": "Form状態管理", "column": "状態"}):
            self.assertIn("error", self.do("/api/master/update", body))
        gone = {"table": "看板_LVC", "row_key": rows["11"]["__行"], "key": "11", **pw}
        self.assertTrue(self.do("/api/master/delete", gone).get("ok"))
        self.do("/api/master/delete", gone)
        self.do("/api/master/delete", {**gone, "row_key": rows["6"]["__行"], "key": "6"})
        rule = {"table": "アクセス権限", "db": "access", **pw}
        self.assertTrue(self.do("/api/master/insert", {**rule, "values": {"管理番号": "1", "PC名": "PC-1", "権限": "mode:field", "有効": "1"}}).get("ok"))
        self.assertTrue(self.do("/api/master/insert", {**rule, "values": {"管理番号": "2", "PC名": "PC-1", "権限": "mode:material", "有効": "1"}}).get("ok"))
        self.do("/api/master/insert", {**rule, "values": {"管理番号": "3", "権限": "mode:field"}})
        self.do("/api/access")
        # 表の入れ替え。Access の代わりに、変換した .sqlite3 と、本物の .accdb
        source = self.place / "元.sqlite3"
        conn = sqlite3.connect(source)
        conn.execute('CREATE TABLE "看板_LVC" ("管理番号" INTEGER, "資材" TEXT, "サイズ" TEXT)')
        conn.executemany('INSERT INTO "看板_LVC" VALUES (?,?,?)', [(i, f"新しい資材{i}", f"{i} : 3本") for i in (*range(1, 11), 12, 30)])
        conn.commit()
        conn.close()
        os.utime(source, (self.now.timestamp() - 100,) * 2)
        accdb = Path(__file__).resolve().parent.parent / "src-tauri" / "biz" / "tests" / "data" / "sample.accdb"
        conn = sqlite3.connect(self.place / "共有" / "看板マスタ.sqlite3")
        conn.execute('CREATE TABLE "休み管理" ("ID" INTEGER, "日付" TEXT, "区分" TEXT, "元からある列" TEXT)')
        conn.commit()
        conn.close()
        for path, tables in ((source, ["看板_LVC"]), (accdb, ["休み管理"])):
            plan = self.do("/api/table-refresh/plan", {"path": str(path), **pw})["plan"]
            self.assertTrue(plan["ok"], plan)
            facts = {"source": str(path), "size": plan["source_facts"]["size"], "modified": plan["source_facts"]["modified"]}
            run = {"path": str(path), "tables": tables, "plan": facts, **pw}
            self.assertEqual(self.do("/api/table-refresh/run", {**run, "plan": {**facts, "size": 1}})["error"]["code"], "plan_mismatch")
            done = self.do("/api/table-refresh/run", run)
            self.assertTrue(done.get("ok"), done)
        self.do("/api/table-refresh/run", {"path": str(source), "tables": ["無い表"], **pw})
        self.sent()

    @_exe.beside
    def test_盤と共有DBも_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.desk("p", True), self.desk("r", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=str(want[:2])[:200]):
                self.assertEqual([], list(differences(want, got)), "".join(self.warned))
        self.assertEqual(by_python[1], by_rust[1])

    # ---------------------------------------------------------------- 看5: 画面の道
    def plain(self, text: str) -> str:
        """実行のたびに変わる値(時刻・番号・合言葉・宛先)を、決まった字に替える。"""
        text = self.steady(text).replace(self.token, "<合言葉>").replace(self.url, "<宛先>").replace(self.url.split("//")[1], "<宛先>")
        text = re.sub(r"\b[REWI]-\d{4}-\d{6}-[0-9a-f]{4}", "<番号>", text)
        text = re.sub(r'("pid": ?)\d+', r"\g<1>0", text)
        text = re.sub(r'("held_sec": ?)[\d.]+', r"\g<1>0", text)
        text = re.sub(r"[\d.]+ 秒", "<秒> 秒", text)
        text = re.sub(r"\d+ 回$", "<回>", text, flags=re.M)
        text = re.sub(r"(<いま>)\.\d{3}", r"\1", text)
        text = re.sub(r"(127\.0\.0\.1|localhost):\d+", r"\1:<口>", text)
        text = re.sub(r"_\d{8}_\d{6}", "_<時刻>", text)
        text = re.sub(r"(exe_)?shared_[0-9a-f_.]+\.sqlite3", "shared_<印>.sqlite3", text)
        return re.sub(r'("ms": ?)\d+', r"\g<1>0", text)

    def screens(self, name: str, python: bool) -> tuple:
        self.open(name, python)
        out: list = []
        try:
            def do(method: str, path: str, body=None, raw=None, **headers) -> None:
                head = {"X-Tool-Token": self.token, "X-Screen": "gamen-1", "Content-Type": "application/json", **headers}
                status, got, data = _exe.http(self.url + quote(path, safe="/?&=%+"), method=method, headers={k.replace("_", "-"): v for k, v in head.items() if v is not None},
                                              body=raw if raw is not None else None if body is None else json.dumps(body).encode())
                seen = {k: got.get(k) and self.plain(got[k]) for k in (*KEPT, "location", "content-security-policy", "x-record-ref", "allow")}
                seen["allow"] = sorted((seen["allow"] or "").split(", "))        # Python は並びが毎回違う
                out.append([method, self.plain(path), body and self.plain(json.dumps(body, ensure_ascii=False)), headers, status, seen, self.plain(data.decode("utf-8"))])

            quiet = {"X_Tool_Token": None}
            for path in ("/board", "/settings", "/?t=x", "/", "/nope", "/api/nope", "/board/", "/api/ui-memory", "/api/health", "/static/js/nope.js", "/static/js/api.js", "/static/js/api.js?v=x",
                         "/report/site?line=LVC", "/report/x?line=LVC", "/report/site", "/api/trace/item", "/api/stats/csv?kind=x", "/api/board/order", "/api/access", "/api/log-dir", "/api/settings",
                         "/api/admin/state", "/api/table-refresh/upload", "/api/inner/ask"):
                do("GET", path)
            for path in ("/board", "/api/board", "/report/site?line=LVC", f"/report/site?line=LVC&t={self.token}", "/api/board?t=x", "/api/health", "/api/ui-memory", "/static/css/base.css", "/api/alive"):
                do("GET", path, **quiet)
            for path in ("/api/board", "/board", "/report/site?line=LVC"):
                do("GET", path, Sec_Fetch_Site="cross-site")
                do("GET", path, Host="example.com")
            do("HEAD", "/board")
            do("HEAD", "/api/board")
            do("OPTIONS", "/api/board")
            for path in ("/board", "/api/board", "/nope", "/api/nope", "/settings"):
                do("POST", path, {})
            do("PUT", "/api/board/order", {})
            do("DELETE", "/api/ui-memory")
            # 画面の覚え
            for body in ({"set": {"kanban.comments.draft/LVC/1": "かきかけ <b>", "save_out.folder": "/x", "kanban.theme_choice": "dark"}}, {"set": {"ちがう": "x"}}, {"set": 5}, [],
                         {"set": {}, "remove": ["save_out.folder"]}):
                do("POST", "/api/ui-memory", body)
            do("POST", "/api/ui-memory", raw=b"{")
            do("GET", "/board")
            # 画面の持ち主
            alive = "/api/alive?screen="
            do("POST", "/api/board/acknowledge", {"line": "LVC"}, X_Screen=None)                    # 持ち主が居ないので通る
            for path in (alive + "gamen-1", alive + "gamen-2", alive + "gamen-2&hidden=1", alive + "gamen-1&hidden=1", alive + "gamen-2", alive + "gamen-1&take=1", "/api/alive", alive + "gamen-2&leaving=1",
                         alive + "gamen-3&replaces=gamen-1", alive + "gamen-4&reloads=gamen-1", alive + "gamen-3&take=1"):
                do("POST", path)
            do("POST", "/api/board/order", {**self.item("1")}, X_Screen="betsu")
            do("POST", "/api/board/order", {}, X_Screen=None)
            do("POST", "/api/board/order", {**self.item("1")}, X_Screen="gamen-9", X_Screen_Prior="gamen-3")
            do("POST", "/api/mode", {"mode": "x"}, X_Screen="betsu")
            do("POST", alive + "gamen-1&take=1")
            # 断られた操作・本文の形
            for path, body in (("/api/board/order", {}), ("/api/board/order", []), ("/api/board/ship", {"line": "LVC", "mgmt_no": "1"}), ("/api/comments", {"line": "x"}), ("/api/line", {"line": "LS", "password": "ちがう"}),
                               ("/api/behavior", {"values": {"import_interval_sec": "x"}, "password": PASSWORD}), ("/api/admin/lock", {}), ("/api/trace", {})):
                do("POST", path, body)
            do("POST", "/api/board/order", raw=b"{")
            do("POST", "/api/board/order", raw="字".encode("cp932"))
            # 画面の不具合・記録
            fault = {"message": "こわれた <b>\n2行目", "source": "a.js", "line": 3, "col": 7, "page": "/board", "stack": "Error\n  at x", "type": "TypeError", "action": "押した"}
            for body in (fault, {**fault, "message": "あ" * 1200, "stack": "", "line": "x" * 20}, {}, []):
                do("POST", "/api/client-log", body)
            do("GET", "/api/log-dir")
            # 直接書く
            here = str(self.place)
            for path, body in (("", {"name": "a.csv", "text": "あ,い", "folder": here}), ("", {"name": "a.csv", "text": "\ufeffう", "folder": here}), ("", {"name": "a.exe", "text": "x", "folder": here}),
                               ("", {"name": "a.csv", "folder": here}), ("", {"name": "a.csv", "text": "x", "folder": here + "/無い"}), ("", {"name": "b.csv", "text": "x"}),
                               ("/folders", {"path": here + "/共有"}), ("/folders", {}), ("/open", {"path": "x"})):
                do("POST", "/api/save-out" + path, body)
            out.append([p.read_bytes() for p in (self.place / "a.csv", self.place / "a (2).csv", self.out / "b.csv")])
            # 落としたファイル
            data = (self.place / "共有" / "看板マスタ.sqlite3").read_bytes()
            key = {"X_Admin_Password": quote(PASSWORD), "Content_Type": "application/octet-stream"}
            up = "/api/table-refresh/upload"
            do("POST", f"{up}?name=元.sqlite3&size={len(data)}", raw=data, Content_Type="application/octet-stream", X_Admin_Password="x")
            for query in (f"name=元.sqlite3&size={len(data)}", f"name=元.sqlite3&size={len(data) + 1}", "name=元.txt&size=3", "size=3", "name=C:\\x\\元.db"):
                do("POST", f"{up}?{query}", raw=data if "元" in query else b"abc", **key)
            form = b"--k\r\nContent-Disposition: form-data; name=\"password\"\r\n\r\n" + PASSWORD.encode() + b"\r\n--k\r\nContent-Disposition: form-data; name=\"file\"; filename=\"form.sqlite3\"\r\n\r\n" + data + b"\r\n--k--\r\n"
            do("POST", up, raw=form, Content_Type="multipart/form-data; boundary=k")
            out.append(sorted(p.name for p in self.place.rglob("中身を入れ替える/*")))
            # 終わり方の返事(止めない)
            for body in ({"check": True}, {"check": True, "force": True}, {"check": True, "force": "x"}):
                do("POST", "/api/shutdown", body)
            do("POST", "/api/shutdown", {"check": True}, X_Tool_Token="x")
            # 壊れた設定・読めない設定
            config = self.place / "config.json"
            kept = config.read_bytes()
            config.write_text("{こわれた", encoding="utf-8")
            do("GET", "/settings")
            do("POST", "/api/behavior", {"values": {"import_interval_sec": 50}})
            config.write_bytes(kept)
            # 読めない(掴まれている・権限が無い)のと同じことを、フォルダで作る
            config.unlink()
            config.mkdir()
            for method, path in (("GET", "/settings"), ("GET", "/api/settings"), ("GET", "/board"), ("GET", "/api/log-dir")):
                do(method, path)
            do("POST", "/api/behavior", {"values": {"import_interval_sec": 50}, "password": PASSWORD})
            do("POST", "/api/csv-dir", {"path": "", "password": PASSWORD})
            config.rmdir()
            config.write_bytes(kept)
            # 置き場所を変える → そこにも書く
            moved = self.place / "記録2"
            moved.mkdir()
            do("POST", "/api/log-dir", {"path": str(moved), "password": PASSWORD})
            do("GET", "/api/log-dir")
            do("POST", "/api/log-dir", {"path": str(self.logs), "password": PASSWORD})
            self.assertTrue(list(moved.glob("kanban/LVC/kanban_DebugLog_*.txt")) and list(moved.glob("kanban/記録/*/kanban_記録_PC-1_*.jsonl")), "新しい場所へ書かない")
            out.append(self.records())
            lines = [re.sub(r"  \[記録 .*", "", self.plain(line.split(" | ", 1)[-1])) for line in self.log().splitlines() if " | " in line]
            return out, [line for line in lines if re.search(r"拒否|画面|断りました|持ち主|ファイルを受け取り|書き出し|記録の置き場所|前のログ|ログの置き場所|パスワード|帳票", line)]
        finally:
            self._end(self.run_)

    def records(self) -> list:
        """残した記録。書いた行番号(Python だけ)と、糸の名前は比べない。"""
        rows = []
        for path in sorted(self.place.rglob("kanban_記録_PC-1_*.jsonl")):
            for line in path.read_text(encoding="utf-8").splitlines():
                row = json.loads(line)
                if row["what"].startswith("見本") or row["kind"] in ("startup", "error"):
                    continue
                if row["kind"] == "warning":
                    row["where"] = row["where"].split(" (")[0]
                    self.assertIn("thread", row["extra"])
                    row["extra"].pop("thread")
                    row.pop("exception", None)
                row["state"] = sorted(set(row.get("state", {})) - {"最後の取り込み", "最後の書き戻し"})        # 裏の仕事が、もう1度回ったかで変わる
                rows.append([json.loads(self.plain(json.dumps(row, ensure_ascii=False))), list(row)])
        return rows

    @_exe.beside
    def test_画面の道がPythonと1字も違わない(self) -> None:
        (by_python, said), (by_rust, told) = self.screens("hp", True), self.screens("hr", False)
        self.assertEqual(len(by_python), len(by_rust))
        for want, got in zip(by_python, by_rust):
            with self.subTest(what=str(want[:4])[:200]):
                if len(want) == 7 and isinstance(want[-1], str):
                    self.assertEqual(want[:-1], got[:-1])
                    self.assertEqual(want[-1].splitlines(), got[-1].splitlines())
                elif want and isinstance(want[0], list):
                    self.assertEqual([w[0]["what"] for w in want], [g[0]["what"] for g in got])
                    for w, g in zip(want, got):
                        self.assertEqual(w, g)
                else:
                    self.assertEqual(want, got)
        # 開ききる前の画面が出るかは、速さしだい
        said, told = ([x for x in lines if "画面 GET / → " not in x] for lines in (said, told))
        self.assertEqual([x for x in said if x not in told], [x for x in told if x not in said], "ログ")
        self.assertEqual(sorted(said), sorted(told), "ログ")        # 置き場所ごとに別のファイル

    def viewed(self, name: str, python: bool, mode: str, site: str) -> list:
        """倉庫・倉庫参照・現場の併用で開いたときの画面と、できること。"""
        self.open(name, python)
        try:
            self.again(mode)
            self.launch()
            out = []
            if site:
                out.append(self.get("/api/view-site", "POST", {"line": site, "password": PASSWORD}))
            for path in ("/board", "/board?line=LS", "/settings", "/api/health", "/api/report/available?line=LVC", "/api/report/available", "/report/site?line=LVC", "/report/site?line=LS", "/report/warehouse?line=LS"):
                out.append([path, *self.get(path)])
            out.append(self.get("/api/board/order", "POST", self.item("1")))
            out.append(self.get("/api/board/ship", "POST", self.item("2")))
            return [[self.plain(x) if isinstance(x, str) else x for x in row] for row in out]
        finally:
            self._end(self.run_)

    def again(self, mode: str) -> None:
        """モードを変えて、終える。"""
        for no, right in (("1", "mode:field"), ("2", "mode:material")):
            rule = {"table": "アクセス権限", "db": "access", "password": PASSWORD, "values": {"管理番号": no, "PC名": "PC-1", "権限": right, "有効": "1"}}
            self.assertTrue(json.loads(self.get("/api/master/insert", "POST", rule)[2]).get("ok"))
        found = json.loads(self.get("/api/mode", "POST", {"mode": mode, "password": PASSWORD})[2])
        self.assertTrue(found.get("ok"), found)
        self._end(self.run_)

    @_exe.beside
    def test_モードごとの画面も同じ(self) -> None:
        for mode, site in (("warehouse", ""), ("view", ""), ("view", "LVC")):
            by_python, by_rust = self.viewed(f"p{mode}{site}", True, mode, site), self.viewed(f"r{mode}{site}", False, mode, site)
            for want, got in zip(by_python, by_rust):
                with self.subTest(mode=mode, site=site, what=str(want[0])):
                    self.assertEqual(*(str(w).splitlines() if isinstance(w, str) else [x.splitlines() if isinstance(x, str) else x for x in w] for w in (want, got)))

    def started(self, name: str, python: bool) -> list:
        """開いたときに残すもの(記録・ログ)。配った設定を受け取り、権限の無いモードを開き直し、表のラインに合わせる。"""
        self.open(name, python)
        try:
            self.again("warehouse")
            shutil.rmtree(self.logs / "kanban")
            dist = self.place / "無い配布設定"
            dist.mkdir(parents=True)
            (dist / "設定.json").write_text(json.dumps({"format": 1, "settings": {"import_interval_sec": 77, "line": "LS"}}, ensure_ascii=False), encoding="utf-8")
            conn = sqlite3.connect(self.place / "共有" / "梱包資材マスタ.sqlite3")
            conn.execute("UPDATE \"アクセス権限\" SET \"権限\" = 'LS' WHERE \"管理番号\" = '2'")
            conn.commit()
            conn.close()
            self.launch()
            rows = [json.loads(line) for p in self.logs.rglob("kanban_記録_PC-1_*.jsonl") for line in p.read_text(encoding="utf-8").splitlines()]
            lines = [re.sub(r"  \[記録 .*", "", self.plain(line.split(" | ", 1)[-1])) for line in self.log().splitlines() if " | " in line]
            page = self.get("/board")[2]
            return [json.loads(self.plain(json.dumps([r for r in rows if r["kind"] == "startup"], ensure_ascii=False))), sorted(set(lines)), re.findall(r'id="startup-notice".*?</div>', page, re.S)]
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_開いたときの記録も同じ(self) -> None:
        (want, said, notice), (got, told, shown) = self.started("bp", True), self.started("br", False)
        self.assertTrue(notice)
        self.assertEqual(notice, shown)
        self.assertEqual(len(want), len(got))
        for w, g in zip(want, got):
            extra = (w["extra"], g["extra"])
            self.assertEqual(list(extra[0]), list(extra[1]))
            for key in ("Python", "画面"):
                for e in extra:
                    e.pop(key, None)
            self.assertEqual(w, g)
        mine = {line for line in told if "動かし方" in line}
        theirs = {line for line in said if re.search(r"Python|Flask|組み立て|錠|アプリ生成|create_app|版を|ポート", line)}
        # 開ききる前の画面が出るかは、どちらも速さしだい
        early = {line for line in (*said, *told) if "画面 GET / → 200" in line}
        theirs, mine = theirs | early, mine | early
        self.assertEqual([x for x in said if x not in told and x not in theirs], [x for x in told if x not in said and x not in mine])

    def test_Pythonを起こさない(self) -> None:
        """Python が動かない PC でも、看板は動く。終えたら後始末をする。"""
        self.env["KANBAN_PYTHON"] = str(self.dir / "無い-python")
        self.open("alone", False)
        self.assertEqual(self.get("/api/inner/reply", "POST", {})[0], 404)
        code, text = self.call("--stop")
        self.assertEqual(code, 0, text)
        self._end(self.run_)
        self.assertIn("終了しました: mode=site(デスクトップ版)", self.log())
        self.assertNotIn("Traceback", self.log())

    def test_起こし直すと受け持ち直す(self) -> None:
        self.open("again", False)
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        try:
            for turn, tools in enumerate((["kanban"], [])):                  # 前の版で「Python の処理に戻す」にしてあっても、exe が動かす
                portal.write_text(json.dumps({"python_tools": tools}), encoding="utf-8")
                self.assertEqual(self.get("/__alltools__/restart", "POST")[0], 200)
                self.waited(lambda: self.log().count("デバッグログ開始") >= turn + 2 and json.loads(_exe.http(self.url + "/api/health")[2]).get("ready"), "起き直さない")
                self.assertEqual(self.log().count(NATIVE), turn + 2)
                self.token = self.waited(self.token_of, "画面が出ない")
                self.assertEqual(self.get("/api/board/order", "POST", self.item("1"))[0], 200)
                self.sent()
        finally:
            self._end(self.run_)

    @_exe.with_old
    def test_ブラウザ版と同時に動かない(self) -> None:
        """ブラウザ版の印(モードごと)と、デスクトップ版の錠。残っていた印は片付ける。"""
        tool = _exe.OLD_ROOT / "tools" / "kanban"
        local = self.dir / "r" / "KanbanSystem"
        code = ("import http.server, json, os, sys, launch_guard as g\n"
                "class H(http.server.BaseHTTPRequestHandler):\n"
                "    def log_message(self, *a): pass\n"
                "    def do_GET(self):\n"
                "        body = json.dumps({'app_id': g.app_config.app_id(), 'mode': 'warehouse'}).encode()\n"
                "        self.send_response(200); self.send_header('Content-Length', str(len(body))); self.end_headers(); self.wfile.write(body)\n"
                "s = http.server.ThreadingHTTPServer(('127.0.0.1', 0), H)\n"
                "g.write_lock(g.LockInfo(g.app_config.app_id(), 'warehouse', os.getpid(), s.server_port, '', g.time.time(), process_started=g.my_started()))\n"
                "print('ok', flush=True)\n"
                "import threading; threading.Thread(target=s.serve_forever, daemon=True).start(); sys.stdin.read()\n")
        env = {**self.env, "KANBAN_LOCAL_DIR": str(local)}
        keep = subprocess.Popen([sys.executable, "-c", code], cwd=tool, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
        try:
            self.assertEqual(keep.stdout.readline().strip(), "ok")
            self.limit = 8
            with self.assertRaises(AssertionError) as found:
                self.open("r", False)
            self.assertIn("ブラウザ版が動いています", str(found.exception))
        finally:
            self.limit = 60
            keep.communicate("")
            self._end(self.run_)
        # ブラウザ版が片付けずに終わった印は、邪魔をしない
        self.assertTrue((local / "runtime" / "warehouse.lock").is_file())
        self.launch()
        try:
            self.assertFalse((local / "runtime" / "warehouse.lock").exists(), "残っていた印を片付けない")
            said = subprocess.run([sys.executable, "-c", "import launch_guard as g; print(g.desktop_running())"], cwd=tool, capture_output=True, text=True, env=env).stdout
            self.assertEqual(said.strip(), "True", "ブラウザ版から見えない")
        finally:
            self._end(self.run_)


if __name__ == "__main__":
    unittest.main()
