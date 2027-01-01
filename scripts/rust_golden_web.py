"""日8 画面の道の見本。本物の Flask に要求を順に送り、答え・手元DB・書いたファイル・記録を残す(`rust_golden.py` から使う)。

画面の HTML は長いので印だけを残す(`GOLDEN_FULL` で中身そのもの)。版・部品の印は、版を上げるたびに変わるので伏せる。
"""
from __future__ import annotations

import base64
import contextlib
import hashlib
import importlib
import io
import json
import os
import platform
import re
import shutil
import sqlite3
import sys
import time
import datetime as datetime_module
from datetime import date, datetime, timedelta, timezone
from types import SimpleNamespace
from unittest import mock

from werkzeug.datastructures import MultiDict

TOKEN = "合言葉".encode().hex()
PC = "PC-1"
DAYS = [f"2026年8月{d}日" for d in (4, 3, 2, 1)]
SHIFTS = ["1直", "2直", "3直", "4直", "日勤"]


class Scene:
    """1つの場面。`send` で要求を送り、変わった物を残す。"""

    def __init__(self, g, rng, n, name, lines):
        self.g, self.rng, self.n, self.steps = g, rng, n, []
        self.root = g.fresh(name)
        self.line = lines[n % len(lines)]
        self.now = {"at": datetime(2026, 8, 4, 9, 0, n % 60, 120), "mono": 1000.0}
        self.says = ["OK:3"]
        self.scripts = []
        self.envs, self.watch, self.times = {}, [], {}                                                   # 環境変数・ほかに見るDB・ファイルの日時
        self.plant = {}                                                                                 # 前からあるファイル
        ref = self.root / "家" / "NippouGwRef"
        ref.mkdir(parents=True)
        (self.root / "控え").mkdir()
        (self.root / "共有").mkdir()
        self.masters = g.master_sheet(rng)
        self.masters[1].extend(self.people())
        self.conf = {"local_backup_dir": f"{g.PLACE}/控え", "report_output_dir": f"{g.PLACE}/出力1", "access_dir": f"{g.PLACE}/共有", "monthly_dir": f"{g.PLACE}/月",
                     **({"report_output_dir_2": f"{g.PLACE}/出力2"} if n % 3 == 1 else {}), **({"flash_report_dir": f"{g.PLACE}/速報"} if n % 4 == 1 else {}), **({"terminal_line": self.line} if n % 9 != 8 else {}),
                     "time_split_shift_enabled": n % 5 != 4, "time_split_lot_enabled": n % 5 != 3}
        if n % 2:
            more = ', "対象ライン" TEXT, "早出(分)" TEXT, "残業" TEXT' if n % 4 == 3 else ""
            times = [["1", "7:00", "15:00"], ["2", "15:00", "22:50"], ["3", "22:50", "7:00"], ["昼", "8:00", "17:00"]]
            self.masters[0].append([f'CREATE TABLE "時間用" ("直" TEXT, "開始" TEXT, "終了" TEXT{more})'])
            self.masters[0].extend([f"INSERT INTO \"時間用\" VALUES ({','.join('?' * (len(row) + 3 * bool(more)))})", *row, *(["", "", ""] if more else [])] for row in times)
        self.made = {"伝送用ファイル.sqlite3": self.masters[0], "梱包資材マスタ.sqlite3": self.masters[1], **self.stock()}

    @staticmethod
    def people():
        rows = [["人1", "A", ""], ["人2", "B", ""], ["人3", "A", "にん"]]
        return [['CREATE TABLE "班員名簿" ("名前", "班", "読み")'], *(["INSERT INTO \"班員名簿\" VALUES (?,?,?)", *row] for row in rows)]

    def stock(self):
        """仕掛(ロット・引当・受注)。"""
        g, rng = self.g, self.rng
        lots = [n for n in g.GW_LOTS if len(n) == 7]
        self.lots = lots
        table = lambda columns, rows: [[f"CREATE TABLE \"仕掛\" ({', '.join(chr(34) + c + chr(34) for c in columns)})"], *([f"INSERT INTO \"仕掛\" VALUES ({','.join('?' * len(columns))})", *row] for row in rows)]     # noqa: E731
        return {"SIKALOT.sqlite3": table(g.GW_LOT_COLUMNS, [g.gw_lot_row(rng, lot, False) for lot in lots]),
                "SIKAHIKI.sqlite3": table(["ﾛｯﾄ番号", "受注番号", "引当番号", "引当数量", "引当調整NO"], [[lot, rng.choice(g.GW_ORDERS), str(i), "5枚", None] for lot in lots for i in range(rng.choice([1, 1, 2]))]),
                "SIKAODR.sqlite3": table(g.GW_ORDER_COLUMNS, [g.gw_order_row(rng, order) for order in g.GW_ORDERS])}

    # ---------------------------------------------------------------- 動かす
    @contextlib.contextmanager
    def running(self):
        g, root = self.g, self.root
        for name, statements in self.made.items():
            g.make_db(root / "家" / "NippouGwRef" / name, statements)
        for name, at in self.times.items():
            os.utime(root / name, (at, at))
        g.plant(root, {"PC1/runtime/user_config.json": json.dumps(self.conf, ensure_ascii=False).replace(g.PLACE, str(root)), **{name: self.here(name, text) for name, text in self.plant.items()}})
        envs = {"HOME": str(root / "家"), "USERPROFILE": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "PC1"), "NIPPOU_DIST_DIR": str(root / "配布設定"), "ALLTOOLS_LOCAL_DIR": str(root / "複合"), "COMPUTERNAME": PC, **{k: self.here(k, v) for k, v in self.envs.items()}}
        now = self.now
        stopped = type("stop", (type,), {"__instancecheck__": lambda cls, x: isinstance(x, datetime)})("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: now["at"] if tz is None else now["at"].replace(tzinfo=timezone.utc))})
        today = type("stop", (type,), {"__instancecheck__": lambda cls, x: isinstance(x, date)})("today", (date,), {"today": classmethod(lambda cls: now["at"].date())})
        with mock.patch.dict(os.environ, envs), g.tool_modules("nippou"):
            mine = lambda: [m for m in sys.modules if m.split(".")[0] in ("nippou", "app")]                 # noqa: E731
            aside = {name: sys.modules.pop(name) for name in mine()}                                      # 前の場面の覚えを残さない
            web = importlib.import_module("app")
            self.app = web.create_app(token=TOKEN, port=8733)
            self.app.config["READY"] = True
            self.client = self.app.test_client()
            load = lambda full: importlib.import_module(full)                                            # noqa: E731
            pusher, runner, backup = load("nippou.access_bridge.pusher"), load("nippou.access_bridge.runner"), load("nippou.services.local_backup")
            self.repository, self.connection, self.models = load("nippou.db.repository"), load("nippou.db.connection"), load("nippou.db.models")
            self.pm, self.routes = load("nippou.presenters.entry"), load("app.routes.entry")
            for name in ("nippou.source_db", "nippou.awake_clock", "nippou.services.other_terminal", "nippou.services.load_factor", "nippou.services.push_history", "nippou.services.standard_time", "nippou.services.csv_check", "nippou.services.rebuild_all",
                         "nippou.services.exe_desk", "nippou.services.month_rollover", "nippou.services.handover", "nippou.services.standard_import", "nippou.services.access_rights"):
                with contextlib.suppress(ModuleNotFoundError):
                    load(name)
            run_once = runner.run_with_retry

            def told(text):
                self.scripts.append(text)
                return runner._parse_output(self.says[(len(self.scripts) - 1) % len(self.says)])
            fake = SimpleNamespace(run=told)
            put = lambda *a, **k: stack.enter_context(mock.patch.object(*a, **k))                          # noqa: E731
            self.view = None
            heard_page = lambda sender, template, context, **_: setattr(self, "view", context.get("view"))    # noqa: E731
            with contextlib.ExitStack() as stack, g.heard() as self.logs, load("flask").template_rendered.connected_to(heard_page, self.app):
                put(time, "monotonic", lambda: now["mono"]), put(time, "sleep", lambda s: None), put(time, "time", lambda: now["at"].replace(tzinfo=timezone.utc).timestamp())
                put(os, "getpid", lambda: 1), put(platform, "node", lambda: PC)
                put(datetime_module, "datetime", stopped), put(datetime_module, "date", today)                 # 関数の中で読み込むもの
                put(load("nippou.awake_clock"), "now", lambda: now["mono"])
                for name, module in list(sys.modules.items()):
                    if name.split(".")[0] not in ("app", "nippou"):
                        continue
                    for word, true, new in (("datetime", datetime, stopped), ("date", date, today)):
                        if getattr(module, word, None) is true:
                            put(module, word, new)
                    if hasattr(module, "this_pc"):
                        put(module, "this_pc", lambda: PC)
                put(pusher, "run_with_retry", lambda build, runner=None: run_once(build, fake))
                put(load("nippou.services.csv_check"), "note", lambda *a, **k: None)
                put(backup, "flush_soon", self.flush_now)
                put(load("nippou.services.event_log"), "record", lambda *a, **k: None)
                self.backup = backup
                conn = self.connection.connect(self.hand)
                conn.close()
                yield self
            for name in mine():
                del sys.modules[name]
            sys.modules.update(aside)

    def flush_now(self):
        """控えへ写すのを、裏ではなくその場で。"""
        conn = self.connection.connect(self.hand)
        try:
            done = self.backup.flush(self.repository.NippouRepository(conn))
            if done.written or done.pulled or done.removed:
                self.backup.log.info("%s", done.message)
        finally:
            conn.close()

    @property
    def hand(self):
        return self.root / "PC1" / "data" / "nippou_local.sqlite3"

    def look(self):
        g, root = self.g, self.root
        out = {"PC1": g.hand_rows(self.hand)}
        for row in out["PC1"].get("push_history", [0, 0, []])[2]:
            row[0] = "番号"
        for name in self.watch:
            if (root / name).exists():
                out[name] = g.hand_rows(root / name)
        for p in sorted((root / "控え").rglob("*.sqlite3")) + sorted((root / "共有").glob("*.sqlite3")) + sorted((root / "PC1" / "消した日報").glob("*.sqlite3")):
            out[p.relative_to(root).as_posix()] = g.send_rows(p) if p.parent.name == "共有" else g.hand_rows(p) if p.read_bytes()[:6] not in (b"", b"broken") else {}
        return out

    def files(self):
        full, root = bool(os.environ.get("GOLDEN_FULL")), self.root
        found = [p for top in ("出力1", "出力2", "速報", "月", "配布設定", "PC1/runtime", "PC1/data", "PC1/work", "控え", "家", "無い", "配った先") for p in sorted((root / top).rglob("*")) if p.is_file() and not any(word in p.name for word in (".sqlite3", ".lock", "_動作記録_", "_出来事_"))]
        plain = lambda p: self.hide(p.read_bytes().decode("utf-8", "replace"))        # noqa: E731
        return {p.relative_to(root).as_posix(): plain(p) if full or p.suffix == ".json" or "GW計算記録" in p.name or p.name == "はじめに読む.txt" else hashlib.sha256(p.read_bytes()).hexdigest()[:16] for p in found}

    def sql(self, statements):
        """手元DB を直に書きかえる(前からあったデータ)。"""
        conn = sqlite3.connect(self.hand)
        with conn:
            for st in statements:
                conn.execute(st[0], st[1:])
        conn.close()
        self.steps.append({"act": "SQL", "sql": [[st[0], *map(self.g.enc, st[1:])] for st in statements]})
        self.last = self.look()

    def told(self, got):
        g, kind = self.g, got.headers.get("Content-Type", "")
        if "json" in kind:
            return self.brief(self.hide_all(self.near(got.request, json.loads(json.dumps(got.get_json())))))
        text = got.get_data(as_text=True) if kind.startswith("text/") else hashlib.sha256(got.get_data()).hexdigest()
        if "html" in kind:
            text = self.hide(text)
            return text if os.environ.get("GOLDEN_FULL") else {"長さ": len(text), "印": hashlib.sha256(text.encode()).hexdigest()[:16]}
        return text

    @staticmethod
    def brief(told):
        """設定の全部の中身は長いので、まとまりごとの印にする(`GOLDEN_FULL` で中身そのもの)。"""
        if not (isinstance(told, dict) and "path_map" in told) or os.environ.get("GOLDEN_FULL"):
            return told
        text = {k: re.sub(r"\[(Errno|WinError) \d+\] [^:]*:", "[断り]:", json.dumps(v, ensure_ascii=False, sort_keys=True, separators=(",", ":"))) for k, v in told.items()}
        return {k: {"長さ": len(text[k]), "印": hashlib.sha256(text[k].encode()).hexdigest()[:16]} if len(text[k]) > 200 else v for k, v in told.items()}

    def near(self, asked, told):
        """フォルダを選ぶ窓。PC ごとに違う所(試験の場所より上・ドライブ)は見ない。"""
        if asked.path != "/api/fs/list":
            return told
        if not asked.args.get("path", "").strip():
            return {k: told[k] for k in ("path", "exists", "error")}
        return {**told, "drives": bool(told["drives"]), "crumbs": [c for c in told["crumbs"] if c["path"].startswith(str(self.root) + os.sep)]}

    def hide_all(self, v, name=""):
        if isinstance(v, dict):
            return {self.hide(k): self.hide_all(x, k) for k, x in v.items()}
        if isinstance(v, list):
            return [self.hide_all(x) for x in v]
        return self.hide(v) if isinstance(v, str) else 0 if name == "size" and type(v) is int else v

    def hide(self, text):
        conf = self.app.config
        label = importlib.import_module("nippou.app_config").version_label()
        whole = json.loads((self.g.ROOT / "config" / "app.json").read_text(encoding="utf-8"))["version"]
        text = text.replace(conf["STATIC_STAMP"], "<印>").replace(label, "<版>").replace(conf["VERSION"], "<版>").replace(whole, "<全体の版>")
        for wild, calm in ((r"\b\d{16,}-\d+", "<日時の印>"), (r'("size": ?)\d+', r"\g<1>0"), (r"\bE\d{4}-\d{4}-[0-9A-Z]{3}\b", "<エラー番号>"), (r"pbkdf2\$200000\$[^$]+\$[\w+/=]+", "<撹拌した値>"), (r"(cache[/\\]+source[/\\]+[^/\\\"<]*_)[0-9a-f]{8}\b", r"\g<1>道の印"), (r"\b\d+ K?B\b", "n B")):
            text = re.sub(wild, calm, text)
        text = re.sub(r"\b20\d\d([-/])\d\d\1\d\d \d\d:\d\d(:\d\d)?\b", lambda m: "<いま>" if abs(datetime.strptime(m[0][:16].replace("/", "-"), "%Y-%m-%d %H:%M") - datetime.now()) < timedelta(days=2) else m[0], text)          # 動かした時に書いたファイルの日時
        text = text.replace(str(self.g.ROOT), "<一式>")
        return self.g.no_place(text, self.root)

    def send(self, method, path, body=None, *, query=None, after=None, heads=None, parts=None):
        """1つの要求。答えの中身を返す。`parts` は記入欄([名前, ファイル名か None, 中身])。道の中の `<場所>` は、その場所にして送る。"""
        rng, now = self.rng, self.now
        now["at"] += after if after is not None else timedelta(seconds=rng.choice([1, 5, 61]), microseconds=7)
        now["mono"] += (after.total_seconds() if after is not None and after.total_seconds() > 0 else rng.choice([1.0, 5.0, 61.0]))
        self.says = [rng.choice(["OK:3", "OK:3", "OK:3", "OK:3", "ERRCODE=-2147217900|ERRDESC=構文エラー", "ERRCODE=3000|ERRDESC=ほか"]) for _ in range(5)]
        self.scripts.clear(), self.logs.clear()
        for own in self.root.rglob(f"*_出来事_*_{PC}.jsonl"):          # 自分で書いた分(ログの出力パスを変えたあとだけ書く)で、エラーの数の札が変わらないように
            own.unlink()
        before, files = getattr(self, "last", None) or self.look(), getattr(self, "placed", None) or self.files()
        put = lambda v: json.loads(json.dumps(v).replace(json.dumps(self.g.PLACE)[1:-1], json.dumps(str(self.root))[1:-1]))          # noqa: E731
        asked = {"data": self.form(parts), "content_type": "multipart/form-data"} if parts is not None else {"json": put(body) if method != "GET" else None}
        got = self.client.open(path, method=method, **asked, query_string=put(query or {}), headers={"Host": "127.0.0.1", "X-Tool-Token": TOKEN, "X-Tab": "た1", **(heads or {})})
        answer = self.told(got)
        got.close()
        self.last, self.placed = self.look(), self.files()
        g = self.g
        self.steps.append({"act": method, "path": path, **({"query": query} if query else {}), **({"parts": [[name, file, base64.b64encode(data).decode()] for name, file, data in parts]} if parts is not None else {"body": json.loads(json.dumps(body))} if method != "GET" else {}), **({"heads": heads} if heads else {}), "now": now["at"].isoformat(), "mono": now["mono"], "says": self.says,
                           "status": got.status_code, "kind": got.headers.get("Content-Type"), "told": g.enc(answer), "scripts": g.no_place(list(self.scripts), self.root),
                           "logs": g.no_place(self.heard(), self.root),
                           "db": {name: {k: v[2] if k in before.get(name, {}) else v for k, v in one.items() if before.get(name, {}).get(k) != v} for name, one in self.last.items() if one != before.get(name)},
                           "files": {k: self.placed.get(k) for k in sorted({*self.placed, *files}) if self.placed.get(k) != files.get(k)}})
        return got.get_json() if "json" in (got.headers.get("Content-Type") or "") else self.view

    def heard(self):
        """この要求のあいだの記録。配布設定を読めない知らせは、読むたびに出る(読む回数は答えではない)ので、先頭に1つだけ。"""
        all_ = [[name, level, self.hide(text).split("\n")[0]] for name, level, text in self.logs if level != "DEBUG" and name not in self.g.FLOW_QUIET]
        again = [x for x in all_ if x[2].endswith("(無いものとして続行)")]
        return [list(x) for x in sorted({tuple(x) for x in again})] + [x for x in all_ if x not in again]

    @staticmethod
    def form(parts):
        """記入欄の中身。同じ名前がいくつあってもよい。"""
        out = MultiDict()
        for name, file, data in parts:
            out.add(name, data.decode() if file is None else (io.BytesIO(data), file))
        return out

    def here(self, name, text):
        """置くファイルの中の `<場所>` を、その場所にする。"""
        return text.replace(self.g.PLACE, json.dumps(str(self.root))[1:-1] if name.endswith(".json") else str(self.root))

    def put(self, files):
        """ファイルを置く・消す(None)・フォルダにする(True)。ほかの人が直したことにする。"""
        for name, text in files.items():
            path = self.root / name
            if text is None:
                shutil.rmtree(path) if path.is_dir() else path.unlink(missing_ok=True)
            elif text is True:
                path.mkdir(parents=True, exist_ok=True)
            else:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(self.here(name, text).encode())
        self.steps.append({"act": "置く", "put": files})
        self.last, self.placed = self.look(), self.files()

    def admin(self, on):
        """管理者モードを、合言葉なしで切り替える。"""
        importlib.import_module("nippou.work_context").get_context().admin = on
        self.steps.append({"act": "管理者", "on": on})

    def rights(self):
        """起動のときに、アクセス権限を読む。"""
        importlib.import_module("nippou.services.access_rights").apply()
        self.steps.append({"act": "権限"})

    def result(self):
        g = self.g
        return {"masters": {name: [[sql, *map(g.enc, values)] for sql, *values in one] for name, one in self.made.items()}, "conf": self.conf, **({"plant": self.plant} if self.plant else {}), **({"envs": self.envs} if self.envs else {}), **({"watch": self.watch} if self.watch else {}), **({"times": self.times} if self.times else {}), "steps": json.loads(json.dumps(g.no_place(self.steps, self.root)))}


# ---------------------------------------------------------------- 前からあるデータ
def seed(sc):
    """前の直・前の日のページ。"""
    g, rng = sc.g, sc.rng
    m = SimpleNamespace(models=sc.models)
    conn = sc.connection.connect(sc.hand)
    repo = sc.repository.NippouRepository(conn)
    with sc.app.test_request_context():
        Row = importlib.import_module("nippou.logic.shift_rows").ShiftRow
        rows = [Row("1", "07:00", "15:00"), Row("2", "15:00", "22:50"), Row("3", "22:50", "7:00"), Row("昼", "08:00", "17:00")]
        rows += rng.choice([[], [Row("4", "8:30", "17:15", (sc.line,), 30, 90)]])
        repo.replace_shift_rows(rows)
        keys = [(d, line, s, p) for d in DAYS for line in (sc.line, sc.line, "HVC") for s in SHIFTS for p in (1, 2)]
        if sc.n % 3 == 0:                                                                              # 前の直の残りが無い(保存まで進む)
            keys = [k for k in keys if k[1] != sc.line] + [(DAYS[0], sc.line, "1直", 1)]
        for key in rng.sample(sorted(set(keys)), min(rng.randint(3, 8), len(set(keys)))):
            head, details = g.typed_page(rng, m, key, rng.random() < 0.8)
            repo.save(head, details, test=rng.random() < 0.05)
        for key in rng.sample(sorted(repo.list_keys()), min(2, len(list(repo.list_keys())))):
            conn.execute("UPDATE daily_header SET dirty=0 WHERE report_date=? AND line=? AND shift=? AND page=?", key)
        conn.commit()
    conn.close()
    keep(sc)


def keep(sc):
    """いまの手元DB を、そのまま前からあったデータにする。"""
    g, dump = sc.g, []
    conn = sqlite3.connect(sc.hand)
    for (table,) in conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name<>'sqlite_sequence'").fetchall():
        cur = conn.execute(f'SELECT * FROM "{table}"')
        names = ",".join(f'"{c[0]}"' for c in cur.description)
        dump += [[f'INSERT OR REPLACE INTO "{table}" ({names}) VALUES ({",".join("?" * len(row))})', *row] for row in cur.fetchall()]
    conn.close()
    sc.steps.append({"act": "SQL", "sql": [[st[0], *map(g.enc, st[1:])] for st in dump]})


# ---------------------------------------------------------------- 入力画面
def straight(rng, shift, count):
    """直の始まりから、すき間なく打った紙。"""
    clock, out = {"2直": 900, "3直": 1370, "日勤": 480, "4直": 510}.get(shift, 420), {}
    for n in range(1, count + 1):
        span = rng.choice([10, 20, 30])
        out[str(n)] = {"LOT": f"{rng.choice('BCD')}{n:06}", "MAI": "10", "TUT": "1", "CON": "10", "UNI": "1.5", "VC": "", "HIT": "2",
                       **dict(zip(("KZ", "KH", "SZ", "SH"), (f"{v:02}" for v in (clock % 1440 // 60, clock % 60, (clock + span) % 1440 // 60, (clock + span) % 60))))}
        clock += span
    return out


def typed(sc, view):
    """画面の中身を少し変えて送る形。`view` は、さっき画面に出た中身。"""
    g, rng = sc.g, sc.rng
    rows = {str(r): dict(v) for r, v in (view.get("rows") or {}).items()} if isinstance(view.get("rows"), dict) else {}
    payload = {"rows": rows, "header": dict(view.get("header") or {}), "checks": dict(view.get("checks") or {}), "day_shift": bool(view.get("day_shift"))}
    payload["opened"] = {"report_date": view.get("report_date", ""), "shift": view.get("shift", ""), "page": view.get("page", 1), "line": view.get("line", ""), "loaded": sc.now["mono"] - 1}
    if rng.random() < 0.35:
        payload["rows"] = straight(rng, payload["opened"]["shift"], 12 if rng.random() < 0.3 else rng.randint(1, 8))
    elif rng.random() < 0.6:
        payload["rows"] = g.full_sheet(rng) if rng.random() < 0.5 else g.spread_sheet(rng, {})
    if rng.random() < 0.7:
        payload["header"]["worker"] = rng.choice(["人1", "人1", "人3", "人2", "", "人1・人3"])
    return payload


def entry(sc, count):
    """日報入力。開く・打つ・保存・新しいページ・割り振り・直の選び直し・引き継ぎ・自動確定・班員・全停。"""
    rng = sc.rng
    page = lambda after=None: sc.send("GET", "/", after=after)                                              # noqa: E731
    view = page()
    ways = ["state"] * 4 + ["save"] * 8 + ["newpage"] * 3 + ["distribute-times", "distribute-lot", "check", "mark", "lot", "verify", "key", "key", "pick-shift", "start-next", "handover", "handover", "prev-shift-ack", "close", "close", "line", "line", "open", "open", "open",
                                                                "members", "preselect", "apply", "reasons", "all-stop", "admin"]
    for _ in range(count):
        act, after = rng.choice(ways), timedelta(hours=rng.choice([1, 5, 8]), minutes=rng.choice([0, 50])) if rng.random() < 0.06 else None
        body, got = typed(sc, view), None
        if act == "open":
            got = page(after)
        elif act == "key":
            got = sc.send("GET", "/api/shift/key", query={k: str(v) for k, v in body["opened"].items() if k in ("report_date", "shift", "page")}, after=after)
        elif act == "state":
            body |= rng.choice([{}, {"row": 2, "changed": "SH"}, {"stamp": {"row": 1, "which": "end"}}, {"copy_above": {"row": 2}}, {"fill_packs": True}])
            got = sc.send("POST", "/api/entry/state", body, after=after)
        elif act == "save":
            body |= rng.choice([{}, {}, {"silent": True}, {"draft": True}, {"shift_choice": "opened"}])
            got = sc.send("POST", "/api/entry/save", body, after=after)
        elif act == "newpage":
            body["rows"] = sc.g.full_sheet(rng) if rng.random() < 0.3 else straight(rng, body["opened"]["shift"], 12)
            body["confirm"] = rng.random() < 0.8
            got = sc.send("POST", "/api/entry/newpage", body, after=after)
        elif act in ("distribute-times", "distribute-lot"):
            body["rows"] = sc.g.spread_sheet(rng, body["rows"])
            got = sc.send("POST", f"/api/entry/{act}", body | {"dry_run": rng.random() < 0.2, "focus_row": rng.choice([1, 3, None])}, after=after)
        elif act == "check":
            got = sc.send("POST", "/api/entry/check", body | {"name": rng.choice([*body["checks"], "無い"])}, after=after)
        elif act == "mark":
            got = sc.send("POST", "/api/entry/mark", body | {"key": rng.choice(["ear", "ex", "無い"]), "row": rng.choice([1, 13])}, after=after)
        elif act == "lot":
            body["rows"].setdefault("1", {})["LOT"] = rng.choice([*sc.lots, "B000001", "短い"])
            got = sc.send("POST", "/api/entry/lot", body | {"row": rng.choice([1, 1, 0])}, after=after)
        elif act == "verify":
            sc.send("POST", "/api/entry/verify", body, after=after)
        elif act == "pick-shift":
            sc.send("POST", "/api/entry/pick-shift", {"report_date": rng.choice(DAYS[:2]), "shift": rng.choice(SHIFTS)}, after=after)
        elif act in ("start-next", "prev-shift-ack", "close"):
            sc.send("POST", f"/api/entry/{act}", {}, after=after)
        elif act == "handover":
            sc.send("POST", "/api/entry/handover", rng.choice([{}, {"worker": "人3"}]), after=after)
        elif act == "line":
            got = sc.send("POST", "/api/entry/line", {"line": rng.choice([sc.line, "HVC", "無い"]), "maru_sub": "2"}, after=after)
        elif act == "members":
            sc.send("GET", "/api/staff/members", after=after)
        elif act == "preselect":
            sc.send("POST", "/api/staff/preselect", {"current": rng.choice(["人1・人3", "人1 人3", "", "人1　ほか"]), "roster": ["人1", "人3"]}, after=after)
        elif act == "apply":
            sc.send("POST", "/api/staff/apply", {"current": rng.choice(["人1 人3", "", "ほか"]), "names": rng.choice([["人1"], ["人1", "人3"], [], ["ほか"]]), "roster": ["人1", "人3"], "trainee_suffix": rng.choice(["", "(見習)"])}, after=after)
        elif act == "reasons":
            sc.send("GET", "/api/formstop/reasons", after=after)
        elif act == "all-stop":
            sc.send("POST", "/api/formstop/execute", {"reason": rng.choice(["朝礼", "段取り", "無い"]), "code": rng.choice(["1", "タ", ""]), "worker": rng.choice(["人1", "人3", ""])}, after=after)
        elif act == "admin":
            sc.admin(rng.random() < 0.7)
        if isinstance(got, dict) and isinstance(got.get("rows"), (dict, list)):
            view = got
    page()


# ---------------------------------------------------------------- 集計・標準作業時間・グラフ
def pressed(sc, now):
    """「共有へ保存」を押した記録。自動で送った・止めた・手で送った。"""
    rng = sc.rng
    conn = sc.connection.connect(sc.hand)
    repo = sc.repository.NippouRepository(conn)
    keys = sorted({k[:3] for k in repo.list_keys()} | {(DAYS[0], sc.line, s) for s in SHIFTS[:3]})
    conn.close()
    names, rows = list(repo.PUSH_HISTORY_COLUMNS), []
    for n in range(rng.randrange(2, 7)):
        key, auto = (now[0], sc.line, now[1]) if rng.random() < 0.6 else rng.choice(keys), rng.random() < 0.6
        rows.append({"id": f"h{sc.now['mono']}-{n}", "pressed_at": f"2026-08-04T{rng.randrange(0, 9):02}:00:00", "report_date": key[0], "line": key[1], "shift": key[2], "pages": rng.choice([0, 1, 2]), "worker": "人1", "result": rng.choice(["送れた", "送れた", "関門で止めた", "送れなかった", "一部送れなかった", "送るもの無し", "直せないまま引き継いだ"]),
                     "failed_pages": 0, "detail": rng.choice(["", "わけ"]), "pressed_key": f"{key[0]} {key[2]}", "pressed_by": "(自動確定)" if auto else "人1", "via": "残り5分の自動確定" if auto else "", "terminal": PC})
    sc.sql([[f"INSERT OR IGNORE INTO push_history ({','.join(names)}) VALUES ({','.join('?' * len(names))})", *(row.get(c, "") for c in names)] for row in rows])


def timed_pages(sc):
    """標準作業時間に数える仕事(用途・包装仕様・人数がそろった行)のページ。"""
    rng, conn = sc.rng, sc.connection.connect(sc.hand)
    repo = sc.repository.NippouRepository(conn)
    keys = [(d, line, s, 5) for d in DAYS for line in (sc.line, sc.line, "HVC") for s in SHIFTS[:3]]
    for key in rng.sample(keys, 10):
        head, rows, clock = sc.models.HeaderRecord(*key, worker=rng.choice(["人1", "人2", "人1・人3", "ほか"])), [], {"2直": 900, "3直": 1370}.get(key[2], 420)
        for n in range(1, rng.randint(2, 9)):
            span = rng.choice([10, 20, 30, 120])
            cells = dict(zip(("kz", "kh", "sz", "sh"), (f"{v:02}" for v in (clock % 1440 // 60, clock % 60, (clock + span) % 1440 // 60, (clock + span) % 60))))
            rows.append(sc.models.DetailRecord(*key, row_no=n, lot=f"D{n:06}", siz=rng.choice(["1×2×3", "1×2×4", "8×1528×3053", ""]), hit=rng.choice(["2", "3", "1", ""]), mai="10", tut=rng.choice(["1", "2"]), con=rng.choice(["10", "25"]), wei="100", tim=str(span), others1=rng.choice(["U1", "U1", "U2", ""]),
                                               others2="名", others4=rng.choice(["P1", "P1", "P2"]), **cells))
            clock += span
        repo.save(head, rows)
    if sc.n % 3:                                                                                          # 前の直は、もう共有へ出してある
        conn.execute("UPDATE daily_header SET dirty=0")
    conn.commit()
    conn.close()
    keep(sc)


def agg_before(sc):
    """音のフォルダと、オペレーターの区分。"""
    sc.made["梱包資材マスタ.sqlite3"] = [[st[0].replace('"読み")', '"読み", "オペレーター")'), *st[1:]] if "CREATE" in st[0] and "班員名簿" in st[0] else [st[0].replace("(?,?,?)", "(?,?,?,?)"), *st[1:], {"人1": "AOP", "人2": "BOP"}.get(st[1], "")] if "班員名簿" in st[0] else st
                                      for st in sc.made["梱包資材マスタ.sqlite3"]]
    if sc.n % 3 == 1:                                                                                     # ほかのラインも見られる PC
        sc.made["伝送用ファイル.sqlite3"] = [*sc.made["伝送用ファイル.sqlite3"], ['CREATE TABLE "アクセス権限" ("ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効")'], ['INSERT INTO "アクセス権限" VALUES (?,?,?,?)', None, PC, "Administrator", 1]]
    if sc.n % 2:
        sc.conf["sound_dir"] = f"{sc.g.PLACE}/音"
        sc.plant = {"音/鳴る.wav": "RIFF"}
        sc.conf["sound_file_daily_result"] = "鳴る.wav"


def agg(sc, count):
    """集計管理・標準作業時間・グラフ・直の終わりの確認。"""
    rng, pick = sc.rng, sc.rng.choice
    timed_pages(sc)
    sc.rights()
    sc.send("POST", "/api/agg/tables", {"start": "2026-07-31", "end": "2026-08-04"})
    sc.send("POST", "/api/standard-time/backfill", {"start": "2026-07-31", "end": "2026-08-04"})
    view = sc.send("GET", "/")
    body = typed(sc, view)
    body["rows"], body["header"]["worker"] = straight(rng, body["opened"]["shift"], 4), "人1"
    got = sc.send("POST", "/api/entry/save", body)
    view = got if "rows" in got else view
    pages, seen = ["/agg", "/standard-time", "/graph"], [(DAYS[0], "1直")]
    apis = ["/api/agg/tables"] * 3 + ["/api/agg/csv"] * 2 + ["/api/agg/push-log"] * 2 + ["/api/agg/push-log/csv"] + ["/api/agg/code99"] * 3 + ["/api/agg/code99/csv", "/api/graph/dashboard", "/api/graph/dashboard", "/api/graph/history"] + ["/api/graph/csv"] * 3 + ["/api/standard-time/backfill"]
    timed = ["standards", "standards", "works", "works", "power", "power", "standards/csv", "works/csv", "power/csv"]
    ways = ["page"] * 3 + ["api"] * 9 + ["timed"] * 5 + ["review"] * 4 + ["review-page"] * 3 + ["notice", "closing", "closing", "ack", "ack", "save", "save", "admin", "admin", "admin", "pressed", "pressed", "line"]

    def span():
        days = ["2026-07-31", "2026-08-01", "2026-08-02", "2026-08-03", "2026-08-04"]
        a, b = sorted([pick(days), pick(days)])
        if rng.random() < 0.15:
            a, b = pick([(b, a), ("2026-08-04", "2026-08-01"), ("x", b), (a, ""), (None, b), ("20260801", b), (a, 5)])
        return {k: v for k, v in (("start", a), ("end", b)) if rng.random() < 0.97}
    for _ in range(count):
        act = pick(ways)
        after = timedelta(hours=pick([1, 5, 8]), minutes=pick([0, 50])) if rng.random() < 0.06 else None
        if rng.random() < 0.15:                                                                                 # 直の終わりの近く
            at = sc.now["at"]
            end = next(d for d in (at.replace(hour=h, minute=m, second=0, microsecond=0) + timedelta(days=k) for k in (0, 1) for h, m in ((6, 50), (14, 52), (15, 0), (22, 41), (22, 50))) if d > at)
            after = end - at
        if act == "page":
            sc.send("GET", pick(pages), after=after)
        elif act == "api":
            body = {**span(), **pick([{}, {}, {"line": pick([sc.line, "HVC", "HVC", "AIM", "", "無い"])}, {"scope": "all"}]), **pick([{}, {"mode": "period"}, {"with_target": False}, {"report_date": pick(DAYS)}])}
            sc.send("POST", pick(apis), body, after=after)
        elif act == "timed":
            body = pick([{}, {"scope": "all"}]) | {k: pick(v) for k, v in (("group", ["team", "worker", "operator", "shift", "date", "line", "x"]), ("team", ["A", "B", "全班", "", " A "]), ("formulas", [True, "1", False]), ("packages", [3, "2", "x"]), ("workers", [2, "1.5"])) if rng.random() < 0.4}
            what = pick(timed)
            if what.startswith("works"):
                body |= pick([{}, {"size": "1"}, {"purpose_code": "U1"}, {"purpose_code": "U1・U2 U3"}, {"purpose_code": "U1", "packing_spec_no": "P1", "join": "or"}, {"size": "1×2", "only_overrun": True}]) | pick([{}, {"include_excluded": True}]) | pick([{}, {"line": pick(["", sc.line, "HVC", "機側", "無い"])}])
            elif rng.random() < 0.3:
                body |= {"purpose_code": "U"}
            if rng.random() < 0.5:
                body |= span()
            sc.send("POST", f"/api/standard-time/{what}", body, after=after)
        elif act == "review":
            told = sc.send("GET", "/api/graph/review", after=after)
            seen.append((told["report_date"], told["shift"]))
        elif act == "review-page":
            date_, shift = pick(seen)
            sc.send("GET", "/graph/review", query=pick([{}, {}, {"after": "push", "report_date": date_, "shift": shift}, {"after": "push"}]), after=after)
        elif act == "notice":
            date_, shift = pick(seen)
            sc.send("POST", "/api/graph/review/notice/ack", pick([{"stage": "warn", "report_date": date_, "shift": shift}, {"stage": "autofail", "report_date": date_, "shift": shift}, {"stage": "end", "report_date": date_, "shift": shift}, {}]), after=after)
        elif act == "closing":
            sc.send("GET", "/api/graph/review/closing", query=pick([{}, {"pushed": "1"}]), after=after)
        elif act == "ack":
            date_, shift = pick(seen)
            sc.send("POST", "/api/graph/review/ack", pick([{}, {"stage": "end"}, {"stage": "auto"}, {"stage": "x"}, {"after": "push", "report_date": date_, "shift": shift}]), after=after)
        elif act == "save":
            body = typed(sc, view)
            body["rows"] = straight(rng, body["opened"]["shift"], rng.randint(1, 8))
            for row in body["rows"].values():
                row |= {"others1": pick(["U1", "U2"]), "others4": "P1", "SIZ": pick(["1×2×3", "1×2×4"])}
            got = sc.send("POST", "/api/entry/save", body, after=after)
            view = got if isinstance(got, dict) and isinstance(got.get("rows"), (dict, list)) else sc.send("GET", "/")
        elif act == "line":
            sc.send("POST", "/api/entry/line", {"line": pick([sc.line, "HVC"]), "maru_sub": "2"}, after=after)
            view = sc.send("GET", "/")
        elif act == "pressed":
            told = sc.send("GET", "/api/graph/review", after=after)
            pressed(sc, (told["report_date"], told["shift"]))
            sc.send("GET", "/api/graph/review")
        else:
            sc.admin(rng.random() < 0.7)


# ---------------------------------------------------------------- GW計算・VC計算・鍵・テストモード
KEY = "かぎ-1"


def calc_before(sc):
    """資材の重さ・VC計算マスタ・この試験だけの鍵。"""
    g, rng, n = sc.g, sc.rng, sc.n
    sheet = sc.made["梱包資材マスタ.sqlite3"]
    if n % 7 != 5:
        kept = [m for m in g.GW_MATERIALS if rng.random() < (0.97 if n % 7 else 0.8)]
        sheet += [['CREATE TABLE "資材重量" ("番号", "梱包資材名", "単位質量", "係数")'], *(['INSERT INTO "資材重量" VALUES (?,?,?,?)', i, m, rng.choice([0.5, "0.123", 1, 0.0875]), rng.choice([1, 1.05, "1.1"])] for i, m in enumerate(kept))]
        sheet += [['CREATE TABLE "VC重量" ("品名", "単位質量", "係数")'], *(['INSERT INTO "VC重量" VALUES (?,?,?)', f, 0 if f == "重さ無し" else rng.choice([0.06, "0.0455"]), rng.choice([1, 1, 1.2])] for f in g.GW_FILMS)]
    if n % 11 == 10:
        del sc.made["SIKAODR.sqlite3"]
    if n % 4 == 2:                                                                                       # 前からあるもう1つの名前
        sc.made["vc_master.sqlite3"] = [["CREATE TABLE 一時 (値)"]]
    if n % 8 == 6:
        sc.made["VC計算マスタ.sqlite3"] = [["CREATE TABLE 一時 (値)"]]
    if n % 5 == 3:
        sc.conf["vc_master_dir"] = f"{g.PLACE}/無いフォルダ"
    if n % 3 != 2:
        sc.conf["admin_password"] = hashed(KEY)
    if n % 3:
        sc.conf["gw_record_format"] = ["both", "jsonl"][n % 2]
    if n % 6 == 5:
        del sc.conf["report_output_dir"]
    sc.envs = {"USERNAME": "使う人"}
    sc.watch = [f"家/NippouGwRef/{name}.sqlite3" for name in ("VC計算マスタ", "vc_master")]
    sc.times = {"家/NippouGwRef/梱包資材マスタ.sqlite3": 1782864009 + n}


def hashed(word):
    """この試験だけの鍵(繰り返しは少なく)。"""
    return "$".join(["pbkdf2", "10", base64.b64encode(b"salt").decode(), base64.b64encode(hashlib.pbkdf2_hmac("sha256", word.encode(), b"salt", 10)).decode()])


def calc(sc, count):
    rng, pick, g = sc.rng, sc.rng.choice, sc.g
    seeds = importlib.import_module("nippou.vc.seed")
    names, blocks = [p[1] for p in seeds.PRODUCTS], [b[1] for b in seeds.QUICK_BLOCKS]
    given = lambda: pick([{}, {"password": KEY}, {"password": "ちがう"}, {"password": None}, *[{"password": KEY}] * 6])              # noqa: E731
    for page in ("/gw", "/vc", "/gw/records"):
        sc.send("GET", page)
    for _ in range(count):
        act = pick(["page", "page", "gw", "gw", "gw", "gw", "print", "print", "lot", "lot", "order", "vc", "vc", "vc", "vc", "vc", "unlock", "test", "admin", "line"])
        if act == "page":
            path, query = pick([("/gw", {}), ("/vc", {}), ("/vc", {"window": "quick"}), ("/vc", {"window": "x"}), ("/gw/records", {}), ("/gw/records", {}), ("/api/gw/master", {}), ("/api/test-mode", {})])
            sc.send("GET", path, query=query)
        elif act == "gw":
            sc.send("POST", "/api/gw/calculate", calm(g.gw_payload(rng)) if rng.random() < 0.5 else whole_sheet(sc))
        elif act == "print":
            sc.send("GET", "/report/gw", query=calm(g.gw_args(rng)) if rng.random() < 0.5 else {k: str(v) for k, v in whole_sheet(sc).items()})
        elif act == "lot":
            sc.send("POST", "/api/gw/lot", {"lot_no": pick([*sc.lots, *sc.lots, "ｎ７１３１ｔ０", "a-123456789", "", "無い", None, "Z9"])})
        elif act == "order":
            sc.send("POST", "/api/gw/order", {"order_no": pick([*g.GW_ORDERS, " J001 ", "", "J9", None]), **pick([{}, {"vertical_bands": pick([0, 1, "2", "x", None])}])})
        elif act == "vc":
            what, body = g.vc_ask(rng, names, blocks)
            if what in ("state", "quick", "settings"):
                sc.send("GET", f"/api/vc/{what}")
            else:
                if what not in ("select", "inside", "run"):
                    body |= given()
                elif rng.random() < 0.05:
                    body["fields"] = pick([[1], "x", 3])
                sc.send("POST", f"/api/vc/{what}", body)
        elif act == "unlock":
            sc.send("POST", "/api/master/unlock", pick([{}, {"enable": False}, {"enable": True, **given()}, {"enable": True, "password": KEY}]))
        elif act == "test":
            sc.send("POST", "/api/test-mode", pick([{}, {"enable": False}, {"enable": True, **given()}, {"enable": True, "password": KEY}]))
        elif act == "line":
            sc.send("POST", "/api/entry/line", {"line": pick([sc.line, "HVC"]), "maru_sub": "2"})
        else:
            sc.admin(rng.random() < 0.5)


def whole_sheet(sc):
    """そろっている計算票。"""
    pick = sc.rng.choice
    return {"thickness_mm": pick([1.5, 0.8, "3"]), "width_mm": pick([1000, 1219]), "length_mm": pick([2000, 2438.5]), "count": pick([1, 100, 250]), "vertical_bands": pick([0, 1, 2]), "horizontal_bands": pick([0, 3]),
            "pack_height_mm": pick([500, 20000]), "pallet_weight_kg": pick([35, "12.5"]), "stack_pattern": pick([1, 2, 3]), "band_kind": pick(["", "シール無", "PETバンド"]), "lot_no": pick(sc.lots),
            **pick([{}, {"packs": 3}, {"dunplate": True, "interleaf": True, "band": True}])}


def calm(body):
    """けた外れの数は、計算の見本(日4_GW)で見ている。"""
    return {k: 1 if str(v) in ("1e400", "nan", "inf") else v for k, v in body.items()}


# ---------------------------------------------------------------- マスタ管理
def master_before(sc):
    """直す表を、形の違うものまでそろえる。"""
    calc_before(sc)
    g, rng, n = sc.g, sc.rng, sc.n
    sheet, line = sc.made["梱包資材マスタ.sqlite3"], sc.made["伝送用ファイル.sqlite3"]
    if n % 3 == 1:
        sheet += [['ALTER TABLE "班員名簿" ADD COLUMN "オペレーター"'], ['UPDATE "班員名簿" SET "オペレーター"=? WHERE "班"=?', "aop", "A"], ['UPDATE "班員名簿" SET "オペレーター"=? WHERE "班"=?', "検査", "B"]]
    if n % 3 != 2:
        name = ["アクセス権限", "ｱｸｾｽ権限"][n % 6 == 3]
        sheet += [[f'CREATE TABLE "{name}" ("管理番号" INTEGER PRIMARY KEY, "ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)'],
                  *([f'INSERT INTO "{name}" VALUES (?,?,?,?,?)', *row] for row in [[1, "使う人", PC, rng.choice(["Administrator", "AIM", "中板", "中板3,mode:fullaccess"]), 1], [2, "", "", "NS", 1], [3, "ほか", "PC-9", "機側", 0]])]
    if not any("集計から除く" in st[0] for st in sheet):
        sheet += [['CREATE TABLE "集計から除く" ("管理番号" INTEGER PRIMARY KEY, "作業者", "班", "理由", "有効")']]
    sheet += [['CREATE TABLE "いろいろ" ("番" INTEGER PRIMARY KEY, "名" TEXT NOT NULL, "数" INTEGER, "重さ" REAL NOT NULL DEFAULT 1.5, "一つ" TEXT UNIQUE, "ほか")'],
              *(['INSERT INTO "いろいろ" ("名", "数", "重さ", "一つ", "ほか") VALUES (?,?,?,?,?)', rng.choice(["a", "b", "ア_%", "1.50", " 2"]), rng.choice([None, 3, -4, "字"]), rng.choice([1, 2.25]), f"一{i}", rng.choice([None, "", "+1.5", "-", b"ab"])] for i in range(230 if n % 4 == 1 else 6))]
    if n % 6 == 4:
        line += [['CREATE TABLE "ツールで足した列" ("表", "列", "型", "最初の値", "足した端末", "足した日時", PRIMARY KEY ("表", "列"))'], ['INSERT INTO "ツールで足した列" VALUES (?,?,?,?,?,?)', "時間用", "終了", "", "", "", ""]]
    if n % 7 == 6:
        line += [['CREATE TABLE "案内表示" ("番号", "文")']]
    if n % 9 == 7:
        sc.conf["access_db_filename"] = "日報データ.accdb"
    if n % 9 == 5:
        sc.conf["transmission_master_dir"] = f"{g.PLACE}/無い所"
    if n % 8 == 5:
        sc.plant["家/NippouGwRef/SIKALOT.sqlite3"] = "こわれた"
        del sc.made["SIKALOT.sqlite3"]
    sc.watch = [*sc.watch, *(f"家/NippouGwRef/{name}.sqlite3" for name in ("伝送用ファイル", "梱包資材マスタ")), "家/NippouGwRef/backup/VC計算マスタ_20260804.sqlite3"]


WORDS = {"開始": ["7:00", "06:30", "２２：５０", "25:00", "7", ""], "終了": ["15:00", "16:10", "7:00", "", "x"], "直": ["1", "2直", "昼", "４", "4直", "10", "", "x"], "対象ライン": ["", "NS1", "機側、AIM", "HVC", "LVC,無い", "中板"],
         "早出(分)": ["", "30", "30分", "x"], "残業": ["", "90", "1441", "1.5"], "権限": ["Administrator", "AIM", "中板", "中板3 mode:fullaccess", "NS", "", "なにか"], "有効": ["0", "1", "x"], "オペレーター": ["AOP", "bop", "だれ"],
         "枠色": ["navy", "紫", " teal "], "品種名": ["V700", "新しい", "無い品種"], "VC厚": ["0.05", "0", "-1"], "内径": ["76", "x", ""], "値": ["1", "０", "切り捨て", "へん"], "キー": ["丸め", "肉厚の逆算"], "理由": ["試し", " ", ""], "作業者": ["人1", ""], "班": ["", "A"],
         "数": ["5", "1.5", "１２", "1e3", "inf", "x", ""], "重さ": ["2", "１.5", "x", ""], "名": ["c", ""], "一つ": ["一1", "新"]}


def master(sc, count):
    """マスタ管理。見る・絞る・並べる・鍵・行を直す/足す/消す・列を足す。"""
    rng, pick = sc.rng, sc.rng.choice
    sc.send("GET", "/api/vc/state")                                                                      # VC計算マスタを作る
    place = {"file": "", "table": ""}
    view = sc.send("GET", "/api/master/browse")
    sc.send("POST", "/api/master/unlock", {"enable": True, "password": KEY})
    likes = ["アプリ設定", "早見表ブロック", "VC品種", "時間用", "時間用", "班員名簿", "アクセス権限", "ｱｸｾｽ権限", "集計から除く", "いろいろ", "いろいろ"]

    def browse(**more):
        return sc.send("GET", "/api/master/browse", query={**place, **more})

    def words(columns, few):
        keep = columns if not few else rng.sample(columns, min(len(columns), pick([1, 1, 2])))
        return {c: pick(WORDS.get(c, ["字", "12", "0.5", "", "ｶﾅ"])) for c in keep}
    for _ in range(count):
        act = pick(["look", "look", "find", "sort", "save", "save", "save", "save", "save", "add", "add", "add", "delete", "column", "column"] + ["key", "admin"] * (rng.random() < 0.3))
        page = (view or {}).get("page") or {}
        place = {"file": (view or {}).get("file", ""), "table": page.get("table", "")}
        names, rows = page.get("columns") or [], page.get("rows") or []
        if act == "look":
            file = pick([f for f in view["files"] if f["tables"] and (f["editable"] or rng.random() < 0.3)] or view["files"])
            liked = [t for t in likes if t in file["tables"]]
            place = {"file": pick([file["key"]] * 12 + ["無い", ""]), "table": pick([*file["tables"] * 2, *liked * 6, "無い表", "", "_メタ", "ツールで足した列"])}
            view = browse()
        elif act == "find":
            view = browse(q=pick(["1", "人", "%", " a ", "無い字", "'"]))
        elif act == "sort":
            view = browse(sort=pick([*names, "無い列", ""]), sort_dir=pick(["asc", "desc", "x"]), q=pick(["", "", "1"]))
        elif act == "save":
            row = pick(rows) if rows else {}
            body = {**place, "key": pick([row.get("__行", 1)] * 16 + ["999", "x", None]), "values": pick([words(names, True)] * 6 + [{**row, **words(names, True)}, {}, None]), **pick([{}, {"original": row}, {"original": row}, {"original": {**row, **words(names, True)}}]), **pick([{}, {"sort": pick(names or [""]), "q": "1"}])}
            view = sc.send("POST", "/api/master/row/save", body)
        elif act == "add":
            view = sc.send("POST", "/api/master/row/add", {**place, "values": pick([words(names, False)] * 4 + [{}, words(names, True)])})
        elif act == "delete":
            view = sc.send("POST", "/api/master/row/delete", {**place, "key": pick([pick(rows).get("__行")] * 5 + ["999"]) if rows else "1"})
        elif act == "column":
            view = sc.send("POST", "/api/master/column/add", {**place, "name": pick(["対象ライン", "早出(分)", "備考", "新しい列", "新しい列", "直", "a]b", "rowid", "長" * 41, "", "__x", " 前後 "]), **pick([{}, {"kind": "int", "initial": pick(["1,200", "1.5", "", "x"])}, {"kind": "real", "initial": "１.25"}, {"kind": "text", "initial": " はじめ "}, {"kind": "日付"}])})
        elif act == "key":
            sc.send("POST", "/api/master/unlock", pick([{}, {"enable": True, "password": KEY}, {"enable": True, "password": KEY}]))
        else:
            sc.admin(rng.random() < 0.5)
        if not (view or {}).get("files"):
            view = browse()


# ---------------------------------------------------------------- ページを消す
def removal_before(sc):
    n = sc.n
    if n % 4 == 3:
        sc.conf["access_db_filename"] = "日報データ.accdb"
        (sc.root / "共有" / "日報データ.accdb").write_bytes(b"x")
        sc.plant["共有/日報データ.accdb"] = "x"
    if n % 3 == 1:
        sc.conf["standard_time_output_dir"] = f"{sc.g.PLACE}/出力1"
    sc.envs = {"USERNAME": "使う人"}
    sc.conf["admin_password"] = hashed(KEY)


def shared(sc):
    """いまのページを共有へ送ってあったことにする。"""
    pusher = importlib.import_module("nippou.access_bridge.pusher")
    conn, name = sc.connection.connect(sc.hand), "共有/日報データ.sqlite3"
    pusher.push_pending(sc.repository.NippouRepository(conn), sc.root / name)
    conn.close()
    keep(sc)
    conn = sqlite3.connect(sc.root / name)
    sc.steps.append({"act": "SQL", "file": name, "sql": [[line] for line in conn.iterdump() if line not in ("BEGIN TRANSACTION;", "COMMIT;")]})
    conn.close()


def removal(sc, count):
    """ページを消す面。一覧・手元から消す・共有から消す/消さない。"""
    rng, pick = sc.rng, sc.rng.choice
    serial = iter(range(1, 10000))
    gone = importlib.import_module("nippou.services.shift_removal")
    gone.uuid = SimpleNamespace(uuid4=lambda: SimpleNamespace(hex=f"消し{next(serial):04}"))                 # Rust の側も、手元DB に入った順に読み替える
    importlib.import_module("nippou.access_bridge.runner").run_with_retry = importlib.import_module("nippou.access_bridge.pusher").run_with_retry     # 台本を残すほうへ
    if sc.n % 4 != 3 and sc.n % 9 != 8:
        shared(sc)
    listed = sc.send("GET", "/api/settings/removal")
    ids, key = [], lambda page: {k: page.get(k) for k in ("report_date", "line", "shift", "page", "stamp")}         # noqa: E731
    sc.admin(True)
    if sc.n % 2:
        sc.send("POST", "/api/test-mode", {"enable": True, "password": KEY})
        view = sc.send("GET", "/")
        sc.send("POST", "/api/entry/save", typed(sc, view))
        sc.send("POST", "/api/test-mode", {})
    for _ in range(count):
        act = pick(["list", "list", "list", "remove", "remove", "remove", "shared", "shared", "shared", "save", "save", "admin", "entry"])
        if act == "list":
            listed = sc.send("GET", "/api/settings/removal", query=pick([{}, {}, {"kind": "test"}, {"kind": "empty"}, {"kind": "x"}, {"day": "2026-08-03"}, {"line": sc.line}, {"line": "HVC", "shift": "1直"}, {"kind": "all", "day": "へん"}]))
        elif act == "remove":
            have = (listed or {}).get("pages") or []
            items = [{**key(page), **pick([{}, {}, {}, {"reason": "test"}, {"stamp": "ちがう"}, {"page": "x"}])} for page in rng.sample(have, min(len(have), pick([1, 1, 2])))]
            got = sc.send("POST", "/api/settings/removal/delete", {"items": pick([items, items, items, items, items + items, items + [3, {}], "x", []])})
            ids += (got or {}).get("ids") or []
            listed = sc.send("GET", "/api/settings/removal")
        elif act == "shared":
            some = rng.sample(ids, min(len(ids), pick([1, 2])))
            sc.send("POST", "/api/settings/removal/shared", {"ids": pick([some, some, some, ["無い"], []]), **pick([{"remove": True}, {"remove": True}, {"remove": True}, {}])})
        elif act == "admin":
            sc.admin(rng.random() < 0.85)
        elif act == "entry":
            sc.send("GET", "/")
        else:
            view = sc.send("GET", "/")
            sc.send("POST", "/api/entry/save", typed(sc, view))


# ---------------------------------------------------------------- 設定(場所・配布・目標・停止内訳)
SOUNDS = ["印刷忘れにご注意.wav", "本日の梱包結果なのだ.wav", "ほか.mp3", "B.WAV", "a.ogg", "読む.txt"]
GOALS = ["機側,120\r\nAIM,50\r\n", "# 覚え\n機側\t1,200\n\nL-1 35.5\n機側,90\nだれか,7\nHVC,x\nNS1,-1\n中板1,3\nAIM\n", "", "\ufeffLVC;80\nＬＳ；７０\n"]
STOPS = ["1,5,点検\n2,ナ,待ち\n", "分類,内訳番号,内訳,備考\n1,0,休憩,\"a,b\"\n管理ロス,99\n設備停止,ア,片仮名\n2,タ,別\n3,a\n4,z,なし\n1,,無い\n1,0,同じ\n3,Ｂ,\"つ\"\"り\"\n", "# 何も\n", "3\tb\t運ぶ\t備考\n3\t7\t数字\n"]


def given(rng, n, *, items=12, format=1, at="2026-08-01 10:00"):
    """配布設定の中身。"""
    from nippou import distribution
    place = "<場所>"
    have = {"gw_reference_dir": f"{place}/家/NippouGwRef", "report_output_dir": f"{place}/配った先", "access_dir": f"{place}/家/共有", "terminal_line": "HVC", "admin_password": hashed("配った鍵"), "time_split_shift_enabled": False, "sound_file_saved": "a.ogg", "sound_file_error": "B.WAV",
            "log_dir": "", "wip_master_dir_2": f"{place}/家/下", "line_target_file": f"{place}/家/NippouGwRef/ライン毎目標.csv", "知らない": 1}
    settings = {k: have[k] for k in rng.sample(sorted(have), min(items, len(have)))}
    assert set(settings) - {"知らない"} <= distribution.SETTING_KEYS
    return {"format": format, "created_at": at, "created_on": "PC-9", "version": "1", "settings": settings}


def settings_places_before(sc):
    g, rng, n = sc.g, sc.rng, sc.n
    calc_before(sc)
    sc.conf["admin_password"] = hashed(KEY)
    sc.plant |= {f"{top}/nippou/前.txt": "" for top in ("PC1/logs", *(["記録"] if n % 5 == 1 else []))}          # ログのフォルダは、起動のときにできている
    if n % 3 == 0:
        sc.plant |= {f"{'記録' if n % 5 == 1 else 'PC1/logs'}/nippou/nippou_出来事_2026-08-04_PC-2.jsonl": "".join(json.dumps({"id": f"{k[0].upper()}0804-0700-A{i}", "at": f"2026-08-04T07:00:0{i}.000", "kind": k, "terminal": "PC-2", "message": "だめ"}, ensure_ascii=False) + "\n" for i, k in enumerate(rng.choices(["error", "warning", "op"], k=5)))}
    sheet = sc.made["梱包資材マスタ.sqlite3"]
    if n % 3 != 2:
        sheet += [['CREATE TABLE "アクセス権限" ("管理番号" INTEGER PRIMARY KEY, "ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)'],
                  *(['INSERT INTO "アクセス権限" VALUES (?,?,?,?,?)', *row] for row in [[1, "使う人", PC, ["Administrator", "AIM", "中板3,mode:fullaccess"][n // 3 % 3], 1], [2, "", "", "NS", 1], [3, "ほか", "PC-9", "機側", 0]])]
    if n % 4 != 3:
        sc.plant |= {f"家/NippouApp/sounds/{name}": "音" for name in rng.sample(SOUNDS, rng.choice([3, 6]))} | {"家/NippouApp/sounds/下/c.wav": "音"}
    if n % 3 != 1:
        sc.plant |= {"家/NippouGwRef/ライン毎目標.csv": GOALS[n % 4], "家/NippouGwRef/停止内訳.csv": STOPS[n // 2 % 4]}
    if n % 5 == 1:
        sc.conf |= {"wip_master_dir_2": f"{g.PLACE}/家/下", "wip_master_2_lot_file": "SIKALOT2.sqlite3", "gw_reference_dir": f"{g.PLACE}/家/NippouGwRef", "log_dir": f"{g.PLACE}/記録", "stop_reason_file": f"{g.PLACE}/家/下/停止内訳.csv"}
    if n % 5 == 2:
        sc.conf |= {"material_master_dir": "下/無い", "sound_file_saved": "ほか.mp3", "sound_file_print_reminder": "鳴らさない", "sound_file_daily_result": "無い.wav", "line_target_file": "目標.csv", "access_db_filename": "日報データ.accdb"}
    if n % 5 == 3:
        del sc.conf["access_dir"], sc.conf["local_backup_dir"]
        sc.conf["report_output_dir"] = "~/出力"
    kind = ["無し", "ある", "音も", "こわれた", "ほかの形", "まとめ", "音だけ", "空"][n % 8]
    if kind in ("ある", "音も"):
        sc.plant["配布設定/設定.json"] = json.dumps(given(rng, n), ensure_ascii=False)
    if kind in ("音も", "音だけ"):
        sc.plant |= {"配布設定/音/a.ogg": "音1", "配布設定/音/保存.wav": "音2"}
    if kind in ("こわれた", "ほかの形"):
        sc.plant["配布設定/設定.json"] = "{" if kind == "こわれた" else json.dumps(given(rng, n, format=2), ensure_ascii=False)
    if kind == "まとめ":
        sc.envs["ALLTOOLS_DISTRIBUTION_DIR"] = f"{g.PLACE}/まとめ"
        sc.plant["まとめ/日報複合ツール.json"] = json.dumps({"tools": {"nippou": given(rng, n, at="2026-08-02 09:00")}}, ensure_ascii=False)
    if kind == "空":
        sc.plant["配布設定/読む.txt"] = "x"


def settings_places(sc, count):
    """設定の画面・場所・配布設定・パスワード・フォルダを選ぶ窓・目標・停止内訳・直の時刻・権限。"""
    from nippou import distribution
    rng, pick, place = sc.rng, sc.rng.choice, sc.g.PLACE
    config = importlib.import_module("nippou.config")
    names = [item.key for item in distribution.ITEMS]
    key = {"now": KEY}
    page = lambda: sc.send("GET", "/settings")                                                             # noqa: E731
    page()
    sc.admin(sc.n % 3 != 2)
    sc.send("GET", "/api/settings/state")
    sc.rights() if sc.n % 2 else None
    dirs = [f"{place}/家/NippouGwRef", f"{place}/家/下", f"{place}/無い", f'"{place}/控え"', "~/家の中", "", "  ", f"{place}/出力1/", "~"]
    files = ["SIKALOT2.sqlite3", "日報データ.accdb", "x.txt", "a/b.sqlite3", "a\\b.db", "", "LS4LOT.SQLITE3", '"c.db"', "名前"]
    fixed = [f"{place}/家/下", f"{place}/家/下/目標.csv", "目標.csv", "目標.xlsx", "", f"{place}/無い", f"{place}/家/下/"]

    def choose(k):
        if k in ("line_target_file", "stop_reason_file"):
            return pick(fixed)
        return pick(files if k.endswith(("_file", "_filename")) else dirs + ["相対/下"] * k.startswith(("wip", "coil", "material", "transmission", "sound")))

    def bag(goods):
        return [["file", *pick([["目標 1.csv", pick(goods).encode(pick(["utf-8", "utf-8-sig", "cp932"]), "ignore")]] * 6 + [["空.csv", b" \r\n"], ["へん.csv", b"\xff\xfe\x81"], ["", b""]])]] if rng.random() < 0.93 else [["ほか", "a.csv", b"1"]]
    ways = ["paths"] * 9 + ["sounds"] * 2 + ["page"] * 5 + ["state"] * 2 + ["recheck", "export", "export", "export", "export", "reapply", "reapply", "remove", "word", "word", "word", "browse", "browse", "browse", "goal", "goal", "goal-up", "goal-up", "goal-up", "goal-in",
                                                                     "stop", "stop", "stop-up", "stop-up", "stop-up", "shift", "rights", "admin", "admin", "put", "put"]
    for _ in range(count):
        act, lock = pick(ways), pick([{}, {"password": key["now"]}, {"password": key["now"]}, {"password": "ちがう"}])
        if act == "page":
            page()
        elif act == "state":
            sc.send("GET", "/api/settings/state")
        elif act == "paths":
            some = rng.sample(config.PATH_KEYS, pick([1, 1, 1, 2, 3]))
            sc.send("POST", "/api/settings/paths", {**{k: choose(k) for k in some}, **lock, **pick([{}, {}, {"知らない": "x"}])})
        elif act == "sounds":
            sc.send("POST", "/api/settings/paths", pick([{f"sound_file_{k}": pick(["鳴らさない", "ほか.mp3", "x.exe", "a/b.wav", "", "B.WAV"]) for k in rng.sample(["saved", "error", "print_reminder", "pack_over"], 2)}] * 5 + [{}, None, [1]]))
        elif act == "recheck":
            sc.send("POST", "/api/settings/paths/recheck", {})
        elif act == "export":
            sc.send("POST", "/api/settings/distribution/export", {**lock, **pick([{"items": rng.sample(names, 8), "files": pick([[], [], ["sounds"]])}] * 6 + [{"items": names, "files": ["sounds"]}, {"items": ["terminal_line", "admin_password"]}, {"items": [], "files": []}, {"items": ["無い"]}, {"items": "x"}, {"items": [1]}, {"items": ["coil_master_file"]}])})
        elif act == "reapply":
            sc.send("POST", "/api/settings/distribution/reapply", lock)
        elif act == "remove":
            sc.send("POST", "/api/settings/distribution/remove", lock)
        elif act == "word":
            new = pick(["新しい鍵", "かぎ-2", KEY, "abc", ""])
            body = pick([{"current": key["now"], "new": new, "confirm": new}] * 3 + [{"current": "ちがう", "new": new, "confirm": new}, {"current": key["now"], "new": new, "confirm": "x"}, {"reset": True, "current": key["now"]}, {"reset": True}])
            got = sc.send("POST", "/api/settings/admin-password", body)
            if "error" not in got:
                key["now"] = body.get("new") or "配った鍵"
        elif act == "browse":
            sc.send("GET", "/api/fs/list", query=pick([{}, {"path": place + "/家"}, {"path": place + "/家/NippouGwRef"}, {"path": place + "/家/NippouGwRef/"}, {"path": place + "/無い"}, {"path": place + "/家/NippouGwRef/ライン毎目標.csv"}, {"path": "~"}, {"path": f' "{place}/PC1" '}, {"path": place + "/家/いっぱい"}]))
        elif act == "goal":
            sc.send("POST", "/api/settings/line-targets/" + pick(["template", "reload"]), {})
        elif act == "goal-up":
            sc.send("POST", "/api/settings/line-targets/upload", parts=bag(GOALS) + pick([[], [["apply", None, b"1"]], [["apply", None, b"1"]]]))
        elif act == "goal-in":
            sc.send("POST", "/api/settings/line-targets/import", {})
        elif act == "stop":
            sc.send("POST", "/api/settings/stop-reasons/" + pick(["template", "reload"]), {})
        elif act == "stop-up":
            sc.send("POST", "/api/settings/stop-reasons/upload", parts=bag(STOPS) + pick([[], [["apply", None, b"1"]], [["apply", None, b"1"]]]))
        elif act == "shift":
            sc.send("POST", "/api/settings/sync-shift", {})
        elif act == "rights":
            sc.send("POST", "/api/settings/access-rights", {})
        elif act == "admin":
            sc.admin(rng.random() < 0.7)
        else:
            sc.put(pick([{"家/NippouGwRef/停止内訳.csv": pick(STOPS)}, {"家/NippouGwRef/停止内訳.csv": ""}, {"家/NippouGwRef/ライン毎目標.csv": pick(GOALS)}, {"家/NippouGwRef/ライン毎目標.csv": None}, {"家/下": True, "無い": True}, {"家/NippouApp/sounds": None},
                         {"家/下/停止内訳.csv": STOPS[1], "家/下/ライン毎目標.csv": GOALS[1]}, {"配布設定/設定.json": json.dumps(given(rng, 0, items=8), ensure_ascii=False)}, {"配布設定": None}, {f"家/いっぱい/{i:03}.sqlite3": "x" for i in range(310)}, {"家/いっぱい/b/c.txt": "x", "家/いっぱい/A.db": "x", "家/いっぱい/x.ACCDB": "xy"},
                         {"PC1/logs/nippou/nippou_出来事_20260804_PC-9.jsonl": '{"id": "E1", "at": "2026-08-04T08:00:00", "kind": "error", "message": "x", "terminal": "PC-9"}\n'}]))


LINES = ["機側", "L-1", "AIM", "機側", "HVC", "中板", "トット"]


def make(g, rng, many, name, steps, lines=None):
    out = []
    for n in range(120 if many else 9):
        sc = Scene(g, rng, n, name, lines or LINES)
        globals().get(f"{steps.__name__}_before", lambda sc: None)(sc)
        with sc.running():
            seed(sc)
            steps(sc, rng.randrange(25, 50) if many else 28)
            out.append(sc.result())
    return {"場面": out}
