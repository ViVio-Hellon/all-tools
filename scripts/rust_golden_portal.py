"""入1〜入3 入口の画面の道の見本。本物の Flask に要求を順に送り、答え・DB・書いたファイル・記録を残す(`rust_golden.py` から使う)。

外のことはここで決める: 時刻・乱数・この PC の名前・裏の仕事(その場で済ませる)・4ツールの書き出し(決めた答え)。
"""
from __future__ import annotations

import importlib
import json
import logging
import os
import shutil
import sqlite3
import sys
import time
from datetime import datetime, timedelta
from pathlib import Path
from types import SimpleNamespace
from unittest import mock
from urllib.parse import quote, urlencode

TOKEN = "合言葉".encode().hex()
FIRST = "試験-はじめ"                                             # 変えていないときのパスワード(本物の既定は見本に書かない)
WORDS = ["試験-いま", "試験-つぎ", "みじか"[:2]]
#: 何も言わないときの頭(これと同じなら書かない)
HEADS = {"Content-Type": "application/json", "X-Content-Type-Options": "nosniff", "Content-Security-Policy": "frame-ancestors 'self'",
         "Referrer-Policy": "no-referrer", "Cache-Control": "no-store"}
LINES = ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板", "中板3", "コイル", "大板小板"]
MODULES = ("access_guide", "admin_password", "app_config", "awake_clock", "browser_tools", "catalog", "distribution", "guide_notice",
           "guide_store", "identity", "logging_utils", "remote_stop", "rights_store", "shared_db", "stop_mode", "tab_rights", "ui_memory",
           "user_settings", "web")


def portal(g):
    """入口の部品(1度だけ読む。記録の先は決めた所へ替える)。"""
    if "portal.web" not in sys.modules:
        home = g.fresh("portal_import")
        with mock.patch.dict(os.environ, {"ALLTOOLS_LOCAL_DIR": str(home), "ALLTOOLS_LOG_QUIET": "1"}):
            sys.path.insert(0, str(g.ROOT))
            importlib.import_module("portal.web")
            importlib.import_module("portal.stop_mode")
        for handler in list(logging.getLogger("portal").handlers):
            logging.getLogger("portal").removeHandler(handler)
            handler.close()
    return SimpleNamespace(**{name: sys.modules.get(f"portal.{name}") or importlib.import_module(f"portal.{name}") for name in MODULES})


class Now:
    """場面の時計。`time` と `datetime` の代わり。"""

    def __init__(self, at: datetime) -> None:
        self.wall, self.mono = at.timestamp(), 1000.0
        mine = self

        class Stamp(datetime):
            @classmethod
            def now(cls, tz=None):
                return cls.fromtimestamp(mine.wall, tz)
        self.datetime = Stamp
        self.time = SimpleNamespace(
            time=lambda: self.wall, monotonic=lambda: self.mono, sleep=lambda sec: None, localtime=time.localtime,
            strftime=lambda form, at=None: time.strftime(form, at or time.localtime(self.wall)))


class Inline:
    """その場で済ませる Thread / Timer。"""

    def __init__(self, *args, target=None, **kw) -> None:
        self.work = target or args[1]

    def start(self) -> None:
        self.work()

    def join(self, _limit=None) -> None: ...

    def is_alive(self) -> bool:
        return False


class Scene:
    def __init__(self, g, rng, n) -> None:
        self.g, self.rng, self.n, self.steps = g, rng, n, []
        self.p = portal(g)
        self.root = g.fresh("portal")
        self.bundle = self.root / "一式"
        self.view = ["desktop", "browser", "desktop"][n % 3]
        self.now = Now(datetime(2026, 8, 3, 6, 50) + timedelta(hours=rng.choice([0, 3, 8, 16, 40])))
        self.env = {"ALLTOOLS_LOCAL_DIR": str(self.root / "家" / "AllTools"), "XDG_DATA_HOME": str(self.root / "家"),
                    "LOGNAME": "user0", "ALLTOOLS_LOGIN_ID": "user1", "ALLTOOLS_PC_NAME": "PC-1", "ALLTOOLS_SHARED_DB_DIR": str(self.root / "共有"),
                    "ALLTOOLS_REMOTE_STOP_TIMES": "", "ALLTOOLS_SHELL": "1"}
        if self.view == "browser":
            self.env["ALLTOOLS_TOOL_URLS"] = json.dumps({"kanban": "http://127.0.0.1:5001/", "nippou": "http://127.0.0.1:5002/"})
        self.calm = n % 3 != 0                                  # 共有が切れない・壊れない場面
        self.exports, self.salt, self.fresh = {}, 0, 0
        self.before, self.seen = {}, {}
        for name in ("家", "共有", "共有2"):
            (self.root / name).mkdir()
        tools = self.bundle / "tools"
        shutil.copytree(g.ROOT / "portal" / "templates", self.bundle / "portal" / "templates")
        (self.bundle / "config").mkdir()
        shutil.copy(g.ROOT / "config" / "tools.json", self.bundle / "config" / "tools.json")
        app = {"app_id": "nlm.all-tools", "display_name": "日報複合ツール", "version": "9.8.7", "local_dir_name": "AllTools"}
        (self.bundle / "config" / "app.json").write_text(json.dumps(app, ensure_ascii=False), encoding="utf-8")
        for i, name in enumerate(("nippou", "kanban", "calendar", "inspection")):
            (tools / name / "config").mkdir(parents=True)
            (tools / name / "config" / "app.json").write_text(json.dumps({"version": f"{i + 1}.2.3", "app_id": f"t.{name}"}), encoding="utf-8")
        self.main, self.sent = self.root / "共有" / "梱包資材マスタ.sqlite3", self.root / "共有" / "伝送用ファイル.sqlite3"

    # ---- 外のことを変える(Rust の側も同じ順にする)
    def told(self, **step) -> None:
        self.steps.append(step)

    def place(self, path: Path) -> str:
        return path.relative_to(self.root).as_posix()

    def sql(self, path: Path, *lines) -> None:
        conn = sqlite3.connect(path)
        with conn:
            for text, values in lines:
                conn.execute(text, values)
        conn.close()
        self.told(sql=[self.place(path), [[t, list(v)] for t, v in lines]])

    def file(self, path: Path, text) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        if text is None:
            path.unlink(missing_ok=True)
        else:
            path.write_bytes(text.encode("utf-8"))
        self.told(file=[self.place(path), self.plain(text)])

    def move(self, a: Path, b: Path) -> None:
        a.rename(b)
        self.told(move=[self.place(a), self.place(b)])

    def wait(self, sec: float, asleep: float = 0) -> None:
        self.now.wall += sec
        self.now.mono += sec - asleep
        self.told(wait=[sec, sec - asleep])

    def who(self, login: str, pc: str) -> None:
        self.env.update(ALLTOOLS_LOGIN_ID=login, ALLTOOLS_PC_NAME=pc)
        os.environ.update(ALLTOOLS_LOGIN_ID=login, ALLTOOLS_PC_NAME=pc)
        self.told(who=[login, pc])

    def export(self, **given) -> None:
        self.exports = given
        self.told(exports=given)

    # ---- 送る
    def ask(self, method: str, path: str, body=None, query=None, **headers) -> None:
        sent = {"Host": "app.localhost", "X-Tool-Token": TOKEN, **{k.replace("_", "-"): v for k, v in headers.items()}}
        sent = {k: v for k, v in sent.items() if v is not None}
        raw = b""
        if body is not None:
            raw = body.encode("utf-8") if isinstance(body, str) else json.dumps(body, ensure_ascii=False).encode("utf-8")
            sent.setdefault("Content-Type", "application/json")
        where = quote(path) + ("?" + urlencode(query) if query else "")
        self.logs.clear()
        got = self.client.open(where, method=method, headers=sent, data=raw)
        head = {k: v for k, v in got.headers.items() if k not in ("Content-Length", "Allow")}
        told = {k: head.get(k) for k in {**HEADS, **head} if head.get(k) != HEADS.get(k)}
        text = got.get_data(as_text=True)
        more = {k: v for k, v in sent.items() if (k, v) not in (("Host", "app.localhost"), ("X-Tool-Token", TOKEN))}
        more.update({k: None for k in ("Host", "X-Tool-Token") if k not in sent})      # 付けなかった頭
        step = {"ask": [method, path, query or {}, more,
                        self.plain(raw.decode("utf-8"))], "status": got.status_code, "answer": self.short(path, text, got.mimetype)}
        if told:
            step["head"] = self.plain(told)
        if self.logs:
            step["logs"] = self.plain(list(self.logs))
        if self.quits:
            step["quit"] = len(self.quits)
            self.quits.clear()
        changed = self.changed()
        if changed:
            step["files"] = changed
        self.steps.append(step)
        self.last = got.get_json(silent=True) if got.mimetype == "application/json" else None

    def plain(self, value):
        """試すたびに変わる場所だけを消す(`\\n` や `配布設定\\…` の `\\` は、そのまま残す)。"""
        if isinstance(value, str):
            return value.replace(str(self.root), "<場所>")
        if isinstance(value, dict):
            return {k: self.plain(v) for k, v in value.items()}
        return [self.plain(v) for v in value] if isinstance(value, (list, tuple)) else value

    def short(self, path: str, text: str, mime: str):
        """本文。JSON は、前に出した同じ欄の値と同じなら `=` とだけ書く(書き方そのものは、印で比べる)。"""
        text = self.plain(text)
        if mime != "application/json":
            return text if len(text) < 1500 or os.environ.get("GOLDEN_FULL") else {"長さ": len(text), "印": self.g.hashlib.sha1(text.encode()).hexdigest()}
        value = json.loads(text)
        if not isinstance(value, dict):
            return value
        if "pid" in value:
            value["pid"] = 0
        out = {}
        for key, v in value.items():
            same = self.seen.get(key) == v and len(json.dumps(v)) > 40
            self.seen[key] = v
            out[key] = "=" if same else v
        return out

    def changed(self) -> dict:
        now = {}
        for top in ("家", "共有", "共有2", "一式/配布設定"):
            for path in sorted((self.root / top).rglob("*")) if (self.root / top).is_dir() else []:
                if not path.is_file() or path.name.endswith(("-wal", "-shm", "-journal")):
                    continue
                now[self.place(path)] = self.dump(path) if path.suffix in (".sqlite3", ".あと") else self.plain(path.read_bytes().decode("utf-8", "replace"))
        cache = "家/AllTools/data/tab_rights_cache.json"
        if cache in now:                                        # ファイルの大きさと日時は、動かすたびに違う
            value = json.loads(now[cache])
            now[cache] = json.dumps({**value, "stamp": len(value.get("stamp") or [])}, ensure_ascii=False)
        out = {k: v for k, v in now.items() if self.before.get(k) != v}
        out.update({k: None for k in self.before if k not in now})
        self.before = now
        return out

    def dump(self, path: Path):
        try:
            conn = sqlite3.connect(f"file:{quote(str(path))}?mode=ro", uri=True)
            found = {}
            for name, text in conn.execute("SELECT name, sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").fetchall():
                found[name] = [text, [list(r) for r in conn.execute(f'SELECT * FROM "{name}"')]]
            conn.close()
            return found
        except sqlite3.Error:
            return "読めない"

    # ---- 動かす
    def run(self, play) -> dict:
        p, rng = self.p, self.rng
        self.logs, self.quits, self.last = [], [], None

        class Ear(logging.Handler):
            def emit(_self, record) -> None:                    # noqa: N805
                self.logs.append([record.name, record.levelname, record.getMessage()])
        ear, log = Ear(), logging.getLogger("portal")
        disabled = logging.root.manager.disable
        logging.disable(logging.NOTSET)
        log.addHandler(ear)

        def tool(one):
            ok, message, reason, applied, kept, files = self.exports.get(one.id, [False, "既定のまま", "nothing", [], [], None])
            if files is not None:
                path = Path(one.dir) / "配布設定" / "設定.json"
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_text(files, encoding="utf-8")
            return p.distribution.Result(ok, message, reason, applied=list(applied), carried=list(kept))

        def salt(size):
            self.salt += 1
            return bytes([self.salt % 256] * size)

        def fresh():
            self.fresh += 1
            return SimpleNamespace(hex=f"{self.fresh:032x}")
        thread = SimpleNamespace(**{k: getattr(p.web.threading, k) for k in ("Lock", "RLock", "Condition", "Event")}, Thread=Inline, Timer=Inline)
        clean = {k: v for k, v in os.environ.items() if not k.startswith(("ALLTOOLS_", "LOCALAPPDATA", "USERNAME", "COMPUTERNAME", "NIPPOU_",
                                                                       "KANBAN_", "CALENDAR_", "INSPECTION_"))}
        t = self.now.time
        patches = [mock.patch.dict(os.environ, {**clean, **self.env}, clear=True), mock.patch.object(p.app_config, "APP_ROOT", self.bundle),
                   mock.patch.object(p.app_config, "CONFIG_PATH", self.bundle / "config" / "app.json"),
                   mock.patch.object(p.app_config, "_cache", None), mock.patch.object(p.catalog, "_cache", None),
                   mock.patch.object(p.catalog, "CATALOG_PATH", self.bundle / "config" / "tools.json"),
                   mock.patch.object(p.web, "PORTAL_DIR", self.bundle / "portal"), mock.patch.object(p.web, "threading", thread),
                   mock.patch.object(p.web, "time", t), mock.patch.object(p.web.awake_clock, "now", t.monotonic),
                   mock.patch.object(p.web, "store", p.rights_store.Store()), mock.patch.object(p.web, "close_ask", p.web.CloseAsk()),
                   mock.patch.object(p.web, "_shutdown_hook", lambda: self.quits.append(1)),
                   mock.patch.object(p.rights_store, "time", t), mock.patch.object(p.rights_store, "threading", thread),
                   mock.patch.object(p.shared_db, "time", t), mock.patch.object(p.user_settings, "time", t),
                   mock.patch.object(p.admin_password, "time", t), mock.patch.object(p.admin_password, "session", p.admin_password.Session()),
                   mock.patch.object(p.admin_password, "DEFAULT_PASSWORD", FIRST),
                   mock.patch.object(p.admin_password, "secrets", SimpleNamespace(token_bytes=salt)),
                   mock.patch.object(p.guide_store, "_time", t), mock.patch.object(p.guide_store, "datetime", self.now.datetime),
                   mock.patch.object(p.stop_mode, "time", t), mock.patch.object(p.stop_mode, "_admin_cache", {"at": -1e9, "value": (False, "")}),
                   mock.patch.object(p.remote_stop, "time", t), mock.patch.object(p.remote_stop, "uuid", SimpleNamespace(uuid4=fresh)),
                   mock.patch.object(p.remote_stop, "_setup", p.remote_stop.Setup()), mock.patch.object(p.remote_stop, "_settle", lambda: None),
                   mock.patch.object(p.distribution, "export_tool", tool), mock.patch.object(p.app_config, "time", t),
                   mock.patch.object(p.distribution, "_now", lambda: datetime.fromtimestamp(self.now.wall).strftime("%Y/%m/%d %H:%M:%S"))]
        try:
            for one in patches:
                one.start()
            p.guide_store.reset()
            p.web.forget_screens()
            p.remote_stop.reset()
            p.stop_mode.configure()
            play(self, rng)
        finally:
            for one in reversed(patches):
                one.stop()
            log.removeHandler(ear)
            logging.disable(disabled)
        return {"view": self.view, "at": self.start, "urls": self.env.get("ALLTOOLS_TOOL_URLS", ""), "steps": self.steps}

    def begin(self) -> None:
        """入口を組み立てる(ここより前の準備は、起動の前からあった物)。"""
        p = self.p
        self.start = self.now.wall
        self.logs.clear()
        p.app_config.ensure_local_dirs()
        p.distribution.apply_on_start()
        blocked = p.stop_mode.startup_block()
        app = p.web.create_app(token=TOKEN, bridge=True, view=self.view)
        self.client = app.test_client()
        p.web.store.sync_in_background()
        self.told(begin=self.plain(blocked), logs=self.plain(list(self.logs)), files=self.changed())


# ==================================================================
# 何を送るか
# ==================================================================
RIGHTS = "タブ表示権限"
MAKE_RIGHTS = f'CREATE TABLE "{RIGHTS}" ("管理番号" INTEGER PRIMARY KEY AUTOINCREMENT, "ログインID" TEXT, "PC名" TEXT, "表示タブ" TEXT, "既定タブ" TEXT, "有効" INTEGER, "備考" TEXT)'
TABS = ["日報", "日報, 看板", "すべて", "ｶﾝﾊﾞﾝ", "点検表・暦", "日報 在庫", "日ほう", "", "calendar;kanban", "ALL", "看 板, 点検表印刷", "カレンター"]
PEOPLE = [("user1", ""), ("", "PC-1"), ("user1", "PC-1"), ("ＵＳＥＲ１", ""), ("", "pc-1"), ("user2", "PC-1"), ("user2", ""), ("", "PC-2"), ("", ""), (" user1 ", None)]
NOTICE = [("ID", "TEXT"), ("有効", "INTEGER"), ("ライン", "TEXT"), ("直", "TEXT"), ("曜日", "TEXT"), ("タイミング", "TEXT"), ("時刻", "TEXT"), ("分", "INTEGER"),
          ("表示文", "TEXT"), ("確認の文", "TEXT"), ("ボタン", "TEXT"), ("大きさ", "TEXT"), ("色", "TEXT"), ("名前を選ぶ", "INTEGER"), ("過ぎても出す", "INTEGER"),
          ("開始日", "TEXT"), ("終了日", "TEXT"), ("並び", "INTEGER")]
CELLS = {
    "ID": ["点検", "掃除", "", "点検", "Ａ案内", "b"], "有効": [1, 1, 1, None, 0, "いいえ", "×", ""],
    "ライン": ["", "機側", "", "L-1", "NS1,機側", "中板", "中板3", "PC-1", "pc-1", "PC-2、機側", "きがわ", "ＨＶＣ"],
    "直": ["", "", "1直", "2直", "1直,3直", "日勤", "３", "1,2,3", "4直", "夜"], "曜日": ["", "", "", "月", "月,水,金", "平日", "土日", "毎日", "月〜水", "金~月", "月水金", "火曜日", "ほか", "月〜夜"],
    "タイミング": ["", "", "直の始まり", "時刻", "直の終わり前", "あと"], "時刻": ["", "", "", "14:30", "7", "２３：１５", "6時40分", "25:00", "14:3x"],
    "分": [None, None, 30, "15", "x", -5, 600, "１０"], "表示文": ["計量器の点検", "床を掃く", "", " 空きを見る ", "2行\n目"], "確認の文": ["", "済みですか？", None],
    "ボタン": ["", "済み", "ＯＫ"], "大きさ": ["", "大", "中", "小", "特大"], "色": ["", "注意", "警告", "案内", "緑"], "名前を選ぶ": [1, 0, None, "なし"],
    "過ぎても出す": [1, 1, 0, None], "開始日": ["", "", "", "2026-08-01", "2026/8/5", "2026年8月3日", "8月"], "終了日": ["", "", "", "2026-08-31", "2026.08.02", "x"],
    "並び": [None, 1, 2, "3.7", "x"]}


def notice_row(rng, clean=False) -> dict:
    row = {k: rng.choice(v) for k, v in CELLS.items()}
    if clean:
        row.update(rng.choice([
            {"タイミング": "", "時刻": ""}, {"タイミング": "時刻", "時刻": rng.choice(["14:30", "7", "23:15"])}, {"タイミング": "", "時刻": "8:10"},
            {"タイミング": "直の終わり前", "時刻": "", "分": 30}]))
        row.update({"表示文": row["表示文"] or "見る", "ライン": rng.choice(["", "機側", "", "PC-1", "L-1,機側"]), "直": rng.choice(["", "1直", "2直", "1,3"]),
                    "開始日": rng.choice(["", "2026-08-01"]), "終了日": rng.choice(["", "2026-08-31"]), "曜日": rng.choice(["", "", "平日", "月,火"]),
                    "有効": rng.choice([1, 1, 1, None, 0]), "大きさ": rng.choice(["", "大", "中", "小"]), "色": rng.choice(["", "注意", "警告", "案内"]),
                    "名前を選ぶ": rng.choice([1, 0, None]), "並び": rng.choice([None, 1, 2, "3"])})
    return row


def make_notice(rng, count, clean=None, skip=()) -> list:
    names = [(n, k) for n, k in NOTICE if n not in skip]
    lines = [("CREATE TABLE \"案内表示\" (" + ", ".join(f'"{n}" {k}' for n, k in names) + ")", [])]
    for _ in range(count):
        row = notice_row(rng, rng.random() < 0.6 if clean is None else clean)
        lines.append((f"INSERT INTO \"案内表示\" VALUES ({', '.join('?' for _ in names)})", [row[n] for n, _ in names]))
    return lines


def make_rights(rng, count) -> list:
    lines = [(MAKE_RIGHTS, [])]
    for _ in range(count):
        login, pc = rng.choice(PEOPLE)
        lines.append((f'INSERT INTO "{RIGHTS}" ("ログインID", "PC名", "表示タブ", "既定タブ", "有効", "備考") VALUES (?,?,?,?,?,?)',
                      [login, pc, rng.choice(TABS), rng.choice(["", "日報", "看板", "点検表", "なぞ", None]), rng.choice([1, 1, 1, 0, None, -1]), rng.choice(["", "1ライン", None])]))
    return lines


def make_access(rng, name="アクセス権限") -> list:
    columns = rng.choice([("ログインID", "PC名", "権限", "有効"), ("ログインＩＤ", "ＰＣ名", "権限"), ("UserName", "端末", "権限", "有効"), ("PC名", "権限")])
    lines = [(f'CREATE TABLE "{name}" (' + ", ".join(f'"{c}"' for c in columns) + ")", [])]
    for _ in range(rng.randint(1, 7)):
        login, pc = rng.choice(PEOPLE)
        row = {"権限": rng.choice(["Administrator", "ａdministrator、機側", "機側", "L-1", "中板3", "mode:field", "コイル", "機側,NS1", "", None, "L-1 / HVC", "大板小板"]),
               "有効": rng.choice([1, 1, 1, "", None, 0, "無効", "×"])}
        cells = [row[c] if c in row else (pc if c in ("PC名", "ＰＣ名", "端末") else rng.choice([login, f"ALUMI\\{login}" if login else login])) for c in columns]
        lines.append((f"INSERT INTO \"{name}\" VALUES ({', '.join('?' for _ in columns)})", cells))
    return lines


def make_times(rng) -> list:
    lines = [('CREATE TABLE "時間用" ("直" TEXT, "開始" TEXT, "終了" TEXT, "対象ライン" TEXT)', [])]
    for shift, a, b in (("1", "7:00", "15:00"), ("2", "15:00", "22:50"), ("3", "22:50", "7:00"), ("昼", "8:00", "17:00"), ("４", "8:30", "17:15")):
        if rng.random() < 0.85:
            lines.append(('INSERT INTO "時間用" VALUES (?,?,?,?)', [shift, a, b, rng.choice(["", None, ""])]))
        if rng.random() < 0.3:
            lines.append(('INSERT INTO "時間用" VALUES (?,?,?,?)', [shift, rng.choice(["6:30", "7:10", "x"]), b, rng.choice(["機側", "LS、AIM", "MARU", "NS1/HVC", "L1"])]))
    return lines


def people(rng) -> list:
    lines = [('CREATE TABLE "班員名簿" ("名前" TEXT, "班" TEXT)', [])]
    return lines + [('INSERT INTO "班員名簿" VALUES (?,?)', [name, rng.choice(["A班", "B班", None, " A班 "])]) for name in ("試験-一", "試験-二", " 試験-三 ", "", None)]


def prepare(sc, rng) -> None:
    """起動の前からある物。"""
    data = sc.root / "家" / "AllTools" / "data" / "user_settings.json"
    pick = rng.random()
    if pick < 0.15 and not sc.calm:
        sc.file(data, rng.choice(["{こわれ", "[]", "\ufeff{}"]))
    elif pick < 0.6:
        got = {"theme_default": rng.choice(["dark", "light", "青"]), "first_contact_min": rng.choice([5, 9, 0, True, "3"]),
               "python_tools": rng.choice([[], ["kanban"], ["nippou", "なぞ"], "x"]), "覚え": 1}
        if rng.random() < 0.4:
            got["shared_db_dir"] = str(rng.choice(["@共有2", "@無い所"]))
        sc.file(data, json.dumps({k: str(sc.root / v[1:]) if isinstance(v, str) and v.startswith("@") else v for k, v in got.items()}, ensure_ascii=False))
    if sc.calm or rng.random() < 0.7:
        sc.sql(sc.main, *(make_rights(rng, rng.choice([0, 1, 3, 6])) if rng.random() < 0.8 else []), *(make_access(rng) if rng.random() < 0.7 else []),
               *(people(rng) if rng.random() < 0.6 else []), *(make_notice(rng, rng.choice([1, 3, 6]), skip=rng.choice([(), (), ("並び", "色")])) if rng.random() < 0.7 else []),
               ("CREATE TABLE 覚え (x)", []))
    if rng.random() < 0.6:
        sc.sql(sc.sent, *(make_times(rng) if rng.random() < 0.8 else []), *(make_access(rng, rng.choice(["アクセス権限", "ｱｸｾｽ権限"])) if rng.random() < 0.4 else []),
               *(make_notice(rng, 2) if rng.random() < 0.4 else []), ("CREATE TABLE 覚え (x)", []))
    if rng.random() < 0.4:                                      # 前の版から上げた端末(画面の覚えがまだ無い)
        sc.file(sc.root / "家" / "AllTools" / "logs" / "portal_20260801.log", rng.choice(["2026-08-01 08:00:00,000 INFO [portal.web] 起動\n", "2026-12-31 08:00:00,000\n", "x"]))
    nippou = sc.root / "家" / "NippouTool" / "runtime"
    if rng.random() < 0.3:
        sc.file(nippou / "user_config.json", json.dumps({"terminal_line": rng.choice(["機側", "中板", "ほか", 5]), "terminal_maru_sub": rng.choice(["3", "", None])}))
    if rng.random() < 0.35:
        overdue(sc, rng, nippou)
    if rng.random() < 0.3:
        shipped(sc, rng)


def overdue(sc, rng, nippou=None) -> None:
    items = [{"key_text": f"2026年8月{d}日 機側 2直", "workers": rng.choice([["試験-一"], [], ["試験-一", "試験-二"]]), "days": rng.choice([3, 5])} for d in rng.sample(range(1, 4), rng.randint(0, 2))]
    sc.file((nippou or sc.root / "家" / "NippouTool" / "runtime") / "overdue_errors.json", rng.choice([json.dumps({"items": items + ["x"]}), json.dumps({"items": items}), "こわれ"]))


def shipped(sc, rng, name=None) -> None:
    """配られた設定。"""
    at = rng.choice(["2026/08/01 10:00:00", "2026-07-01 09:00", "", "2027/01/01 00:00:00"])
    tools = {t: {"settings": {"folder": "x", "admin_password": "y", "dark": True}, "labels": {"folder": "フォルダ"}, "created_at": rng.choice([at, "2026/08/02 10:00:00"]),
                 "version": rng.choice(["1.2.3", "0.9.0"])} for t in rng.sample(["nippou", "kanban", "calendar", "inspection"], rng.randint(0, 3))}
    hashed = sc.p.admin_password._encode(rng.choice(WORDS), b"0" * 16)
    settings = {k: v for k, v in {"shared_db_dir": str(sc.root / rng.choice(["共有", "共有2"])), "shared_db_name": rng.choice(["", "", "", "別.sqlite3"]),
                                  "admin_password": rng.choice([hashed, WORDS[0], ""]), "ほか": 1}.items() if rng.random() < 0.7}
    text = json.dumps({"format": rng.choice([1, 1, 1, 2]), "created_at": at, "created_on": "PC-9", "version": "1.0.0", "settings": settings, "tools": tools}, ensure_ascii=False)
    sc.file(sc.bundle / "配布設定" / (name or rng.choice(["日報複合ツール.json", "日報複合ツール.json", "統合ツール.json"])), rng.choice([text] * 6 + ["{こわれ", "[]"]))


def exporting(sc, rng) -> None:
    out = {}
    for t in ("nippou", "kanban", "calendar", "inspection"):
        made = json.dumps({"settings": {"folder": f"{t}の所", "password": "x", "keep": False}, "labels": {"folder": "フォルダ"}, "created_at": "2026/08/03 08:00:00",
                           "created_on": "PC-1", "app_version": "1.2.3"}, ensure_ascii=False)
        out[t] = rng.choice([[True, "書きました", "", ["フォルダ"], rng.choice([[], ["音"]]), made], [False, "既定のまま", "nothing", [], [], None],
                             [False, "書けません", "failed", [], [], None], [True, "書きました", "", [], [], "{こわれ"]])
    sc.export(**out)


def rule_of(sc, rng) -> dict:
    """いま画面に出ている行の1つ(無ければ作りもの)。"""
    rules = (sc.seen.get("rules") or []) if isinstance(sc.seen.get("rules"), list) else []
    return dict(rng.choice(rules)) if rules else {"key": 1, "login_id": "user1", "pc_name": "", "tabs": "日報", "default_tab": "", "enabled": True, "note": ""}


def press_rights(sc, rng) -> None:
    what = rng.choice(["add", "add", "save", "save", "save", "delete", "create-table", "sync", "other"])
    ids = rng.sample(["nippou", "kanban", "calendar", "inspection"], rng.randint(0, 4)) + rng.choice([[], ["無い"]])
    login, pc = rng.choice(PEOPLE)
    made = {"login_id": login, "pc_name": pc or "", "tab_ids": ids, "default_tab": rng.choice(["", "nippou", "看板", "なぞ"]), "enabled": rng.random() < 0.8, "note": rng.choice(["", " 覚え "])}
    if rng.random() < 0.15:
        made.pop("tab_ids")
        made["tabs"] = "日報、なぞ"
    if what == "other":                                         # ほかの人が先に直す
        if sc.main.is_file() and RIGHTS in (sc.dump(sc.main) or {}):
            sc.sql(sc.main, rng.choice([(f'UPDATE "{RIGHTS}" SET "備考"=? WHERE rowid=?', ["ほかの人", rng.randint(1, 4)]), (f'DELETE FROM "{RIGHTS}" WHERE rowid=?', [rng.randint(1, 4)])]))
        return
    if what in ("sync", "create-table"):
        return sc.ask("POST", f"/api/rights/{what}", {})
    if what == "add":
        return sc.ask("POST", "/api/rights/add", made)
    was = rule_of(sc, rng)
    body = {"key": was["key"], "was": {k: was[k] for k in ("login_id", "pc_name", "tabs", "default_tab", "enabled", "note") if rng.random() < 0.95}}
    if rng.random() < 0.08:
        body["key"] = rng.choice([99, "x", None])
    if what == "save":
        body.update({k: was[k] for k in ("login_id", "pc_name", "default_tab", "enabled")} if rng.random() < 0.5 else made)
        body["tab_ids"], body["note"] = (was.get("tab_ids", ids) if rng.random() < 0.5 else ids), "直した"
    sc.ask("POST", f"/api/rights/{what}", body)


def press_notice(sc, rng) -> None:
    what = rng.choice(["add", "add", "save", "save", "delete", "import-old", "line", "line", "other"])
    values = notice_row(rng, rng.random() < 0.7)
    if what == "other":
        if sc.main.is_file() and "案内表示" in (sc.dump(sc.main) or {}):
            sc.sql(sc.main, rng.choice([('UPDATE "案内表示" SET "表示文"=? WHERE rowid=?', ["ほかの人の文", rng.randint(1, 3)]), ('DELETE FROM "案内表示" WHERE rowid=?', [rng.randint(1, 3)])]))
        return
    if what == "import-old":
        return sc.ask("POST", "/api/notice/import-old", {})
    if what == "line":
        return sc.ask("POST", "/api/notice/line", {"line": rng.choice(["機側", "", "中板3", "ほか", "L-1", "トット", None])})
    if what == "add":
        return sc.ask("POST", "/api/notice/add", {"values": {**values, "なぞ": 1}})
    rows = [r for r in sc.seen.get("rows") or [] if isinstance(r, dict) and "__行" in r]
    row = dict(rng.choice(rows)) if rows else {"__行": 1}
    body = {"key": row["__行"] if rng.random() < 0.93 else rng.choice([99, "x"]), "was": {k: v for k, v in row.items() if k != "__行"}}
    if what == "save":
        body["values"] = {**body["was"], "表示文": "直した文", **({"直": "2直"} if rng.random() < 0.5 else values)}
    sc.ask("POST", f"/api/notice/{what}", body)


def press_ack(sc, rng) -> None:
    sc.ask("GET", "/api/notice/due", query={"page": "a"})
    got = sc.last or {}
    if not got.get("notice"):
        return
    body = {"id": got["notice"]["id"], "report_date": got["report_date"], "shift": got["shift"], "worker": rng.choice(["試験-一", " 試験 二 ", "", "試験-一"])}
    if rng.random() < 0.1:
        body["shift"] = "0直"
    sc.ask("POST", "/api/notice/ack", body)


def press_settings(sc, rng) -> None:
    sc.ask(*rng.choice([
        lambda: ("POST", "/api/settings/theme", {"theme": rng.choice(["dark", "light", "x"])}),
        lambda: ("POST", "/api/settings/first-contact", {"minutes": rng.choice([5, "12", 0, 61, "x", None, " 7 ", 3.5])}),
        lambda: ("POST", "/api/settings/engine", {"tool": rng.choice(["nippou", "kanban", "inspection", "portal", "無い", None]), "python": rng.choice([True, False, "x"])}),
        lambda: ("POST", "/api/settings/location", {"folder": rng.choice(["", "", str(sc.root / "共有"), str(sc.root / "共有"), " ", str(sc.root / rng.choice(["共有2", "無い所", "共有"]))]),
                                                    "name": rng.choice(["", "", "", "梱包資材マスタ.sqlite3", "a/b.sqlite3", "別.sqlite3"])}),
        lambda: ("POST", "/api/settings/password", {"current": rng.choice([FIRST, *WORDS, *WORDS]), "new": rng.choice([*WORDS, *WORDS, "かえた-ことば"]),
                                                    "confirm": rng.choice([WORDS[1], WORDS[0], "かえた-ことば"])}),
        lambda: ("GET", "/api/settings"),
    ])())


def unlock(sc, rng) -> None:
    for word in rng.sample([FIRST, WORDS[0], WORDS[1], "かえた-ことば"], 4):
        sc.ask("POST", "/api/settings/auth", {"password": word})
        if (sc.last or {}).get("admin") or (sc.last or {}).get("error", {}).get("code") == "settings_unreadable":
            return


def press_shape(sc, rng) -> None:
    """守り・画面・知らない道。"""
    sc.ask(*(rng.choice([
        lambda: ("GET", "/"), lambda: ("GET", "/api/health"), lambda: ("GET", "/api/tabs"), lambda: ("GET", "/api/control"), lambda: ("GET", "/api/無い"), lambda: ("GET", "/無い"),
        lambda: ("GET", "/static/無い.css"), lambda: ("POST", "/api/tabs", {}), lambda: ("GET", "/api/ui-memory"), lambda: ("POST", "/api/ui-memory", {"set": {"alltools.lastTab": rng.choice(["nippou", "settings", "kanban"])}}),
        lambda: ("POST", "/api/log/client", {"level": rng.choice(["error", "info"]), "message": "画面の\n字", "where": rng.choice(["a.js:3", ""])}), lambda: ("POST", "/api/log/client", "こわれ"),
        lambda: ("POST", "/api/alive", {"page": rng.choice(["a", "b"]), "hidden": rng.random() < 0.4, "leaving": rng.random() < 0.3}), lambda: ("POST", "/api/alive", "[1]"),
        lambda: ("GET", "/api/close-ask", None, {"page": "a"}), lambda: ("POST", "/api/close-answer", {"page": "a", "seq": 0, "state": rng.choice(["ok", "working", "refused", "x"])}),
        lambda: ("GET", "/api/tools/status", None, {"ids": "nippou"}), lambda: ("POST", f"/api/tools/{rng.choice(['nippou', 'kanban', 'calendar', '無い'])}/open", {}),
        lambda: ("POST", "/api/shutdown", rng.choice([{"check": True}, {}, {"force": True}]))])()),)


def press_guard(sc, rng) -> None:
    path, more = rng.choice(["/", "/api/tabs", "/api/health", "/api/alive"]), rng.choice([
        {"Host": "evil.example"}, {"Host": "127.0.0.1:99"}, {"Sec_Fetch_Site": "cross-site"}, {"Sec_Fetch_Site": "same-origin"}, {"X_Tool_Token": "ちがう".encode().hex()},
        {"X_Tool_Token": None}, {"Sec_Fetch_Site": "none"}])
    sc.ask("POST" if path.endswith("alive") else "GET", path, None, rng.choice([None, {"t": TOKEN}, {"t": "x"}]), **more)


def press_ship(sc, rng) -> None:
    what = rng.choice(["export", "export-all", "export-all", "remove", "reapply", "file", "tools"])
    if what == "file":
        return shipped(sc, rng)
    if what == "tools":
        exporting(sc, rng)
        what = "export-all"
    sc.ask("POST", f"/api/distribution/{what}", {})


def press_stop(sc, rng) -> None:
    request = sc.root / "共有" / "日報複合ツール_管理者以外停止"
    sc.ask(*rng.choice([
        lambda: ("GET", "/api/remote-stop"), lambda: ("GET", "/api/remote-stop"),
        lambda: ("POST", "/api/remote-stop/start", {"password": rng.choice([FIRST, *WORDS[:2], ""]), "reason": rng.choice(["", "入れ替え", "あ" * 300])}),
        lambda: ("POST", "/api/remote-stop/clear", {"password": rng.choice([FIRST, *WORDS[:2]])}),
        lambda: ("GET", "/api/remote-stop/screen", None, {"page": "a", "unsaved": '["入力の途中"]'}), lambda: ("POST", "/api/remote-stop/flushed", {})])())
    if rng.random() < 0.3 and (sc.root / "共有").is_dir():
        now = sc.now.wall
        sc.file(request / "稼働中" / f"PC-{rng.randint(1, 3)}.json", json.dumps({
            "pc": rng.choice(["PC-1", "PC-2"]), "login": "user2", "app": "日報", "kind": "desktop", "version": "1.0.0", "state": rng.choice(["running", "waiting", "stopped", "なぞ"]),
            "detail": "入力", "beat_at": now - rng.choice([5, 500]), "request_id": rng.choice(["", f"{1:032x}"])}, ensure_ascii=False))


def press_world(sc, rng) -> None:
    """外で起きること。"""
    what = rng.choice(["wait", "wait", "wait", "long", "who", "lost", "broken", "settings", "overdue", "overdue"])
    if what == "wait":
        sc.wait(rng.choice([1, 31, 60, 600]))
    elif what == "long":
        sc.wait(rng.choice([3600 * 4, 3600 * 8, 3600 * 24 + 7, 3600 * 24 * 3]), rng.choice([0, 3000]))
    elif what == "who":
        sc.who(*rng.choice([("user1", "PC-1"), ("user2", "PC-2"), ("", "PC-1"), ("user1", "PC-9")]))
    elif what in ("lost", "broken", "settings") and sc.calm:
        return
    elif what == "lost":
        here, away = sc.root / "共有", sc.root / "切れた共有"
        if here.is_dir() != away.is_dir():
            sc.move(*((here, away) if here.is_dir() else (away, here)))
    elif what == "broken":
        for name in ("梱包資材マスタ.sqlite3", "伝送用ファイル.sqlite3"):
            path = sc.root / "共有" / name
            if path.is_file() and rng.random() < 0.5:
                sc.move(path, path.with_suffix(".あと"))
            elif path.with_suffix(".あと").is_file():
                sc.move(path.with_suffix(".あと"), path)
    elif what == "settings":
        path = sc.root / "家" / "AllTools" / "data" / "user_settings.json"
        aside = path.with_name("控え.json")
        if aside.is_file():
            sc.move(aside, path)
        elif path.is_file():
            sc.move(path, aside)
            sc.file(path, "{こわれ")
    else:
        overdue(sc, rng)


PRESSES = [(press_rights, 5), (press_notice, 5), (press_ack, 4), (press_settings, 4), (press_shape, 5), (press_guard, 1), (press_ship, 3), (press_stop, 3), (press_world, 5), (unlock, 1)]


def play(sc, rng) -> None:
    prepare(sc, rng)
    sc.begin()
    sc.ask("GET", "/")
    sc.ask("GET", "/api/tabs")
    sc.ask("GET", "/api/control")
    if rng.random() < 0.8:
        unlock(sc, rng)
    sc.ask("GET", "/api/settings")
    sc.ask("GET", "/api/notice/settings")
    names, weights = zip(*PRESSES)
    for _ in range(40):
        rng.choices(names, weights)[0](sc, rng)
        if rng.random() < 0.15:
            sc.ask("GET", "/api/notice/checks", query=rng.choice([None, {"days": "3"}, {"days": "x"}, {"days": "400"}]))
        if rng.random() < 0.1:
            sc.ask("GET", "/api/notice/settings")


def make(g, rng, many):
    return [Scene(g, rng, n).run(play) for n in range(150 if many else 15)]
