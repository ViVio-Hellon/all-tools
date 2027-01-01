"""看板(台帳の 看2・看3)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    看板集計・CSV・記録の検索・帳票 → 応答の本文と見出し、保存した CSV の中身が同じ
    盤の操作・コメント・更新・接続先の変更・終了と開き直し → 応答の本文・手元DB・共有DB の中身が同じ
    Python の処理に戻す設定 → exe に頼まない
"""
from __future__ import annotations

import json
import os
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
TAKEN = "看板集計・記録の検索・帳票は exe(Rust)が計算します"
OWNED = "看板の操作・取り込み・書き戻し・状態管理は exe(Rust)が受け持ちます"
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
            self.assertEqual(OWNED in self.log(), not python, self.log()[-2000:])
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
            self.assertEqual(logs.count(OWNED), 0 if python else 2)
            self.assertNotIn("Python が受け持ちます", logs)
            return self.steps, sorted(set(re.sub(r"\s+\[記録 .*", "", line.split(" | ", 3)[-1]) for line in logs.splitlines() if "コメント: " in line or "一括" in line or "名乗り" in line))
        finally:
            # 食い違ったときに、共有DBを読めなかった・写し直した、の記録も見せる
            self.warned = getattr(self, "warned", []) + [line for line in self.log().splitlines(True) if "共有DB" in line][-20:]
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
        accdb = Path(__file__).resolve().parent.parent / "tools" / "calendar" / "tests" / "data" / "sample.accdb"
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

    def test_盤と共有DBも_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.desk("p", True), self.desk("r", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=str(want[:2])[:200]):
                self.assertEqual([], list(differences(want, got)), "".join(self.warned))
        self.assertEqual(by_python[1], by_rust[1])


if __name__ == "__main__":
    unittest.main()
