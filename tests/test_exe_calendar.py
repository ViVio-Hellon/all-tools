"""カレンダー(台帳の 暦1〜暦4)を、本物の exe で Rust と Python の両方に動かさせて比べる

    画面     カレンダー・履歴・設定の HTML・見出し・断り方・覚え・画面の錠・終わり方の返事が1字も違わない
    印刷     同じ手元DB・設定・カレンダーマスタ → 応答の本文と見出しが同じ(出力日時だけ、そろえてから比べる)
    同じ操作 登録・削除・同期・取り込み・設定・履歴 → 応答・手元DB・共有・ログの操作の行が同じ
    設定     参照パス・ライン・パスワード・ログフォルダ・配布設定・マスタ管理 → 応答・設定ファイル・共有・配布設定が同じ
    起動     配布設定・予約・アクセス権限を、開いたときに受け取る
    終わり方 共有が見えないまま終わる → 残した数を覚え、次に開いたときに送る
"""
from __future__ import annotations

import json
import re
import sqlite3
import subprocess
import sys
import time
import unittest
from datetime import datetime, timedelta
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
LINES = ("コイル", "LVC", "HVC", "作業長")
#: 試験だけの管理者パスワード(環境変数で決める)
WORD = "shiken-no-aikotoba"
KEPT = ("content-type", "cache-control", "referrer-policy", "x-content-type-options")


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class CalendarTests(_exe.ExeCase):
    maxDiff = 3000
    reserve = False
    limit = 60

    def open(self, name: str, python: bool, line: str) -> None:
        """手元の領域と共有(写し)を分けて、1台を起こす。"""
        self.place = self.dir / name
        share = self.place / "共有"
        share.mkdir(parents=True)
        self.shared(share)
        if self.reserve:
            conn = sqlite3.connect(share / "連絡帳.sqlite3")
            names = ("端末キー", "PC名", "ログインID", "ライン", "次のライン", "版", "最終更新", "予約日時", "予約者")
            conn.execute(f'CREATE TABLE "端末設定" ({", ".join(chr(34) + n + chr(34) + " TEXT NOT NULL DEFAULT " + chr(39) * 2 for n in names)})')
            conn.execute('INSERT INTO "端末設定" ("端末キー","PC名","次のライン") VALUES (\'PC-1\',\'PC-1\',\'LVC\')')
            conn.commit()
            conn.close()
        self.data = self.place / "LineCalendar" / "data"
        self.data.mkdir(parents=True, exist_ok=True)
        (self.data / "settings.json").write_text(json.dumps(
            {"PCライン": line, "保存用DBフォルダ": str(share), "マスタDBフォルダ": f' "{share}" '}, ensure_ascii=False), encoding="utf-8")
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.parent.mkdir(parents=True)
        portal.write_text(json.dumps({"python_tools": ["calendar"] if python else []}), encoding="utf-8")
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal),
                        ALLTOOLS_DISTRIBUTION_DIR=str(self.place / "まとめた配布設定"), LOCALAPPDATA=str(self.place),
                        XDG_DATA_HOME=str(self.place), CALENDAR_DISTRIBUTION_DIR=str(self.place / "配布設定"),
                        CALENDAR_PC_NAME="PC-1", CALENDAR_LOGIN_ID="user1", CALENDAR_ADMIN_PASSWORD=WORD)
        self.run_ = self.start()
        portal_url = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        page = _exe.http(portal_url + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        opened = _exe.http(f"{portal_url}/api/tools/calendar/open", method="POST", headers=mine, body=b"{}")[2]
        self.url = json.loads(opened)["url"].rstrip("/")
        self.token = self.waited(self.token_of, "カレンダーの画面が出ない")
        self.waited(self.imported, "取り込みが終わらない")
        # 行が入ってから「受け取った時刻」を覚えるまでに、わずかな間がある。そこで操作を始めると「同期済み」の言い方が変わる
        self.waited(lambda: (lambda s: not s["busy"] and s["last_received_at"])(json.loads(self.ask("GET", "/api/sync")[5])), "始めの同期が終わらない")
        self.waited(lambda: json.loads(_exe.http(self.url + "/api/health")[2])["ready"], "準備が終わらない")
        self.assertEqual("動かし方: 日報複合ツールの exe の中(Rust)" in self.log(), not python)

    def shared(self, share: Path) -> None:
        """共有の作り物。休み・連絡は、画面と同じ表の形で置く。"""
        conn = sqlite3.connect(share / "連絡帳.sqlite3")
        conn.execute('CREATE TABLE "休み管理" ("ID" INTEGER PRIMARY KEY, "日付" TEXT, "区分" TEXT, "登録内容" TEXT, "識別コード" TEXT,'
                     ' "直" TEXT, "残業者" TEXT, "早出者" TEXT, "班" TEXT, "ライン" TEXT, "記入班" TEXT, "登録日時" TEXT)')
        conn.execute('CREATE TABLE "削除履歴" ("ID" INTEGER PRIMARY KEY, "削除日時" TEXT, "削除実行者" TEXT, "対象日付" TEXT, "区分" TEXT,'
                     ' "登録内容" TEXT, "識別コード" TEXT, "班" TEXT, "ライン" TEXT)')
        for i in range(60):
            rest = i % 3 > 0
            conn.execute('INSERT INTO "休み管理" VALUES (NULL,?,?,?,?,?,?,?,?,?,?,?)', (
                f"2026/05/{i % 31 + 1:02d}", "休み" if rest else "その他", f"見本{i:02d} <&'\">", f"9{i:03d}" if rest else "-", "", "", "",
                "ABCD"[i % 4], LINES[i % 4], "" if rest or i % 2 else "B", ""))
        conn.commit()
        conn.close()
        conn = sqlite3.connect(share / "梱包資材マスタ.sqlite3")
        conn.execute('CREATE TABLE "班員名簿" ("管理番号" TEXT, "苗字" TEXT, "班" TEXT, "名前" TEXT, "読み" TEXT, "担当ライン" TEXT)')
        conn.execute("INSERT INTO \"班員名簿\" VALUES ('9001','見本','A','見本 一','みほん','LVC')")
        conn.commit()
        conn.close()

    def waited(self, look, why: str):
        end = time.monotonic() + self.limit
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}\n{_exe.http(self.url + '/')[2].decode('utf-8', 'replace')[-3000:]}")

    def token_of(self):
        text = _exe.http(self.url + "/calendar")[2].decode("utf-8")
        found = re.search(r'token["\']?\s*[:=]\s*["\']([^"\']{20,})["\']', text)
        return found and found.group(1)

    def imported(self) -> bool:
        path = self.data / "calendar.db"
        if not path.exists():
            return False
        conn = sqlite3.connect(path)
        try:
            return conn.execute('SELECT count(*) FROM "休み管理"').fetchone()[0] == 60
        except sqlite3.Error:
            return False
        finally:
            conn.close()

    def log(self) -> str:
        return "".join(p.read_text(encoding="utf-8", errors="replace") for p in self.place.rglob("LineCalendar/logs/**/*.log"))

    def pages(self) -> list:
        out = []
        for query in ("year=2026&month=5", "year=2026&month=4", "year=2019&month=10", "year=2100&month=13", "year=1&month=1", "year=+2026&month=٥",
                      "year=2026&month=", "year=x", "month=5&year=2026&year=2030"):
            for given in (self.token, "ちがう".encode().hex()):
                status, head, body = _exe.http(f"{self.url}/print?{quote(query)}&t={given}")
                text = re.sub(r"出力日時: \d{4}/\d\d/\d\d \d\d:\d\d:\d\d", "出力日時: <時刻>", body.decode("utf-8"))
                out.append((query, given == self.token, status, {k: head.get(k) for k in KEPT}, text))
        return out

    def one(self, name: str, python: bool, line: str) -> tuple:
        self.open(name, python, line)
        try:
            # カレンダーマスタは、画面を開いたときに出来る。1か所だけ決まりを変えて、そのとおりに出るかも見る
            master = self.place / "共有" / "カレンダーマスタ.sqlite3"
            _exe.http(self.url + "/api/calendar?year=2026&month=5", headers={"X-Tool-Token": self.token})
            self.waited(master.exists, "カレンダーマスタが出来ない")
            before = self.pages()
            conn = sqlite3.connect(master)
            conn.execute("INSERT INTO \"閲覧権限\" (\"PC名\",\"休みを見るライン\",\"連絡を見るライン\") VALUES ('pc-1','HVC','全部')")
            conn.commit()
            conn.close()
            time.sleep(6)                                            # 決まりは5秒ごとに見直す
            return before, self.pages(), self.log().count("印刷用ページを返しました")
        finally:
            self._end(self.run_)

    # ---- 同じ操作 ----------------------------------------------------
    def ask(self, method: str, path: str, body=None, **headers) -> list:
        head = {"X-Tool-Token": self.token, "X-Screen-Id": "gamen-1", "Content-Type": "application/json", **headers}
        status, got, data = _exe.http(self.url + quote(path), method=method, headers=head,
                                      body=None if body is None else json.dumps(body).encode())
        text = data.decode("utf-8")
        if path in ("/api/rest", "/api/comment", "/api/delete") and status == 200:
            # 書いた直後の同期の様子は、裏の同期がどこまで進んだかで変わる
            text = json.dumps({**json.loads(text), "sync": None})
        return [method, path, body and self.steady(json.dumps(body, ensure_ascii=False)), status, {k: got.get(k) for k in KEPT}, self.steady(text)]

    def steady(self, value):
        """実行のたびに変わる値(いまの時刻・送信ID・置き場所・記録番号)を、決まった字に替える。"""
        if not isinstance(value, str):
            return value
        # 例外の文の中の道(repr)を JSON に入れると、「\」がもう1回重なる
        once = json.dumps(str(self.place))[1:-1]
        for shown in (json.dumps(once)[1:-1], once, str(self.place)):
            value = value.replace(shown, "<場所>")
        value = re.sub(r"\b[0-9a-f]{32}\b", "<送信ID>", value)
        value = re.sub(r"pbkdf2\$[^\"\s]+", "<撹拌した値>", value)

        def when(m):
            at = datetime.fromisoformat(m[0].replace("/", "-"))
            return "<いま>" if abs(datetime.now() - at) < timedelta(hours=1) else m[0]
        return re.sub(r"\d{4}([/-])\d\d\1\d\d \d\d:\d\d(:\d\d)?", when, value)

    def idle(self) -> None:
        """裏の同期が送り終えて、受け取り終えるまで待つ。"""
        self.waited(lambda: (lambda s: not s["busy"] and s["pending"] == 0)(json.loads(self.ask("GET", "/api/sync")[5])), "同期が終わらない")

    def tables(self, path: Path) -> dict:
        conn = sqlite3.connect(path)
        try:
            out = {}
            for name, sql in conn.execute("SELECT name, sql FROM sqlite_master WHERE type IN ('table','index','view') AND sql IS NOT NULL ORDER BY name").fetchall():
                out[name] = [sql]
                if sql.upper().startswith("CREATE TABLE") and name != "sqlite_sequence":
                    out[name] += [[self.steady(v) for v in row] for row in conn.execute(f'SELECT * FROM "{name}" ORDER BY 1, 2')]
            return out
        finally:
            conn.close()

    def operate(self, name: str, python: bool) -> tuple:
        self.open(name, python, "作業長")
        try:
            share, out = self.place / "共有", []
            do = lambda *a, **k: out.append(self.ask(*a, **k))                                     # noqa: E731
            self.ask("POST", "/api/screen/claim", {"screen_id": "gamen-1", "force": True})
            # 裏の同期と競わないように、決めた所でだけ同期する
            do("POST", "/api/settings/auto-sync", {"enabled": False, "interval": 3600})
            self.idle()
            day, person = "2026/05/20", {"date": "2026/05/20", "code": "9001", "shift": "2"}
            see = ("/api/calendar?year=2026&month=5", "/api/calendar?year=x", "/api/calendar", f"/api/day/{day}", "/api/day/x", "/api/workers", "/api/comment-targets",
                   "/api/history", "/api/history?year=2026&month=5", "/api/history?month=13", "/api/history?year=y", f"/api/history/day/{day}", "/api/history/day/1999/01/01",
                   "/api/settings")
            for path in see:
                do("GET", path)
            do("GET", "/api/calendar", **{"X-Tool-Token": "wrong"})
            do("POST", "/api/rest", person, **{"X-Screen-Id": "betsu"})
            do("POST", "/api/rest", person, Origin="http://example.com")
            for what, body in (("rest", person), ("rest", person), ("rest", {}), ("rest", {**person, "code": "?"}),
                               ("comment", {"date": day, "line": "LVC", "group": "A", "text": "れんらく\n2行目", "submit_id": "s1"}),
                               ("comment", {"date": day, "line": "LVC", "group": "A", "text": "れんらく\n2行目", "submit_id": "s1"}),
                               ("comment", {"date": day, "line": "LVC", "group": "A", "text": ""}), ("delete", {"date": day, "ids": [20]}),
                               ("delete", {"date": day, "ids": [20]}), ("delete", {"date": day, "ids": ["a"]})):
                do("POST", f"/api/{what}", body)
                self.idle()
            for path in see:
                do("GET", path)
            do("POST", "/api/sync/now", {})
            do("GET", "/api/sync")
            # ほかの PC が先に入れた休み → 送らずに知らせる
            conn = sqlite3.connect(share / "連絡帳.sqlite3")
            conn.execute("INSERT INTO \"休み管理\" (\"日付\",\"区分\",\"登録内容\",\"識別コード\",\"直\",\"班\",\"ライン\") VALUES ('2026/05/21','休み','見本 一','9001','1','A','LVC')")
            conn.commit()
            conn.close()
            do("POST", "/api/rest", {**person, "date": "2026/05/21"})
            self.idle()
            do("GET", "/api/sync")
            do("POST", "/api/sync/skipped/ack", {})
            do("POST", "/api/sync/now", {})
            do("GET", "/api/day/2026/05/21")
            # 取り込み・設定
            do("POST", "/api/import", {"target": "all"})
            do("POST", "/api/import", {"target": "master"})
            (self.place / "名簿.csv").write_text("管理番号,名前,班,担当ライン\n9002,見本 二,B,HVC\n", encoding="cp932")
            do("POST", "/api/import/csv", {"path": str(self.place / "名簿.csv")})
            do("GET", "/api/workers")
            # 共有が見えないとき
            away = self.place / "away"
            share.rename(away)
            do("POST", "/api/comment", {"date": day, "line": "HVC", "group": "B", "text": "まだ送れない"})
            self.waited(lambda: json.loads(self.ask("GET", "/api/sync")[5])["offline"] and not json.loads(self.ask("GET", "/api/sync")[5])["busy"], "見えないと分からない")
            do("GET", "/api/sync")
            do("POST", "/api/sync/now", {})
            do("POST", "/api/import", {})
            away.rename(share)
            do("POST", "/api/import", {})
            do("POST", "/api/sync/now", {})
            do("GET", f"/api/day/{day}")
            logs = [re.sub(r"^.*?\| (INFO|WARNING|ERROR) +\|", r"\1 |", self.steady(line)) for line in self.log().splitlines()
                    if re.search(r"操作 |断りました|登録しました|削除しました|確かめました|取り込みました|送らなかった", line)]
            logs = [re.sub(r"\(\d+ms\)|\b[rs]=\w+|\bbridge_\d+|\btokio-[\w-]+", "", line) for line in logs]
            return out, self.tables(self.data / "calendar.db"), self.tables(share / "連絡帳.sqlite3"), sorted(logs)
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_同じ操作で応答も残る中身も同じ(self) -> None:
        by_python, by_rust = self.operate("p", True), self.operate("r", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=want[:3]):
                self.assertEqual(want, got)
        for part, want, got in zip(("手元DB", "共有"), by_python[1:3], by_rust[1:3]):
            self.assertEqual(sorted(want), sorted(got), part)
            for table in want:
                with self.subTest(part=part, table=table):
                    self.assertEqual(want[table], got[table])
        self.assertEqual(by_python[3], by_rust[3], "ログ")
        self.assertGreater(len(by_rust[3]), 20)

    def arrange(self, name: str, python: bool) -> tuple:
        self.open(name, python, "作業長")
        try:
            share, out, ok = self.place / "共有", [], {"password": WORD}
            do = lambda *a, **k: out.append(self.ask(*a, **k))                                     # noqa: E731
            post = lambda what, **body: do("POST", f"/api/{what}", body)                           # noqa: E731
            see = lambda: (self.idle(), do("GET", "/api/settings"))                                # noqa: E731
            self.ask("POST", "/api/screen/claim", {"screen_id": "gamen-1", "force": True})
            post("settings/auto-sync", enabled=False, interval=3600)
            see()
            do("POST", "/api/settings/theme", {"theme": "dark"}, **{"X-Screen-Id": "betsu"})
            do("POST", "/api/settings/theme", [])
            for theme in ("dark", "x"):
                post("settings/theme", theme=theme)
            for more in ({}, {"password": "x"}, ok):
                post("settings/line", line="HVC", **more)
            post("settings/paths", data_db_dir=str(self.place / "無い"), **ok)
            post("settings/paths", data_db_dir=str(share), master_db_dir=str(share), **ok)
            (self.place / "記録").mkdir()
            for folder in (str(self.place / "無い"), str(self.place / "記録")):
                post("settings/log-dir", log_dir=folder)
            self.assertTrue(list((self.place / "記録" / "PC-1").glob("*.log")), "指定の所へ書かない")
            see()
            post("settings/log-dir", log_dir="")
            for path in (str(share), str(self.place / "記録"), str(self.place / "無い"), ""):
                post("settings/browse", path=path)
            post("settings/admin-password", current="x", new="tsugi-no-aikotoba", confirm="tsugi-no-aikotoba")
            post("settings/admin-password", current=WORD, new="tsugi-no-aikotoba", confirm="tsugi-no-aikotoba")
            post("settings/line", line="LVC", **ok)
            post("settings/admin-password", current="tsugi-no-aikotoba", reset=True)
            items = ["PCライン", "自動同期", "保存用DBフォルダ", "マスタDBフォルダ", "ログフォルダ"]
            post("settings/distribution/export", items=items)
            post("settings/distribution/export", items=items, **ok)
            see()
            given = [self.steady((self.place / "配布設定" / n).read_bytes().decode("utf-8")) for n in ("設定.json", "はじめに読む.txt")]
            post("settings/line", line="コイル", **ok)
            post("settings/distribution/reapply", **ok)
            see()
            for table in ("班員名簿", "端末設定", "アクセス権限", "閲覧権限", "削除履歴", "x"):
                do("GET", f"/api/master?table={table}&q=&sort=PC名&desc=1")
            post("master/save", table="班員名簿", key="9001", values={"班": "B"}, expected={"班": "A"}, view={"q": "見本"})
            post("master/save", table="班員名簿", key="9001", values={"班": "C"}, expected={"班": "A"})
            post("master/add", table="班員名簿", values={"管理番号": "9009", "名前": "見本 九", "担当ライン": "HVC"})
            post("master/delete", table="班員名簿", key="無い")
            post("master/add", table="閲覧権限", values={"PC名": "PC-1", "休みを見るライン": "全部"}, **ok)
            post("master/add", table="アクセス権限", values={"PC名": "PC-1", "権限": "HVC"}, **ok)
            post("master/add", table="端末設定", values={"PC名": "PC-5", "次のライン": "LVC"}, **ok)
            see()
            post("settings/distribution/remove", **ok)
            self.assertFalse((self.place / "配布設定").exists())
            tables = [self.tables(share / n) for n in ("連絡帳.sqlite3", "梱包資材マスタ.sqlite3", "カレンダーマスタ.sqlite3")]
            logs = [re.sub(r"^.*?\| (INFO|WARNING|ERROR) +\|", r"\1 |", self.steady(line)) for line in self.log().splitlines()
                    if re.search(r"操作 |断りました|変えました|変えます|変更しました|書き出しました|読み込み|戻しました|直しました|追加しました|アクセス権限", line)]
            # 書いた糸の名前・操作の番号・かかった時間と、開発用の細かい記録は、作りが違えば変わる(水準・部品の名前・文を比べる)
            logs = [re.sub(r"\(\d+ms\)|\b[rs]=\w+", "", " | ".join(p for i, p in enumerate(line.split(" | ")) if i not in (2, 3)))
                    for line in logs if "| DEBUG |" not in line]
            self.assertNotIn(WORD, self.log(), "パスワードをログに出した")
            self.raw = getattr(self, "raw", "") + f"\n== {name}\n" + "\n".join(x[:200] for x in self.log().splitlines() if "calendar_app.sync_service" in x)
            return out, self.steady((self.data / "settings.json").read_text(encoding="utf-8")), given, *tables, sorted(logs)
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_設定とマスタの答えも残る中身も同じ(self) -> None:
        by_python, by_rust = self.arrange("sp", True), self.arrange("sr", False)
        for want, got in zip(by_python[0], by_rust[0]):
            with self.subTest(what=want[:3]):
                self.assertEqual(want, got)
        for part, want, got in zip(("設定ファイル", "配布設定", "連絡帳", "マスタ", "カレンダーマスタ", "ログ"), by_python[1:], by_rust[1:]):
            with self.subTest(part=part):
                self.assertEqual(want, got, self.steady(self.raw) if part == "ログ" else None)

    @_exe.beside
    def test_開いたときに配布設定と予約と権限を受け取る(self) -> None:
        for python in (True, False):
            with self.subTest(python=python):
                name = f"boot{python}"
                share = self.dir / name / "共有"
                dist = self.dir / name / "配布設定"
                dist.mkdir(parents=True)
                (dist / "設定.json").write_text(json.dumps({"format": 1, "settings": {"自動同期間隔秒": 77, "PCライン": "HVC"}}, ensure_ascii=False), encoding="utf-8")
                self.reserve = True
                self.open(name, python, "コイル")
                try:
                    conf = json.loads((self.data / "settings.json").read_text(encoding="utf-8"))
                    self.assertEqual((conf["自動同期間隔秒"], conf["PCライン"]), (77, "LVC"), "配った設定は無いものだけ・予約は受け取る")
                    self.assertNotIn("LVC", str([r[5] for r in self.tables(share / "連絡帳.sqlite3")["端末設定"][1:]]), "予約が残っている")
                    for text in ("配布設定を読み込みました: 取り込み間隔(秒)", "予約されていたラインを設定しました: LVC"):
                        self.assertIn(text, self.log())
                    self.assertNotIn("Traceback", self.log())
                finally:
                    self.reserve = False
                    self._end(self.run_)

    def test_送れないまま終わっても次に送る(self) -> None:
        self.open("exit", False, "作業長")
        share, away = self.place / "共有", self.place / "away"
        self.ask("POST", "/api/screen/claim", {"screen_id": "gamen-1", "force": True})
        self.idle()
        share.rename(away)
        self.assertEqual(self.ask("POST", "/api/comment", {"date": "2026/05/20", "line": "LVC", "group": "A", "text": "残る連絡"})[3], 200)
        self._end(self.run_)
        conn = sqlite3.connect(self.data / "calendar.db")
        kept = dict(conn.execute('SELECT "key","value" FROM "_sync_meta"').fetchall())
        conn.close()
        self.assertEqual(kept["unsent_at_exit"], "1")
        self.assertIn("未送信 1 件を残して終わります", self.log())
        away.rename(share)
        self.run_ = self.start()
        try:
            url = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
            page = _exe.http(url + "/")[2].decode("utf-8")
            mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
            _exe.http(f"{url}/api/tools/calendar/open", method="POST", headers=mine, body=b"{}")
            self.waited(lambda: "残る連絡" in str(self.tables(share / "連絡帳.sqlite3")["休み管理"]), "次に送らない")
            self.waited(lambda: "1件 (" in str(self.tables(share / "連絡帳.sqlite3").get("端末設定")), "残した数を知らせない")
        finally:
            self._end(self.run_)
        self.assertNotIn("Traceback", self.log())

    # ---- 画面の道 ----------------------------------------------------
    def screens(self, name: str, python: bool) -> list:
        self.open(name, python, "LVC")
        try:
            self.ask("POST", "/api/screen/claim", {"screen_id": "gamen-1", "force": True})
            self.ask("POST", "/api/settings/auto-sync", {"enabled": False, "interval": 3600})
            self.idle()
            out = []

            def do(method: str, path: str, body=None, raw=None, **headers) -> None:
                head = {"X-Tool-Token": self.token, "X-Screen-Id": "gamen-1", "Content-Type": "application/json", **headers}
                status, got, data = _exe.http(self.url + quote(path), method=method, headers={k: v for k, v in head.items() if v is not None},
                                              body=raw if raw is not None else None if body is None else json.dumps(body).encode())
                text = self.steady(data.decode("utf-8")).replace(self.token, "<合言葉>").replace(self.url, "<宛先>")
                text = re.sub(r'(pid"?: ?)\d+', r"\1<pid>", text)
                text = re.sub(r'("uptime_sec": ?)[\d.]+', r"\1<秒>", text)
                text = re.sub(r"E\d{8}-\d{6}-[A-Z0-9]{3}", "<記録番号>", text)
                text = re.sub(r'("holder_since":")\d\d:\d\d:\d\d', r"\1<時刻>", text)
                text = re.sub(r"\d\d:\d\d:\d\d から", "<時刻> から", text)
                text = re.sub(r"\d{4}/\d\d/\d\d \d\d:\d\d:\d\d\.\d{3}", "<いま>", text)
                out.append([method, path, body and self.steady(json.dumps(body, ensure_ascii=False)), headers, status, {k: got.get(k) for k in (*KEPT, "location", "allow" if status == 200 else "location")}, text])

            for path in ("/", "/calendar", "/history", "/settings", "/nope", "/api/nope", "/calendar/", "/api/day/", "/api/ui-memory", "/api/health",
                         "/api/rest", "/api/logs/report", "/api/logs/report?ref=E20200101-000000-AAA", "/api/workers?t=x", "/static/js/nope.js"):
                do("GET", path)
            for path in ("/calendar", "/api/workers", "/api/settings", "/api/ui-memory", "/print"):
                do("GET", path, **{"X-Tool-Token": None})
            do("HEAD", "/calendar")
            for path in ("/calendar", "/api/calendar", "/nope", "/api/nope"):
                do("POST", path, {})
            do("PUT", "/api/rest", {})
            do("PUT", "/api/ui-memory", {})
            # 画面の覚え
            for body in ({"set": {"calendar.draft/a": "かきかけ <b>", "save_out.folder": "/x"}}, {"set": {"ちがう": "x"}}, {"set": 5}, [], {"set": {}, "remove": ["save_out.folder"]}):
                do("POST", "/api/ui-memory", body)
            do("POST", "/api/ui-memory", raw=b"{")
            do("GET", "/api/ui-memory")
            do("GET", "/calendar")
            # 見た目と、送っていない数の印
            do("POST", "/api/settings/theme", {"theme": "dark"})
            do("GET", "/calendar")
            do("POST", "/api/settings/theme", {"theme": "auto"})
            do("GET", "/settings")
            # 画面の錠・心拍
            for body in ({"screen_id": "gamen-2"}, {"screen_id": " "}, {}, {"screen_id": "gamen-2", "force": True}, {"screen_id": "gamen-1"}):
                do("POST", "/api/screen/claim", body)
            do("POST", "/api/settings/theme", {"theme": "light"})
            for body in ({"screen_id": "gamen-1"}, {"screen_id": "gamen-2", "state": "hidden"}, {"screen_id": "gamen-1", "leaving": True}, {"screen_id": "gamen-2", "leaving": True}, {}):
                do("POST", "/api/alive", body)
            do("POST", "/api/alive", {"screen_id": "gamen-1"}, Origin="http://example.com")
            do("POST", "/api/screen/claim", {"screen_id": "gamen-1"})
            # 画面の不具合・記録の後追い
            fault = {"kind": "error", "message": "こわれた\r\n2行目", "source": "a.js", "line": 3, "col": 7, "page": "/calendar", "stack": "Error\n  at x (a.js:3)\n\n"}
            for body in (fault, fault, {"message": "あ" * 600}, {}, []):
                do("POST", "/api/client-log", body)
            logs = json.loads(self.ask("GET", "/api/logs")[5])
            self.assertEqual([e["where"] for e in logs["errors"]], ["画面(ブラウザ)"] * 3)
            out.append([logs["status"], [{k: e[k] for k in ("level", "where", "what", "pc")} for e in logs["errors"]], logs["days"]])
            told = self.ask("GET", f"/api/logs/report?ref={logs['errors'][-1]['ref']}")
            report = re.sub(r"<いま>\.\d{3}", "<いま>", json.loads(told[5])["text"])
            # 起動時の様子・直前の流れは、作りが違えば行が違う。項目の並びと、不具合そのものを比べる
            out.append([told[3], re.findall(r"^(?:■|  [^ ].*? *:) ?[^(\n]*", re.sub(r"\d+ 行", "N 行", report.split("■ 直前の流れ")[0]), re.M),
                        report.split("■ 例外の全文")[1], "■ 起動時の様子\n  20" in report.replace("<いま>", "20")])
            # 直接書く
            for path, body in (("", {"name": "a.csv", "text": "あ,い", "folder": str(self.place)}), ("", {"name": "a.csv", "text": "\ufeffう", "folder": str(self.place)}),
                               ("", {"name": "a.exe", "text": "x", "folder": str(self.place)}), ("", {"name": "a.csv", "text": "x", "folder": "場所"}),
                               ("", {"name": "a.csv", "folder": str(self.place)}), ("", {"name": "a.csv", "text": "x", "folder": str(self.place / "無い")}), ("", {"name": "a.csv", "text": "x"}),
                               ("/folders", {"path": str(self.place / "共有")}), ("/folders", {"path": str(self.place / "無い")}), ("/folders", {}), ("/open", {"path": "x"})):
                do("POST", "/api/save-out" + path, body)
            out.append([(self.place / n).read_bytes() for n in ("a.csv", "a (2).csv")])
            # 終わり方の返事(止めない)
            for body in ({"check": True}, {"check": True, "force": True}):
                do("POST", "/api/shutdown", body)
            do("POST", "/api/shutdown", {"check": True}, **{"X-Tool-Token": "x"})
            # 壊れた設定・読めない設定
            file = self.data / "settings.json"
            kept = file.read_bytes()
            file.write_text("{こわれた", encoding="utf-8")
            do("POST", "/api/settings/theme", {"theme": "dark"})
            out.append([file.read_text(encoding="utf-8")])
            file.unlink()
            file.mkdir()
            do("POST", "/api/settings/theme", {"theme": "dark"})
            do("POST", "/api/settings/line", {"line": "HVC", "password": WORD})
            do("GET", "/calendar")
            do("GET", "/print?year=2026&month=5")
            file.rmdir()
            file.write_bytes(kept)
            self.lines = [re.sub(r"\(\d+ms\)", "", self.steady(line.split(" | ", 5)[-1]).replace("gamen", "")) for line in self.log().splitlines()
                          if re.search(r"操作 |断りました|画面を入れ替え|画面が閉じ|心拍を無視|種類: |場所: a", line)]
            self.lines = [re.sub(r"\d\d:\d\d:\d\d から", "<時刻> から", line) for line in self.lines if "auto-sync" not in line]
            return out
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_画面の道がPythonと1字も違わない(self) -> None:
        by_python = self.screens("hp", True)
        said = self.lines
        by_rust = self.screens("hr", False)
        self.assertEqual(len(by_python), len(by_rust))
        for want, got in zip(by_python, by_rust):
            with self.subTest(what=want[:4]):
                if isinstance(want[-1], str) and len(want) == 7:
                    self.assertEqual(want[:-1], got[:-1])
                    self.assertEqual(want[-1].splitlines(), got[-1].splitlines())
                else:
                    self.assertEqual(want, got)
        self.assertEqual(said, self.lines, "ログ")

    def test_Pythonを起こさない(self) -> None:
        """Python が動かない PC でも、カレンダーは動く。終えたら後始末をする。"""
        self.env["CALENDAR_PYTHON"] = str(self.dir / "無い-python")
        self.open("alone", False, "LVC")
        self.assertEqual(self.ask("POST", "/api/inner/record", {})[3], 404)
        code, text = self.call("--stop")
        self.assertEqual(code, 0, text)
        self._end(self.run_)
        self.assertIn("終了しました(デスクトップ版)", self.log())

    def test_起こし直すと受け持ち直す(self) -> None:
        self.open("again", False, "LVC")
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        try:
            for turn, tools in enumerate((["calendar"], [])):                # 前の版で「Python の処理に戻す」にしてあっても、exe が動かす
                portal.write_text(json.dumps({"python_tools": tools}), encoding="utf-8")
                self.assertEqual(self.ask("POST", "/__alltools__/restart")[3], 200)
                self.waited(lambda: self.log().count("待機画面まで") >= turn + 2 and json.loads(_exe.http(self.url + "/api/health")[2]).get("ready"), "起き直さない")
                self.assertEqual(self.log().count("exe の中(Rust)"), turn + 2)
                self.token = self.waited(self.token_of, "画面が出ない")
                self.assertEqual(self.ask("GET", "/api/day/2026/05/20")[3], 200)
        finally:
            self._end(self.run_)

    @_exe.with_old
    def test_ブラウザ版と同時に動かない(self) -> None:
        tool, local = _exe.OLD_ROOT / "tools" / "calendar", self.dir / "r" / "LineCalendar"
        look = "import sys, launch_guard as g; "
        env = {**self.env, "CALENDAR_LOCAL_DIR": str(local)}
        keep = subprocess.Popen([sys.executable, "-c", look + "print(g.StartupLock().acquire(), flush=True); sys.stdin.read()"], cwd=tool,
                                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
        self.limit = 8
        try:
            self.assertEqual(keep.stdout.readline().strip(), "True")
            with self.assertRaises(AssertionError) as found:
                self.open("r", False, "LVC")
            self.assertIn("ライン管理カレンダーのブラウザ版が動いています", str(found.exception))
        finally:
            keep.communicate("")
            self._end(self.run_)
            self.limit = 60
        self.open("s", False, "LVC")
        try:
            env["CALENDAR_LOCAL_DIR"] = str(self.place / "LineCalendar")
            said = subprocess.run([sys.executable, "-c", look + "print(g.desktop_running(), g.StartupLock().acquire())"], cwd=tool, capture_output=True, text=True, env=env).stdout
            self.assertEqual(said.strip(), "True False", "ブラウザ版から見えない")
        finally:
            self._end(self.run_)

    @_exe.beside
    def test_RustとPythonの1枚が同じ(self) -> None:
        for line in ("LVC", "作業長"):
            by_python, by_rust = self.one(f"p{line}", True, line), self.one(f"r{line}", False, line)
            for when, want_all, got_all in zip(("はじめ", "決まりを変えたあと"), by_python, by_rust):
                for want, got in zip(want_all, got_all):
                    with self.subTest(line=line, when=when, query=want[0], token=want[1]):
                        self.assertEqual(want[:4], got[:4])
                        self.assertEqual(*(w[4].splitlines() for w in (want, got)))
            self.assertNotEqual(by_rust[0][0][4], by_rust[1][0][4], "決まりを変えても同じ")
            self.assertEqual(by_python[2], by_rust[2], "記録の数")
            self.assertIn("見本", by_rust[0][0][4])


def quote(query: str) -> str:
    from urllib.parse import quote as q
    return q(query, safe="=&+/?")


if __name__ == "__main__":
    unittest.main()
