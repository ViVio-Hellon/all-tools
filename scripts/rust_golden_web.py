"""日8 画面の道の見本。本物の Flask に要求を順に送り、答え・手元DB・書いたファイル・記録を残す(`rust_golden.py` から使う)。

画面の HTML は長いので印だけを残す(`GOLDEN_FULL` で中身そのもの)。版・部品の印は、版を上げるたびに変わるので伏せる。
"""
from __future__ import annotations

import contextlib
import hashlib
import importlib
import json
import os
import sqlite3
import sys
import time
import datetime as datetime_module
from datetime import date, datetime, timedelta, timezone
from types import SimpleNamespace
from unittest import mock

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
        g.plant(root, {"PC1/runtime/user_config.json": json.dumps(self.conf, ensure_ascii=False).replace(g.PLACE, str(root))})
        envs = {"HOME": str(root / "家"), "USERPROFILE": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "PC1"), "NIPPOU_DIST_DIR": str(root / "配布設定"), "ALLTOOLS_LOCAL_DIR": str(root / "複合"), "COMPUTERNAME": PC}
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
                put(os, "getpid", lambda: 1)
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
        for p in sorted((root / "控え").rglob("*.sqlite3")) + sorted((root / "共有").glob("*.sqlite3")):
            out[p.relative_to(root).as_posix()] = g.send_rows(p) if p.parent.name == "共有" else g.hand_rows(p) if p.read_bytes()[:6] not in (b"", b"broken") else {}
        return out

    def files(self):
        full, root = bool(os.environ.get("GOLDEN_FULL")), self.root
        found = [p for top in ("出力1", "出力2", "速報", "月", "配布設定", "PC1/runtime", "PC1/data", "PC1/work", "控え") for p in sorted((root / top).rglob("*")) if p.is_file() and ".sqlite3" not in p.name and ".lock" not in p.name]
        return {p.relative_to(root).as_posix(): self.g.no_place(p.read_bytes().decode("utf-8", "replace"), root) if full or p.suffix == ".json" else hashlib.sha256(p.read_bytes()).hexdigest()[:16] for p in found}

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
            return g.no_place(json.loads(json.dumps(got.get_json())), self.root)
        text = got.get_data(as_text=True) if kind.startswith("text/") else hashlib.sha256(got.get_data()).hexdigest()
        if "html" in kind:
            text = self.hide(text)
            return text if os.environ.get("GOLDEN_FULL") else {"長さ": len(text), "印": hashlib.sha256(text.encode()).hexdigest()[:16]}
        return text

    def hide(self, text):
        conf = self.app.config
        label = importlib.import_module("nippou.app_config").version_label()
        return self.g.no_place(text.replace(conf["STATIC_STAMP"], "<印>").replace(label, "<版>").replace(conf["VERSION"], "<版>"), self.root)

    def send(self, method, path, body=None, *, query=None, after=None, heads=None):
        """1つの要求。答えの中身を返す。"""
        rng, now = self.rng, self.now
        now["at"] += after if after is not None else timedelta(seconds=rng.choice([1, 5, 61]), microseconds=7)
        now["mono"] += (after.total_seconds() if after is not None and after.total_seconds() > 0 else rng.choice([1.0, 5.0, 61.0]))
        self.says = [rng.choice(["OK:3", "OK:3", "OK:3", "OK:3", "ERRCODE=-2147217900|ERRDESC=構文エラー", "ERRCODE=3000|ERRDESC=ほか"]) for _ in range(5)]
        self.scripts.clear(), self.logs.clear()
        before, files = getattr(self, "last", None) or self.look(), getattr(self, "placed", None) or self.files()
        got = self.client.open(path, method=method, json=body if method != "GET" else None, query_string=query or {}, headers={"Host": "127.0.0.1", "X-Tool-Token": TOKEN, "X-Tab": "た1", **(heads or {})})
        answer = self.told(got)
        got.close()
        self.last, self.placed = self.look(), self.files()
        g = self.g
        self.steps.append({"act": method, "path": path, **({"query": query} if query else {}), **({"body": json.loads(json.dumps(body))} if method != "GET" else {}), **({"heads": heads} if heads else {}), "now": now["at"].isoformat(), "mono": now["mono"], "says": self.says,
                           "status": got.status_code, "kind": got.headers.get("Content-Type"), "told": g.enc(answer), "scripts": g.no_place(list(self.scripts), self.root),
                           "logs": g.no_place([[name, level, self.hide(text).split("\n")[0]] for name, level, text in self.logs if level != "DEBUG" and name not in g.FLOW_QUIET], self.root),
                           "db": {name: {k: v[2] if k in before.get(name, {}) else v for k, v in one.items() if before.get(name, {}).get(k) != v} for name, one in self.last.items() if one != before.get(name)},
                           "files": {k: self.placed.get(k) for k in sorted({*self.placed, *files}) if self.placed.get(k) != files.get(k)}})
        return got.get_json() if "json" in (got.headers.get("Content-Type") or "") else self.view

    def admin(self, on):
        """管理者モードを、合言葉なしで切り替える。"""
        importlib.import_module("nippou.work_context").get_context().admin = on
        self.steps.append({"act": "管理者", "on": on})

    def result(self):
        g = self.g
        return {"masters": {name: [[sql, *map(g.enc, values)] for sql, *values in one] for name, one in self.made.items()}, "conf": self.conf, "steps": json.loads(json.dumps(g.no_place(self.steps, self.root)))}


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
    dump = []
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


LINES = ["機側", "L-1", "AIM", "機側", "HVC", "中板", "トット"]


def make(g, rng, many, name, steps, lines=None):
    out = []
    for n in range(120 if many else 9):
        sc = Scene(g, rng, n, name, lines or LINES)
        with sc.running():
            seed(sc)
            steps(sc, rng.randrange(25, 50) if many else 28)
            out.append(sc.result())
    return {"場面": out}
