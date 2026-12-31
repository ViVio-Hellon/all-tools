"""カレンダーの印刷用の1枚(台帳の 暦1)を、本物の exe で Rust と Python の両方に作らせて比べる

    同じ手元DB・設定・カレンダーマスタ → 応答の本文と見出しが同じ(出力日時だけ、そろえてから比べる)
"""
from __future__ import annotations

import json
import re
import sqlite3
import sys
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
LINES = ("コイル", "LVC", "HVC", "作業長")
KEPT = ("content-type", "cache-control", "referrer-policy", "x-content-type-options")


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class CalendarTests(_exe.ExeCase):
    maxDiff = 3000

    def open(self, name: str, python: bool, line: str) -> None:
        """手元の領域と共有(写し)を分けて、1台を起こす。"""
        self.place = self.dir / name
        share = self.place / "共有"
        share.mkdir(parents=True)
        self.shared(share)
        self.data = self.place / "LineCalendar" / "data"
        self.data.mkdir(parents=True)
        (self.data / "settings.json").write_text(json.dumps(
            {"PCライン": line, "保存用DBフォルダ": str(share), "マスタDBフォルダ": f' "{share}" '}, ensure_ascii=False), encoding="utf-8")
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.parent.mkdir(parents=True)
        portal.write_text(json.dumps({"python_tools": ["calendar"] if python else []}), encoding="utf-8")
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal),
                        ALLTOOLS_DISTRIBUTION_DIR=str(self.place / "まとめた配布設定"), LOCALAPPDATA=str(self.place),
                        XDG_DATA_HOME=str(self.place), CALENDAR_DISTRIBUTION_DIR=str(self.place / "配布設定"),
                        CALENDAR_PC_NAME="PC-1", CALENDAR_LOGIN_ID="user1")
        self.run_ = self.start()
        portal_url = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        page = _exe.http(portal_url + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        opened = _exe.http(f"{portal_url}/api/tools/calendar/open", method="POST", headers=mine, body=b"{}")[2]
        self.url = json.loads(opened)["url"].rstrip("/")
        self.token = self.waited(self.token_of, "カレンダーの画面が出ない")
        self.waited(self.imported, "取り込みが終わらない")
        if not python:
            self.waited(lambda: "exe(Rust)が作ります" in self.log(), "exe に頼まない")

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
        end = time.monotonic() + 60
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}")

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
            # カレンダーマスタは、画面を開いたときに Python が作る。1か所だけ決まりを変えて、そのとおりに出るかも見る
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
    return q(query, safe="=&+")


if __name__ == "__main__":
    unittest.main()
