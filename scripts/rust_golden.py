# -*- coding: utf-8 -*-
"""Python の答えを「見本」に固める(Rust 版の業務の処理が同じ答えを出すかを確かめるため)

    python scripts/rust_golden.py            見本を作り直す(src-tauri/biz/tests/golden/)
    python scripts/rust_golden.py --check    いまの Python の答えと、置いてある見本が同じかを見る(違えば 1)
    python scripts/rust_golden.py --many --out <フォルダ>
                                             乱数の入力をたくさん足した見本を別の所へ作る(CI と手元の大きい照合)
                                             → 環境変数 ALLTOOLS_GOLDEN_DIR=<フォルダ> で cargo test -p alltools-biz

**計算を直したら見本も作り直す。** `tests/test_rust_golden.py` が、直し忘れ(見本と Python の食い違い)を見つける。

共有フォルダ・この PC の手元DB・設定には触らない。使うのは、一時フォルダに作った作り物だけ。
名前・PC名・合言葉も、全部ここで作った作り物。

値の書き方: 小数は {"f": "repr"}、バイト列は {"b": "16進"}、例外で止まるものは {"err": true}。
"""
from __future__ import annotations

import argparse
import contextlib
import dataclasses
import datetime as datetime_module
import hashlib
import importlib
import importlib.util
import itertools
import json
import logging
import logging.handlers
import os
import random
import re
import shutil
import sqlite3
import sys
import tempfile
import threading
import time
import unicodedata
from collections import OrderedDict
from datetime import date, datetime, timedelta, timezone
from pathlib import Path
from types import SimpleNamespace
from unittest import mock
from urllib.parse import unquote

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "src-tauri" / "biz" / "tests" / "golden"
PLACE = "<場所>"

# 手元の設定・DB・ログをいつもの場所に作らせない(読み込む前に決める)
WORK = Path(tempfile.mkdtemp(prefix="alltools-golden-")).resolve()
for _name in [n for n in os.environ if n.startswith(("NIPPOU_", "ALLTOOLS_", "CALENDAR_", "KANBAN_"))]:
    del os.environ[_name]
os.environ["LOCALAPPDATA"] = os.environ["XDG_DATA_HOME"] = str(WORK / "local")
os.environ["NIPPOU_LOCAL_DIR"] = str(WORK / "local" / "nippou")
sys.path.insert(0, str(ROOT / "tools" / "nippou"))
os.environ["INSPECTION_LOCAL_DIR"] = str(WORK / "local" / "inspection")


def load(name: str, *parts: str):
    """ツールの部品を1つだけ読む(ツールどうしで同じ名前の部品があるため、道で指す)。"""
    path = ROOT.joinpath(*parts)
    inside = [str(path.parent)] if path.name == "__init__.py" else None
    spec = importlib.util.spec_from_file_location(name, path, submodule_search_locations=inside)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


def enc(value):
    """JSON に入れる形へ。"""
    if isinstance(value, bool) or value is None or isinstance(value, (int, str)):
        return value
    if isinstance(value, float):
        return {"f": repr(value)}
    if isinstance(value, bytes):
        return {"b": value.hex()}
    if isinstance(value, dict):
        return {k: enc(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [enc(v) for v in value]
    raise TypeError(type(value))


def answer(fn, *args, **kwargs):
    """答え。例外なら {"err": true}。"""
    try:
        return enc(fn(*args, **kwargs))
    except Exception:                               # noqa: BLE001 - 何の例外でも「断った」
        return {"err": True}


def said(fn, *args, **kwargs):
    """答え。例外なら、その文を {"err": 文}。"""
    try:
        return enc(fn(*args, **kwargs))
    except Exception as exc:                        # noqa: BLE001
        return {"err": str(exc)}


def no_place(value, *roots):
    """道の違い(実行のたびに変わる場所・区切り)を消す。"""
    if isinstance(value, (str, Path)):
        value = str(value)
        for root in roots:
            value = value.replace(str(root), PLACE)
        return value.replace("\\", "/")
    if isinstance(value, dict):
        return {k: no_place(v, *roots) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [no_place(v, *roots) for v in value]
    return value


def tree(root: Path) -> dict:
    """フォルダの中のファイルぜんぶ(相対の道 → 中身)。行の終わりは \\n にそろえる。"""
    return {p.relative_to(root).as_posix(): p.read_bytes().decode("utf-8").replace("\r\n", "\n")
            for p in sorted(root.rglob("*")) if p.is_file()}


def plant(root: Path, files: dict) -> None:
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(text.encode("utf-8"))


_COUNT = [0]


def fresh(name: str) -> Path:
    _COUNT[0] += 1
    path = WORK / f"{name}{_COUNT[0]}"
    path.mkdir(parents=True)
    return path


# ==================================================================
# 土1 丸め・文字
# ==================================================================
FLOATS = [0.0, -0.0, 0.5, 1.5, 2.5, 3.5, -0.5, -1.5, -2.5, 0.8, 43.7, 107.8, 1e14, 1e15, 1e16, 1e17, 123456789012345.6,
          562949953421312.5, 106.475, 304.05, 8.444999999999999, 1e-4, 1e-5, 1.5e-7, 9.995, 0.05, 0.005, 1.005, 2.675,
          1160.5, 1e22, 1e27, 1.7e308, 5e-324, 3.5e38, float("inf"), float("-inf"), float("nan"), 0.1 + 0.2, 100.0,
          99999.5, 999999999999999.0, 0.82, 0.8200000001, 0.49999999999999994, 4503599627370497.5]
TEXTS = ["", " ", "\u3000", "0", "00", "12", "-12", "+12", "12abc", "abc", ".5", "5.", ".", "-", "+", "1.2.3", "1e3", "1e",
         "1E-2", "1,234", "1 234", " 12 ", "\t12", "12", "12.5", "-5", "1_000", "_1", "1_", "1__0",
         "inf", "-Infinity", "nan", "NaN", "0x10", "1e999", "-1e999", "12\n", "\x1c7", "٣٤", "0.8mm", "+-1", "1.", "1.e2",
         "₅", "½", "Ⅴ", "㎏", "アイウ", "ガ", "¥5", "True", "106.475", "-0", "-0.001", "0.0", "9" * 40, "Straße", "İı", "ΣΑΣ",
         "DŽ", "ffi", "コイル", "㈱テスト", "①②", "L-1", "LVC", "a\u3000b\x1fc\u2003d", "\u200b12", "\ufeffx"]


def random_floats(rng: random.Random, n: int) -> list:
    out = []
    for _ in range(n):
        k = rng.randrange(6)
        if k == 0:
            out.append(rng.randrange(1, 40000) / rng.choice([2, 4, 8, 10, 20, 100, 200, 1000]))
        elif k == 1:
            out.append(rng.randrange(1, 30000) / (rng.randrange(1, 9999) / 100))
        elif k == 2:
            out.append(rng.uniform(-1, 1) * 10 ** rng.randrange(-8, 20))
        elif k == 3:
            out.append(rng.randrange(1, 10 ** 6) / 1000 + 0.0005)
        elif k == 4:
            out.append(rng.randrange(1, 60) * (rng.randrange(1, 99999) / 100))
        else:
            out.append(-rng.randrange(1, 10 ** 5) / 100 - 0.005)
    return out


def random_texts(rng: random.Random, n: int) -> list:
    pool = list("0123456789") * 2 + list("..,+-eE_ \u3000\t") + ["1", "2", "0", ".", "a", "無"]
    return ["".join(rng.choice(pool) for _ in range(rng.randrange(1, 9))) for _ in range(n)]


def cell(rng: random.Random) -> str:
    """実績の欄に入っていそうな字。"""
    return rng.choice(["", "", "0", "0.0", " ", "12", "3", "5", "12", " 7 ", "1.5", "abc", "-3", "1e3", "0.05",
                       str(rng.randrange(1, 500)), f"{rng.randrange(1, 99999) / 100:.2f}", f"{rng.randrange(1, 9999) / 10:.1f}"])


def rounding(rng, many):
    from nippou.logic import calculations as calc, numeric as num
    floats = FLOATS + random_floats(rng, 40000 if many else 260)
    texts = TEXTS + random_texts(rng, 20000 if many else 140)
    values = [None, True, False, 0, 1, -7, 123456789012] + floats + texts

    def simple(name, count):
        fn = getattr(calc, name)
        rows = [[cell(rng) for _ in range(count)] for _ in range(20000 if many else 250)]
        return [[row, answer(fn, *row)] for row in rows]
    pages = []
    for _ in range(6000 if many else 120):
        numbers = list(range(1, rng.randrange(2, 9)))
        rng.shuffle(numbers)
        page = {n: {k: cell(rng) for k in ("UNI", "MAI", "TUT", "WEI", "CON") if rng.random() < 0.85}
                for n in numbers if rng.random() < 0.9}
        before = [[n, dict(r)] for n, r in page.items()]
        asks = [[n, k, answer(calc.weight_needs_asking, page, n, k), answer(calc.weight_if_recalculated, page, n),
                 answer(calc.previous_unit_weight, page, n)] for n in range(0, 9) for k in ("MAI", "TUT", "UNI")]
        whole = answer(calc.totals, page)
        done = answer(calc.apply_weights, page, row_count=8)
        pages.append([before, asks, whole, done, None if done == {"err": True} else [[n, dict(r)] for n, r in page.items()]])
    weights = []
    for _ in range(20000 if many else 250):
        con, mai, tut, wei = (cell(rng) for _ in range(4))
        unit = rng.choice([0.0, -1.0, 12.35, rng.randrange(1, 9999) / 100])
        weights.append([[con, enc(unit), mai, tut, wei], answer(calc.work_weight, con=con, unit=unit, mai=mai, tut=tut, wei=wei)])
    # 文字: 古い Unicode にもある字だけ(Python の版で答えが変わらないもの)
    old = unicodedata.ucd_3_2_0
    letters = [chr(c) for c in range(0x20, 0x30000) if not 0xD800 <= c < 0xE000 and old.category(chr(c)) not in ("Cn", "Co")]
    letters = letters if many else rng.sample([c for c in letters if c < "\u2000" or "\u3000" <= c < "\u3400" or "\uf900" <= c < "\U00010000"], 700)
    strings = texts + letters + ["".join(rng.choice(letters) for _ in range(5)) for _ in range(20000 if many else 200)]
    from nippou.logic import access_rights
    fold = access_rights.fold
    return {
        "values": [[enc(v), num.is_numeric(v), answer(num.to_float, v)] for v in values],
        "floats": [[enc(v)] + [answer(num.vba_round_half_away_from_zero, v, n) for n in range(4)]
                   + [answer(num.format_fixed, v, n) for n in range(4)] for v in floats],
        "unit_weight": simple("unit_weight", 4), "package_count": simple("package_count", 2),
        "package_total": simple("package_total", 2), "tons": simple("tons", 1), "work_weight": weights, "pages": pages,
        "strings": [[t, unicodedata.normalize("NFKC", t), t.casefold(), fold(t), " ".join(t.split()), t[:3]] for t in strings],
    }


# ==================================================================
# 土2 共有の読み方
# ==================================================================
def random_db(rng: random.Random) -> list:
    """作り物の表(文と値の並び)。"""
    out = []
    for t in rng.sample(["品名マスタ", "作業者", "x\"y", "空の表", "T1"], rng.randrange(1, 5)):
        cols = rng.sample(["ID", "名称", "値", "備考 欄", "a\"b"], rng.randrange(1, 5))
        name = '"' + t.replace('"', '""') + '"'
        kinds = [rng.choice(["", "TEXT", "INTEGER", "REAL", "BLOB"]) for _ in cols]
        out.append([f"CREATE TABLE {name} (" + ", ".join('"' + c.replace('"', '""') + f'" {k}' for c, k in zip(cols, kinds)) + ")"])
        for _ in range(0 if t == "空の表" else rng.randrange(0, 6)):
            row = [rng.choice([None, 1, -3, 1.5, 2.0, "あ", "", "007", b"\x00\xff", "1.50", 10 ** 12]) for _ in cols]
            out.append([f"INSERT INTO {name} VALUES (" + ",".join("?" * len(cols)) + ")"] + row)
    if rng.random() < 0.4:
        out.append(["CREATE VIEW 見る AS SELECT 1 AS n"])
    return out


def make_db(path: Path, statements) -> None:
    conn = sqlite3.connect(str(path))
    try:
        for sql, *values in statements:
            conn.execute(sql, values)
        conn.commit()
    finally:
        conn.close()


def rows_of(rows) -> list:
    return [[[k, enc(v)] for k, v in r.items()] for r in rows]


TABLE = [["CREATE TABLE \"表\" (\"番号\" INTEGER PRIMARY KEY, \"名\" TEXT UNIQUE, \"値\")"],
         ["CREATE INDEX \"値の印\" ON \"表\" (\"値\")"],
         ["INSERT INTO \"表\" VALUES (1, 'あ', 1.5)"], ["INSERT INTO \"表\" VALUES (2, 'い', NULL)"],
         ["INSERT INTO \"表\" VALUES (3, 'う', 1.5)"]]


def random_ops(rng: random.Random) -> list:
    val = lambda: {rng.choice(["番号", "名", "値", "無い列"] if rng.random() < 0.15 else ["番号", "名", "値"]):     # noqa: E731
                   rng.choice([None, 1, 2, 7, 1.5, "あ", "い", "え", ""]) for _ in range(rng.randrange(0, 3))}
    table = lambda: "表" if rng.random() < 0.93 else "無い表"                                                    # noqa: E731
    out = []
    for _ in range(rng.randrange(3, 9)):
        how = rng.choice(["insert", "update", "delete", "execute", "query"])
        if how in ("insert", "delete"):
            out.append([how, table(), val()])
        elif how == "update":
            out.append([how, table(), val(), val()])
        elif how == "execute":
            out.append(["execute", rng.choice(["DELETE FROM \"表\" WHERE \"番号\" > ?", "UPDATE \"表\" SET \"値\" = 1 WHERE \"番号\" = ?"]), [2]])
        else:
            out.append(["query", "SELECT * FROM \"表\" WHERE \"番号\" >= ? ORDER BY \"番号\"", [rng.randrange(0, 4)]])
    return out


def do_op(conn, op):
    how, *a = op
    if how == "query":
        return rows_of(conn.query(*a))
    return getattr(conn, how)(*a)


def sources(rng, many):
    from nippou import source_db as ns
    load("golden_calendar_dbkit", "tools", "calendar", "calendar_app", "dbkit", "__init__.py")
    cs = importlib.import_module("golden_calendar_dbkit.source_db")
    times = 400 if many else 12
    paths = ["/共有/マスタ/品名.sqlite3", "/a/b.db", "/a/no_ext", "/a/x.y.z.sqlite3", "/A/B.DB", "/あ い/う%#?.sqlite3"]

    # ---- 読む
    reads = []
    for i in range(times):
        root = fresh("読む")
        db, statements = root / f"元{i}.sqlite3", random_db(rng)
        make_db(db, statements)
        tables = ns.list_tables(db, strict=True)
        with cs.connect(db) as conn:
            cal = [conn.way, conn.table_names(), [[t, conn.columns(t), rows_of(conn.query(f"SELECT * FROM {cs.quote_identifier(t)}")),
                                                  conn.has_table(t), conn.has_index(t)] for t in conn.table_names() if '"' not in t], conn.has_table("無い表")]
        p, c = ns.probe(db), cs.probe(db)
        reads.append([db.name, statements, {
            "tables": tables, "counts": list(ns.table_counts(db).items()),
            "each": [[t, ns.columns(db, t), rows_of(ns.read_table(db, t))] for t in tables],
            "missing": [ns.columns(db, "無い表"), no_place(said(ns.read_table, db, "無い表"), root)],
            "query": [rows_of(ns.read_query(db, "SELECT ? AS a, ? AS b, 1 AS a", ("あ", None))), said(ns.read_query, db, "壊れた文")],
            "probe": [p.exists, p.is_sqlite, p.sidecars, p.journal, p.tables, p.error, p.ok],
            "calendar": cal, "calendar_probe": [c.ok, c.is_sqlite, c.sidecars, c.journal, c.opened_by, c.tables, c.error, c.hint()],
            "calendar_missing": said(lambda: cs.connect(db).query("SELECT * FROM 無い表")),
        }])

    # ---- 開けないもの(中身 → 断り方)
    bad = []
    for name, data in [("無い.sqlite3", None), ("文字.sqlite3", b"hello"), ("空.sqlite3", b""), ("頭だけ.db", b"SQLite format 3\0" + b"x" * 200)]:
        root = fresh("壊")
        path = root / name
        if data is not None:
            path.write_bytes(data)
        with mock.patch.object(ns.time, "sleep"):
            p = ns.probe(path)
            got = [said(ns.read_table, path, "表"), ns.table_counts(path), ns.list_tables(path),
                   [p.exists, p.is_sqlite, p.sidecars, p.journal, p.tables, p.error, p.ok]]
        c = cs.probe(path)
        # sqlite の断り方の文は、版で変わらないものだけがここに出る
        bad.append([name, enc(data), no_place(got, root), no_place([said(cs.connect, path) if data is None else None,
                                                                  c.ok, c.is_sqlite, c.opened_by, c.hint()], root)])

    # ---- 書く
    writes = []
    for _ in range(times * 2):
        ops = random_ops(rng)
        got = []
        for kit, ways in ((ns, {}), (cs, {"read_only": False})):
            db = fresh("書く") / "元.sqlite3"
            make_db(db, TABLE)
            with kit.connect(db, **ways) as conn:
                out = [said(do_op, conn, op) for op in ops]
                out.append(rows_of(conn.query("SELECT * FROM \"表\" ORDER BY \"番号\"")))
            got.append(out)
        writes.append([ops] + got)
    groups = []
    for ops in [[["insert", "表", {"名": "か"}], ["delete", "表", {"番号": 1}]], [["insert", "表", {"名": "か"}], ["insert", "表", {"名": "あ"}]]]:
        db = fresh("組") / "元.sqlite3"
        make_db(db, TABLE)
        with ns.connect(db) as conn:
            def together():
                with conn.transaction() as tx:
                    for how, table, values in ops:
                        tx.execute(*(cs.build_insert if how == "insert" else cs.build_delete)(table, values))
            groups.append([ops, said(together), rows_of(conn.query("SELECT * FROM \"表\" ORDER BY \"番号\""))])
    unless = []
    db = fresh("無ければ") / "元.sqlite3"
    make_db(db, TABLE)
    with cs.connect(db, read_only=False) as conn:
        for values, exists in [({"名": "お"}, "お"), ({"名": "お"}, "お"), ({"名": "あ"}, "無い")]:
            unless.append([values, exists, said(conn.insert_unless, "表", values, "SELECT COUNT(*) FROM \"表\" WHERE \"名\" = ?", (exists,))])
        end = rows_of(conn.query("SELECT * FROM \"表\" ORDER BY \"番号\""))
    with cs.connect(db) as conn:
        readonly = [said(conn.insert, "表", {"名": "x"}), said(conn.insert_unless, "表", {"名": "x"}, "SELECT 0")]

    # ---- 文と断り方
    names = ["表", "x\"y", "a b", "x]y", "", " ", "a;b", "[x]", "あ\0", "a\nb"]
    builds = []
    for table in ("表", "x\"y", ""):
        for values in ({}, {"a": 1}, {"a": None, "b\"c": "x"}, {"": 1}):
            builds.append([table, values, said(cs.build_insert, table, values), said(cs.build_delete, table, values),
                           said(cs.build_delete_one, table, values), said(cs.build_update, table, {"v": 2.5}, values),
                           said(cs.build_update, table, values, {"k": 1})])
    marks = ["database is locked", "DATABASE TABLE IS LOCKED", "database is busy", "UNIQUE constraint failed: t.a", "no such column: x",
             "no such table: t", "table t has no column named z", "disk I/O error", "unable to open database file", "file is not a database",
             "attempt to write a readonly database", "PRIMARY KEY must be unique", "column a is not unique", "NOT NULL constraint failed: t.a",
             "interrupted", "cannot commit", "database schema has changed", "network name is no longer available"]
    kinds = [cs.is_lock_error, cs.is_duplicate_error, cs.is_missing_column_error, cs.is_missing_table_error, cs.is_transient_error]
    messages = [[m] + [fn(sqlite3.OperationalError(m)) or fn(sqlite3.IntegrityError(m)) for fn in kinds] for m in marks]

    # ---- 探す
    finds = []
    pool = ["品名.sqlite3", "品名.db", "作業者.DB", "作業者.db", "x.pending_1.sqlite3", "読む.txt", "Master.SQLITE3", "master.db", "下/中.db", "拡張なし"]
    for _ in range(times):
        root = fresh("探す")
        files = sorted(rng.sample(pool, rng.randrange(0, 7)))
        # 大文字小文字だけが違う名前は、Windows では同じファイルになる
        files = [f for i, f in enumerate(files) if f.lower() not in {g.lower() for g in files[:i]}]
        for f in files:
            (root / f).parent.mkdir(exist_ok=True)
            (root / f).write_bytes(b"x")
        asks = rng.sample(["品名", "品名.accdb", "作業者", "MASTER.accdb", "無い", "中"], 3)
        finds.append([files, asks, no_place([ns.find(root, *asks), [cs.find(root, a) for a in asks],
                                             [p.name for p in cs.list_source_files(root)],
                                             [cs.file_checked(root / f) for f in ("品名.db", "無い/無い.db")],
                                             cs.confirmed_absent(root / "無い" / "a"), cs.list_source_files_checked(root / "無い")], root)])
    asks = ["品名", "無い"]
    return enc({"copy_names": [[p, ns._copy_name(Path(p))] for p in paths], "reads": reads, "bad": bad, "table": TABLE, "writes": writes,
            "groups": groups, "unless": [unless, end, readonly], "builds": builds, "messages": messages,
            "quotes": [[n, ns.quote_identifier(n), said(cs.quote_identifier, n)] for n in names], "finds": finds, "asks": asks,
            "unreadable": cs.unreadable_message("X:/共有", OSError("つながらない"))})


# ==================================================================
# 土3 手元DB
# ==================================================================
def random_json(rng, depth=0):
    k = rng.randrange(9 if depth < 3 else 7)
    if k <= 1:
        return "".join(rng.choice(["あ", "A", "\"", "\\", "\n", "\t", "\x01", "/", " ", "é", "😀", "\u2028", "\x7f", "<", ",", "'", "\u3000"])
                       for _ in range(rng.randrange(0, 6)))
    if k <= 6:
        return [rng.randrange(-10 ** 6, 10 ** 12), rng.randrange(-9999, 9999) / 100, True, None, False][k - 2]
    if k == 7:
        return [random_json(rng, depth + 1) for _ in range(rng.randrange(0, 4))]
    return {rng.choice(["あ", "b", "c", "名", "10", "2"]): random_json(rng, depth + 1) for _ in range(rng.randrange(0, 4))}


def local_store(rng, many):
    from dbkit import sqlite_toolkit as kit
    from nippou.db import connection as con
    first = ["CREATE TABLE t (id INTEGER PRIMARY KEY, 名 TEXT UNIQUE, 値 REAL)", "INSERT INTO t VALUES (1, 'あ', 1.5)",
             "INSERT INTO t VALUES (2, 'い', NULL)"]
    R = dict(max_retry=0, retry_wait_sec=0)
    pick = rng.choice

    def random_op():
        values = lambda: {pick(["名", "値", "id", "無い列"] if rng.random() < 0.1 else ["名", "値", "id"]):          # noqa: E731
                          pick([None, 1, 5, 2.5, "あ", "う", "え", "xyz"]) for _ in range(rng.randrange(1, 3))}
        return pick([["insert", values()], ["key", pick(["id", "名"]), pick([1, 2, 3, "あ", "無い"]), values()],
                     ["where", "値 > ?", [pick([0, 1, 5])], values()], ["exec", "DELETE FROM t WHERE 名 = ?", [pick(["あ", "え"])]],
                     ["all", "SELECT * FROM t ORDER BY id", []], ["one", "SELECT 名, 値 FROM t ORDER BY id DESC", []]])
    fixed = [["insert", {"名": "う", "値": 3}], ["insert", {"名": "う", "値": 3}], ["insert", {"無い列": 1}], ["key", "id", 99, {"値": 1}],
             ["where", "無い = 1", [], {"値": 0}], ["exec", "CREATE TABLE u (x)", []], ["exec", "壊れた文", []],
             ["all", "SELECT * FROM t WHERE id > 50", []], ["all", "SELECT * FROM 無い", []], ["one", "SELECT 名 FROM t WHERE 0", []]]
    runs = []
    for ops in [fixed] + [[random_op() for _ in range(8)] for _ in range(3000 if many else 40)]:
        conn = sqlite3.connect(":memory:")
        conn.row_factory = sqlite3.Row
        for sql in first:
            conn.execute(sql)
        conn.commit()
        got = []
        for how, *a in ops:
            if how in ("insert", "exec"):
                r = kit.insert_record(conn, "t", a[0], **R) if how == "insert" else kit.execute_with_retry(conn, a[0], a[1], **R)
                got.append([r.ok, r.rowcount, r.error])
            elif how in ("key", "where"):
                u = kit.update_record(conn, "t", a[0], a[1], a[2], **R) if how == "key" else \
                    kit.update_record(conn, "t", "", None, a[2], where_clause=a[0], where_params=a[1], **R)
                got.append([u.ok, u.rowcount, u.reason, u.error])
            elif how == "all":
                rows = kit.fetch_all(conn, a[0], a[1], **R)
                got.append(None if rows is None else rows_of([dict(r) for r in rows]))
            else:
                row = kit.fetch_one(conn, a[0], a[1], **R)
                got.append(None if row is None else rows_of([dict(row)])[0])
        conn.close()
        runs.append([enc(ops), enc(got)])

    # ---- 開き方(読めない ≠ 無い)
    opens = []
    for files, target, create, base in [
            ([], "手元.db", False, None), ([], "手元.db", True, None), ([], "無い/手元.db", True, None), ([], "無い/深い/手元.db", True, "."),
            ([], "手元.db", True, "."), (["手元.db"], "手元.db", False, None), (["手元.db"], "手元.db", True, None),
            ([], "無い/手元.db", False, None), ([], "無い/手元.db", True, "無い")]:
        root = fresh("開く")
        for f in files:
            (root / f).write_bytes(b"")                    # 0 バイト = 書きかけ
        path = root / target

        def go():
            conn = con.open_rw(path, create=create, base=None if base is None else root / base)
            n = conn.execute("SELECT count(*) FROM sqlite_master").fetchone()[0]
            conn.close()
            return n
        opens.append([files, target, create, base, answer(con.file_state, path), no_place(said(go), root),
                      sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())])

    def broken(make):
        """わざと起こした失敗を、壊れていると見るか。"""
        try:
            make()
        except sqlite3.Error as exc:
            return con.is_broken_db_error(exc)
        return None
    junk = fresh("壊") / "a.db"
    junk.write_bytes(b"x" * 5000)
    memory = lambda *sql: [c.execute(s) for c in [sqlite3.connect(":memory:")] for s in sql]        # noqa: E731
    judged = {"壊れた中身": broken(lambda: sqlite3.connect(str(junk)).execute("SELECT * FROM t")),
              "無い表": broken(lambda: memory("SELECT * FROM 無い")), "重なり": broken(lambda: memory(
                  "CREATE TABLE t (a UNIQUE)", "INSERT INTO t VALUES (1)", "INSERT INTO t VALUES (1)")),
              "開けない": broken(lambda: sqlite3.connect(str(junk.parent / "無い" / "a.db")))}
    values = [random_json(rng) for _ in range(4000 if many else 100)]
    return {"first": first, "runs": runs, "opens": opens, "judged": judged,
            "locks": [[m, kit.is_lock_error(sqlite3.OperationalError(m))] for m in
                      ["database is locked", "DATABASE IS BUSY", "no such table: t", "database table is locked: t"]],
            "sanitize": [[t, kit.sanitize_for_db(t)] for t in (" a\tb\r\nc\n", "\u3000x\u3000", "\r\r\n", "")],
            "json": [[v, json.dumps(v, ensure_ascii=False), json.dumps(v, ensure_ascii=False, sort_keys=True),
                      json.dumps(v, ensure_ascii=False, indent=2), json.dumps(v, ensure_ascii=False, indent=1), str(v)] for v in values]}


# ==================================================================
# 土4 ログ・出来事
# ==================================================================
def random_event(rng: random.Random, rule, at: datetime) -> dict:
    pick = rng.choice
    kind = pick(["error", "client", "warn", "refused", "op", "info"])
    fields = {"terminal": pick(["PC-01", "PC-02", ""]), "screen": pick(["日報入力", "設定", ""]),
              "action": pick(["POST /api/entry/save", "GET /records", "POST /api/知らない", "/だけ", ""]),
              "status": pick([200, 400, 500, "", None]), "message": pick(["", "保存できません", "エラー番号 E1", "あ", "長い" * 251 if rng.random() < 0.2 else "x"]),
              "cause": pick(["", "OSError: 書けない", "ValueError: x"]), "where": pick(["", "a.py:10 (f)"]), "line": pick(["L-1", ""]),
              "key": pick(["2026/12/01 L-1 1直", ""]), "recall": pick([True, False]), "admin": pick([True, False]),
              "tab": pick(["t1", "t2", ""]), "ms": pick([12, 3.5, ""]), "version": pick(["4.55.0", ""]), "logger": pick(["nippou.x", ""]),
              "input": pick([{"a": "1", "b[0]": "x,y"}, {}, ""]), "crumbs": pick([["押した", "開いた"], [], ""]), "trace": pick(["", "x\ny\"z"]),
              "count": pick(["", "前の1分に同じものがほか 3 件"]), "知らない欄": 1}
    if rng.random() < 0.3:
        fields["label"] = pick(["保存", ""])
    fields = {k: v for k, v in fields.items() if rng.random() < 0.8}
    ident = f"{pick('ECWROI')}{at:%m%d}-{at:%H%M}-{rng.randrange(999):03d}"
    return [kind, at.isoformat(timespec="milliseconds"), ident, fields, rule.make(kind, at=at, id=ident, **fields)]


def logs(rng, many):
    from nippou import log_names as names
    from nippou.logic import event_log as rule
    from nippou.services import event_log as svc
    pick, big = rng.choice, 30 if many else 1
    terms = ["PC-01", "a b/c:d", "", "///", "端末 1号", "_x_", "コン\\ピュ*タ", "a\u3000\tb"]
    day = datetime(2026, 12, 3, 4, 5, 6, 789000)
    named = [[t, names.safe(t), names.text_log_name(t), names.launch_log_name("launcher.log", t), names.launch_log_name("guard.log", t),
              names.launch_log_name("ほか.log", t), names.event_name(day.date(), t), names.note_name(t)] for t in terms]
    dates = [[n, (lambda d: d and d.isoformat())(names.event_date(n))] for n in
             ["nippou_出来事_2026-12-03_PC.jsonl", "出来事_2026-12-03_PC.jsonl", "出来事_2026-13-03_PC.jsonl", "nippou_なぜなぜ_PC.jsonl",
              "出来事_2026-1-3_PC.jsonl", "nippou_出来事_2026-12-03.jsonl", "x出来事_2026-12-03_P.jsonl", "出来事_0000-01-01_P.jsonl"]]

    # ---- 動作の記録(書き方・送り)
    texts = []
    even = len("2026-12-03 04:05:06,789\tINFO\tnippou\tabc\n")
    for size, keep in [(200, 5), (90, 2), (10 ** 6, 5), (even * 2, 3)]:     # 最後は、ちょうど上限に届く長さ
        root = fresh("記録")
        h = logging.handlers.RotatingFileHandler(root / "a.log", maxBytes=size, backupCount=keep, encoding="utf-8")
        h.setFormatter(logging.Formatter("%(asctime)s\t%(levelname)s\t%(name)s\t%(message)s"))
        lines = []
        for i in range(40):
            level, name, text = pick(["DEBUG", "INFO", "WARNING", "ERROR"]), pick(["nippou", "nippou.db"]), "あa1"[:rng.randrange(1, 4)] * rng.randrange(1, 20)
            at = day + timedelta(milliseconds=rng.randrange(10 ** 7))
            if size == even * 2:
                level, name, text = "INFO", "nippou", "abc"
            rec = logging.LogRecord(name, getattr(logging, level), "x.py", 1, text, None, None)
            rec.created, rec.msecs = at.timestamp(), at.microsecond // 1000
            h.emit(rec)
            lines.append([at.isoformat(timespec="milliseconds"), level, name, text])
        h.close()
        texts.append([size, keep, lines, tree(root)])

    # ---- 決まり
    methods = ["GET", "POST", "post", "PUT", "DELETE", "HEAD"]
    urls = sorted({p for _, p in rule.ACTION_LABELS} | {"/", "/favicon.ico", "/static/a.js", "/api/health", "/api/知らない", "/gwx", "/records/1",
                                                      "/api/entry/save", "/api/settings/admin", "/sv/x", "/api/log/list"})
    calls = [[m, u, rule.label_of(m, u), [rule.should_record(m, u, s, quiet=q) for s in (200, 404, 500) for q in (False, True)]]
             for m in methods for u in urls + [u + "/x" for u in urls]]
    bodies = [{"draft": True}, {"draft": 0}, {"enable": 1}, {"enable": ""}, {}, None, [1], "x"]
    labels = [[m, u, b, rule.request_label(m, u, b)] for m, u in [("POST", "/api/entry/save"), ("POST", "/api/settings/admin"), ("GET", "/")]
              for b in bodies]
    inputs = [{"password": "作り物", "x": {"token": "", "y": None}}, {"a": list(range(13)), "b": [], "c": [1, [2, [3, [4, [5]]]]]}, "x", 3, None,
              {f"k{i}": i for i in range(50)}, {"長い": "あ  い\n" * 40}, {"新しいパスワード": "x", "Secret_Key": 5, "deep": {"a": {"b": {"c": {"d": 1}}}}},
              {"current": "作り物1", "new": "作り物2", "confirm": "作り物2", "x": {"confirm": True, "current": 3}}]
    inputs += [random_json(rng) for _ in range(150 * big)]
    events = [random_event(rng, rule, day.replace(hour=8) + timedelta(seconds=rng.randrange(7200))) for _ in range(50 * big)]
    records = [e[4] for e in events]
    notes = [rule.clean_analysis(b) for b in [{}, {"whys": ["a", "  b ", None, 3, "e", "f"], "status": "done", "by": "x" * 60, "measure": "あ" * 500},
                                              {"whys": "abc", "status": "無い"}, {"status": "doing", "measure": " 直す "}] if not isinstance(b.get("whys"), str)]
    raws = [{}, {"whys": ["a", "  b ", None, 3, "e", "f"], "status": "done", "by": "x" * 60, "measure": "あ" * 500}, {"status": "doing", "measure": " 直す "}]
    each = []
    for i, r in enumerate(records):
        note = pick([None] + notes)
        steps = rule.timeline(records[max(0, i - 20):i + 20], r)
        each.append([note, [s["id"] for s in steps], rule.step_text(r), rule.headline(r), rule.why_hint(r), rule.sheet(r, steps, note),
                     rule.csv_row(r, note), rule.list_row(r, note)])
    selects = [[scope, term, text, limit, [r["id"] for r in rule.select(records, scope=scope, terminal=term, text=text, limit=limit)]]
               for scope in ("errors", "problems", "all", "知らない") for term in ("", "PC-01") for text in ("", "保存", " OSERROR ", "無い字")
               for limit in (500, 5)]
    times = ["2026-12-03T04:05:06.789", "2026-12-03T04:05:06", "2026-12-03", "", "x", "2026-13-01T00:00:00", "2026-12-03T04:05"]

    # ---- 置き場所と読み書き
    stores = []
    today = date(2026, 12, 3)
    for i in range(6 * big):
        root = fresh("出来事")
        want, local, term = root / "共有", root / "手元", "PC 01"
        blocked = i % 3 == 2                               # 決めた所に書けない(同じ名前のファイルがある)
        before = {f"共有/{d}{p}{day}_{t}.jsonl": '{"id": "E1203-0800-OLD", "at": "2026-12-03T08:00:00", "kind": "error"}\n壊れた行\n[1]\n\n{"at": "x"}\n'
                  for d, p, day, t in [("", "出来事_", "2026-12-03", "PC_01"), ("nippou/", "nippou_出来事_", "2026-01-01", "PC_01"),
                                      ("nippou/", "nippou_出来事_", "2026-01-01", "PC_02"), ("nippou/", "nippou_出来事_", "2026-12-02", "PC_01")]
                  if rng.random() < 0.7} if not blocked else {"共有": "x"}
        plant(root, before)
        put = [pick(records) for _ in range(6)]
        with mock.patch.object(svc, "configured_dir", lambda: want), mock.patch.object(svc, "default_dir", lambda: local), \
                mock.patch.object(svc, "terminal_name", lambda: term):
            svc.reset()
            for r in put:
                svc.record(r)
            svc.flush()
            fell = bool(svc._fallback["reason"])
            wrote = [[r["id"], raws[1]] for r in put[:2]]
            with mock.patch.object(svc, "datetime", mock.Mock(now=lambda: day)):
                for ident, body in wrote:
                    svc.save_analysis(ident, body)
            files = tree(root)
            loaded = [r.get("id") for r in svc.load(today - timedelta(days=1), today)]
            errors = svc.open_errors(2, today=today)
            found = svc.find(put[0]["id"], around=today)[0]
            kept = svc.analyses()
            whole = svc.load(today - timedelta(days=1), today)
            svc.export_csv(whole, kept, now=day)
            out = tree(root)
            csv = {k: v for k, v in out.items() if k not in files}
            gone = svc.purge(today)
            stores.append([before, put, wrote, {"fell": fell, "files": files, "loaded": loaded, "errors": errors, "found": found,
                                                "notes": sorted(kept), "csv": csv, "gone": gone, "left": sorted(tree(root)),
                                                "terminals": svc.terminals(whole)}])
            svc.reset()
    ids = []
    for seed in range(20):
        order, r = [], random.Random(seed)
        rule._ISSUED.clear()
        with mock.patch.object(rule.random, "choice", lambda text: order.append(r.randrange(len(text) if seed else 1)) or text[order[-1]]):
            got = [rule.new_id(pick(["error", "op", "無い"]) if seed else "op", day) for _ in range(3)]
        ids.append([order, got])
    return {"named": named, "dates": dates, "export": names.export_name(day), "texts": texts, "calls": calls, "labels": labels,
            "inputs": [[v, rule.summarize_input(v)] for v in inputs], "status": [[s, rule.kind_of_status(s)] for s in (200, 302, 399, 400, 499, 500, 503)],
            "keys": [[a, rule.key_text(recall=a[0], report_date=a[1], line=a[2], shift=a[3], page=a[4])] for a in
                     [[True, "2026/12/01", "L-1", "1直", 2], [False, "2026/12/01", "L-1", "", 2], [True, "", "", "", 2], [True, "", "HVC", "", None]]],
            "events": events, "each": each, "selects": selects, "raws": [[b, rule.clean_analysis(b)] for b in raws],
            "times": [[t, (lambda d: d and d.isoformat())(rule.parse_at(t))] for t in times], "stores": stores, "ids": ids}


# ==================================================================
# 土5 設定・配布設定・管理者パスワード・アクセス権限
# ==================================================================
def settings(rng, many):
    from nippou import admin_password as ap, config, distribution as dist, user_settings as us
    from nippou.logic import access_rights as ar, line_names as ln
    pick, times = rng.choice, 1500 if many else 60

    def value():
        return pick(["", " ", None, True, False, 0, 3, 1.5, "あ", "X:\\共有", ["a"], {"b": 1}])
    keys = ["report_out_dir", "terminal_line", "terminal_maru_sub", "time_split_enabled", "time_split_shift_enabled", "sound_dir", "自由"]
    stored = []
    for i in range(times):
        root = fresh("設定")
        path = root / "data" / "user_settings.json"
        before = pick([None, "{}", "", "壊れ{", "[1]", json.dumps({k: value() for k in rng.sample(keys, 4)}, ensure_ascii=False)])
        if before is not None:
            plant(root, {"data/user_settings.json": before})
        ops = [["forget", pick(keys)] if rng.random() < 0.3 else ["save", {k: value() for k in rng.sample(keys, rng.randrange(1, 3))}]
               for _ in range(rng.randrange(1, 4))]
        shared = {k: v for k, v in ((k, value()) for k in keys) if us._is_set(v)}
        if before is None:                                 # Python は 0 と False、1 と 1.0 と True を同じ値とみなす
            ops, shared = [["save", dict(zip(keys, (0, False, 1, True, 1.0, [0])))]], dict(zip(keys, (False, 0, 1.0, 1, 2, [False])))
        with mock.patch.object(config, "USER_CONFIG_PATH", path), \
                mock.patch.object(dist, "value", shared.get):
            for how, a in ops:
                us.forget(a) if how == "forget" else us.save_many(a)
            data = us.load_checked()
            stored.append([before, ops, tree(root), shared, [[k, us.get(k), us.terminal_value(k, data), us.origin(k)] for k in keys]])

    # ---- 管理者パスワード(作り物)
    default = "見本の合言葉"
    fixed = [ap._encode(p, s, n) for p, s, n in [("たんご1234", b"0123456789abcdef", 1000), ("x", b"\xff" * 16, 7), ("", b"", 1)]]
    matches = [[p, s, ap._matches(p, s)] for p in ("たんご1234", "x", "", "違う") for s in
               fixed + ["", "pbkdf2$1000$x", "md5$1$eA==$eA==", "pbkdf2$abc$eA==$eA==", fixed[0][:-4] + "AAA=", "pbkdf2$7$!!$x"]]
    changes = []
    for mine, shared, how, args in [
            (None, None, "change", (default, "あたらしい", "あたらしい")), (None, None, "change", ("違う", "あたらしい", "あたらしい")),
            (None, None, "change", (default, "短い", "短い")), (None, None, "change", (default, "あたらしい", "あたらしく")),
            (None, None, "change", (default, default, default)), (fixed[0], None, "change", ("たんご1234", "12345", "12345")),
            (fixed[0], None, "change", (default, "12345", "12345")), (None, fixed[0], "change", ("たんご1234", "12345", "12345")),
            (fixed[1], fixed[0], "reset", ("x",)), (fixed[1], None, "reset", ("x",)), (fixed[1], None, "reset", ("違う",)),
            ("", None, "reset", (default,)), (5, None, "reset", (default,)), ("壊れた値", None, "change", (default, "12345", "12345"))]:
        root = fresh("合言葉")
        path = root / "u.json"
        if mine is not None:
            plant(root, {"u.json": json.dumps({"admin_password": mine, "残る": 1}, ensure_ascii=False)})
        with mock.patch.object(config, "USER_CONFIG_PATH", path), mock.patch.object(dist, "value", lambda k: shared), \
                mock.patch.object(ap, "SETTINGS", SimpleNamespace(admin_password=default)), \
                mock.patch.object(ap.os, "urandom", lambda n: b"salt" * (n // 4)):
            r = getattr(ap, how)(*args)
        changes.append([mine, shared, how, list(args), [r.ok, r.message, r.reason], tree(root)])

    # ---- ラインの名前
    words = ["L-1", "L1", "l-1", "L-1", "LVC", "lvc", "HVC", "機側", "LS", "ls", "NS1", "AIM", "トット", "トット", "TOT", "バランサー", "BALA",
             "中板", "中板3", "中板3", "中板0", "中板8", "中板 3", "中板12", "MARU", "maru3", "MARU:3", "中板:3", "L1:2", "", " ", "知らない", "3",
             "L 1", "中板a", "x中板3", "NS1:", "H-V-C", "中板٣"]
    words += ["".join(pick(["L", "-", "1", "中板", "3", " ", "V", "C", "MARU", ":", "機側", "8"]) for _ in range(rng.randrange(1, 4))) for _ in range(times * 3)]
    lines = [[w, ln.same(w), ln.upgrade(w), ln.upgrade_key(w), ln.label(w, "3"), (lambda r: [r.code or "", str(r.number or ""), r.problem])(ln.read(w)),
              ln.hint(w), ln.check(w)] for w in words]

    # ---- アクセス権限
    people, pcs = ["user01", "USER02", "山 太郎", "会社\\user01"], ["PC-01", "pc-02", "PC-01"]
    rights = ["L-1", "中板3", "中板", "L-1,HVC", "Administrator", "administrator・中板2", "mode: fullaccess", "閲覧;L1", "", "MARU3/知らない", "L-1、L-1", "中板9", None]
    tables = [[], [{"名": "x"}], [{"権限": "L-1", "名前": "user01"}]]
    for _ in range(times * 4):
        cols = pick([["管理番号", "ログインID", "PC名", "権限", "有効"], ["ログイン名", "権限"], ["PC名", "権限", "有効"], ["だれ", "権限"], ["ユーザーID", "コンピュータ名", "権限"]])
        make = {"管理番号": lambda i: i + 10, "権限": lambda i: pick(rights), "有効": lambda i: pick([None, "", 1, 0, "いいえ", "×", True, False, "有効", 1.0])}
        tables.append([{c: make.get(c, lambda i, c=c: pick([None, ""] + (pcs if "PC" in c or "コン" in c else people)))(i) for c in cols}
                       for i in range(rng.randrange(1, 6))])
    who = [("user01", "PC-01", ""), ("user02", "PC-09", "山 太郎"), ("", "", ""), ("USER01", "pc-02", ""), ("", "PC-01", "")]
    decided = []
    for rows in tables:
        got = []
        for me in rng.sample(who, 2):
            d = ar.decide(rows, ar.Identity(*me))
            got.append([list(me), [d.admin, d.full_access, d.line, d.number or "", list(d.lines),
                                   [[r.number, r.matched_by, r.matched_value, r.rights] for r in d.rows], list(d.ignored), d.problem,
                                   d.applied_key, d.summary()]])
        decided.append([[[[k, enc(v)] for k, v in r.items()] for r in rows], got, [[f.number, f.key, f.message, f.describe()] for f in ar.inspect(rows)]])

    # ---- 配布設定
    all_keys = [k for i in dist.ITEMS for k in i.setting_keys]

    def some(n):
        return {k: pick([True, False, 0, 1]) if "time_split" in k or "enabled" in k else pick(["あ", "い", "", "X:\\共有", fixed[0] if k == "admin_password" else 3])
                for k in rng.sample(all_keys, min(n, len(all_keys)))}
    shares = []
    for i in range(times * 3):
        root = fresh("配布")
        launch = root / "tools" / "nippou"
        launch.mkdir(parents=True)
        files, own = {}, launch / "配布設定"
        dump = lambda v: json.dumps(v, ensure_ascii=False, indent=2)                                               # noqa: E731
        if rng.random() < 0.75:
            files["config/tools.json"] = "{}"
        stamp = lambda: pick(["2026-12-01 08:00", "2026-12-02 09:30", "2026-12-02 09:30:10", "", "x"])             # noqa: E731
        meta = lambda: {"format": pick([1, 1, 1, 1, 2, "1"]), "created_at": stamp(), "created_on": "PC-01",         # noqa: E731
                        "settings": pick([some(5), some(8), {}, {"知らない": 1}])}
        if rng.random() < 0.7:
            files["tools/nippou/配布設定/設定.json"] = pick(["", "\ufeff"]) + pick([dump(meta()), dump(meta()), dump(meta()), "[1]"])
        if rng.random() < 0.3:
            files["tools/nippou/配布設定/音/押す.wav"] = "wav1"
            files["tools/nippou/配布設定/音/鳴る.wav"] = "wav2"
        if rng.random() < 0.5:
            files["配布設定/日報複合ツール.json"] = dump({"tools": pick([{"nippou": meta()}, {"nippou": meta()}, {}, [1]])})
        if rng.random() < 0.2:
            files["tools/nippou/配布先/設定.json"] = dump(some(4))
        if rng.random() < 0.2:
            files["tools/nippou/config/site.json"] = dump(some(4))
        plant(root, files)
        first = {**some(6), **({"distribution_values": some(4)} if rng.random() < 0.5 else {}),
                 **({"sound_dir": pick(["", "D:\\音"])} if rng.random() < 0.4 else {})}
        if rng.random() < 0.8:
            plant(root, {"手元/u.json": dump(first)})
            files["手元/u.json"] = dump(first)
        overwrite = rng.random() < 0.3
        with mock.patch.object(config, "USER_CONFIG_PATH", root / "手元" / "u.json"), mock.patch.object(dist, "launch_dir", lambda: launch), \
                mock.patch.object(dist, "terminal_sound_dir", lambda: root / "手元" / "音声"), mock.patch.object(dist, "_now", lambda: "2026-12-03 04:05"):
            bundle, error = dist._read()
            got = {"error": bool(error)}
            if not error and bundle is not None:
                reading = dist.reading(bundle)
                got.update(settings=bundle.settings, sounds=[p.name for p in bundle.sounds], at=bundle.created_at, on=bundle.created_on,
                           legacy=bundle.legacy, integrated=bundle.integrated, file=str(bundle.file or ""), source=str(bundle.source),
                           contents=[[c["label"], c["value"]] for c in dist.contents(bundle)], reading=[reading["applied"], reading["kept"]],
                           values=[[k, dist.value(k)] for k in ("sound_dir", "report_out_dir", "terminal_line")])
                r = dist._apply(bundle, overwrite=overwrite)
                got.update(applied=r.applied, kept=r.kept, text=r.as_text())
                got["after"] = tree(root / "手元")
                r = dist._apply(bundle, overwrite=False)            # もう1度読んでも変わらない
                got["again"] = [r.applied, r.kept, tree(root / "手元")]
        got = no_place(got, str(root).replace("\\", "\\\\"), root)
        shares.append([files, overwrite, got])
    stamps = ["2026-12-01 08:00", "", "2026", "20261201", "2026/12/01 08:00:05.123456", "x2026-12-01"]
    return {"keys": keys, "stored": stored, "default": default, "matches": matches, "changes": changes, "lines": lines, "decided": decided,
            "tokens": [[t, ar.tokens(t)] for t in ["a,b、c/d/e・f;g;h", " , ", "", "a , b"]],
            "shares": shares, "stamps": [[t, dist.stamp(t)] for t in stamps],
            "encoded": [["たんご1234", b"0123456789abcdef".hex(), 1000, fixed[0]], ["x", (b"\xff" * 16).hex(), 7, fixed[1]], ["", "", 1, fixed[2]]]}


# ==================================================================
# 土7 画面の覚え・フォルダーへ直接書く
# ==================================================================
def screens(rng, many):
    ui = load("golden_ui_memory", "tools", "nippou", "ui_memory.py")
    so = load("golden_save_out", "tools", "kanban", "save_out.py")
    pick, times = rng.choice, 1500 if many else 60
    names, prefixes = ["色", "文字の大きさ"], ["書きかけ:", "欄:"]
    memories = []
    for _ in range(times):
        root = fresh("覚え")
        key = lambda: pick(names + ["書きかけ:1", "書きかけ:2", "欄:</script>", "知らない"] if rng.random() < 0.2 else names + ["書きかけ:1", "欄:a"])  # noqa: E731
        val = lambda: pick(["", "dark", "あ<b>\"\\\n", "😀\x7f", "1"] if rng.random() < 0.95 else [3, None])      # noqa: E731
        before = pick([None, None, "{}", "壊れ{", "[]", json.dumps({"色": "x", "知らない": "y", "欄:z": 3}, ensure_ascii=False)])
        if before is not None:
            plant(root, {ui.FILENAME: before})
        bodies = []
        for _ in range(rng.randrange(1, 5)):
            body = {k: v for k, v in {"set": {key(): val() for _ in range(rng.randrange(0, 3))}, "take": {key(): val() for _ in range(rng.randrange(0, 2))},
                                      "remove": [key() for _ in range(rng.randrange(0, 2))]}.items() if rng.random() < 0.7}
            bodies.append(pick([body] * 12 + [None, [], {"set": []}, {"set": [1]}, {"remove": "x"}, {"remove": 0}, {"take": "a"}]))
        memory = ui.Memory(lambda: root, names, prefixes, theme_key="色")
        got = []
        for body in bodies:
            got.append(said(memory.apply, body))
        tag = memory.tag("印") if not memories else None
        files = {("脇へ" if "壊れていた" in k else k): v for k, v in tree(root).items()}
        memories.append([before, bodies, got, files, tag])
    theme = []
    for text in (None, "{}", '{"theme_default": "dark"}', '\ufeff{"theme_default": "light"}', '{"theme_default": 3}', "[1]", "壊"):
        root = fresh("色")
        if text is not None:
            plant(root, {"u.json": text})
        with mock.patch.dict(os.environ, ALLTOOLS_PORTAL="1", ALLTOOLS_SETTINGS_PATH=str(root / "u.json")):
            theme.append([text, ui.shell_theme()])

    words = ["集計.csv", "a/b:c*.CSV", " x.txt ", "x.txt. .", "x.exe", "", "con.csv", "COM1.txt", "com10.csv", "conx.csv", "a\x00b.csv", ".csv", "あ" * 146 + ".csv",
             "あ" * 147 + ".csv", "nul", "lpt9.a.csv", "\u3000名\u3000.csv", "..csv", "aux .csv"]
    words += ["".join(pick(["a", "あ", ".", " ", "/", "\\", ".csv", ".txt", "con", "com", "1", "?"]) for _ in range(rng.randrange(1, 6))) for _ in range(times * 2)]
    saves = []
    for _ in range(times):
        root = fresh("書出")
        plant(root, {f: "前" for f in rng.sample(["a.csv", "a (2).csv", "b.txt", "下/c.csv"], rng.randrange(0, 4))})
        before, got = tree(root), []
        for i in range(rng.randrange(1, 4)):
            ask = [pick(["", "", "下", "無い", "無い/深い"]), pick(["a.csv", "b.txt", "c/d.csv", "x"]), f"中身{i}", rng.random() < 0.4]
            try:
                answer_ = no_place(so.save(root / ask[0] if ask[0] else root, ask[1], ask[2].encode(), create=ask[3]), root)
            except so.Refused as exc:
                answer_ = {"err": [exc.code, no_place(str(exc), root), exc.status]}
            got.append([ask, answer_])
        saves.append([before, got, tree(root)])
    dirs = []
    for files, text in [(["b/x", "A/x", "c.txt"], ""), ([], ""), ([], "無い"), (["あ/x", "い/深い/x"], "い")]:
        root = fresh("選ぶ")
        plant(root, {f: "x" for f in files})
        r = so.folders(str(root / text if text else root))
        dirs.append([files, text, no_place([r["path"], r["parent"], [[d["name"], d["path"]] for d in r["dirs"]], r["message"]], root, root.parent)])
    memory, sizes = ui.Memory(lambda: fresh("覚え"), names), []
    for n in (60000, 60001):
        sizes.append([n, said(lambda: len(memory.apply({"set": {"色": "長" * n}})["色"]))])
    return {"names": names, "prefixes": prefixes, "sizes": sizes, "memories": memories, "theme": theme,
            "clean": [[w, said(so.clean_name, w)] for w in words], "saves": saves, "folders": dirs, "empty": so.folders(" ")["path"]}


# ==================================================================
# 点1 点検表: 名前の決め方・設定ファイル・読めなかったフォルダを前の一覧から残す
# ==================================================================
@contextlib.contextmanager
def tool_modules(folder):
    """ほかのツールにも `app` `dbkit` があるので、使う間だけそのツールのフォルダを先に見る。"""
    def mine():
        return [n for n in sys.modules if n.split(".")[0] in ("app", "core", "dbkit")]
    aside = {n: sys.modules.pop(n) for n in mine()}
    try:
        with mock.patch.object(sys, "path", [str(ROOT / "tools" / folder), *sys.path]):
            yield
    finally:
        for n in mine():
            del sys.modules[n]
        sys.modules.update(aside)


def inspection(rng, many):
    with tool_modules("inspection"):
        from app.services import inspection_service as sv
        from app.services import settings_service as st

    parts = ["梱包", "Line A", "ßtraße", "SS", "ﾗｲﾝB", "İx", "日常 点検", "Ａ", "a_b", ""]
    names = []
    for _ in range(3000 if many else 150):
        cat, sub_ = rng.choice(parts), rng.choice(parts)
        head = rng.choice([f"{cat}_{sub_}_", f"{cat}_{sub_}_".upper(), f"{cat}_{sub_}_".lower(), f" {cat}_{sub_}_", f"{cat}_", ""])
        base, need = head + rng.choice(["コンベア", " x ", "", "v1.2", "_"]), rng.random() < .7
        names.append([cat, sub_, base, need, sv.display_name(cat, sub_, base, need), sv.make_item_id(cat, sub_, base)])

    confs = []
    texts = [None, "", "[]", "{", "{}", '{"extensions": ["XLSX", ".Xls", "xlsm"], "root_folder": null}',
             '{"extensions": [".DOC", " ", 5], "require_name_prefix": 0, "root_folder": 12}', '{"extensions": [], "require_name_prefix": ""}',
             '{"extensions": "xls", "root_folder": "//s/k//a/../b/"}', "\ufeff{\"root_folder\": \"x\"}"]
    for text in texts:
        path = fresh("conf") / "c.json"
        if text is not None:
            path.write_text(text, encoding="utf-8")
        cfg = st.load_inspection_config(path)
        confs.append([text, cfg.root_folder, cfg.extensions, cfg.require_name_prefix, bool(cfg.load_error), st.normalize_folder(cfg.root_folder)])

    def item(root, cat, sub_, name):
        return sv.InspectionItem(id=sv.make_item_id(cat, sub_, name), name=name, file_name=name, category=cat, subcategory=sub_,
                                 path="/".join([root, cat, sub_, name]), ext="xlsx", size=rng.randint(0, 9), modified=rng.random() * 1e9)

    def listing(root):
        inv = sv.Inventory(root=root, root_exists=True, scanned_at=rng.random() * 1e9, scan_ms=rng.randint(0, 99))
        for c in sorted(rng.sample(["b", "A", "ß", "c"], rng.randint(0, 3)), key=sv._sort_key):
            cat = sv.Category(c)
            for u in sorted(rng.sample(["x", "Y", "z"], rng.randint(1, 3)), key=sv._sort_key):
                got = sv.SubCategory(u)
                for n in sorted(rng.sample(["1.xlsx", "あ.xlsx", "B.xlsx", "ß.xlsx", "a.xlsx"], rng.randint(0, 4)), key=sv._sort_key):
                    got.items.append(item(root, c, u, n))
                if rng.random() < .3 or not got.items:
                    got.unmatched.append(sv.UnmatchedFile("他.xls", f"{c}_{u}_"))
                inv.total_files += len(got.items) + len(got.unmatched)
                inv.listed_files += len(got.items)
                cat.subcategories.append(got)
            inv.categories.append(cat)
        return inv

    def whole(inv):
        return {**sv.inventory_to_cache(inv), "unreadable": inv.unreadable, "kept": inv.kept, "notice": inv.notice}

    keeps = []
    for _ in range(2000 if many else 50):
        old, new = listing(rng.choice(["/r", "/r/", "/r", "/q"])), listing("/r")
        old.root_exists = rng.random() < .95
        spots = ["/r/b", "/r/A", "/r/A/x", "/r/b/z", "/r/ß/Y", "/r//c/x", "/r/A/Y/a.xlsx", "/r/b/x/1.xlsx"] + ["/r"] * (rng.random() < .2)
        new.errors = [{"path": p, "message": "読めない"} for p in rng.sample(spots, rng.randint(0, 5))]
        if rng.random() < .15:
            new = sv.Inventory(root="/r", root_exists=False, scanned_at=5.5, errors=new.errors, unreadable=rng.random() < .6)
        keeps.append([whole(old), whole(new), whole(sv.keep_unread(new, old)), sv.keep_unread(new, old).to_dict()])
    return {"names": names, "confs": confs, "keeps": keeps}


# ==================================================================
# 点2 点検表: プレビューと印刷。Excel・Word の代わりは `tools/inspection/tests/fake_worker.py`
# ==================================================================
FAKE_WORKER = ROOT / "tools" / "inspection" / "tests" / "fake_worker.py"
OFFICE_TREE = ["梱包_日常_1号機.xlsx", "梱包_日常_fail.xls", "梱包_日常_手順.docx", "梱包_日常_一覧.doc", "梱包_日常_エラー.xlsm"]


def office(rng, many):
    with tool_modules("inspection"):
        return _office(rng, many)


def _office(rng, many):
    from types import SimpleNamespace

    from app.errors import ApiError
    from app.repositories.preview_cache import PreviewCache
    from app.services import excel_service as ex
    from app.services import inspection_service as sv
    from app.services import preview_service as pv
    from app.services import print_service as pr
    from app.services import settings_service as st
    from core import event_log
    from core.process_tracking import TrackedProcessRegistry

    out = {}
    codes = [*ex.ERROR_MESSAGES, "知らない"]
    out["messages"] = [[c, ex.message_for(c), ex.message_for(c, "excel"), ex.message_for(c, "word")] for c in codes]
    out["stages"] = [[s, ex.stage_label(s)] for s in [*ex.STAGE_LABELS, "知らない", ""]]
    numbers = [f"0x{n:08X}" for n in ex._ERRNO_HINTS] + ["0x1CE", "1ce", " 0X1AD ", "0x5", "", "x", "0x", "462", "-2146827284", "0x800A03EC"]
    out["errnos"] = [[n, ex.explain_errno(n)] for n in numbers]
    paths = ["a.xlsx", "b/あ.DOC", "x.docm", "x.docx.xls", "doc", ".doc", "a.b/c", "x.DocX"]
    out["kinds"] = [[p, ex.kind_of(p)] for p in paths]
    out["labels"] = [[k, ex.app_label(k)] for k in ([], ["word"], ["excel"], ["excel", "word"], ["word", "word"])]

    owners = []
    names = ["Yamada", "現場 太郎", "a", "ﾔﾏﾀﾞ", " x ", "", "a\tb"]
    for _ in range(2000 if many else 60):
        name = rng.choice(names)
        ansi = name.encode("cp932")
        size = rng.choice([len(name), len(ansi), len(name), rng.randint(0, 20)])
        data = bytes([size]) + ansi
        data = (data + b" " * 60)[:rng.choice([53, 54, 55, 56])] if rng.random() < .8 else data
        if rng.random() < .7:
            data += bytes([rng.choice([size, len(name)]), 0]) + name.encode("utf-16-le")
        data = data[:rng.choice([len(data), len(data), rng.randint(0, len(data))])]
        owners.append([data.hex(), ex._owner_name(data)])
    out["owners"] = owners

    copies = [1, 0, -3, 2.5, 3.5, 100, 101, 1e300, "5", " 7 ", "1_0", "２", "x", "", None, True, "nan", "inf", "0.5", "1.5", [], 99.5]
    out["copies"] = [[c, most, answer(pr.parse_copies, c, most)] for c in copies for most in (100, 5)]
    out["pdf_ranges"] = [[a, b, ex.pdf_range_label(a, b)] for a in (0, 1, 5) for b in (0, 1, 3, 5, 9)]
    out["dummy"] = [ex._dummy_svg("<点検&\"表'>"), ex._dummy_pdf().hex()]
    values = [None, True, False, 0, 1, 5, 12.7, -4, 1e9, "30", " 40.9 ", "x", "", "nan", "inf", [], "printer", "Printer", "DUMMY", "vbscript"]
    keys = ["backend", "disable_macros", "block_password_prompt", "preview_timeout_sec", "print_item_timeout_sec", "excel_exit_grace_sec",
            "keep_alive_sec", "preview_appearance", "preview_scale", "preview_max_pixels", "preview_max_rows", "preview_max_cols",
            "close_open_copy", "word_preview_pdf", "word_preview_max_pages"]
    confs = [{}, {"excel": []}, {"print": 5}]
    confs += [{"excel": {k: v}} for k in keys for v in values] + [{"print": {"max_copies": v}} for v in values]
    out["confs"] = []
    place = fresh("office") / "c.json"
    for raw in confs:
        place.write_text(json.dumps(raw), encoding="utf-8")
        cfg = st.load_inspection_config(place)
        e = cfg.excel
        service = pv.PreviewService(cfg, None, SimpleNamespace(backend_name=e.backend), None, None)
        out["confs"].append([raw, [e.backend, e.disable_macros, e.block_password_prompt, e.preview_timeout_sec, e.print_item_timeout_sec,
                                   e.excel_exit_grace_sec, e.keep_alive_sec, e.preview_scale, cfg.max_copies, e.close_open_copy],
                             [service._variant(k, p) for k in ("excel", "word") for p in (True, False)]])
    out["keys"] = [[p, m, n, v, PreviewCache.make_key(p, m, n, v)] for p, m, n, v in
                   [("/a/あ.xlsx", 1700000000123456789, 5, "x|1"), ("/a/../b.doc", 0, 0, ""), ("rel", 12, 34, "vbscript|screen|2.0")]]
    if os.name != "nt":                                 # Windows では本物のクリップボードを読むので、見本と比べない
        out["runs"] = office_runs(SimpleNamespace(**locals()))
    return out


def office_runs(m):
    """1つの場面 = 指示に足すもの・設定・押した順。答え、記録、ログ、残った控えを見本にする。"""
    png = "89504e470d0a1a0a00"
    pdf = b"%PDF-1.7\nx\n%%EOF".hex()
    one, bad, doc, old, err = range(5)
    see, image, draw = lambda *i: ["preview", *i], lambda *i: ["image", *i], lambda *i: ["print", *i]
    scenes = [
        ["絵(グラフ経由)と控え", {"fake_png_hex": png}, {}, [see(one), see(one), ["force", one]]],
        ["絵を取れない", {}, {}, [see(one)]],
        ["コピーに失敗", {"fake_copy_fail": "1"}, {}, [see(one), draw(one)]],
        ["Excel が無い", {"fake_no_excel": "1"}, {}, [see(one), draw(one, doc)]],
        ["指示が届かない", {"fake_job_unreadable": "1"}, {}, [see(one), see(doc), draw(one)]],
        ["途中で落ちる", {"fake_die_after": "1"}, {}, [see(one), see(old), draw(one, doc), draw(old)]],
        ["入力が切れる", {"fake_stdin_eof": "1"}, {}, [draw(one, doc)]],
        ["印刷いろいろ", {}, {}, [draw(one, bad, doc), draw(doc, old), draw(one, one)]],
        ["2件目で止まる", {"fake_hang_at": "2"}, {"print_item_timeout_sec": 1}, [draw(one, old, doc)]],
        ["残さない設定", {}, {"keep_alive_sec": 0}, [draw(one), draw(doc)]],
        ["Word の PDF", {}, {}, [see(doc), see(doc), image(doc)]],
        ["PDF のページ", {"fake_pages": "30", "fake_pdf_hex": pdf}, {"word_preview_max_pages": 20}, [see(old)]],
        ["PDF にしない設定", {}, {"word_preview_pdf": False}, [see(doc)]],
        ["PDF の形でない", {"fake_pdf": "bad"}, {}, [see(doc)]],
        ["古い Word", {"fake_pdf": "none"}, {}, [see(doc)]],
        ["Word が無い", {"fake_no_word": "1"}, {}, [see(doc), draw(one, doc)]],
        ["Word で開けない", {"fake_word_open_fail": "1"}, {}, [see(doc), draw(doc, one)]],
        ["Word が開く所で止まる", {"fake_word_hang": "open"}, {"preview_timeout_sec": 1, "print_item_timeout_sec": 1}, [see(doc), draw(doc)]],
        ["Word が印刷で止まる", {"fake_word_hang": "print"}, {"print_item_timeout_sec": 1}, [draw(doc, one)]],
        ["利用者の Word", {"fake_user_word": "1", "fake_shared_window": "1"}, {}, [see(doc), draw(doc, old)]],
        ["利用者の文書", {"fake_user_doc": "1"}, {}, [draw(doc)]],
        ["開いたまま", {"fake_open_here": "1,3"}, {}, [see(doc), draw(one, bad, doc)]],
        ["開いたままを閉じない", {"fake_open_here": "1"}, {"close_open_copy": False}, [see(doc), draw(one)]],
        ["ほかの人が開いている", {}, {}, [["owner", doc], ["owner", one], see(doc), draw(one, doc, bad)]],
        ["無いファイル", {}, {}, [["delete", one], see(one), draw(one)]],
        ["断り", {}, {}, [["preview", None], ["print"], ["print", None, one], ["copies", "x", one], ["copies", 250, one], ["cancel"]]],
        ["中止", {}, {}, [["stop", one, doc]]],
    ]
    for gone in ("open", "pdf", "page", "print"):
        for times in ("", ":twice"):
            scenes.append([f"Word が {gone} で終わる{times}", {"fake_word_gone": gone + times}, {}, [see(doc), draw(doc, one)]])
    return [[name, extra, conf, steps, run_scene(m, extra, conf, steps)] for name, extra, conf, steps in scenes]


def run_scene(m, extra, conf, steps):
    root = fresh("scene")
    folder = root / "表" / "梱包" / "日常"
    folder.mkdir(parents=True)
    inv = m.sv.Inventory(root=str(root / "表"), root_exists=True, scanned_at=1.0)
    sub_ = m.sv.SubCategory("日常")
    for name in OFFICE_TREE:
        path = folder / name
        path.write_bytes(b"x")
        base = m.sv.display_name("梱包", "日常", path.stem, True)
        sub_.items.append(m.sv.InspectionItem(id=m.sv.make_item_id("梱包", "日常", name), name=base, file_name=name, category="梱包",
                                              subcategory="日常", path=str(path), ext=path.suffix[1:], size=1, modified=1.0))
    inv.categories.append(m.sv.Category("梱包", [sub_]))
    items = sub_.items
    said, logs = [], []

    class Catch(logging.Handler):
        def emit(self, r):
            if r.levelno >= logging.INFO:
                logs.append([r.name, r.levelname, r.getMessage()])

    def logger(name):
        got = logging.Logger(name)
        got.addHandler(Catch())
        return got

    class Backend(m.ex.VbsExcelBackend):
        def _command(self):
            return [sys.executable, str(FAKE_WORKER), "session", json.dumps(extra)]

    def record(op, result="info", *, ref="", why=None, **fields):
        said.append([op, result, {k: v for k, v in fields.items() if k != "screen" and v is not None and v != ""}])
        return ref

    raw = {"preview_timeout_sec": 5, "print_item_timeout_sec": 5, "excel_exit_grace_sec": 1, **conf}
    cfg = m.st.InspectionConfig(excel=m.st.ExcelConfig(backend="vbscript", **raw))
    registry = m.TrackedProcessRegistry(str(root / "runtime" / "tracked_processes.json"), logger("app.excel"))
    inspection_ = m.SimpleNamespace(get_item=lambda i: next((x for x in items if x.id == i), None))
    results = []

    def step(fn):
        try:
            return ["ok", fn()]
        except m.ApiError as exc:
            return ["断り", exc.status, exc.code, exc.message, exc.detail or "", {k: v for k, v in exc.context.items() if v is not None and v != ""}]

    # 見本作りの間は記録を止めてある。ここだけは、記録も見本にする
    before = logging.root.manager.disable
    logging.disable(logging.NOTSET)
    try:
        return _scene(m, steps, items, results, said, logs, root, step, record, Backend, cfg, registry, inspection_, logger)
    finally:
        logging.disable(before)


def _scene(m, steps, items, results, said, logs, root, step, record, Backend, cfg, registry, inspection_, logger):
    with mock.patch.object(m.event_log, "record", record), \
            mock.patch.dict(os.environ, {"ISP_FAKE_TEMP": str(root / "temp")}):
        excel = m.ex.ExcelService(cfg, logger("app.excel"), registry, str(root / "work"))
        excel.backend = Backend(cfg, str(root / "work"), registry, logger("app.excel"))
        excel.backend.printer_provider = lambda: "P1"
        cache = m.PreviewCache(str(root / "cache"))
        preview = m.pv.PreviewService(cfg, inspection_, excel, cache, logger("app.preview"))
        printing = m.pr.PrintService(inspection_, excel, lambda: "P1", logger("app.print"), max_copies=100)
        for what, *targets in steps:
            ids = [items[t].id if isinstance(t, int) else "無い" for t in targets[what == "copies":] if t is None or isinstance(t, int)]
            if what in ("preview", "force", "image"):
                got = step(lambda: preview.get_preview(ids[0], force=what == "force", as_image=what == "image"))
                if got[0] == "ok":
                    data, mime = cache.read(got[1]["key"])
                    got.append([hashlib.sha1(data).hexdigest(), mime])
                results.append(got)
            elif what in ("print", "copies", "stop"):
                raw_copies = 2
                if what == "copies":
                    raw_copies = targets[0]
                got = step(lambda: printing.start(ids, raw_copies, "s1"))
                if got[0] == "ok":
                    if what == "stop":
                        printing.cancel()
                    printing.wait_idle(60)
                    got = ["ok", printing.status()]
                results.append(got)
            elif what == "cancel":
                results.append(step(printing.cancel))
            elif what == "owner":
                item = Path(items[targets[0]].path)
                (item.parent / ("~$" + (item.name[2:] if targets[0] == 2 else item.name))).write_bytes(owner_file("現場 太郎"))
            elif what == "delete":
                os.remove(items[targets[0]].path)
        excel.shutdown("試験")
        left = len(registry.entries())
    return steady(no_place([results, said, sorted(logs) if any(s[0] == "stop" for s in steps) else logs, left], root))


#: 実行のたびに変わるもの(時刻・番号・かかった時間)。Rust の試験(`biz/tests/office.rs`)も同じ決まりで消す
CHANGING = ("started_at", "finished_at", "generated_at", "elapsed_ms", "job", "job_id", "ref")
CHANGING_TEXT = [(r"\b[0-9a-f]{32}\b", "<鍵>"), (r"\b(job|pid)=[0-9a-f]+", r"\1=0"), (r"\b\d+ ?ms", "0ms"), (r"\b\d+\.\d秒", "0秒")]


def steady(value):
    if isinstance(value, dict):
        return {k: (0 if k in CHANGING and v else steady(v)) for k, v in value.items()}
    if isinstance(value, list):
        return [steady(v) for v in value]
    if isinstance(value, str):
        for pattern, to in CHANGING_TEXT:
            value = re.sub(pattern, to, value)
    return value


def owner_file(name):
    head = bytes([len(name)]) + name.encode("cp932")
    return head.ljust(54, b" ") + bytes([len(name), 0]) + name.encode("utf-16-le")


# ==================================================================
# 暦1 カレンダー: 祝日・見せる範囲・印刷の1枚
# ==================================================================
def calendar(rng, many):
    with mock.patch.object(sys, "path", [str(ROOT / "tools" / "calendar"), *sys.path]):
        from calendar_app import db, holiday, printing, view_rights
        from calendar_app import settings as conf
        from calendar_app import config
        from calendar_app.presenters import calendar as screen
        from calendar_app.repository import Repository

    day, names = date(1946, 1, 1), []
    while day.year < 2156:
        if holiday.holiday_name(day):
            names.append([day.isoformat(), holiday.holiday_name(day)])
        day += timedelta(days=1)
    months = [[y, m, *screen.clamp(y, m)] for y in (-5, 1999, 2000, 2026, 2100, 2101, 10 ** 12) for m in (-3, 0, 1, 7, 12, 13, 99)]

    ints = []
    for text in ["5", " 12 ", "+7", "-3", "", " ", "1_0", "1__0", "_1", "1_", "٣", "１２", "1.0", "5月", "- 5", "+-5", "0x1", "007", "9" * 18, "9" * 4301, "²", "\x1c5", "5\x1f", "\x855", "\u30005", "\x0b5", "+"]:
        row = [text]
        for read in (int, float):
            try:
                row.append(enc(read(text)))
            except ValueError:
                row.append(None)
        ints.append(row)

    words = [*config.ALL_LINE_NAMES, "全部", "自分", "以外", "その他", "コイル以外", "自分以外", "全部以外", "ＬＶＣ", "ｺｲﾙ以外", "", "無い", "l-1"]

    def spec():
        return rng.choice(["", " ", "　"]) + rng.choice([",", "、", "・", "/", ";", " ", "，", " , "]).join(rng.choices(words, k=rng.randint(0, 4)))

    lines = [*config.ALL_LINE_NAMES, "", "その他", "無い"]
    allowed = []
    for _ in range(20000 if many else 400):
        row = [spec(), rng.choice(lines), rng.choice(lines)]
        allowed.append([*row, view_rights.allows(*row)])

    def rights(r):
        return [r.rest, r.comment, r.choose, r.origin]

    def rule():
        some = lambda *v: rng.choice(v)                                               # noqa: E731
        return {"ログインID": some("", "", None, "user1", "ＵＳＥＲ１", " user1 "), "PC名": some("", "", None, "PC-1", "pc-1", "PC-2"),
                "ライン": some(*lines, None, " コイル", "ＬＶＣ"), "休みを見るライン": some(spec(), None), "連絡を見るライン": spec(),
                "宛先を選べる": some(0, 1, None, "無効", "×", "FALSE", "false", 1.0, 2), "有効": some(1, 1, 1, None, 0, "×", "OFF", " No ", "無効", "", "Ｎ")}

    decided = []
    for _ in range(6000 if many else 150):
        rows = [rule() for _ in range(rng.randint(0, 5))]
        who = [rng.choice(lines), rng.choice(["User1", "other", ""]), rng.choice(["pc-1", "PC-9"])]
        decided.append([[[*r.items()] for r in rows], *who, rights(view_rights.decide(rows, *who))])
    decided += [[None, line, "", "", rights(view_rights.fallback(line))] for line in lines]

    # 印刷: 手元DB・設定・閲覧権限の表から、1枚の HTML まで
    class Now(datetime):
        @classmethod
        def now(cls, tz=None):
            return cls(2026, 11, 9, 5, 7, 3)

    texts = ["見本 一郎", "a<b>&\"c\"'d'", "@ROWS@ 1@2", "長い連絡 " * 6, "改\n行", "", "　空白 "]
    prints = []
    for i in range(150 if many else 8):
        root = fresh("calendar")
        year, month = rng.choice([(2026, 5), (2019, 10), (2026, 2), (2000, 1), (2100, 12), (rng.randint(2000, 2100), rng.randint(1, 12))])
        start = screen.grid_start(year, month)
        records = []
        for _ in range(rng.choice([0, 30, 120])):
            on = (start + timedelta(days=rng.randint(-2, 44))).strftime("%Y/%m/%d")
            records.append([on, rng.choice(["休み", "休み", "その他", "その他", "別"]), rng.choice(texts), rng.choice(["A", "B", " 昼勤 ", ""]),
                            rng.choice([*config.ALL_LINE_NAMES, "", " LVC "]), rng.choice(["", "A", " C "])])
        records.append(["2026-05-03", "休み", "日付の形が違う", "A", "コイル", ""])
        statements = [['INSERT INTO "休み管理" ("日付","区分","登録内容","班","ライン","記入班") VALUES (?,?,?,?,?,?)', *r] for r in records]
        table = [rule() for _ in range(rng.randint(1, 4))] if i % 3 else None
        given = {"PCライン": rng.choice([*config.ALL_LINE_NAMES, "", "<b>", 5]), "マスタDBフォルダ": rng.choice(["share", ' "share" ', "無い", ""]),
                 "保存用DBフォルダ": rng.choice(["share", "", 3])}
        conn = db.connect(root / "calendar.db")
        for sql, *values in statements:
            conn.execute(sql, values)
        conn.commit()
        (root / "share").mkdir()
        make_db(root / "share" / "梱包資材マスタ.sqlite3", [["CREATE TABLE x (y)"]])
        rows = [[f"CREATE TABLE \"閲覧権限\" (\"管理番号\" INTEGER PRIMARY KEY, " + ", ".join(f'"{n}"' for n in rule()) + ")"]]
        for r in table or []:
            rows.append([f'INSERT INTO "閲覧権限" ({", ".join(chr(34) + n + chr(34) for n in r)}) VALUES ({", ".join("?" * len(r))})', *r.values()])
        make_db(root / "share" / view_rights.FILE, rows)
        view_rights.reset()
        with mock.patch.object(conf, "load_checked", lambda: given), mock.patch.object(printing._dt, "datetime", Now), \
                mock.patch.object(config, "resolve_dir", lambda t: root / t.strip().strip('"')), \
                mock.patch.object(printing, "_version_label", lambda: "VER9.<9>"), \
                mock.patch.dict(os.environ, {"CALENDAR_LOGIN_ID": "user1", "CALENDAR_PC_NAME": "PC-1"}):
            found = Repository(conn).get_month_records(start, start + timedelta(days=41))
            page = printing.render_month_document(year=year, month=month, start=start, records=found, my_line=conf.get_my_line())
        conn.close()
        # 決まった部分は毎回同じなので、2枚目からは変わる所だけを置く(比べるときは全文の合計で確かめる)
        body = page if i == 0 else page[page.index("<tbody>"):page.index("<script>")]
        prints.append({"year": year, "month": month, "settings": given, "db": statements, "rights": rows, "html": body,
                       "sum": hashlib.sha256(page.encode("utf-8")).hexdigest()})
    schema = [r[0] for r in db.connect(":memory:").execute("SELECT sql FROM sqlite_master WHERE type='table' AND name='休み管理'")]
    return {"holidays": names, "months": months, "ints": ints, "allows": allowed, "decided": decided, "schema": schema, "prints": prints}


# ==================================================================
# 暦2 カレンダー: 登録・削除・履歴・共有との同期
# ==================================================================
SHARE = ["CREATE TABLE \"休み管理\" (\"ID\" INTEGER PRIMARY KEY, " + ", ".join(
             f"\"{n}\" TEXT NOT NULL DEFAULT ''" for n in ("日付", "区分", "登録内容", "識別コード", "直", "残業者", "早出者", "班", "ライン")) + ")",
         "CREATE TABLE \"削除履歴\" (\"ID\" INTEGER PRIMARY KEY, " + ", ".join(
             f"\"{n}\" TEXT NOT NULL DEFAULT ''" for n in ("削除日時", "削除実行者", "対象日付", "区分", "登録内容", "識別コード", "班", "ライン")) + ")"]
MASTER = ["CREATE TABLE \"班員名簿\" (\"管理番号\" TEXT PRIMARY KEY, " + ", ".join(
              f"\"{n}\" TEXT NOT NULL DEFAULT ''" for n in ("苗字", "班", "名前", "読み", "担当ライン")) + ")",
          "CREATE TABLE \"アクセス権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT, \"PC名\" TEXT, \"権限\" TEXT, \"有効\", \"備考\" TEXT)"]
MEMBERS = [("A1", "見本", "A", "見本 一郎", "みほん いちろう", "コイル"), ("A2", "見本", "B", "見本 二郎", "みほん じろう", "コイル"),
           ("B1", "試", "昼勤", "試 三子", "ためし みつこ", "HVC"), ("B2", "試", "C", "試 四子", "ためし よつこ", "LVC"),
           ("B3", "例", "A", "例 五郎", "れい ごろう", "L-1"), ("C1", "例", "", "例 六郎", " れい ろくろう", " コイル "), ("", "番号なし", "A", "x", "x", "コイル")]
#: 同期のあとの、手元と共有の中身(読む順 = 送信ID に番号を振る順)
LOCAL_DUMP = ["SELECT * FROM \"休み管理\" ORDER BY \"ID\"", "SELECT * FROM \"削除履歴\" ORDER BY \"ID\"", "SELECT * FROM \"班員名簿\" ORDER BY \"管理番号\"",
              "SELECT * FROM \"アクセス権限\" ORDER BY \"管理番号\"", "SELECT * FROM \"_pending_deletes\" ORDER BY \"seq\"",
              "SELECT * FROM \"Access同期記録\" ORDER BY \"テーブル名\", \"行ID\"", "SELECT * FROM \"_sync_meta\" ORDER BY \"key\"",
              "SELECT name, seq FROM sqlite_sequence ORDER BY name"]
SHARE_DUMP = ["SELECT name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite%' ORDER BY name", "SELECT * FROM \"休み管理\" ORDER BY \"ID\"",
              "SELECT * FROM \"削除履歴\" ORDER BY \"ID\"", "SELECT * FROM \"端末設定\" ORDER BY 1"]
MASTER_DUMP = ["SELECT name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite%' ORDER BY name", "SELECT * FROM \"アクセス権限\""]
_WHEN = re.compile(r"\d{4}([/-])\d\d\1\d\d[ T]\d\d:\d\d(:\d\d)?")
_ID = re.compile(r"\b[0-9a-f]{32}\b")
_HASH = re.compile(r"pbkdf2\$[^\"\s]+")


class Steady:
    """実行のたびに変わる値(いまの時刻・乱数の送信ID・置き場所)を、決まった字に替える。"""

    def __init__(self, root):
        self.root, self.ids = root, {}

    def when(self, m):
        at = datetime.fromisoformat(m[0].replace("/", "-"))
        return "<いま>" if timedelta(minutes=-1) < datetime.now() - at < timedelta(hours=1) else m[0]

    def __call__(self, value):
        if isinstance(value, str):
            value = _HASH.sub("<撹拌した値>", value)
            value = _ID.sub(lambda m: self.ids.setdefault(m[0], f"<送信{len(self.ids) + 1}>"), value)
            return no_place(_WHEN.sub(self.when, value), self.root)
        if isinstance(value, dict):
            return {k: self(v) for k, v in value.items()}
        return [self(v) for v in value] if isinstance(value, (list, tuple)) else value


def dump_db(path, queries):
    """`PRAGMA` の要らない読み方で、表の中身を読む。無い表は null。"""
    if not path.is_file():
        return None
    conn = sqlite3.connect(path)
    try:
        out = []
        for sql in queries:
            try:
                found = conn.execute(sql)
                out.append([[d[0] for d in found.description], *(enc(r) for r in found)])
            except sqlite3.OperationalError:
                out.append(None)
        return out
    finally:
        conn.close()


class Terminal:
    """1台の PC。モジュールが覚えているものを、使う間だけ入れ替える。"""

    def __init__(self, m, root, name, conf):
        self.m, self.home, self.service, self.seen, self.backed = m, root / name, None, OrderedDict(), {}
        self.home.mkdir()
        (self.home / "settings.json").write_text(json.dumps(conf, ensure_ascii=False), encoding="utf-8")
        self.env = {"CALENDAR_HOME": str(self.home), "CALENDAR_LOCAL_DIR": str(self.home), "CALENDAR_PC_NAME": name, "CALENDAR_LOGIN_ID": "User1"}

    @contextlib.contextmanager
    def on(self):
        m = self.m
        m.view_rights.reset()
        with mock.patch.dict(os.environ, self.env), mock.patch.object(m.sync_service, "_service", self.service), \
                mock.patch.object(m.route, "_SEEN_SUBMITS", self.seen), mock.patch.object(m.source_db, "_LAST_BACKUP", self.backed):
            yield
            self.service = m.sync_service._service


def sync_step(m, term, root, client, step):
    kind, *rest = step
    service = m.sync_service.get_service()
    if kind == "get":
        got = client.get(rest[0], headers=m.head)
        return [got.status_code, got.get_json()]
    if kind == "post":
        body = {k: v.replace(PLACE, str(root)) if isinstance(v, str) else v for k, v in rest[1].items()} if isinstance(rest[1], dict) else rest[1]
        got = client.post(f"/api/{rest[0]}", headers=m.head, json=body)
        return [got.status_code, got.get_json()]
    if kind == "sync":
        return service.run_now(receive=rest[0])
    if kind == "sql":
        for sql, *values in rest[1]:
            conn = sqlite3.connect(term.home / "calendar.db" if rest[0] == "local" else root / rest[0])
            conn.execute(sql, values)
            conn.commit()
            conn.close()
        return None
    if kind == "move":
        (root / rest[0]).rename(root / rest[1])
        return None
    if kind == "conf":
        path = term.home / "settings.json"
        path.write_text(json.dumps({**json.loads(path.read_text(encoding="utf-8")), **rest[0]}, ensure_ascii=False), encoding="utf-8")
        service.reload()
        return None
    if kind == "start":
        m.start_app._read_distribution(m.sync_service)
        m.start_app._begin_by_python(m.db, m.sync_service)
        return None
    if kind == "file":
        path = root / rest[0]
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(bytes.fromhex(rest[1]))
        return None
    if kind == "exit":
        return m.sync_service.send_before_exit(5)
    conn = m.db.connect()
    try:
        if kind == "publish":
            return m.terminals.publish()
        try:
            if kind == "import":
                return m.importer.import_source(conn, root / rest[0], force=rest[1]).describe()
            if kind == "import_table":
                return m.importer.import_master_table(conn, root / rest[0], rest[1])
            (root / "名簿.csv").write_bytes(bytes.fromhex(rest[0]))
            return m.importer.import_members_csv(conn, root / "名簿.csv")
        except Exception as exc:                        # noqa: BLE001
            return {"err": str(exc)}
    finally:
        conn.close()


def sync_scenes(rng, many):
    """決めた場面と、乱数の場面。1つの場面は [共有の文, マスタの文, 端末の設定, 手順]。"""
    def member(row):
        return ["INSERT INTO \"班員名簿\" VALUES (?,?,?,?,?,?)", *row]

    share, master = [[s] for s in SHARE], [[s] for s in MASTER] + [member(r) for r in MEMBERS]
    conf = {"保存用DBフォルダ": "share", "マスタDBフォルダ": "share", "PCライン": "コイル"}
    day = "2026/11/10"

    def rest(code="A1", on=day, shift="1", **more):
        return ["post", "rest", {"date": on, "code": code, "shift": shift, **more}]

    def note(text="連絡です", on=day, line="コイル", group="A", **more):
        return ["post", "comment", {"date": on, "line": line, "group": group, "text": text, **more}]

    def put(day_, kubun, text, code, shift="1", group="A", line="コイル"):
        return ["INSERT INTO \"休み管理\" (\"日付\",\"区分\",\"登録内容\",\"識別コード\",\"直\",\"班\",\"ライン\") VALUES (?,?,?,?,?,?,?)", day_, kubun, text, code, shift, group, line]

    def fault(name, table, what="INSERT"):
        return [f"CREATE TRIGGER \"{name}\" BEFORE {what} ON \"{table}\" BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END"]

    see, status, sync = ["get", f"/api/day/{day}"], ["get", "/api/sync"], ["sync", True]
    lost = ["sql", "local", [["UPDATE \"Access同期記録\" SET \"状態\"='送信中', \"同期日時\"='2026-01-01 00:00:00' WHERE \"状態\"='済' AND \"送信ID\" IS NOT NULL"]]]
    delete = lambda *ids, **more: ["post", "delete", {"date": day, "ids": list(ids), **more}]                      # noqa: E731
    seeded = share + [put(day, "休み", "見本 二郎", "A2", group="B"), put("2026-10-05T00:00:00", "その他", "共有の\t連絡", "-", ""),
                      put("2026/09/01", "休み", "試 三子", "B1", "", "昼勤", "HVC"), put("変な日付", "休み", "x", "A1")]
    old_terminals = [["CREATE TABLE \"端末設定\" (\"PC名\" TEXT PRIMARY KEY, \"ログインID\" TEXT, \"ライン\" TEXT)"],
                     ["INSERT INTO \"端末設定\" VALUES ('PC-1','User1','コイル')"], ["INSERT INTO \"端末設定\" VALUES ('PC-9','','HVC')"]]
    right = lambda *r: ["INSERT INTO \"アクセス権限\" VALUES (?,?,?,?,?,?)", *r]                                 # noqa: E731
    out = [
        ("登録して送る", seeded, master, conf, [
            status, sync, ["get", "/api/calendar?year=2026&month=11"], ["get", "/api/workers"], ["get", "/api/comment-targets"], rest(), rest(), rest("A2"),
            rest("C1", shift="2", overtime="甲", early=" "), note(), see, status, sync, see, status, delete(1), see, sync, status]),
        ("断る", seeded, master, conf, [
            sync, rest("無い"), rest(on="2026-11-10"), rest(""), rest(shift="9"), rest("B1"), note(line="HVC", group="昼勤"), note(group="Z"), note(""), note(group=""),
            ["post", "delete", {"date": day, "ids": []}], ["post", "delete", {"date": day, "ids": ["x"]}], ["post", "delete", {"date": "x", "ids": [1]}],
            ["post", "delete", {"date": day, "ids": [1], "marks": {"x": "y"}}], delete(1, marks={"1": "違う"}), delete(999), delete("1", 1), ["post", "rest", []], ["post", "rest", {}]]),
        ("同じ物を2回送る", seeded, master, conf, [
            sync, rest(submit_id="s1"), rest(submit_id="s1"), rest("A2", submit_id="s2"), note(submit_id="s3"), note(submit_id="s3"), note(submit_id=" s4 "), note(submit_id="s4"), sync, see]),
        ("途中で通信が切れる", seeded, master, conf, [
            sync, rest(), note(), ["sync", False], lost, status, sync, status, rest("C1"), ["sql", "share/連絡帳.sqlite3", [fault("断る", "休み管理")]], sync, status, sync,
            ["sql", "share/連絡帳.sqlite3", [["DROP TRIGGER \"断る\""]]], sync, status, delete(1), note("もう1件"), ["sync", False], lost, delete(6),
            ["sql", "share/連絡帳.sqlite3", [fault("断る", "休み管理", "DELETE"), fault("断る2", "削除履歴")]], sync, sync,
            ["sql", "share/連絡帳.sqlite3", [["DROP TRIGGER \"断る\""], ["DROP TRIGGER \"断る2\""]]], sync, see, status]),
        ("送りかけで消す", seeded, master, conf, [
            sync, rest(), note(), ["sync", False], lost, delete(5, 6), sync, status, rest(), delete(5), rest("C1"), sync]),
        ("共有が見えない", seeded, master, conf, [
            sync, rest(), ["move", "share", "away"], sync, status, note(), see, ["exit"], ["move", "away", "share"], sync, status, ["exit"], sync]),
        ("2台が同時に書く", seeded, master, conf, [
            sync, ["at", 1], sync, rest(shift="3"), ["at", 0], rest(), note("1台目"), ["at", 1], note("2台目"), sync, ["at", 0], sync, status, see,
            ["post", "sync/skipped/ack", {}], status, delete(1), ["at", 1], delete(1), sync, ["at", 0], sync, ["at", 1], sync, see]),
        ("同じ番号の別の登録", seeded, master, conf, [
            sync, delete(1), ["sql", "share/連絡帳.sqlite3", [["UPDATE \"休み管理\" SET \"登録内容\"='別の人' WHERE \"ID\"=1"]]], sync, see]),
        ("置き場所が無い", None, None, {}, [status, rest(), note(), delete(1), sync, ["exit"], ["get", "/api/history"], ["get", "/api/workers"], ["get", "/api/comment-targets"], ["publish"]]),
        ("取り込み", seeded, master, conf, [
            ["import", "share/連絡帳.sqlite3", False], rest(), ["import_csv", "\ufeff管理番号,名前,担当ライン\r\nX1,\"甲,\"\"乙\"\"\",コイル\r\n\r\n,無し,コイル\r\nX2, 丙 \r\n".encode().hex()],
            ["import_csv", "Y1,姓,A,\"名\r\n前\",よみ,HVC,余り\nY2,ab\"c,\"d\"e\n".encode("cp932").hex()], ["import_csv", "ff81"], ["import_csv", ""],
            ["import_table", "share/梱包資材マスタ.sqlite3", "班員名簿"], rest(), ["import", "share/連絡帳.sqlite3", False], ["import", "share/連絡帳.sqlite3", True],
            ["import", "share/梱包資材マスタ.sqlite3", False], ["import", "share/無い.sqlite3", False], ["import_table", "share/梱包資材マスタ.sqlite3", "休み管理"],
            ["import_table", "share/連絡帳.sqlite3", "班員名簿"], ["import_table", "share/梱包資材マスタ.sqlite3", "別の表"], status]),
        ("前の版の共有", seeded + old_terminals, master + [right(1, "user1", "", "HVC", 1, None), right(2, "", "PC-2", "作業長", "×", ""), right(3, "", "", "LVC", 1, "")], conf, [
            sync, status, rest("B1"), rest("A1"), sync, ["publish"], ["get", "/api/comment-targets"]]),
        ("権限の表が無い", share[:1], master[:1] + master[2:], {**conf, "PCライン": "作業長"}, [
            sync, status, rest("B2"), note(line="LVC", group="C"), note(line="HVC", group="昼勤"), sync, delete(1), sync, ["get", "/api/workers"], ["get", "/api/comment-targets"]]),
        ("履歴", seeded, master, {**conf, "PCライン": "作業長"}, [
            ["get", "/api/history"], sync, ["get", "/api/history"], ["get", "/api/history?year=2026&month=9"], ["get", "/api/history?year=2026&month=11"], ["get", "/api/history?month=13"],
            ["get", "/api/history/day/2026/10/05"], ["get", "/api/history/day/2026/09/01"], ["get", "/api/history/day/2026/11/10"], ["get", "/api/history/day/2025/01/01"],
            ["conf", {"PCライン": ""}], ["get", "/api/history?year=2026&month=9"], ["get", "/api/history/day/2026/09/01"], ["get", "/api/calendar?year=1999&month=5"], ["get", "/api/calendar?year=2100&month=12"], ["get", "/api/calendar"]]),
        ("置き場所を変える", seeded, master, conf, [
            sync, rest(), ["conf", {"保存用DBフォルダ": "無い"}], status, sync, ["conf", {"保存用DBフォルダ": ""}], status, rest("C1"), ["conf", {"保存用DBフォルダ": "share", "PCライン": 5}], status, sync]),
    ]
    for i in range(300 if many else 10):
        steps, on = [sync], ["2026/11/10", "2026/11/11", "2026/10/30"]
        for _ in range(rng.randint(6, 30)):
            k = rng.randrange(20)
            if k < 6:
                steps.append(rest(rng.choice(["A1", "A2", "B1", "B2", "C1"]), rng.choice(on), rng.choice("1234"), overtime=rng.choice(["", "甲"]), submit_id=rng.choice(["", "x", "y"])))
            elif k < 9:
                steps.append(note(rng.choice(["連絡", "a\nb\tc", " "]), rng.choice(on), rng.choice(["コイル", "HVC"]), rng.choice("AB"), submit_id=rng.choice(["", "x", "z"])))
            elif k < 12:
                steps.append(["post", "delete", {"date": rng.choice(on), "ids": rng.sample(range(1, 9), rng.randint(1, 2))}])
            elif k < 16:
                steps.append(["sync", rng.random() < .8])
            elif k == 16:
                steps.append(["at", rng.randrange(2)])
            elif k == 17:
                steps.append(lost)
            elif k == 18:
                steps += [["sql", "share/連絡帳.sqlite3", [fault("断る", rng.choice(["休み管理", "削除履歴"]), rng.choice(["INSERT", "DELETE"]))]], sync,
                          ["sql", "share/連絡帳.sqlite3", [["DROP TRIGGER \"断る\""]]]]
            else:
                steps.append(["get", rng.choice(["/api/calendar?year=2026&month=11", "/api/history?year=2026&month=10", f"/api/day/{rng.choice(on)}", "/api/sync"])])
        out.append((f"乱数{i}", seeded, master, {**conf, "PCライン": rng.choice(["コイル", "作業長", "HVC"])}, steps))
    return out


def calendar_sync(rng, many, make=sync_scenes, more=False):
    """場面を順に動かし、答えと、変わった中身を残す。``more`` なら、設定ファイル・配布設定・控えも見る。"""
    with tool_modules("calendar"):
        from app import create_app
        from app.routes import calendar as route
        from calendar_app import app_config, config, db, distribution, importer, logging_utils, repository, settings as conf_, sync_service, terminals, view_rights
        from calendar_app.dbkit import outbox_sync
        from calendar_app.presenters import calendar as p1, history as p2, settings as p3
        from calendar_app.sync import business_rules

        class Today(date):
            @classmethod
            def today(cls):
                return cls(2026, 11, 9)

        clock = SimpleNamespace(**{**vars(datetime_module), "date": Today})
        m = SimpleNamespace(route=route, db=db, importer=importer, sync_service=sync_service, terminals=terminals, view_rights=view_rights,
                            start_app=load("calendar_start_app", "tools", "calendar", "start_app.py"), head={"X-Tool-Token": "t"},
                            source_db=importlib.import_module("calendar_app.dbkit.source_db"))
        scenes = []
        with contextlib.ExitStack() as patches:
            put = lambda *a: patches.enter_context(mock.patch.object(*a))                                       # noqa: E731
            for module in (route, p1, p2, p3):
                put(module, "_dt", clock)
            put(sync_service.SyncService, "request", lambda self, *, receive=True: False)
            put(repository, "operator_name", lambda: "<だれ>")
            put(app_config, "version_label", lambda: "VER9.9.9")
            put(sync_service.SyncService, "start", lambda self: None)
            put(app_config, "version", lambda: "9.9.9")
            put(app_config, "display_name", lambda: "見本カレンダー")
            put(app_config, "load_error", lambda: "")
            put(app_config, "version_problem", lambda: "版の書き方が違います")
            put(config, "ADMIN_PASSWORD", MADE_UP)

            def where():
                """ログの書き先(本物のログファイルは作らない)。"""
                text, home = conf_.log_dir_setting(), config.app_home()
                bad = "書けない" in text
                folder = home / "logs" if bad or not text else logging_utils.folder_for(text)
                return {"setting": text, "default": str(home / "logs"), "folder": str(folder), "file": str(folder / "x.log"),
                        "fallback_reason": "書けません" if bad else "", "keep_days": logging_utils.KEEP_DAYS}
            for f in ("status", "reconfigure"):
                put(logging_utils, f, where)
            put(logging_utils, "current_folder", lambda: where()["folder"])
            for name, share, master, given, steps in make(rng, many):
                root = fresh("calendar_sync")
                put(distribution, "DIR", root / "配布設定")
                put(app_config, "CONFIG_PATH", root / "config" / "app.json")
                patches.enter_context(mock.patch.dict(os.environ, {"ALLTOOLS_DISTRIBUTION_DIR": str(root / "まとめ")}))
                put_root = mock.patch.object(app_config, "APP_ROOT", root)
                outbox_sync.reset_op_id_cache()
                business_rules.reset_added_column_cache()
                with put_root, mock.patch.object(config, "resolve_dir", lambda t, root=root: root / t.strip().strip('"')):
                    if share is not None:
                        (root / "share").mkdir()
                        make_db(root / "share" / "連絡帳.sqlite3", share)
                        make_db(root / "share" / "梱包資材マスタ.sqlite3", master)
                    client = create_app(token="t", port=8730)
                    client.config["READY"] = True
                    client = client.test_client()
                    terms = [Terminal(m, root, n, given) for n in ("PC-1", "PC-2")]
                    steady, now, last, done = Steady(root), 0, {}, []
                    for step in steps:
                        if step[0] == "at":
                            now = step[1]
                            continue
                        with terms[now].on():
                            db.connect().close()
                            answer = sync_step(m, terms[now], root, client, step)
                        left = {}
                        for key, path, queries in (("local", terms[now].home / "calendar.db", LOCAL_DUMP), ("share", root / "share" / "連絡帳.sqlite3", SHARE_DUMP),
                                                   ("master", root / "share" / "梱包資材マスタ.sqlite3", MASTER_DUMP)):
                            for i, table in enumerate(steady(dump_db(path, queries) or [])):
                                key_ = f"{key}{now if key == 'local' else ''}.{i}"
                                if last.get(key_, ()) != table:
                                    last[key_] = left[key_] = table
                        for key_, seen in left_more(root, terms[now].home, now, steady).items() if more else ():
                            if last.get(key_, ()) != seen:
                                last[key_] = left[key_] = seen
                        done.append([now, step, steady(answer), left])
                    lines = [json.loads((t.home / "settings.json").read_text(encoding="utf-8")).get("PCライン") for t in terms]
                scenes.append({"name": name, "share": share, "master": master, "conf": given, "steps": done, "lines": lines})
        return {"dumps": [LOCAL_DUMP, SHARE_DUMP, MASTER_DUMP], "schema": [db._SCHEMA], "scenes": scenes}


# ==================================================================
# 暦3 カレンダー: 設定・配布設定・マスタ管理・起動したときの仕事
# ==================================================================
#: 見本だけで使う、作り物の管理者パスワード
MADE_UP, CHANGED = "見本の合言葉", "変えた合言葉9"
VIEW_DUMP = ["SELECT name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite%' ORDER BY name", "SELECT * FROM \"閲覧権限\" ORDER BY 1"]


def left_more(root, home, now, steady):
    """設定ファイル・配布設定・控えの数・カレンダーマスタの中身。"""
    def text(path):
        return steady(path.read_bytes().decode("utf-8")) if path.is_file() else None

    def count(folder):
        names = sorted(re.sub(r"\d{6,}", "<時刻>", p.name) for p in folder.glob("*")) if folder.is_dir() else []
        return names
    return {f"conf{now}": text(home / "settings.json"), f"backup{now}": count(home / "backup"),
            "dist": [text(root / "配布設定" / n) for n in ("設定.json", "はじめに読む.txt")] + count(root / "配布設定"),
            "view": steady(dump_db(root / "share" / "カレンダーマスタ.sqlite3", VIEW_DUMP) or [])}


def setting_scenes(rng, many):
    share, master = [[s] for s in SHARE], [[s] for s in MASTER] + [["INSERT INTO \"班員名簿\" VALUES (?,?,?,?,?,?)", *r] for r in MEMBERS]
    share = share + [["INSERT INTO \"休み管理\" (\"日付\",\"区分\",\"登録内容\",\"識別コード\",\"班\",\"ライン\") VALUES ('2026/11/10','休み','見本 二郎','A2','B','コイル')"]] + [
        ["INSERT INTO \"削除履歴\" (\"削除日時\",\"対象日付\",\"区分\",\"登録内容\",\"ライン\") VALUES (?,?,?,?,?)", f"2026/10/{d:02d} 08:00:00", "2026/10/01", "休み", f"見本{d}", "HVC"] for d in (3, 1, 2)]
    conf = {"保存用DBフォルダ": "share", "マスタDBフォルダ": "share", "PCライン": "コイル"}
    see, sync, ok = ["get", "/api/settings"], ["sync", True], {"password": MADE_UP}
    post = lambda what, **body: ["post", what, body]                                                             # noqa: E731
    line = lambda name, **more: post("settings/line", line=name, **more)                                         # noqa: E731
    paths = lambda **body: post("settings/paths", **body)                                                        # noqa: E731
    word = lambda **body: post("settings/admin-password", **body)                                                # noqa: E731
    dist = lambda what, **body: post(f"settings/distribution/{what}", **body)                                    # noqa: E731
    look = lambda table, more="": ["get", f"/api/master?table={table}{more}"]                                    # noqa: E731
    row = lambda what, table, **body: post(f"master/{what}", table=table, **body)                                # noqa: E731
    text = lambda name, value: ["file", name, (value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)).encode().hex()]  # noqa: E731
    right = lambda *r: ["INSERT INTO \"アクセス権限\" VALUES (?,?,?,?,?,?)", *r]                                 # noqa: E731
    every = ["保存用DBフォルダ", "マスタDBフォルダ", "自動同期", "自動同期間隔秒", "ログフォルダ", "管理者パスワード", "PCライン"]
    old = "2020/01/01 00:00:00"
    tables = ("班員名簿", "端末設定", "アクセス権限", "閲覧権限", "削除履歴")
    terminals = [["CREATE TABLE \"端末設定\" (\"PC名\" TEXT PRIMARY KEY, \"ログインID\" TEXT, \"ライン\" TEXT)"], ["INSERT INTO \"端末設定\" VALUES ('PC-9','','HVC')"]]
    out = [
        ("ライン", share, master, conf, [
            see, sync, see, line("コイル"), line("HVC"), line("HVC", password="違う"), line("HVC", **ok), line(" LVC ", **ok), line("無い", **ok), line(""), line(None), ["post", "settings/line", {}], see]),
        ("権限で決まっている", share, master + [right(1, "user1", "", "HVC", 1, None), right(2, "", "PC-2", "LVC", 1, ""), right(3, "", "pc-2", "作業長", 1, ""), right(4, "", "", "コイル", 1, ""),
                                                right(5, "x", "", "mode:field", 1, "")], conf, [
            see, ["start"], sync, see, line("コイル", **ok), line("HVC"), ["start"], ["at", 1], sync, ["start"], see, line("コイル", **ok), line("作業長", **ok)]),
        ("参照パス", share, master, conf, [
            sync, paths(), paths(data_db_dir="無い"), paths(data_db_dir="share"), paths(data_db_dir=""), paths(data_db_dir="", master_db_dir="", **ok), see, look("班員名簿"), line("HVC", **ok),
            post("sync/now"), post("import"), paths(data_db_dir=" \"share\" ", **ok), see, paths(master_db_dir="share", password="x"), paths(master_db_dir="share", data_db_dir="share", **ok), see,
            paths(data_db_dir="PC-1", **ok), see, paths(data_db_dir="share/連絡帳.sqlite3", **ok), paths(data_db_dir=5, **ok), paths(data_db_dir=None, **ok)]),
        ("自動同期と見た目", share, master, conf, [
            post("settings/auto-sync"), post("settings/auto-sync", enabled=False), see, *[post("settings/auto-sync", interval=v) for v in ("x", 4, 5, 3600, 3601, " 30 ", 12.7, None, True, "")],
            post("settings/auto-sync", enabled="はい", interval=60), *[post("settings/theme", theme=v) for v in ("dark", " light ", "auto", "x", None)], post("settings/theme"), see, ["conf", {"画面の見た目": "x", "自動同期間隔秒": "x"}], see]),
        ("ログフォルダ", share, master, conf, [
            text("記録/x.txt", "x"), text("書けない/x.txt", "x"), post("settings/log-dir"), post("settings/log-dir", log_dir="無い"), post("settings/log-dir", log_dir="記録"), see, post("settings/log-dir", log_dir="記録/x.txt"),
            post("settings/log-dir", log_dir="書けない"), see, post("settings/log-dir", log_dir=" "), see]),
        ("パスワード", share, master, conf, [
            word(), word(current="x", new=CHANGED, confirm=CHANGED), word(current=MADE_UP, new="短い", confirm="短い"), word(current=MADE_UP, new=CHANGED, confirm="x"), word(current=MADE_UP, new=MADE_UP, confirm=MADE_UP),
            word(current=MADE_UP, new=CHANGED, confirm=CHANGED), see, line("HVC", **ok), line("HVC", password=CHANGED), word(reset=True, current="x"), word(reset=True, current=CHANGED), see, line("コイル", **ok),
            text("PC-1/settings.json", "{こわれた"), see, line("HVC", **ok), word(current=MADE_UP, new=CHANGED, confirm=CHANGED), dist("export", items=every, **ok)]),
        ("フォルダを見る", share, master, conf, [
            text("置き場/b.CSV", "x"), text("置き場/A.db", "x"), text("置き場/c.txt", "x"), text("置き場/中/x.csv", "x"), text("空/x/y.txt", ""), *[post("settings/browse", path=p) for p in ("<場所>/置き場", " \"<場所>/置き場\" ", "<場所>/置き場/b.CSV", "<場所>/無い", "<場所>/空", "<場所>/空/x", "無い")]]),
        ("取り込む", share, master, conf, [
            post("import", target="x"), post("import"), post("import", target="data"), post("import", target="master"), post("rest", date="2026/11/10", code="A1", shift="1"), post("import"), post("import", force=True),
            post("import/csv"), post("import/csv", path="無い.csv"), text("a.txt", "x"), post("import/csv", path="<場所>/a.txt"), text("名簿.csv", "管理番号,名前,担当ライン\nX1,甲,コイル\n"), post("import/csv", path=" \"<場所>/名簿.csv\" "),
            text("だめ.CSV", ""), post("import/csv", path="<場所>/だめ.CSV"), see, post("sync/now"), ["move", "share/梱包資材マスタ.sqlite3", "a.sqlite3"], post("import"), post("import", target="master"), see,
            ["move", "share", "away"], post("import"), post("sync/now"), see, look("班員名簿"), look("端末設定")]),
        ("配布設定", share, master, {**conf, "自動同期": True, "自動同期間隔秒": 45}, [
            text("記録/x.txt", "x"), dist("export", items=every), dist("export", items=every, password="x"), dist("export", items=[], **ok), dist("export", items=["無い", "x"], **ok), dist("export", items="x", **ok),
            dist("export", items=[1], **ok), dist("export", **ok), dist("reapply", **ok), dist("export", items=["ログフォルダ"], **ok), dist("export", items=every, **ok), see, post("settings/log-dir", log_dir="記録"),
            word(current=MADE_UP, new=CHANGED, confirm=CHANGED), dist("export", items=every[:6], password=CHANGED), see, ["at", 1], ["start"], see, ["start"], line("HVC", password=CHANGED), post("settings/auto-sync", interval=99),
            ["start"], dist("reapply"), dist("reapply", password="x"), dist("reapply", password=CHANGED), see, line("LVC", **ok), dist("remove"), dist("remove", password=CHANGED), see, dist("reapply", password=CHANGED), ["start"]]),
        ("まとめた配布設定", share, master, {}, [
            ["start"], see, text("まとめ/日報複合ツール.json", {"format": 1, "created_at": old, "tools": {"calendar": {"format": 1, "created_at": old, "created_on": "PC-0", "version": "1", "settings": {
                "保存用DBフォルダ": "share", "マスタDBフォルダ": "share", "PCライン": "HVC", "知らない": 1, "管理者パスワード": CHANGED}}}}), see, ["start"], see,
            text("配布設定/設定.json", {"format": 1, "created_at": "2021/01/01 00:00:00", "settings": {"PCライン": "LVC", "自動同期": False, "ログフォルダ": ""}}), see, ["start"], see, dist("reapply", password=CHANGED),
            text("配布設定/設定.json", {"format": 2, "settings": {"PCライン": "コイル"}}), see, ["start"], text("まとめ/日報複合ツール.json", {"tools": {"calendar": None}}), ["start"], see, text("配布設定/設定.json", {"format": 1, "settings": {}}), ["start"]]),
        ("マスタを見る", share + terminals, master, conf, [
            *[look(t) for t in (*tables, "無い表")], sync, *[look(t) for t in tables], ["get", "/api/master"], look("班員名簿", "&q=みほん"), look("班員名簿", "&q=A 見本"), look("班員名簿", "&sort=名前&desc=1"),
            look("班員名簿", "&sort=管理番号&desc=true"), look("班員名簿", "&sort=無い"), look("班員名簿", "&sort=読み&desc=0"), look("削除履歴", "&q=見本2"), ["at", 1], sync, ["at", 0], look("端末設定", "&sort=ライン")]),
        ("名簿を直す", share, master, conf, [
            sync, row("save", "班員名簿", key="A1", values={"班": "B", "無い列": "x", "管理番号": "ZZ"}), row("save", "班員名簿", key="A1", values={"班": "C"}, expected={"班": "A", "苗字": "見本"}, view={"q": "見本", "sort": "班", "desc": True}),
            row("save", "班員名簿", key="A1", values={"班": "C"}, expected={"班": "B", "苗字": "見本"}), row("save", "班員名簿", key="A1", values={"名前": " "}), row("save", "班員名簿", key="A1", values={}), row("save", "班員名簿", key="A1"),
            row("save", "班員名簿", key="", values={"班": "A"}), row("save", "班員名簿", key="無い", values={"班": "A"}), row("add", "班員名簿", values={"管理番号": "N1", "名前": "新 人", "担当ライン": None, "苗字": 5}), row("add", "班員名簿", values={"管理番号": "N1", "名前": "新"}),
            row("add", "班員名簿", values={"名前": "新"}), row("add", "班員名簿"), row("add", "班員名簿", values={"管理番号": "N2"}), row("delete", "班員名簿", key="N1"), row("delete", "班員名簿", key="N1"), row("delete", "班員名簿", key=" "),
            post("master/save", key="A2", values={"班": "D"}), row("save", "無い表", key="1", values={"x": 1}), row("delete", "削除履歴", key="2026/10/01 08:00:00"), row("save", "削除履歴", key="x", values={"ライン": "x"}), ["get", "/api/workers"],
            ["sql", "share/梱包資材マスタ.sqlite3", [["CREATE TRIGGER \"断る\" BEFORE UPDATE ON \"班員名簿\" BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END"]]], row("save", "班員名簿", key="A2", values={"班": "A"})]),
        ("端末の予約", share + terminals, master, conf, [
            look("端末設定"), row("add", "端末設定", values={"PC名": "PC-8", "次のライン": "HVC"}), sync, look("端末設定"), row("add", "端末設定", values={"PC名": "PC-2", "次のライン": "HVC"}), row("add", "端末設定", values={"PC名": "PC-2", "次のライン": "HVC"}, **ok), row("add", "端末設定", values={"PC名": "PC-2"}), row("add", "端末設定", values={"PC名": "PC-3", "ログインID": "u"}),
            row("add", "端末設定", values={"ログインID": "u"}), row("save", "端末設定", key="PC-9", values={"次のライン": "LVC"}, **ok), row("save", "端末設定", key="PC-9", values={"ライン": "LVC"}, **ok), row("save", "端末設定", key="PC-9", values={"次のライン": ""}, **ok),
            row("save", "端末設定", key="u@PC-3", values={"次のライン": "無いライン"}, **ok), row("delete", "端末設定", key="PC-9"), ["at", 1], ["start"], sync, see, ["start"], look("端末設定"),
            ["sql", "share/連絡帳.sqlite3", [["UPDATE \"端末設定\" SET \"次のライン\"='無いライン' WHERE \"PC名\"='PC-2'"]]], ["start"], look("端末設定")]),
        ("アクセス権限を直す", share, master, conf, [
            sync, look("アクセス権限"), row("add", "アクセス権限", values={"ログインID": "User1", "権限": "HVC"}), row("add", "アクセス権限", values={"ログインID": "User1", "権限": " HVC "}, **ok), see,
            *[row("add", "アクセス権限", values=v, **ok) for v in ({"権限": "コイル"}, {"PC名": "PC-1"}, {"PC名": "PC-1", "権限": "LVC", "有効": "x"}, {"PC名": "PC-1", "権限": "LVC", "有効": "0"}, {"管理番号": 77, "PC名": "PC-7", "権限": "mode:field", "備考": "他"})],
            row("save", "アクセス権限", key="1", values={"有効": 0}, **ok), row("save", "アクセス権限", key="1", values={"ログインID": "", "PC名": ""}, **ok), row("save", "アクセス権限", key="2", values={"有効": "", "権限": "作業長"}, **ok), see,
            row("delete", "アクセス権限", key="2"), row("delete", "アクセス権限", key="2", **ok), ["at", 1], sync, see]),
        ("閲覧権限を直す", share, master, conf, [
            sync, look("閲覧権限"), row("add", "閲覧権限", values={"ライン": "LVC", "休みを見るライン": "全部"}), *[row("add", "閲覧権限", values=v, **ok) for v in (
                {"ライン": "LVC", "休みを見るライン": "全部", "連絡を見るライン": "コイル,HVC"}, {"PC名": "PC-1", "休みを見るライン": "コイル以外", "連絡を見るライン": "自分", "宛先を選べる": "1"}, {"休みを見るライン": "全部"},
                {"ライン": "無い"}, {"ライン": "LVC", "休みを見るライン": "x"}, {"ライン": "LVC", "有効": "2"}, {"ライン": "LVC", "宛先を選べる": "2"})],
            ["get", "/api/day/2026/11/10"], ["get", "/api/comment-targets"], row("save", "閲覧権限", key="1", values={"休みを見るライン": "自分"}, expected={"休みを見るライン": "x"}, **ok), row("save", "閲覧権限", key="1", values={"有効": "0"}, **ok), row("delete", "閲覧権限", key="5", **ok),
            row("delete", "閲覧権限", key="99", **ok), look("閲覧権限")]),
        ("権限の表が無い", share, master[:1] + master[2:], conf, [
            sync, look("アクセス権限"), row("add", "アクセス権限", values={"PC名": "PC-1", "権限": "コイル"}, **ok), look("アクセス権限"), row("delete", "アクセス権限", key="1", **ok)]),
    ]
    for i in range(120 if many else 6):
        steps = [sync]
        for _ in range(rng.randint(8, 25)):
            pw = rng.choice([{}, ok, ok, ok, {"password": CHANGED}])
            k = rng.randrange(10)
            lines = ["コイル", "HVC", "LVC", "作業長", "無い", ""]
            if k == 0:
                steps.append(line(rng.choice(lines), **pw))
            elif k == 1:
                steps.append(paths(**{rng.choice(["data_db_dir", "master_db_dir"]): rng.choice(["share", "", "無い"])}, **pw))
            elif k == 2:
                steps.append(rng.choice([sync, post("sync/now"), post("import"), ["start"], ["at", rng.randrange(2)]]))
            elif k == 3:
                steps.append(dist(rng.choice(["export", "reapply", "remove"]), items=rng.sample(every, rng.randint(1, 7)), **pw))
            elif k == 4:
                steps.append(word(current=rng.choice([MADE_UP, CHANGED]), new=rng.choice([MADE_UP, CHANGED]), confirm=CHANGED, reset=rng.random() < .3))
            elif k == 5:
                steps.append(row("save", "班員名簿", key=rng.choice(["A1", "A2", "B1"]), values={rng.choice(["班", "名前", "読み"]): rng.choice(["A", "9", ""])}, expected=rng.choice([None, {"班": "A"}])))
            elif k == 6:
                steps.append(row(rng.choice(["add", "add", "delete"]), "アクセス権限", key=str(rng.randint(1, 4)), values={"PC名": rng.choice(["PC-1", "pc-2", ""]), "権限": rng.choice(lines), "有効": rng.choice(["0", "1", ""])}, **pw))
            elif k == 7:
                steps.append(row(rng.choice(["add", "save"]), "端末設定", key=rng.choice(["User1@PC-1", "PC-2"]), values={"PC名": rng.choice(["PC-2", "PC-5"]), "次のライン": rng.choice(lines)}, **pw))
            elif k == 8:
                steps.append(look(rng.choice(tables), rng.choice(["", "&q=1", "&sort=PC名&desc=1", "&sort=班", "&q=見本 a"])))
            else:
                steps.append(see)
        out.append((f"乱数{i}", share, master, {**conf, "PCライン": rng.choice(["コイル", "", "HVC"])}, steps))
    return out


def calendar_settings(rng, many):
    made = calendar_sync(rng, many, setting_scenes, True)
    return {"admin": MADE_UP, "view": VIEW_DUMP, **{k: v for k, v in made.items() if k != "schema"}}


# ==================================================================
# 土6 Access: ファイルを直接読む・cscript と ADODB で読み書きする
# ==================================================================
def made_accdb(ar, jet4, rng, tables=None):
    """作り物の Access ファイル(全部の型・長いメモ・消した行・移った行)。"""
    import struct
    f, T = ar._JET4 if jet4 else ar._JET3, ar.T
    size, u16 = f.page_size, lambda n: struct.pack("<H", n & 0xFFFF)
    pages = [bytearray(size) for _ in range(12)]
    pages[0][0:21] = b"\0\1\0\0" + (b"Standard ACE DB" if jet4 else b"Standard Jet DB") + b"\0" + (b"\2" if jet4 else b"\0")
    text = lambda s: s.encode("utf-16-le") if jet4 else s.encode("cp1252")                                       # noqa: E731

    def put_rows(page, owner, rows):
        p, end = pages[page], size
        p[0], p[4:8] = 1, struct.pack("<I", owner)
        p[f.data_num_rows:f.data_num_rows + 2] = u16(len(rows))
        for i, (raw, flag) in enumerate(rows):
            end -= len(raw)
            p[end:end + len(raw)] = raw
            at = f.data_num_rows + 2 + i * 2
            p[at:at + 2] = u16(end | flag)

    def put_def(page, cols, count, ref):
        p, at, var, fixed = pages[page], f.tdef_index_block, 0, 0
        p[0] = 2
        p[f.tdef_num_rows:f.tdef_num_rows + 4], p[f.tdef_num_cols:f.tdef_num_cols + 2] = struct.pack("<I", count), u16(len(cols))
        p[f.tdef_owned_pages:f.tdef_owned_pages + 4] = struct.pack("<I", ref)
        for i, (_, kind, length, scale) in enumerate(cols):
            e = bytearray(f.size_column_header)
            long = kind in (T.TEXT, T.MEMO, T.OLE, T.BINARY)
            e[0], e[f.col_flags] = kind, 0 if long else 1 | (4 if i == 0 else 0)
            for where, n in ((f.col_number, i), (f.col_var_index, var), (f.col_fixed_offset, 0 if long else fixed), (f.col_length, length)):
                e[where:where + 2] = u16(n)
            if jet4:
                e[12] = scale
            var, fixed = var + long, fixed + (0 if long else T.FIXED_SIZES.get(kind, length))
            p[at:at + len(e)] = e
            at += len(e)
        for name, *_ in cols:
            raw = text(name)
            head = u16(len(raw)) if jet4 else bytes([len(raw)])
            p[at:at + len(head) + len(raw)] = head + raw
            at += len(head) + len(raw)

    def row(cols, values):
        fixed, var, mask = b"", [], bytearray((len(cols) + 7) // 8)
        for i, ((_, kind, length, _s), v) in enumerate(zip(cols, values)):
            if v is not None and v is not False:
                mask[i // 8] |= 1 << (i % 8)
            if kind in (T.TEXT, T.MEMO, T.OLE, T.BINARY):
                var.append(v or b"")
            elif kind != T.BOOL:
                fixed += v if v is not None else bytes(T.FIXED_SIZES.get(kind, length))
        head = (u16(len(cols)) if jet4 else bytes([len(cols)])) + fixed
        at, offsets = len(head), []
        for v in [*var, b""]:
            offsets.append(at)
            at += len(v)
        tail = b"".join(u16(o) if jet4 else bytes([o & 0xFF]) for o in reversed(offsets)) + (u16(len(var)) if jet4 else bytes([len(var)]))
        return head + b"".join(var) + tail + bytes(mask)

    system = [("Id", T.LONG, 4, 0), ("Name", T.TEXT, 0, 0), ("Type", T.INT, 2, 0)]
    if tables is not None:
        # 表の名前と列だけのファイル(中身の行は無い)
        put_def(2, system, len(tables), 1 << 8)
        put_rows(3, 2, [(row(system, [struct.pack("<I", 4 + i), n.encode("utf-16-le"), u16(1)]), 0) for i, n in enumerate(tables)])
        for i, names in enumerate(tables.values()):
            put_def(4 + i, [(n, T.TEXT, 100, 0) for n in names], 0, 1 << 8 | 1)
        put_rows(1, 0, [(b"\0" + struct.pack("<I", 0) + bytes([0b00001000]), 0), (b"\0" + struct.pack("<I", 0) + bytes(3), 0)])
        return b"".join(pages)
    cols = [("ID", T.LONG, 4, 0), ("B", T.BOOL, 0, 0), ("By", T.BYTE, 1, 0), ("I", T.INT, 2, 0), ("M", T.MONEY, 8, 0), ("F", T.FLOAT, 4, 0), ("D", T.DOUBLE, 8, 0), ("W", T.DATETIME, 8, 0),
            ("G", T.REPID, 16, 0), ("N", T.NUMERIC, 17, 3), ("C", T.COMPLEX, 4, 0), ("X", 0x33, 3, 0), ("T", T.TEXT, 100, 0), ("Me", T.MEMO, 0, 0), ("O", T.OLE, 0, 0), ("Bi", T.BINARY, 9, 0)]
    if jet4:
        cols = [(n + "列", *r) for n, *r in cols]
    long = lambda n, flag, page, at: struct.pack("<III", n | flag << 24, page << 8 | at, 0)                       # noqa: E731
    squeezed = b"\xff\xfe" + b"2200 \xd7 5" + b"\0" + "本あ".encode("utf-16-le") + b"\0" + b"x"
    memos = [None, long(6, 0x80, 0, 0) + b"abcdef", long(20, 0x40, 9, 0), long(3000, 0, 9, 1), long(99, 0x40, 77, 0), b"short", long(50, 0, 9, 2)]
    rows = [(row(cols, [struct.pack("<i", i), i % 2 == 0, bytes([i]), u16(-i), struct.pack("<q", i * 12345 - 7), struct.pack("<f", i * 1.1), struct.pack("<d", i / 7), struct.pack("<d", 46000 + i / 7),
                        rng.randbytes(16), struct.pack("<BIIII", i % 3, 0, 0, 0, i * 29715), struct.pack("<i", -i), rng.randbytes(3), [squeezed if jet4 else b"\x93a\x81\x94", None, text("abc")][i % 3], memos[i % 7], memos[(i + 2) % 7], rng.randbytes(i)]),
             [0, 0, 0xC000, 0x8000, 0x4000, 0][i % 6]) for i in range(12 if jet4 else 5)]
    put_def(2, system, 3, 1 << 8)
    names = [(4, "T_日報" if jet4 else "T_x", 1), (5, "からの表" if jet4 else "T_e", 1), (2, "MSysObjects", 1), (6, "Q", 5)]
    put_rows(3, 2, [(row(system, [struct.pack("<I", i), n.encode("utf-16-le"), u16(k)]), 0) for i, n, k in names])
    put_def(4, cols, 9, 1 << 8 | 1)
    put_def(5, [("a", T.LONG, 4, 0)], 0, 1 << 8 | 2)
    half = len(rows) // 2
    put_rows(7, 4, rows[:half])
    put_rows(8, 4, rows[half:])
    body = text("長いメモ" * 80) if jet4 else b"long memo " * 40
    put_rows(9, 0, [(text("abcdefghij" * 2), 0), (struct.pack("<I", 10 << 8) + body[:900], 0), (struct.pack("<I", 9 << 8 | 2) + b"loop", 0)])
    put_rows(10, 0, [(struct.pack("<I", 0) + body, 0)])
    pages[11][0] = 5
    pages[11][4] = 0b10000000
    pages[11][5] = 0b00000001
    put_rows(1, 0, [(b"\0" + struct.pack("<I", 0) + bytes([0b00001000]), 0), (b"\1" + struct.pack("<II", 11, 0), 0), (b"\0" + struct.pack("<I", 0) + bytes(3), 0)])
    return b"".join(pages)


def accdb_answer(ar, path):
    """読んだもの。中身は写さず、値の書き方を決めたものの SHA-256 だけを残す(行は1つずつ)。"""
    import struct

    def cell(v):
        if isinstance(v, bool):
            return f"B{int(v)}"
        if isinstance(v, float):
            return f"f{struct.pack('>d', v).hex()}" if v == v else "fnan"
        if isinstance(v, bytes):
            return f"b{v.hex()}"
        return "n" if v is None else f"d{v:%Y-%m-%d %H:%M:%S.%f}" if isinstance(v, datetime) else f"{'i' if isinstance(v, int) else 't'}{v}"

    def careful(work):
        try:
            return work()
        except ar.AccdbError as e:
            return {"err": str(e)}
        except (struct.error, IndexError):
            return {"cut": True}

    def one(db, name):
        t = db.read_table(name)
        rows = [hashlib.sha256("\x1f".join(cell(r[c]) for c in dict.fromkeys(t.column_names())).encode("utf-8", "replace")).hexdigest()[:12] for r in t.rows]
        return [db.defined_rows(name), [[c.name, c.index, c.access_type, c.length, c.is_variable, c.is_auto_number, c.scale, c.category, c.sqlite_type] for c in t.columns],
                rows if len(rows) < 40 else [len(rows), hashlib.sha256("".join(rows).encode()).hexdigest()]]

    def whole():
        with ar.AccdbReader(str(path)) as db:
            return [db.table_names(), [[n, careful(lambda: one(db, n))] for n in db.table_names(True)], db.has_table("無い"), careful(lambda: one(db, "無い"))]
    return no_place(careful(whole), path.parent)


def access(rng, many):
    import base64
    import struct
    import subprocess
    import zlib

    from nippou.access_bridge import errors, importer, lock, runner, script_gen
    from nippou.accdb import reader as ar
    big = 20 if many else 1
    root = fresh("アクセス")
    sample = (ROOT / "tools" / "calendar" / "tests" / "data" / "sample.accdb").read_bytes()
    made = {"jet4": made_accdb(ar, True, rng), "jet3": made_accdb(ar, False, rng)}
    files, reads = {"sample": sample, **made}, []
    path = root / "見本.accdb"
    for name, data in files.items():
        size = 4096 if name != "jet3" else 2048
        for i in range(1 + (25 if name == "sample" else 60) * big):
            edits, raw = [], bytearray(data)
            for _ in range(0 if i == 0 else rng.choice([1, 1, 2, 5, 20])):
                page = rng.choice([0, 1, 2, 2, 3, 4, 5, 7, 7, 8, 8, 9, 10, 11, rng.randrange(len(data) // size)])
                at = page * size + rng.choice([rng.randrange(80), rng.randrange(80), rng.randrange(size), size - 1 - rng.randrange(400)])
                edits.append([at, rng.choice([0, 1, 255, 128, 64, raw[at] ^ (1 << rng.randrange(8)), rng.randrange(256)])])
            for at, b in edits:
                raw[at] = b
            cut = len(raw) if i % 9 else rng.choice([len(raw), 10, 31, size * 3 + 5, len(raw) - 1]) if i else len(raw)
            path.write_bytes(raw[:cut])
            reads.append([name, edits, cut, accdb_answer(ar, path)])
    cells = []
    for _ in range(400 * big):
        kind, scale = rng.choice([2, 3, 4, 5, 6, 6, 7, 8, 8, 15, 16, 16, 18, 51]), rng.choice([0, 0, 1, 3, 28, 255])
        raw = rng.choice([
            lambda: rng.randbytes(rng.choice([0, 1, 4, 8, 16, 17, 17, 17])), lambda: struct.pack("<f", rng.choice([rng.randrange(99999) / 100, 1e-45, 3.4028234e38, 2.9, 0.0, -0.0])),
            lambda: struct.pack("<d", rng.choice([rng.randrange(10**7) / 86400, 46000 + rng.randrange(172801) / 172800, -0.75, -300000.5, 3e6, float("nan"), float("inf"), 1e300, 46000.5 / 3])),
            lambda: struct.pack("<BIIII", rng.choice([0, 1, 128]), rng.choice([0, 0, 1, 2**32 - 1]), rng.choice([0, 9, 2**31]), rng.choice([0, 7]), rng.choice([0, 1, 5, 29715, 2**32 - 1]))])()
        try:
            v = ar.AccdbReader._convert_fixed(None, SimpleNamespace(access_type=kind, scale=scale), raw)
            v = {"i": str(v)} if isinstance(v, int) else enc(v) if not isinstance(v, datetime) else {"d": f"{v:%Y-%m-%d %H:%M:%S.%f}", "s": ar.to_sqlite_value(v)}
        except Exception:                                                                                        # noqa: BLE001
            v = {"err": True}
        cells.append([kind, scale, raw.hex(), v])
    texts = [[raw.hex(), ar._decode_text(raw)] for raw in (rng.choice([b"", b"\xff\xfe"]) + bytes(rng.choice([0, 0x41, 0x30, 0xD8, 0xDC, rng.randrange(256)]) for _ in range(rng.randrange(14))) for _ in range(200 * big))]

    # ---- cscript の側
    values = ["", " ", "1", "a'b", 'a"b', "2026/12/01", "日報 'x'", "@@CSV@@"]
    lits = [[v, c, script_gen.sql_literal(v, c)] for v in values for c in ("NUMBER", "DATE", "TEXT", "")]
    scripts = [[a, script_gen.build_import_script(*a)] for a in [[r"\\\\server\\共有\\a b.accdb", "T_日報", "C:\\x.csv", ""], ['a"b.accdb', 'T"@@SQL@@', "@@CONN@@", "[a]='b\"c'"]]]
    pushes = [[a, s, script_gen.build_push_script(a, s)] for a, s in [["a.accdb", []], ['a"b.accdb', ['DELETE FROM [x] WHERE [a]=\'"\'', "INSERT @@CONN@@", ""]]]]
    says = ["", "Lock violation", "ロックされています", "Provider cannot be found. It may not be properly installed.", "Class not registered", "ACE.OLEDB", "ACEDAO がインストールされていません", "Network path was not found", "ネットワークパスが見つかりません",
            "入力テーブルまたはクエリ 'x' が見つかりませんでした", "The input table or query 'x'", "Unreachable", "Syntax Error", "構文エラーです", "ほか"]
    numbers = [None, 0, -2147467259, -2147217887, 3260, 3261, 3045, 3050, 3218, -2147217865]
    kinds, some = [], root / "表.accdb"
    for text in says:
        for n in numbers:
            e = errors.classify_error(n, text, "err")
            failed = importer.ImportResult(False, error=e)
            kinds.append([n, text, e.kind.name, str(e), importer.missing_table(e), importer.failed_to_read(some, failed), importer.failed_to_read(root / "x.DB", failed)])
    outs = ["", "OK", "OK:5", "OK: 7 ", "OK:x", "OKではない", "\n\n  OK:2\r\n", "ERRCODE=-2147467259|ERRDESC=掴まれています\n", "ERRCODE=x|ERRDESC=a|ERRDESC=b", "ERRCODE=5", "前の行\x0bERRCODE=3|ERRDESC=y\nOK", "なにか", "ERRCODE=1|ERRDESC=Lock", "ERRCODE= 9 |ERRDESC="]
    runs = []
    for i in range(60 * big):
        plan = [rng.choice([[rng.choice(outs), rng.choice(["", "警告"]), rng.choice([0, 0, 0, 1])], ["ERRCODE=3260|ERRDESC=x", "", 1], ["ERRCODE=3260|ERRDESC=x", "", 1], "無い", "時間切れ"]) for _ in range(6)] if i >= len(outs) else [[outs[i], "", 0]] * 6
        used, waits = [], []

        def execute(script, limit):
            how = plan[len(used)]
            used.append([Path(script).suffix, Path(script).name.startswith("nippou_"), Path(script).read_text(encoding="utf-8"), limit])
            if how == "無い":
                raise FileNotFoundError("cscript.exe")
            if how == "時間切れ":
                raise subprocess.TimeoutExpired("cscript.exe", limit)
            return subprocess.CompletedProcess([], how[2], how[0], how[1])
        limit = rng.choice([0, 3]) if i % 5 == 0 else None
        with heard() as said_:
            r = runner.run_with_retry(lambda: "台本\n2行目", runner=runner.ScriptRunner(timeout=60, executor=execute), max_retry=limit, sleep=waits.append)
        runs.append([plan, 3 if limit is None else limit, [r.success, r.stdout, r.stderr, r.return_code, r.err_number, r.err_desc, r.rows, r.attempts, str(r.error) if r.error else None], used, [enc(w) for w in waits], said_])

    # ---- 表を読む
    share = root / "共有.sqlite3"
    share_made = [['CREATE TABLE "表" ("名 前" TEXT, "数", "コード" TEXT)'], ["INSERT INTO \"表\" VALUES (?,?,?)", "[a]", 1.0, "x"], ["INSERT INTO \"表\" VALUES (?,?,?)", None, 1.5, "y"], ["INSERT INTO \"表\" VALUES (?,?,?)", "b", 7, None]]
    make_db(share, share_made)
    lites = []
    for table, where, ok in [["表", "", False], ["表", "[名 前]='[a]'", False], ["表", " ", False], ["無い", "", False], ["無い", "", True], ["表", "[無い]=1 AND", False]]:
        with heard() as said_:
            r = importer.import_table(share, table, where, missing_ok=ok)
        lites.append([table, where, ok, r.success, [list(x.items()) for x in r.rows], str(r.error) if r.error else None, importer.failed_to_read(share, r), [x for x in said_ if x[0].endswith("importer")]])
    csvs = []
    for body in ["", "a,b\r\n", "a,b\r\n1,\r\n", "a,b\r\n\"x,\"\"y\"\"\",\"2行\r\n目\"\r\n", "a\r\n\r\nx\r\n", "a,b\r\n1\r\n", "a,a\r\n1,2\r\n", "\ufeff名,値\n山,\"\"\n", "a,b\n\"x\"y,z\"w\n", "a,b\n1,2"]:
        def write(script, limit):
            out = re.search(r'SaveToFile "(.*?)", 2', Path(script).read_text(encoding="utf-8"))[1]
            Path(out).write_bytes(body.encode("utf-8"))                                                          # noqa: B023
            return subprocess.CompletedProcess([], 0, "OK:1", "")
        r = importer.import_table(root / "x.accdb", "表", runner=runner.ScriptRunner(executor=write))
        csvs.append([body, [list(x.items()) for x in r.rows]])
    (root / "開.accdb").write_bytes(b"x")
    (root / "開.laccdb").write_bytes(b"")
    locks = []
    for n in ("開.accdb", "無い.accdb", "表.accdb"):
        c = lock.check_concurrent_access(root / n)
        locks.append([n, c.laccdb_present, c.exclusively_locked, c.others_may_be_editing, c.message()])
    return {"files": {k: base64.b64encode(zlib.compress(v, 9)).decode() for k, v in made.items()}, "reads": reads, "cells": cells, "texts": texts, "lits": lits, "scripts": scripts, "pushes": pushes,
            "kinds": kinds, "runs": runs, "lites": lites, "csvs": csvs, "share": [[enc(v) for v in st] for st in share_made], "locks": locks}


@contextlib.contextmanager
def heard():
    """`nippou` の記録に出た文(部品の名前・水準・文)。

    前の場面のアプリが付けた聞き手には渡さない(裏で、いまの場面のフォルダにログを書いてしまう)。
    """
    got, h = [], logging.Handler()
    h.emit = lambda r: got.append([r.name, r.levelname, r.getMessage()])
    log, off = logging.getLogger("nippou"), logging.root.manager.disable
    level, log.propagate = log.level, False
    log.addHandler(h)
    log.setLevel(logging.DEBUG)
    logging.disable(logging.NOTSET)
    try:
        yield got
    finally:
        log.removeHandler(h)
        log.setLevel(level)
        log.propagate = True
        logging.disable(off)


# ==================================================================
# ==================================================================
# 看1 看板: 状態の決まり・管理番号・出来事・注文できない日の案内
# ==================================================================
os.environ["KANBAN_CONFIG"] = str(WORK / "local" / "kanban" / "config.json")
MARKS = ["", "〇", " 〇 ", "○", "×", "\u3000〇", "0"]
FIELDS = ("want", "unwant", "ordered_at", "shipped", "confirmed_at", "permanent", "hold", "hold_at")


def kanban_parts():
    with tool_modules("kanban"):
        names = ("closed_day", "config", "keys", "domain.events", "domain.models", "domain.printing", "domain.state", "presenters.stats", "trace")
        return SimpleNamespace(**{n.split(".")[-1]: importlib.import_module(f"kanban.{n}") for n in names})


def kanban_rules(rng, many):
    k = kanban_parts()
    now = datetime(2026, 7, 14, 9, 5, 3)

    def refused(fn, *args):
        try:
            return list(fn(*args).items())
        except k.models.DomainError as exc:
            return {"err": str(exc), "kind": type(exc).__name__}

    def item(marks):
        want, shipped, hold, permanent = marks
        return k.models.KanbanItem("LVC", "1", want=want, unwant="〇", ordered_at="2026/7/1 8:00", shipped=shipped,
                                   confirmed_at="x", permanent=permanent, hold=hold, hold_at="y")
    items = []
    for want in MARKS:
        for shipped in MARKS:
            for hold in MARKS:
                it = item((want, shipped, hold, rng.choice(MARKS)))
                moves = [refused(k.models.order_button_changes, it, False, now), refused(k.models.order_button_changes, it, True, now),
                         refused(k.models.ship_button_changes, it, now), refused(k.models.hold_button_changes, it, now),
                         refused(k.models.acknowledge_cancelled_shipping_changes, it), list(k.models.batch_reset_changes().items()),
                         list(k.models.batch_ship_changes(it, now).items())]
                done = [None if isinstance(m, dict) else [k.events.classify(it, dict(m)), [getattr(it.with_changes(dict(m)), f) for f in FIELDS]]
                        for m in moves]
                flags = [it.is_ordered, it.is_shipped, it.is_non_permanent, it.is_held, it.needs_shipping, it.is_cancelled_while_shipping,
                         it.is_delivered_candidate]
                row = {k.config.COL_WANT: want, k.config.COL_SHIPPED: shipped, k.config.COL_HOLD: hold}
                items.append([[want, shipped, hold, it.permanent], flags, moves, done, k.state.active_labels(row),
                              k.state.active_labels(row, with_color=True), k.state.is_active(row)])
    changes = []
    for _ in range(4000 if many else 200):
        it = item([rng.choice(MARKS) for _ in range(4)])
        given = [[f, rng.choice(MARKS)] for f in rng.sample(["want", "shipped", "hold"], rng.randint(0, 3))]
        changes.append([[it.want, it.shipped, it.hold, it.permanent], given, k.events.classify(it, dict(given))])

    times = ["", " ", "2026/1/28 13:48", "2026/01/28 13:48:09", "2026-1-2 3:4", "2026-01-02 03:04:05", "2026/2/30", "2026/2/3", "2026-2-3", " 2026/2/3 ",
             "26/2/3", "2026/2/3 24:00", "2026/2/3  9:05", "2026/2/3 9:5", "あした", "2026/2/3\t9:05", "２０２６/2/3", "2026/13/1", "2026/2/3 9:05:60"]
    for _ in range(4000 if many else 100):
        times.append(f"{rng.choice([2026, 1999, 999])}{rng.choice('/-')}{rng.randint(0, 13)}{rng.choice('/-')}{rng.randint(0, 32)}"
                     + rng.choice(["", f" {rng.randint(0, 25)}:{rng.randint(0, 61):02d}", f" {rng.randint(0, 24):02d}:{rng.randint(0, 60)}:{rng.randint(0, 62)}"]))
    times = [[t, (lambda d: d and [d.year, d.month, d.day, d.hour, d.minute, d.second])(k.models.parse_datetime(t)), k.models.format_display_time(t)]
             for t in times]

    values = [None, True, False, 0, 1, -1, 1.0, 1.5, -0.0, 1e16, 1e22, 1.5e300, float("inf"), float("nan"), b"\x31", bytes(range(256)), b"a'b", b"a'\"b", *TEXTS, "1.0", "１", " 1 ", "1.", "+1", "-1.0",
              "1.50", "01", "1.00x", "A-1", "ａ１", "1e3", "1000", "12345678901234567890", "1\n", "٣", "+", "1.0.0", "１．０", "1,0"]
    values += random_floats(rng, 2000 if many else 60) + random_texts(rng, 2000 if many else 60)
    norms = [[enc(v), k.keys.normalize(v)] for v in values]
    sames = []
    for _ in range(5000 if many else 300):
        a, b = rng.choice(values), rng.choice(["1", "1.0", 1, 1.5, "1.50", "1000", 1000.0, "inf", rng.choice(values)])
        sames.append([enc(a), enc(b), k.keys.same(a, b)])
    shapes = ["1", "1.0", "１", " 1", "01", "2", "2.0", "２", "A", "Ａ", "a", "", "3"]
    pairs = []
    for _ in range(5000 if many else 200):
        a, b = rng.choices(shapes, k=rng.randint(0, 6)), rng.choices(shapes, k=rng.randint(0, 6))
        got, unclear = k.keys.pair(a, b)
        pairs.append([a, b, list(got.items()), sorted(unclear)])
    first, days = date(1948, 1, 1) if many else date(2025, 1, 1), 60000 if many else 1100
    notices = [[d.isoformat(), t] for d in (first + timedelta(days=n) for n in range(days)) if (t := k.closed_day.notice(d))]
    lines = [[i.code, i.display_name, i.warehouse_target, i.shipping_disabled, k.config.table_name_for(i.code)] for i in k.config.LINE_MASTER]
    return {"lines": lines, "items": items, "changes": changes, "times": times, "norms": norms, "sames": sames, "pairs": pairs,
            "days": [first.isoformat(), days], "notices": notices, "screen": k.state.for_screen(), "initial": list(k.state.INITIAL_STATE.items()),
            "kinds": list(k.events.ALL_KINDS), "now": k.models.now_string(now), "unknown": k.config.display_name("無い")}


# ==================================================================
# 看2 看板: 集計(画面・CSV)と帳票
# ==================================================================
SIZES = ["", "2200 × 50M : 3本", "1030×1520:2", "A:0.5巻", "幅 : １２ 本", "x: 本", "x:3\n本", "x:3本\nあ", ":4", "x:1:2", "x: 2.50 kg", "x:7.", "\"引用\", <b>&'字' : 10枚", "x:1e3"]
MATERIALS = ["ハードボード(大板棚)", "PPバンド", "緩衝材, 白", "<紙>&\"箱\"", "", "とても長い資材の名前でマスに入りきらないもの ABC-123"]


def kanban_reports(rng, many):
    k = kanban_parts()
    st, now = k.stats, datetime(2026, 7, 14, 9, 5, 3)
    codes = [*k.config.all_line_codes(), "無いライン"]

    def history():
        """看板履歴の行。ふつうの流れに、抜け・順の入れ替わり・時計のずれ・読めない行をまぜる。"""
        rows = []
        for _ in range(rng.randint(0, 12)):
            line, no = rng.choice(codes), rng.choice(["1", "2", "10", "1.0", "A-3", ""])
            at, material = datetime(2026, rng.randint(1, 7), rng.randint(1, 28), rng.randint(0, 23), rng.randint(0, 59), rng.choice([0, 0, 30])), rng.choice(MATERIALS)
            for _ in range(rng.randint(1, 5)):
                ordered, size, moment = at, rng.choice(SIZES), at
                for kind in rng.choice([["出した", "倉庫に表示", "発送", "届いた"], ["出した", "注文中", "注文中解除", "発送", "届いた"], ["出した", "取消"], ["出した", "倉庫に表示", "倉庫に表示"],
                                        ["出した", "注文中"], ["出した", "発送", "発送取消", "取消"], ["出した", "発送", "取消"], ["発送", "届いた"], ["注文中", "発送"],
                                        rng.choices(["出した", "発送", "届いた", "取消", "注文中", "注文中解除", "発送取消", "倉庫に表示", "知らない"], k=rng.randint(1, 6))]):
                    rows.append({"ID": rng.choice(["", None, *[f"i{rng.randint(0, 10 ** 6)}"] * 8]), "日時": moment.strftime("%Y/%m/%d %H:%M:%S") if rng.random() < .97 else "?", "ライン": line,
                                 "管理番号": no, "出来事": kind, "資材": material, "サイズ": size, "端末": rng.choice(["PC-1", None]),
                                 "出した日時": rng.choice(["", None, *[ordered.strftime("%Y/%m/%d %H:%M:%S")] * 6])})
                    moment += rng.choice([timedelta(seconds=40), timedelta(minutes=5), timedelta(minutes=15), timedelta(hours=7, minutes=33), timedelta(days=2), timedelta(minutes=-3)])
                at = moment + timedelta(days=rng.randint(0, 40))
        if rng.random() < .3 and rows:
            rows.append(dict(rng.choice(rows)))
        if rng.random() < .3:
            rng.shuffle(rows)
        return rows

    stats = []
    for n in range(700 if many else 24):
        rows = history() if n else []
        data = st.Dataset(available=True, events=st.parse_events(rows), history_rows=rows, history_path="h",
                          totals={c: rng.randint(0, 9) for c in rng.sample(k.config.all_line_codes(), rng.randint(0, 5))})
        data.comments = [{"at": datetime(2026, rng.randint(1, 7), rng.randint(1, 28), 8, rng.randint(0, 59)), "line": e.line, "mgmt_no": e.mgmt_no, "side": rng.choice(["現場", "倉庫"]),
                          "body": rng.choice(["急ぎ", "あと2本, まだ", "改行\nあり"])} for e in rng.sample(data.events, min(4, len(data.events)))]
        a, b = rng.choice([("2026-01", "2026-07"), ("2026-07", "2026-02"), ("2026-03", "2026-03"), ("2025-08", "2026-07")])
        months, line, minutes = st.months_between(a, b), rng.choice(["", "", "", "LVC", "NS1", "コイル"]), rng.choice([5, 5, 0, -1, 60])
        with mock.patch.object(st, "datetime", SimpleNamespace(now=lambda: now, min=datetime.min, max=datetime.max)):
            view = json.dumps(st.view(data, months, line, minutes), ensure_ascii=False)
        stats.append([rows, data.totals, [[c["at"].isoformat(), c["line"], c["mgmt_no"], c["side"], c["body"]] for c in data.comments], [a, b], months, line, minutes, view,
                      [[kind, st.csv_file_name(kind, months, line), st.build_csv(kind, data, months, line, minutes)] for kind in st.CSV_KINDS]])
    quantities = [[t, *enc(st.parse_quantity(t))] for t in [*SIZES, *TEXTS, *["x:" + t for t in TEXTS]]]
    months = [[t, st.parse_month(t)] for t in ["2026-07", " 2026-7 ", "2026-13", "2026-0", "1999-1", "2100-12", "2101-1", "2026", "2026-1-2", "", "a-b", "２０２６-７", "2_026-1"]]
    defaults = [[d.isoformat(), *st.default_months(d)] for d in (date(2026, 1, 1), date(2026, 7, 14), date(2026, 12, 31), date(2024, 2, 29))]

    q, papers = k.printing, []
    with tool_modules("kanban"):
        from app.routes import report as pages
    for n in range(1500 if many else 60):
        items = [k.models.KanbanItem("LVC", str(i), rng.choice(MATERIALS), rng.choice(SIZES), want=rng.choice(["〇", "〇", ""]), shipped=rng.choice(["〇", ""]), hold=rng.choice(["", "", "〇"]),
                                     permanent=rng.choice(["×", ""]), ordered_at=rng.choice(["2026/07/01 08:00:00", "", "7/1"])) for i in range(rng.randint(0, 9) if n else 0)]
        line, kind, auto = rng.choice(["LVC", "LS", "<x>"]), rng.choice(list(pages.KINDS)), rng.random() < .3
        doc = pages.KINDS[kind][0](line, items, now)
        papers.append([line, kind, auto, [[i.material, i.size, i.want, i.shipped, i.hold, i.permanent, i.ordered_at] for i in items], doc.data_row_count,
                       [repr(w) for w in q.column_widths(doc)], q.render_html(doc, auto_print=auto) if n < 12 or many else hashlib.sha256(q.render_html(doc, auto_print=auto).encode()).hexdigest(),
                       hashlib.sha256(pages._empty_page(pages.KINDS[kind][1], line).encode()).hexdigest()])
    return {"stats": stats, "quantities": quantities, "months": months, "defaults": defaults, "papers": papers, "modes": {m: list(v) for m, v in pages.MODE_KINDS.items()}}


class FixedDate(date):
    @classmethod
    def today(cls):
        return cls(2026, 7, 14)


def kanban_records(rng, many):
    """記録のファイル(看板のもの・前の場所のもの・ほかのツールのもの・壊れた行)。{相対の道: 中身}"""
    files, refs = {}, []
    names = [("kanban/記録", "kanban_記録_{pc}_{day}.jsonl")] * 6 + [("KanbanSystem/記録", "{pc}_{day}.jsonl")] * 2 + [
        ("KanbanSystem/記録", "nippou_{pc}_{day}.jsonl"), ("KanbanSystem/記録", "kanban_記録_{pc}_{day}.jsonl"), ("kanban/記録", "{pc}_{day}.jsonl"),
        ("kanban/記録", "kanban_記録_{pc}_{day}.txt"), ("kanban/記録", "kanban_記録__{day}.jsonl"), ("kanban/記録", "kanban_記録_{pc}_2026139.jsonl")]
    values = ["", None, 0, 5, 1.5, True, "あ い", "Ａ", "ß", "a,b", 'q"q', "改\n行", "'x'", ["a", None, 1.0], {"k": "v\u3000w", "n": [False]}]
    for _ in range(60 if many else 25):
        where, form = rng.choice(names)
        day = date(2026, 7, 14) - timedelta(days=rng.choice([0, 0, 1, 2, 3, 6, 7, 30, 200, 399, 401, -1]))
        lines = []
        for n in range(rng.randint(0, 25)):
            ref = rng.choice(refs) if refs and rng.random() < .3 else f"{rng.choice('REWI')}-{day:%m%d}-{rng.randint(0, 235959):06d}-{rng.randint(0, 65535):04x}"
            refs.append(ref)
            r = {"ref": rng.choice([ref] * 12 + [""]), "at": f"{day:%Y/%m/%d} {rng.randint(0, 23):02d}:00:{rng.randint(0, 3):02d}.000", "level": rng.choice(["ERROR", "WARNING", "INFO"]),
                 "kind": rng.choice(["error", "warning", "refused", "operation", "client", "startup", "謎"]), "where": rng.choice(["POST /api/x", "kanban.db (a.py:1 f)"]),
                 "what": rng.choice(["共有DBに届きません", "長い" * 60, "押した"]), "pc": "PC-1", "login": "u", "mode": rng.choice(["site", ""]), "line": rng.choice(["", "LVC", None]),
                 "version": "3.6.0", "pid": rng.choice([10, 11])}
            if rng.random() < .6:
                r["request"] = {"ref": ref, "method": "POST", "path": rng.choice(["/api/board/order", ""]), "args": rng.choice([None, {"a": "1"}]), "body": rng.choice([None, {}, {"line": "LVC", "n": rng.choice(values)}]), "screen": "s"}
            if rng.random() < .5:
                r["response"] = {"status": 400, **rng.choice([{}, {"code": "bad", "message": rng.choice(["だめです", ""])}])}
            if rng.random() < .4:
                r["exception"] = {"chain": [{"type": f"E{i}", "message": rng.choice(["x", "y\nz", ""]), "at": "a.py:3 f"} for i in range(rng.randint(0, 6))], "traceback": "t"}
            if rng.random() < .4:
                r["state"] = {"接続先": rng.choice(values), "未反映": rng.choice(values)}
            if rng.random() < .3:
                del r[rng.choice(["ref", "line", "what", "at", "pid", "version"])]
            lines.append(json.dumps(r, ensure_ascii=False))
            if rng.random() < .1:
                lines.append(rng.choice(["", "  ", "{こわれた", '{"ref": ']))
        files[f"{where}/{day:%Y%m}/{form.format(pc=rng.choice(['PC-1', 'PC-1', 'PC-2', 'PC_2_x']), day=f'{day:%Y%m%d}')}"] = "\n".join(lines) + rng.choice(["\n", ""])
    return files, refs


def kanban_reads(rng, many):
    """共有DB・看板履歴・記録を読む口を、画面の要求のまま呼んだ答え。"""
    kanban_parts()
    k, out = importlib.import_module("kanban.config"), []
    columns = ["ID", "日時", "ライン", "管理番号", "出来事", "資材", "サイズ", "出した日時", "端末"]

    def rows(count):
        made = []
        for i in range(count):
            at = datetime(2026, 6, 1, 8) + timedelta(hours=rng.randint(0, 900))
            made += [[f"i{i}a", f"{at:%Y/%m/%d %H:%M:%S}", "LVC", str(i % 3), "出した", "紙", "x:2本", f"{at:%Y/%m/%d %H:%M:%S}", None],
                     [f"i{i}b", f"{at + timedelta(hours=30):%Y/%m/%d %H:%M:%S}", "LVC", str(i % 3), "届いた", 5, 1.5, f"{at:%Y/%m/%d %H:%M:%S}", "PC"]]
        return made

    def history(count):
        return [["CREATE TABLE [看板履歴] (" + ", ".join(f"[{c}]" for c in columns) + ")"], *[["INSERT INTO [看板履歴] VALUES (?,?,?,?,?,?,?,?,?)", *r] for r in rows(count)]]
    table = lambda code: [f"CREATE TABLE [看板_{code}] ([管理番号], [{k.COL_MATERIAL}], [{k.COL_SIZE}])"]                       # noqa: E731
    master = [table("LVC"), *[["INSERT INTO [看板_LVC] VALUES (?,?,?)", *r] for r in ([1, "紙", "x"], [2, " ", "x"], [3, None, "x"], [4, 0, 7], [5, 1.5, "y"])], table("LS")]
    comments = [["CREATE TABLE [看板コメント] ([日時], [ライン], [管理番号], [書いた側], [本文], [種類])"],
                *[["INSERT INTO [看板コメント] VALUES (?,'LVC',?,'現場',?,?)", f"2026/06/{d:02d} 09:00", str(d % 3), rng.choice(["急ぎ", None, 5]), rng.choice(["コメント", "コメント", "案内"])] for d in range(1, 28)]]
    broken = [["CREATE TABLE [看板コメント] (x)"]]
    cases = [("ふつう", master + comments, history(20)), ("履歴のファイルが無い", master + comments + history(5), None), ("履歴の表が無い", master, table("x") and [table("x")]),
             ("コメントの形が違う", master + broken, history(3)), ("看板の表が無い", [["CREATE TABLE a (b)"]], history(2)), ("共有が無い", None, history(2)),
             ("共有が空", "", history(2)), ("共有が別物", "これは sqlite ではありません" * 9, history(2)), ("履歴が別物", master, "ちがう" * 200)]
    stat_args = [{}, {"from": "2026-06", "to": "2026-07", "line": "LVC"}, {"from": "2020-01", "to": "x", "line": "無い"}]
    csv_args = [{"kind": kind, "from": "2026-06"} for kind in ("cycles", "history", "summary", "x", "")]
    with tool_modules("kanban"):
        import app as web
        from app.routes import settings, trace as pages

        from kanban import trace
        from kanban.presenters import stats
        with tempfile.TemporaryDirectory(dir=WORK) as folder, mock.patch.object(pages, "date", FixedDate), mock.patch.object(trace, "date", FixedDate), \
                mock.patch.object(stats, "date", FixedDate), mock.patch.object(trace, "_dir", None), mock.patch.dict(trace._context, {"pc": "PC-1"}), \
                mock.patch.object(stats, "datetime", SimpleNamespace(now=lambda: datetime(2026, 7, 14, 9, 5, 3), min=datetime.min, max=datetime.max)):
            root = Path(folder)
            made = web.create_app(token="t")

            def call(path, args):
                got = made.test_client().get(path, query_string=args, headers={"X-Tool-Token": "t"})
                body = got.get_data(as_text=True).replace(str(root), "<場所>")
                name = unquote(got.headers.get("Content-Disposition", "").partition("''")[2])
                if got.is_json:
                    body = json.loads(body)
                    body.pop("csv_dir", None)
                    body.get("error", {}).pop("ref", None)
                    body = json.dumps(body, ensure_ascii=False)
                return [got.status_code, name, body.removeprefix("\ufeff")]
            for n, (name, shared, past) in enumerate(cases):
                place = root / f"d{n}"
                place.mkdir()
                for file, given in (("共有.sqlite3", shared), ("履歴.sqlite3", past)):
                    if isinstance(given, str):
                        (place / file).write_text(given, encoding="utf-8")
                    elif given is not None:
                        make_db(place / file, given)
                conf = place / "config.json"
                conf.write_text(json.dumps({"shared_db_path": str(place / "共有.sqlite3"), "history_db_path": str(place / "履歴.sqlite3"), "mistake_minutes": 5}), encoding="utf-8")
                asks = []
                with mock.patch.object(settings, "_cfg", lambda conf=conf: k.load_config(str(conf))), mock.patch.object(importlib.import_module("kanban.app_config"), "local_dir", lambda name: root / name):
                    asks = [["stats", a, *call("/api/stats", a)] for a in stat_args] + [["stats_csv", a, *call("/api/stats/csv", a)] for a in csv_args]
                plain = [x if x is None or isinstance(x, str) else [[st[0], *map(enc, st[1:])] for st in x] for x in (shared, past)]
                out.append([name, *plain, asks])
            traces = []
            for n in range(12 if many else 3):
                files, refs = kanban_records(rng, many) if n else ({}, ["R-0714-000000-0000"])
                logs = root / f"t{n}"
                logs.mkdir()
                for file, text in files.items():
                    target = logs / file
                    target.parent.mkdir(parents=True, exist_ok=True)
                    target.write_bytes(text.encode("utf-8"))
                asks = []
                with mock.patch.object(pages, "_root", lambda logs=logs: logs / "kanban" / "記録"):
                    for _ in range(60 if many else 25):
                        args = {key: rng.choice(pick) for key, pick in {
                            "from": ["2026-07-01", "2025-06-01", "2026-07-14", "x", "2026-02-30"], "to": ["2026-07-14", "2026-07-10", "2025-01-01", ""], "pc": ["", "@me", "PC-2", " PC/2:x ", "無い"],
                            "kinds": ["", "error,client", "operation", "x", "error,warning,refused,operation,client,startup"], "q": ["", "共有", " SS ", "a", "bad", "無い字"], "limit": ["", "0", "3", "-5", "99999", "１０"]}.items() if rng.random() < .5}
                        asks.append(["trace", args, *call("/api/trace", args)])
                        if rng.random() < .4:
                            asks.append(["trace_csv", args, *call("/api/trace/csv", args)])
                    for ref in [*rng.sample(refs, min(len(refs), 80 if many else 12)), "", "R-1399-1", "無い", "R-0714-", " " + refs[0] + " "]:
                        asks.append(["trace_item", {"ref": ref}, *call("/api/trace/item", {"ref": ref})])
                traces.append([files, asks])
    return {"stats": out, "traces": traces}


# ==================================================================
# 看3 看板: 盤・手元DB・共有DB(何台かで1つの共有DB を使う場面)
# ==================================================================
DESK_TABLES = ("meta", "line_source", "kanban_item", "line_status", "operation_log", "app_lock", "kanban_event", "kanban_comment", "comment_read")
#: Python だけが書く記録(起動の段・画面の部品・持ち主を渡す前の仕事)
DESK_OTHER = re.compile("このモードは|名乗りません|自動終了の見張り|アクセス権限|梱包資材マスタ|create_app|準備状態|終了処理|起動時の取り込み: ")


class NoThread:
    """裏の仕事を立てない(場面の中で、決めた所でだけ動かす)。"""

    def __init__(self, *_a, **_k):
        pass

    def start(self):
        pass

    def join(self, timeout=None):
        pass

    def is_alive(self):
        return False


def desk_shared(rng, k):
    """看板マスタの作り物。列の足りない表・型の違う番号・同じ番号・空の行も入れる。"""
    out = []
    for code in ("LVC", "HVC", "LS", "NS1", "コイル"):
        if rng.random() < .05:
            continue
        extra = [k.COL_PERMANENT, k.COL_HOLD, k.COL_HOLD_AT]
        columns = [*k.REQUIRED_COLUMNS, *[c for c in extra if rng.random() < .85]]
        if rng.random() < .03:
            columns.remove(k.COL_SHIPPED)
        kind = rng.choice(["INTEGER", "TEXT", "VARCHAR(9)", "DOUBLE"])
        out.append([f"CREATE TABLE [看板_{code}] (" + ", ".join(f"[{c}] {kind if c == k.COL_KEY else 'TEXT'}" for c in columns) + ")"])
        for n in range(rng.randint(2, 9)):
            out.append(desk_row(rng, k, code, columns, rng.choice([n + 1] * 9 + [f"{n + 1:03d}", f" {n + 1} ", chr(0xFF11 + n), f"A-{n}", None, "", 1])))
    if rng.random() < .85:
        columns = ["管理番号", "ライン名", "状態", "更新日時", *(["ホスト名"] if rng.random() < .8 else [])]
        out.append(["CREATE TABLE [Form状態管理] (" + ", ".join(f"[{c}]" for c in columns) + ")"])
        for n, name in enumerate(rng.sample(["LVC", "HVC", "倉庫", "コイル", "", None], rng.randint(0, 5))):
            out.append([f"INSERT INTO [Form状態管理] VALUES ({','.join('?' * len(columns))})",
                        *[rng.choice([n + 1, str(n + 1), None]), name, rng.choice(["開", "閉", "", None]), rng.choice(["2026/07/14 08:00:00", "", None]), "PC-9"][:len(columns)]])
    if rng.random() < .3:
        out += [["CREATE TABLE [看板履歴] ([ID], [日時], [ライン], [出来事])"], ["INSERT INTO [看板履歴] VALUES ('old1','2026/07/01 08:00:00','LVC','出した')"],
                ["INSERT INTO [看板履歴] VALUES (NULL,'2026/07/01 08:00:00','LVC','出した')"]]
    if rng.random() < .2:
        out.append(["CREATE TABLE [看板コメント] ([ID] TEXT, [日時] TEXT, [ライン] TEXT, [管理番号] TEXT, [種類] TEXT, [端末] TEXT, [本文] TEXT)"])
    return out


def desk_row(rng, k, code, columns, number):
    on, at = rng.random() < .4, "2026/07/13 10:00:00"
    held = on and rng.random() < .2
    values = {k.COL_KEY: number, k.COL_MATERIAL: rng.choice(["紙", "紙", "木", " 紙", "箱", "", None]), k.COL_SIZE: rng.choice(["大", "中", "小", "1x2", 5, " 大 "]),
              k.COL_WANT: "〇" if on else rng.choice(["", None]), k.COL_UNWANT: "" if on else "〇", k.COL_ORDERED_AT: rng.choice([at, "2026/7/1 8:05"]) if on else "",
              k.COL_SHIPPED: "〇" if rng.random() < .2 else "", k.COL_CONFIRMED_AT: rng.choice([at, ""]), k.COL_PERMANENT: rng.choice(["", "×", "〇"]),
              k.COL_HOLD: "〇" if held else "", k.COL_HOLD_AT: at if held else ""}
    return [f"INSERT INTO [看板_{code}] ({', '.join(f'[{c}]' for c in columns)}) VALUES ({','.join('?' * len(columns))})", *[values[c] for c in columns]]


class DeskPc:
    """看板を開いている1台。``start_app._serve`` をそのまま通す。"""

    def __init__(self, m, root, name, mode, line, view_site, shared, no_import, more=None):
        self.m, self.name, self.mode, self.beat = m, name, mode, None
        self.home = root / name
        self.home.mkdir()
        self.conf = self.home / "config.json"
        self.db = self.home / "kanban.sqlite3"
        self.save(shared_db_path=str(shared), history_db_path=str(root / "看板履歴.sqlite3"), sqlite_path=str(self.db), line=line, host_name=name,
                  access_db_path=str(root / "無い.sqlite3"), import_interval_sec=30, export_interval_sec=60, busy_timeout_ms=200, max_retry=0)
        if more is not None:
            self.save(**more)
        self.store = m.store.Store(str(self.db), host_name=name, busy_timeout_ms=200, max_retry=0)
        self.store.ensure_schema()
        self.app, self.kept, start = None, {}, m.start_app
        if view_site:
            self.store.set_view_site(True)
        srv = SimpleNamespace(app=None, stop=lambda: None, mark_stage=lambda *a: None, mark_ready=lambda *a: None, mark_error=lambda why: self.kept.update(error=why))

        def build(**given):
            srv.app = self.app = m.web.create_app(mode, token="t", port=0, **given)
        srv.build = build
        shut = lambda store, importer, exporter: self.kept.update(importer=importer, exporter=exporter)                     # noqa: E731
        with self.on(), mock.patch.multiple(start, _shutdown=shut, _leave_remote_stop=lambda: None, _watch_remote_stop=lambda *a: None, _blocked_by_remote_stop=lambda srv: False):
            args = SimpleNamespace(config=str(self.conf), shared_db="", sqlite="", line="", no_import=no_import)
            cfg = start._load_config(args)
            grant = None if more is None else m.access_control.grant_for(cfg, self.store)
            start._serve(args, cfg, self.store, mode, line, root, srv, NoThread(), grant=grant, watch_idle=False)

    def save(self, **more):
        old = json.loads(self.conf.read_text(encoding="utf-8")) if self.conf.exists() else {}
        self.conf.write_text(json.dumps({**old, **more}, ensure_ascii=False), encoding="utf-8")

    @contextlib.contextmanager
    def on(self):
        with mock.patch.object(self.m.presence, "_current", self.beat), mock.patch.object(self.m.presence, "host_name", lambda: f"{self.name}-本体"):
            yield
            self.beat = self.m.presence._current

    def call(self, method, path, args, body):
        got = self.app.test_client().open(path, method=method, query_string=args, json=body, headers={"X-Tool-Token": "t"})
        return got.status_code, got.get_json(silent=True)

    def scene(self):
        return {"line": self.app.config["LINE"] or "", "view_site": bool(self.app.config["VIEW_SITE"])}


def desk_steady(value, root):
    text = json.dumps(value, ensure_ascii=False)
    return text.replace(json.dumps(str(root), ensure_ascii=False)[1:-1], PLACE).replace(PLACE + "\\\\", PLACE + "/")


ROUTES = {"board": ("GET", "/api/board"), "status": ("GET", "/api/status"), "comments": ("GET", "/api/comments"), "refresh": ("POST", "/api/refresh"),
          "order": ("POST", "/api/board/order"), "ship": ("POST", "/api/board/ship"), "hold": ("POST", "/api/board/hold"), "acknowledge": ("POST", "/api/board/acknowledge"),
          "post_comment": ("POST", "/api/comments"), "batch_reset": ("POST", "/api/board/batch-reset"), "batch_ship": ("POST", "/api/board/batch-ship"),
          "clear_dropped": ("POST", "/api/dropped/clear"), "page": ("GET", "/board")}


def desk_press(rng, pc, k):
    """画面の要求を1つ決める。番号と版は、いま手元にある看板から選ぶ(ときどき、わざと違える)。"""
    mine = ["order"] * 8 + ["hold"] * 5 + ["acknowledge", "acknowledge", "batch_reset"]
    work = {"site": mine, "warehouse": ["ship"] * 9 + ["batch_ship"] * 3, "view": mine[::2]}[pc.mode]
    route = rng.choice(work * 3 + ["order", "hold", "ship", "batch_ship", "batch_reset", "board", "status", "status", "page", "refresh", "refresh", "clear_dropped"] + ["comments"] * 5 + ["post_comment"] * 7)
    lines = [pc.app.config["LINE"] or "LVC"] if pc.mode == "site" or (pc.app.config["LINE"] and rng.random() < .7) else ["LVC", "LVC", "HVC", "LS", "コイル"]
    line = rng.choice(lines * 30 + ["", "NS1", "無い", None, 5])
    items = pc.store.items(line) if isinstance(line, str) and line else []
    unread = [no for no, (_n, u) in pc.store.comment_counts(line, "現場" if pc.mode == "site" else "倉庫").items() if u] if items else []
    fit = {"ship": lambda i: i.is_ordered, "hold": lambda i: i.is_ordered, "acknowledge": lambda i: i.is_cancelled_while_shipping, "post_comment": lambda i: i.is_ordered,
           "comments": lambda i: i.mgmt_no in unread}.get(route)
    item = rng.choice([i for i in items if fit and fit(i)] or items) if items else None
    if item and rng.random() < .1:
        item = rng.choice(items)
    args, body = {}, None
    if route in ("board", "status", "page", "refresh"):
        args = {"line": line} if isinstance(line, str) and rng.random() < .8 else {}
    elif route == "comments":
        args = {"line": line, "mgmt_no": item.mgmt_no if item else "1", **({"view": rng.choice(lines)} if rng.random() < .4 else {})}
        args = {key: v for key, v in args.items() if isinstance(v, str)}
    elif route == "post_comment":
        body = {"line": line, "mgmt_no": item.mgmt_no if item else rng.choice(["1", None]), "body": rng.choice(["急ぎ", "急ぎです\n 2行", "x" * 200, "あ" * 201, "", " \u3000", None, 5, ["a"]] + ["たのみます"] * 5)}
    elif route.startswith("batch"):
        body = {"line": line, "items": [{"mgmt_no": i.mgmt_no, "rev": rng.choice([i.rev] * 9 + [i.rev - 1, str(i.rev), "x", True])} for i in items] + rng.choice([[], [], [5, {}, {"mgmt_no": "無い", "rev": 1}]])}
        if rng.random() < .1:
            body["items"] = rng.choice([None, "x"])
    elif route != "clear_dropped":
        body = {"line": line, "mgmt_no": item.mgmt_no if item else rng.choice(["1", "", " 1 ", 1]), "rev": item.rev if item else 1}
        if rng.random() < .1:
            body["rev"] = rng.choice([None, 0, f" {body['rev']} ", "x", True, 1.5])
        if route == "order" and rng.random() < .7:
            body["delivered"] = rng.choice([True, True, False, 1, "", "0"])
    if body is not None and rng.random() < .04:
        body = rng.choice([[], {}])
    return route, args, body


def desk_tamper(rng, k, shared):
    """Access・マスタ管理・ほかの端末が、共有DB を直接変える。"""
    conn = sqlite3.connect(shared)
    try:
        tables = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE '看板!_%' ESCAPE '!' ORDER BY name")]
        if not tables:
            return []
        table = rng.choice(tables)
        columns = [r[1] for r in conn.execute(f"PRAGMA table_info([{table}])")]
        rowids = [r[0] for r in conn.execute(f"SELECT rowid FROM [{table}] ORDER BY rowid")]
    finally:
        conn.close()
    row = rng.choice(rowids) if rowids else 0
    picks = [[[f"DELETE FROM [{table}] WHERE rowid = ?", row]], [[f"UPDATE [{table}] SET [{k.COL_MATERIAL}] = ? WHERE rowid = ?", rng.choice(["鉄", "紙 ", "紙"]), row]],
             [[f"UPDATE [{table}] SET [{k.COL_KEY}] = ? WHERE rowid = ?", rng.choice(["０１", " 2", 3, "3"]), row]],
             [[f"UPDATE [{table}] SET [{k.COL_WANT}] = ?, [{k.COL_ORDERED_AT}] = ? WHERE rowid = ?", *rng.choice([["〇", "2026/07/14 09:00:00"], ["", ""]]), row]],
             [[f"UPDATE [{table}] SET [{k.COL_CONFIRMED_AT}] = '2026/07/14 09:01:00' WHERE rowid = ?", row]],
             [desk_row(rng, k, table[3:], columns, rng.choice([8, 9, "10"]))], [[f"ALTER TABLE [{table}] RENAME TO [よけた_{table}]"]],
             [["DELETE FROM [看板コメント]"]], [["UPDATE [Form状態管理] SET [ホスト名] = 'PC-9', [状態] = '開'"]]]
    if k.COL_HOLD in columns:
        picks.append([[f"UPDATE [{table}] SET [{k.COL_HOLD}] = '〇' WHERE rowid = ?", row]])
    return rng.choice(picks * 2 + [[["DROP TABLE [看板コメント]"]]])


def desk_rows(path, table):
    conn = sqlite3.connect(path)
    try:
        return [list(r) for r in conn.execute(f"SELECT rowid, * FROM {table} ORDER BY rowid")]
    finally:
        conn.close()


def desk_undo(path, kept):
    """手元DB の中身だけを、前の時点へ戻す。"""
    conn = sqlite3.connect(path)
    try:
        with conn:
            for table, rows in zip(DESK_TABLES, kept):
                conn.execute(f"DELETE FROM {table}")
                names = ["rowid", *[r[1] for r in conn.execute(f"PRAGMA table_info({table})")]]
                conn.executemany(f"INSERT INTO {table} ({', '.join(names)}) VALUES ({', '.join('?' * len(names))})", rows)
    finally:
        conn.close()


def desk_tables(path):
    if not path.is_file() or path.stat().st_size == 0:
        return None
    conn = sqlite3.connect(path)
    try:
        return [[name, sql, *[list(r) for r in conn.execute(f"SELECT rowid, * FROM [{name}] ORDER BY rowid")]]
                for name, sql in conn.execute("SELECT name, sql FROM sqlite_master WHERE type = 'table' ORDER BY name").fetchall()]
    finally:
        conn.close()


def desk_scene(rng, m, root, length):
    """1つの場面。答えは「だれが・いつ・何をして・どうなったか」の一覧。"""
    k, clock, shared, other, past = m.config, m.clock, root / "看板マスタ.sqlite3", root / "看板マスタ2.sqlite3", root / "看板履歴.sqlite3"
    made = [desk_shared(rng, k), desk_shared(rng, k)]
    make_db(shared, made[0])
    make_db(other, made[1])
    empty = rng.random() < .2
    if empty:
        past.write_bytes(b"")
    pcs, steps, sqls = {}, [], [f"SELECT * FROM {t} ORDER BY rowid" for t in DESK_TABLES]
    sha = lambda text: text if os.environ.get("GOLDEN_FULL") else hashlib.sha256(text.encode("utf-8")).hexdigest()[:16]    # noqa: E731

    def record(who, asks, work):
        with heard_kanban() as logs:
            try:
                got = work()
            except Exception as exc:                    # noqa: BLE001
                got = {"err": type(exc).__name__}
        pc = pcs.get(who)
        logs = [[n, lv, t.partition("\n")[0]] for n, lv, t in logs if lv != "DEBUG" and not DESK_OTHER.search(t)]
        local = dump_db(pc.db, sqls) if pc else None
        # 500 字で切る文に道が入るので、切れる所が場所の長さで変わる。はじめの方だけを比べる
        for row in local[0] if local else []:
            if row[0] == "last_import_problem":
                row[1] = json.loads(desk_steady(row[1], root))[:90]
        if isinstance(got, dict) and "import_problem" in (got.get("body") or {}):
            got["body"]["import_problem"] = json.loads(desk_steady(got["body"]["import_problem"], root))[:90]
        steps.append([who, f"{clock.at:%Y-%m-%dT%H:%M:%S}", asks, json.loads(desk_steady(got, root)), json.loads(desk_steady(logs, root)), sha(desk_steady(local, root)),
                      sha(desk_steady([desk_tables(p) for p in (shared, other, past)], root))])

    def screen(pc, route, args, body):
        method, path = ROUTES[route]
        if route != "page":
            status, got = pc.call(method, path, args, body)
        else:
            seen = {}
            with mock.patch.object(m.board, "render_template", lambda _name, **given: seen.update(given) or ""):
                status = pc.call(method, path, args, body)[0]
            got = {key: seen[key] for key in ("lines", "site_board", "shown_line", "state", "empty_reason", "pending")} if seen else None
        if status == 500:
            return {"err": 500}
        for part in (got, got.get("error") or {}):
            part.pop("closed_day", None)
            part.pop("ref", None)
        if "draft_scope" in got:
            got["draft_scope"] = bool(got["draft_scope"])
        return {"status": status, "body": got}

    def start(name):
        mode, line, view = rng.choice([("site", "LVC", False), ("site", "LVC", False), ("site", "HVC", False), ("site", "", False), ("warehouse", "", False), ("warehouse", "", False), ("warehouse", "", False),
                                       ("view", "", False), ("view", "LVC", True), ("view", "LVC", True), ("view", "NS1", True)])
        given = {"path": f"{PLACE}/{name}/kanban.sqlite3", "host": name, "pc": f"{name}-本体", "mode": mode, "line": line, "view_site": view, "shared": f"{PLACE}/{shared.name}", "history": f"{PLACE}/{past.name}",
                 "busy_ms": 200, "max_retry": 0, "import_every": 30, "export_every": 60, "still": True}
        now = rng.random() < .85
        called = m.presence.registered_line(mode, line, view)

        def work():
            pcs[name] = DeskPc(m, root, name, mode, line, view, shared, not now)
            return pcs[name].kept.get("error") and "だめ"
        said_so = [["store", {"name": "set_meta", "args": ["device_view_site", "1"]}]] if view else []
        record(name, [["open", given], *said_so, ["begin", {"import_now": now}], ["presence", {"name": called}]], work)

    hidden = None
    for name in ("PC-1", "PC-2", "PC-3", "PC-4")[:rng.randint(2, 4)]:
        start(name)
    for _ in range(length):
        clock.at += timedelta(seconds=rng.choice([0, 1, 1, 7, 40, 200, 700, 90000 if rng.random() < .1 else 5]))
        who, dice = rng.choice(list(pcs)), rng.random()
        pc = pcs[who]
        scene = pc.scene()
        if dice < .62:
            route, args, body = desk_press(rng, pc, k)
            record(who, [["board", {**scene, "route": route, "args": args, "body": body}]], lambda: screen(pc, route, args, body))
        elif dice < .72:
            record(who, [["send", scene]], lambda: pc.kept["exporter"].run_once() and None)
        elif dice < .74:
            def twice():
                # 送った直後に落ちた(手元には「送った」が残らない)→ もう一度送る
                kept = [desk_rows(pc.db, t) for t in DESK_TABLES]
                pc.kept["exporter"].run_once()
                desk_undo(pc.db, kept)
                pc.kept["exporter"].run_once()
            record(who, [["twice", scene]], twice)
        elif dice < .79:
            record(who, [["import", scene]], lambda: pc.kept["importer"].run_once().summary())
        elif dice < .86:
            with contextlib.suppress(sqlite3.Error):
                target = rng.choice([shared, shared, shared, other])
                if target.is_file():
                    sql = desk_tamper(rng, k, target)
                    try:
                        make_db(target, sql)
                    except sqlite3.Error:
                        sql = []
                    for path in (shared, other):
                        m.shared.SharedDb(str(path)).forget_copy()
                    record("", [["sql", target.name, *sql]], lambda: None)
        elif dice < .88 or (hidden and rng.random() < .3):
            if hidden:
                hidden.rename(shared)
                hidden = None
            else:
                hidden = shared.rename(root / "よけた")
            record("", [["hide", bool(hidden)]], lambda: None)
        elif dice < .93:
            what = rng.choice(["retry_failed", "discard_failed", "pending_details", "sync_failures", "close_comments", "unsent", "has_unsent", "change_token", "imported_lines", "pending_count"])
            args = ["LVC", rng.choice(["1", "2", " 3"])] if what in ("close_comments", "has_unsent") else []

            def ask():
                got = getattr(pc.store, what)(*args)
                return dataclasses.asdict(got) if what == "unsent" else got
            record(who, [["store", {"name": what, "args": args}]], ask)
        elif dice < .95:
            target = rng.choice([shared, other])

            def move():
                pc.save(shared_db_path=str(target))
                return pc.app.config["RECONNECT"](str(target)).summary()
            with pc.on():
                record(who, [["reconnect", {**scene, "shared": f"{PLACE}/{target.name}", "history": f"{PLACE}/{past.name}"}]], move)
        elif dice < .97 and pc.mode != "warehouse":
            line = rng.choice(["LVC", "HVC", "コイル"])

            def change():
                pc.app.config["LINE"] = line
                m.presence.set_line(m.presence.registered_line(pc.mode, line, scene["view_site"]))
            with pc.on():
                record(who, [["presence", {**scene, "line": line, "name": m.presence.registered_line(pc.mode, line, scene["view_site"]), "moved": True}]], change)
        elif dice < .985 and pc.mode == "view" and scene["line"]:
            on = not scene["view_site"]

            def switch():
                pc.app.config["VIEW_SITE"] = on
                pc.app.config["APPLY_VIEW_SITE"](on)
            with pc.on():
                new = {**scene, "view_site": on}
                record(who, [["view_site", new], ["presence", {"name": m.presence.registered_line("view", scene["line"], on)}], ["refresh", {}]], switch)
        elif len(pcs) > 1:
            def leave():
                m.start_app._shutdown(pc.store, pc.kept["importer"], pc.kept["exporter"])
            with pc.on():
                record(who, [["close"]], leave)
            del pcs[who]
    return {"shared": [[[st[0], *map(enc, st[1:])] for st in x] for x in made], "past": empty, "steps": steps}


@contextlib.contextmanager
def heard_kanban():
    got, h, off = [], logging.Handler(), logging.root.manager.disable
    h.emit = lambda r: got.append([r.name, r.levelname, r.getMessage()])
    logs = [logging.getLogger(n) for n in ("kanban", "dbkit")]
    levels = [log.level for log in logs]
    for log in logs:
        log.addHandler(h)
        log.setLevel(logging.INFO)
    logging.disable(logging.NOTSET)
    try:
        yield got
    finally:
        for log, level in zip(logs, levels):
            log.removeHandler(h)
            log.setLevel(level)
        logging.disable(off)


@contextlib.contextmanager
def kanban_stage(extra=()):
    """看板の起動から画面までを、決めた時計で、裏の仕事を立てずに動かす。"""
    kanban_parts()
    with tool_modules("kanban"):
        names = {n.split(".")[-1]: importlib.import_module(n) for n in (
            "kanban.config", "kanban.presence", "kanban.db.store", "kanban.db.sync", "kanban.db.shared", "kanban.domain.models", "app.routes.board", "app.routes.health", *(f"kanban.{n}" for n in extra))}
        with mock.patch.dict(sys.modules):
            m = SimpleNamespace(**names, web=importlib.import_module("app"), start_app=importlib.import_module("start_app"), clock=SimpleNamespace(at=None), count=itertools.count(1))

            class Clock(datetime):
                @classmethod
                def now(cls, tz=None):
                    return m.clock.at
            m.Clock = Clock
            uids = SimpleNamespace(uuid4=lambda: SimpleNamespace(hex=f"u{next(m.count):05d}"))
            still = SimpleNamespace(**{**{n: getattr(threading, n) for n in ("Event", "Lock", "RLock", "local", "current_thread")}, "Thread": NoThread})
            with contextlib.ExitStack() as stack:
                for module in (m.store, m.sync, m.presence, m.models):
                    stack.enter_context(mock.patch.object(module, "datetime", Clock))
                stack.enter_context(mock.patch("datetime.datetime", Clock))
                stack.enter_context(mock.patch.object(m.store, "uuid", uids))
                for module in (m.sync, m.presence):
                    stack.enter_context(mock.patch.object(module, "threading", still))
                stack.enter_context(mock.patch.dict(m.sync.PeriodicTask.__init__.__globals__, threading=still))
                stack.enter_context(mock.patch.object(m.board.closed_day, "notice", lambda *a: ""))
                stack.enter_context(mock.patch.object(m.health, "set_busy_check", lambda f: None))
                yield m


def kanban_desk(rng, many):
    out = []
    with kanban_stage() as m:
        for _ in range(150 if many else 6):
            m.count = itertools.count(1)
            m.clock.at = datetime(2026, 7, 14, 9, 5, 3)
            with tempfile.TemporaryDirectory(dir=WORK) as folder:
                out.append(desk_scene(rng, m, Path(folder).resolve(), 120 if many else 60))
    return {"scenes": out}


# ==================================================================
# 看4 看板: マスタ管理・アクセス権限の表・表の中身の入れ替え
# ==================================================================
MASTER_ME = ("User1", "PC-1")
#: ライン名・権限の打ち間違いの字
RIGHT_WORDS = ["mode:field", "mode:material", "Mode:Field", "mode:feild", "mode:materials", "L-1", "L1", "l-1", "LS", "機側", "大板小板", "トット、バランサー", "L-1、mode:field",
               "ＬＶＣ", "L 1", "コイル/HVC", "NS1", "master:edit", "Administrator", "administrator, L-1", "", "  ", "中板3"]


def master_shared(rng, k):
    """看板マスタの作り物。番号の型・重なり・空・字の番号・知らない表・rowid の無い表。"""
    out = []
    for code in ("LVC", "HVC", "AIM", "L1"):
        columns = [*k.REQUIRED_COLUMNS, *[c for c in (k.COL_PERMANENT, k.COL_HOLD, k.COL_HOLD_AT) if rng.random() < .9]]
        kind = rng.choice(["", "INTEGER", "TEXT", "DOUBLE"])
        dates = rng.choice(["TEXT", "DATETIME"])
        name = f"看板_{code}"
        out.append([f"CREATE TABLE [{name}] (" + ", ".join(
            f"[{c}] {kind if c == k.COL_KEY else dates if c in (k.COL_ORDERED_AT, k.COL_HOLD_AT) else 'TEXT'}" for c in columns) + ")"])
        for n in range(rng.randint(0, 9)):
            out.append(desk_row(rng, k, code, columns, rng.choice([n + 1] * 8 + [f"{n + 1}", f"{n + 1}.0", float(n + 1), f"A-{n}", None, "", 1, 2.5])))
    out.append(["CREATE TABLE [Form状態管理] ([管理番号], [ライン名], [状態], [更新日時], [ホスト名])"])
    out.append(["INSERT INTO [Form状態管理] VALUES (1, '倉庫', '開', '2026/07/14 08:00:00', 'PC-9')"])
    out.append(["CREATE TABLE [並べ] ([番号] INTEGER, [数] REAL, [日] DATETIME, [字] TEXT)"])
    for _ in range(rng.randint(0, 12)):
        out.append(["INSERT INTO [並べ] VALUES (?,?,?,?)", rng.choice([1, 2, 10, None]), rng.choice([1.5, 10, 9, -3, None, "x"]),
                    rng.choice(["2026/9/1", "2026/10/1", "2026/10/01 08:00", "", None, "x", "5"]), rng.choice(["10", "9", "あ", "い", " ", "", None, "nan", "1e3"])])
    if rng.random() < .3:
        out += [["CREATE TABLE [看板履歴] ([ID], [日時])"], ["CREATE TABLE [対応] ([a] TEXT PRIMARY KEY, [b]) WITHOUT ROWID"], ["INSERT INTO [対応] VALUES ('1', 2)"]]
    return out


def master_rights(rng, ac, rows):
    out = [[ac.DDL]] if rng.random() < .85 else []
    out.append(["CREATE TABLE [資材] ([a])"])
    for n in range(rows if len(out) == 2 else 0):
        out.append(["INSERT INTO [アクセス権限] VALUES (?,?,?,?,?,?)", n + 1, rng.choice(["User1", "user1", "x", "", None]), rng.choice(["PC-1", "pc-1", "PC-2", "", None]),
                    rng.choice(RIGHT_WORDS), rng.choice([1, 0, None, "", "×"]), rng.choice(["", None, "メモ"])])
    return out


def refresh_source(rng, k, shared):
    """Access から変換した sqlite3 の作り物。共有DB と少しずつ違う中身にする。"""
    out = []
    for st in shared:
        m = re.match(r"CREATE TABLE \[(看板_\w+|並べ|Form状態管理)\] \((.*)\)$", st[0])
        if not m or rng.random() < .15:
            continue
        name = m.group(1)
        columns = [c for c in re.findall(r"\[([^\]]+)\]", m.group(2)) if rng.random() < .97]
        if not columns:
            continue
        if rng.random() < .3:
            columns.append("Access だけ")
        out.append([f"CREATE TABLE [{name}] (" + ", ".join(f"[{c}]" for c in columns) + ")"])
        for n in range(rng.randint(0, 8)):
            number = rng.choice([float(n + 1)] * 8 + [n + 1, f"{n + 1}"] + ([None, 1.0, "x"] if rng.random() < .2 else []))
            values = {k.COL_KEY: number, k.COL_MATERIAL: rng.choice(["紙", "木", "箱", None]), k.COL_SIZE: rng.choice(["大", "中", 5.0, 5, True]), "数": rng.choice([1, 1.0, "1", "1.50", None]),
                      "字": rng.choice(["あ", "い", "\ufffd"] if rng.random() < .1 else ["あ", "い"])}
            out.append([f"INSERT INTO [{name}] VALUES ({','.join('?' * len(columns))})", *[values.get(c, rng.choice(["", "〇", None])) for c in columns]])
    if rng.random() < .5:
        out += [["CREATE TABLE [MSysX] ([a])"], ["CREATE TABLE [ほか] ([a])"], ["CREATE TABLE [並 べ] ([a])"], ["CREATE TABLE [看板_ＬＶＣ] ([管理番号])"]]
    return out


def master_do(m, root, db_of, step):
    """1つの手順。答えは、画面へ渡す前の形。"""
    what, args = step[0], step[1]
    db = db_of(args.get("access", False))
    given = {"configured": args["configured"]} if "configured" in args else {}
    for name, key in (("expect_key", "key"), ("expect_before", "before")):
        if key in args:
            given[name] = args[key]
    if what == "frame":
        return m.master.to_dict(m.master.frame(db, **given))
    if what == "open":
        db.forget_copy()
        return m.master.to_dict(m.master.open_table(db, args["table"], args.get("page", 0), sort=args.get("sort", ""), sort_dir=args.get("dir", "asc")))
    if what == "update":
        got = m.master.update_cell(db, args["table"], args.get("row_key"), args["column"], args.get("value"), **given)
    elif what == "insert":
        got = m.master.insert_row(db, args["table"], args["values"], **given)
    elif what == "delete":
        unsent = None if args.get("access") else lambda key: key in args.get("unsent", [])
        got = m.master.delete_row(db, args["table"], args.get("row_key"), unsent=unsent, **given)
    elif what == "table":
        return list(m.access_control.ensure_table(db))
    elif what == "problem":
        return m.access_control.path_problem(str(root / args["path"]) if args["path"] else "")
    elif what == "plan":
        seen = m.table_refresh.plan_dict(m.table_refresh.plan(args["path"] and str(root / args["path"]), db))
        for facts in (seen["source_facts"], seen["dest_facts"]):
            facts["size"] = facts["size"] > 0            # 大きさは SQLite の版で変わる
        return seen
    elif what == "refresh":
        r = m.table_refresh.refresh(args["path"] and str(root / args["path"]), db, args["tables"], root / "backup")
        return {"ok": r.ok, "message": r.message, "reason": r.reason, "refreshed": [list(x) for x in r.refreshed], "notes": r.notes, "backup": r.backup,
                "written": r.written, "written_at": bool(r.written_at), "verified": r.verified}
    else:
        raise AssertionError(what)
    return {"ok": got.ok, "message": got.message, "reason": got.reason, "key": got.key}


def master_pick(rng, m, state_, tables):
    """手順を1つ選ぶ。`state_` は、その表のいまの行(rowid を添えたもの)。"""
    k = m.config
    access = rng.random() < .25
    table = "アクセス権限" if access else rng.choice([*tables, tables[0], tables[1], "並べ", "Form状態管理", "無い表"])
    rows = state_(access, table)
    at = {"table": table, **({"access": True} if access else {})}
    row = rng.choice(rows) if rows else {"__行": 1}
    names = [n for n in row if n != "__行"] or [k.COL_KEY]
    if rng.random() < .1:
        names.append("無い列")
    words = (RIGHT_WORDS + ["User1", "PC-1", "1", "0"]) if access else ["紙", "木", "大", "中", "", " ", "〇", "○", "×", "x", "5", "1.50", "2026/9/1", "nan", "１", None, 5, 2.5, True]
    what = rng.choice(["open", "update", "update", "update", "insert", "insert", "delete", "delete"])
    if what == "open":
        return [what, {**at, "page": rng.choice([0, 0, 1, -1, 99]), "sort": rng.choice([*names, ""]), "dir": rng.choice(["asc", "desc", "x"])}]
    if what == "insert":
        values = {n: rng.choice(words) for n in names if rng.random() < .5 or n in (k.COL_MATERIAL, k.COL_SIZE, "権限")}
        for c in m.master.STATE_COLUMNS:
            if rng.random() < .85:
                values.pop(c, None)
        if rng.random() < .8:
            values[names[0]] = rng.choice([str(rng.randint(1, 20)), str(rng.randint(20, 99)), "A-9", "3.0", "", "１２", 7])
        if k.COL_PERMANENT in values and rng.random() < .8:
            values[k.COL_PERMANENT] = rng.choice(["〇", "×", ""])
        return [what, {**at, "values": values}]
    key = row.get(names[0])
    more = {"row_key": rng.choice([row["__行"]] * 9 + [str(row["__行"]), 99, "", None, "x"])}
    if rng.random() < .8:
        more["key"] = rng.choice([key, key, key, str(key), "違う"]) if key is not None else None
    if what == "delete":
        return [what, {**at, **more, **({"unsent": ["1", "2"]} if rng.random() < .2 else {})}]
    column = rng.choice(names)
    if rng.random() < .7:
        more["before"] = rng.choice([row.get(column)] * 9 + ["違う"])
    return [what, {**at, **more, "column": column, "value": rng.choice(words)}]


def kanban_master(rng, many):
    kanban_parts()
    with tool_modules("kanban"):
        m = SimpleNamespace(**{n.split(".")[-1]: importlib.import_module(f"kanban.{n}") for n in (
            "config", "access_control", "db.shared", "presenters.master", "table_refresh", "line_names")})
        me = m.access_control.Identity(*MASTER_ME)
        with mock.patch.object(m.access_control, "current_identity", lambda: me), mock.patch.object(m.shared.time, "sleep", lambda s: None):
            words = [[w, m.access_control.near_known(w), m.master._access_note({"権限": w}), m.line_names.hint(w), m.line_names.check(w)] for w in RIGHT_WORDS]
            sizes = [[name, m.table_refresh.sniff(path)] for name, path in _sniffed()]
            return {"words": words, "sniff": sizes, "scenes": [_master_scene(rng, m, 60 if many else 30) for _ in range(60 if many else 12)]}


SNIFFED = {"空.accdb": b"", "零.accdb": bytes(4096), "表.accdb": b"PK\x03\x04" + bytes(40), "古い.mdb": b"\xd0\xcf\x11\xe0" + bytes(40), "字.sqlite3": "名前だけ変えたファイル".encode() * 100,
           "a.db": b"SQLite format 3\x00", "j.mdb": b"\x00\x01\x00\x00Standard Jet DB\x00"}


def _sniffed():
    folder = WORK / "頭"
    folder.mkdir(parents=True, exist_ok=True)
    for name, raw in SNIFFED.items():
        (folder / name).write_bytes(raw)
        yield name, folder / name


def _master_scene(rng, m, length):
    with tempfile.TemporaryDirectory(dir=WORK) as folder:
        root = Path(folder).resolve()
        made = {"share.sqlite3": master_shared(rng, m.config), "rights.sqlite3": master_rights(rng, m.access_control, rng.randint(0, 6))}
        made["new.sqlite3"] = refresh_source(rng, m.config, made["share.sqlite3"])
        made["other.sqlite3"] = [["CREATE TABLE [アクセス権限] ([a])"], ["CREATE TABLE [ほか] ([a])"]]
        made["empty.sqlite3"] = []
        for name, statements in made.items():
            with contextlib.closing(sqlite3.connect(root / name)) as db:
                for sql, *values in statements:
                    db.execute(sql, values)
                db.execute("PRAGMA user_version = 1")
                db.commit()
        (root / "text.accdb").write_bytes(SNIFFED["字.sqlite3"])
        here = str(root)
        place = {"share": "share.sqlite3", "rights": "rights.sqlite3"}

        def db_of(access):
            path = place["rights" if access else "share"]
            path = str(root / path) if path else ""
            return m.access_control.AccessDb(path, busy_timeout_ms=100) if access else m.shared.SharedDb(path, busy_timeout_ms=100)

        def rows(access, table):
            with contextlib.closing(sqlite3.connect(root / ("rights.sqlite3" if access else "share.sqlite3"))) as db:
                db.row_factory = sqlite3.Row
                try:
                    return [dict(r) for r in db.execute(f"SELECT rowid AS [__行], * FROM [{table}]")]
                except sqlite3.Error:
                    return []

        def state_():
            out = {}
            for name in ("share.sqlite3", "rights.sqlite3"):
                with contextlib.closing(sqlite3.connect(root / name)) as db:
                    for (t,) in db.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").fetchall():
                        q = t.replace("]", "]]")
                        out[f"{name}/{t}"] = [list(map(enc, r)) for r in db.execute(f"SELECT * FROM [{q}]")]
            return out

        def show(v):
            if isinstance(v, str):
                v = re.sub(r"入れ替える前_\d{8}_\d{6}", "入れ替える前_<時刻>", v.replace(here, "<場所>").replace("\\", "/"))
                return re.sub(r"\d{4}/\d\d/\d\d \d\d:\d\d:\d\d(?=$)", "<更新>", v) if v.startswith("20") and len(v) == 19 and v[:10] == f"{datetime.now():%Y/%m/%d}" else v
            if isinstance(v, dict):
                return {k: show(x) for k, x in v.items()}
            return [show(x) for x in v] if isinstance(v, list) else v
        tables = ["看板_LVC", "看板_HVC", "看板_AIM", "看板_L1"]
        start = [["frame", {}], ["frame", {"access": True, "configured": False}], ["table", {"access": True}], ["frame", {"access": True}], *[["open", {"table": t}] for t in tables],
                 ["open", {"table": "アクセス権限", "access": True}], ["problem", {"path": rng.choice(["share.sqlite3", "other.sqlite3", "無い.sqlite3", "", "text.accdb"])}]]
        steps, last = [], state_()

        def play(step):
            nonlocal last
            try:
                answer = show(master_do(m, root, db_of, step))
            except Exception as exc:                                                                             # noqa: BLE001
                answer = {"crash": type(exc).__name__}
            now = state_()
            steps.append([*step, answer, {n: t for n, t in now.items() if last.get(n) != t}])
            last = now
        for step in start:
            play(step)
        for _ in range(length):
            play(master_pick(rng, m, rows, tables))
        for path in ("new.sqlite3", "", "無い.accdb", "share.sqlite3", "text.accdb", "other.sqlite3", "empty.sqlite3"):
            play(["plan", {"path": path}])
        for chosen in ([], ["無い"], ["看板履歴", "Form状態管理"], *[[t] for t in tables], [tables[0], "並べ", tables[0]], ["並べ"], tables):
            play(["refresh", {"path": "new.sqlite3", "tables": chosen}])
        play(["plan", {"path": "new.sqlite3"}])
        place["share"] = rng.choice(["無い.sqlite3", "other.sqlite3", "text.accdb", ""])
        for step in (["frame", {}], ["frame", {"configured": False}], ["open", {"table": "看板_LVC"}], ["insert", {"table": "看板_LVC", "values": {}}], ["plan", {"path": "new.sqlite3"}]):
            play(step)
        return {"made": {n: [[sql, *map(enc, v)] for sql, *v in st] for n, st in made.items()}, "share": place["share"], "moved": len(steps) - 5, "steps": steps}


# ==================================================================
# 看4 看板: 設定画面(設定ファイル・管理者パスワード・権限・モード・接続先・配布設定)
# ==================================================================
PANEL_ROUTES = {
    "state": ("GET", "/api/settings"), "shared_db_status": ("GET", "/api/shared-db-status"), "file_places": ("GET", "/api/file-places"), "history_db_status": ("GET", "/api/history-db-status"),
    "access_state": ("GET", "/api/access"), "admin_state": ("GET", "/api/admin/state"), "master_frame": ("GET", "/api/master"), "master_table": ("GET", "/api/master/table"),
    **{name: ("POST", f"/api/{path}") for name, path in {
        "set_mistake_minutes": "stats/mistake-minutes", "table_refresh_plan": "table-refresh/plan", "table_refresh_run": "table-refresh/run", "distribution_export": "distribution/export",
        "distribution_reapply": "distribution/reapply", "distribution_remove": "distribution/remove", "save_behavior": "behavior", "admin_unlock": "admin/unlock", "admin_lock_now": "admin/lock",
        "verify": "admin/verify", "change_password": "admin/password", "set_mode": "mode", "set_view_site": "view-site", "set_access_db_path": "access-db-path",
        "set_history_db_path": "history-db-path", "set_csv_dir": "csv-dir", "set_line": "line", "set_shared_db_path": "shared-db-path", "discard_failed": "sync/discard-failed",
        "retry_failed": "sync/retry-failed", "reimport": "reimport", "fs_list": "fs/list", "master_update": "master/update", "master_insert": "master/insert", "master_delete": "master/delete"}.items()}}
#: 試験用の合言葉。1つ目を「既定の値」とする
PANEL_WORDS = ["kitei-1", "atarashii-2", "betsu-3"]
PANEL_NAMES = {"settings", "config", "distribution", "fs_browse"}
MASKS = [(re.compile(r"[0-9a-f]{32}\$[0-9a-f]{64}"), "<撹拌>"), (re.compile(r"\[(Errno|WinError) \d+\][^\"]*?'.*?'"), "<失敗>"), (re.compile(r"入れ替える前_\d{8}_\d{6}"), "入れ替える前_<時刻>"),
         (re.compile(r"[A-Z][^()\"]*: line \d+ column \d+ \(char \d+\)"), "<形の誤り>")]


def panel_hash(word, salt="00112233445566778899aabbccddeeff"):
    return salt + "$" + hashlib.pbkdf2_hmac("sha256", word.encode(), bytes.fromhex(salt), 200_000).hex()


def panel_mask(text):
    for pattern, to in MASKS:
        text = pattern.sub(to, text)
    return text


def panel_plain(text, root):
    """JSON でない字の中の場所を伏せる。"""
    return panel_mask(text.replace(str(root), PLACE).replace(PLACE + "\\", PLACE + "/"))


def panel_json(value, root):
    return json.loads(panel_mask(desk_steady(value, root)))


def panel_file(path, root):
    """設定ファイル1つ。JSON なら中身と、書き方(字下げ2)が同じか。"""
    if not path.exists():
        return None
    if path.is_dir():
        return "フォルダ"
    text = path.read_bytes().decode("utf-8", "replace").replace("\r\n", "\n")
    try:
        data = json.loads(text.lstrip("\ufeff"))
    except ValueError:
        return {"text": panel_plain(text, root)}
    return {"json": panel_json(data, root), "indent": text == json.dumps(data, ensure_ascii=False, indent=2)}


def panel_bundle(rng, root, whole):
    """置いてある配布設定(まとめたものは `tools` の中)。"""
    at = str(root)
    pick = {"shared_db_path": [f"{at}/看板マスタ.sqlite3", f"{at}/看板マスタ2.sqlite3", "", None], "access_db_path": [f"{at}/梱包資材マスタ.sqlite3", ""], "history_db_path": [f"{at}/看板履歴.sqlite3", ""],
            "import_interval_sec": [45, "45", "x", True, 30], "export_interval_sec": [90, 0, 60.0], "auto_print": [True, "する", "false", "?"], "mistake_minutes": [7, 5],
            "admin_password_hash": [panel_hash(PANEL_WORDS[2])], "line": ["HVC", "LS", ""], "csv_dir": [f"{at}/出力", ""], "log_dir": [f"{at}/記録"], "知らない": [1]}
    settings = {key: rng.choice(of) for key, of in pick.items() if rng.random() < .55}
    entry = {"format": rng.choice([1] * 9 + [2, "1"]), "created_at": rng.choice(["2026/07/01 08:00:00", "2026-07-10T08:00", "2026/07/20 08:00:00", "", "x"]), "created_on": rng.choice(["PC-9", ""]), "settings": settings}
    return {"tools": rng.choice([{"kanban": entry}] * 9 + [{}, [], None])} if whole else entry


def panel_write(rng, pc, root):
    """ファイルを1つ、外から書き換える。`[名前, 中身]`。中身が `null` なら消す・`{"dir": true}` ならフォルダにする(読めない)。"""
    at, name = str(root), pc.name
    conf = f"{name}/config.json"
    dice = rng.random()
    full = {**pc.m.config.Config().to_dict(), "shared_db_path": f"{at}/看板マスタ.sqlite3", "line": rng.choice(["LVC", "", "HVC"])}
    if dice < .5:
        now = pc.conf.read_text(encoding="utf-8") if pc.conf.is_file() else "{}"
        try:
            now = json.loads(now)
        except ValueError:
            now = {}
        now = now if isinstance(now, dict) else {}
        odd = {"import_interval_sec": rng.choice(["60", 60.0, "x", True, -1, None, " 15 "]), "auto_print": rng.choice(["false", "する", 1, 0, "x", None]), "line": rng.choice([5, "", "  ", ["a"], "L1"]),
               "mistake_minutes": rng.choice([3, "4.0", 2.5]), "知らない": "x", "_付記": {"a": [1]}, "csv_dir": rng.choice([f"{at}/出力", "", f"{at}/無い"]), "max_retry": 0, "busy_timeout_ms": 200}
        return [conf, rng.choice([{"json": {**now, **{k: v for k, v in odd.items() if rng.random() < .4}}}, {"bom": True, "json": now}, {"json": full}, {"text": "{"}, {"text": "[]"}, {"dir": True}, None])]
    if dice < .6:
        return [f"{name}/古い/config.json", rng.choice([{"json": {"line": "HVC", "csv_dir": f"{at}/出力", "mistake_minutes": "8", "log_dir": "", "mode": "view"}}, {"text": "{"}, None])]
    if dice < .8:
        return ["配布設定/設定.json", rng.choice([{"json": panel_bundle(rng, root, False)}] * 5 + [{"text": "{"}, {"text": "[]"}, None])]
    if dice < .87:
        return ["配布設定/config.json", {"json": {**panel_bundle(rng, root, False)["settings"], "_保存日時": "2026/07/02 08:00:00", "_保存した端末": "PC-8"}}]
    return ["一式/日報複合ツール.json", rng.choice([{"json": panel_bundle(rng, root, True)}] * 6 + [{"text": "{"}, {"json": {"tools": {"kanban": 5}}}, None])]


def panel_put(root, name, what):
    path = root / name
    if path.is_dir():
        path.rmdir()
    if what is None:
        path.unlink(missing_ok=True)
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    if what.get("dir"):
        path.unlink(missing_ok=True)
        path.mkdir()
        return
    text = what["text"] if "text" in what else json.dumps(what["json"], ensure_ascii=False, indent=2)
    path.write_bytes((("\ufeff" if what.get("bom") else "") + text).encode("utf-8"))


def panel_press(rng, pc, root, seen):
    """設定画面の要求を1つ決める。"""
    k, at = pc.m.config, str(root)
    shared = [f"{at}/看板マスタ.sqlite3", f"{at}/看板マスタ2.sqlite3"]
    bad = [f"{at}/無い.sqlite3", at, f"{at}/字.sqlite3", "", "  "]
    rights = f"{at}/梱包資材マスタ.sqlite3"
    route = rng.choice(["state"] * 6 + ["access_state"] * 5 + ["set_view_site"] * 6 + ["set_mode"] * 4 + ["set_line"] * 4 + ["change_password"] * 4 + ["distribution_export"] * 5 + ["distribution_reapply"] * 5
                       + ["save_behavior"] * 3 + ["set_mistake_minutes"] * 2 + ["set_shared_db_path"] * 4 + ["set_access_db_path"] * 3 + ["set_history_db_path"] * 3 + ["set_csv_dir"] * 3 + ["admin_unlock"] * 3
                       + ["admin_lock_now"] * 2 + ["master_update"] * 4 + ["master_insert"] * 4 + ["master_delete"] * 4 + ["discard_failed"] * 2 + ["table_refresh_run"] * 2 + list(PANEL_ROUTES))
    lines = ["LVC", "HVC", "LS", "NS1", "コイル", "", "無い", None, 5, " AIM "]
    args, body = {}, {}
    if PANEL_ROUTES[route][0] == "POST":
        body["password"] = rng.choice([seen["word"]] * 12 + PANEL_WORDS + [None, 5])
        if rng.random() < .35:
            del body["password"]
    if route == "set_mistake_minutes":
        body["minutes"] = rng.choice([3, "10", " 0 ", "x", -1, 1441, None, "５", 2.5])
    elif route == "save_behavior":
        body["values"] = rng.choice([{"import_interval_sec": rng.choice([30, "45", "", "x", 90000]), "export_interval_sec": rng.choice([60, " 90 ", 0, None]), "auto_print": rng.choice([True, False, "x", 0])}] * 8 + [None, {}])
    elif route in ("table_refresh_plan", "table_refresh_run"):
        body["path"] = rng.choice([f"{at}/新しい.sqlite3"] * 5 + [*bad, shared[0]])
        if route.endswith("run"):
            body["tables"] = rng.choice([["看板_LVC"], ["看板_LVC", "看板_HVC"], ["無い"], [], None, "x"])
            if rng.random() < .3:
                body["plan"] = {"source": rng.choice([body["path"], "違う"])}
    elif route == "distribution_export":
        keys = [key for key, _label, _on in pc.m.distribution.ITEMS]
        body["items"] = rng.choice([[key for key in keys if key == "admin_password_hash" or rng.random() < .6]] * 6 + [[], None, ["知らない"], ["log_dir"], [5]])
    elif route == "change_password":
        new = rng.choice(PANEL_WORDS + ["", " "])
        body.update(current_password=rng.choice([seen["word"]] * 6 + [PANEL_WORDS[1], ""]), new_password=new, new_password_confirm=rng.choice([new] * 7 + ["違う"]))
    elif route == "set_mode":
        body["mode"] = rng.choice(["site", "warehouse", "view", "view", "x", None, " site "])
    elif route == "set_view_site":
        body.update(rng.choice([{"line": rng.choice(lines)}] * 5 + [{"on": rng.choice([True, False, "1", "TRUE", "x", None])}] * 2))
    elif route == "set_line":
        body["line"] = rng.choice(lines)
    elif route == "set_shared_db_path":
        body["path"] = rng.choice(shared * 4 + [f"{at}/看板マスタ.SQLITE3", rights, *bad])
    elif route == "set_access_db_path":
        body["path"] = rng.choice([rights] * 4 + ["", shared[0], f"{at}/空.sqlite3", *bad])
    elif route == "set_history_db_path":
        body["path"] = rng.choice([f"{at}/看板履歴.sqlite3", f"{at}/看板履歴2.sqlite3", "", shared[0], rights, f"{at}/無い/x.sqlite3", at])
    elif route == "set_csv_dir":
        body["path"] = rng.choice([f"{at}/出力", "", f"{at}/無い", f"{at}/字.sqlite3"])
    elif route == "fs_list":
        body["path"] = rng.choice([at, f"{at}/配布設定", f"{at}/並び", f"{at}/並び/", shared[0], "", f"{at}/無い", None, f" {at}/並び "])
    elif route.startswith("master_"):
        access = rng.random() < .35
        table = "アクセス権限" if access else rng.choice(["看板_LVC"] * 3 + ["看板_HVC", "無い表", ""])
        body.update(table=table, **({"db": "access"} if access else {}))
        rows = panel_rows(root / ("梱包資材マスタ.sqlite3" if access else "看板マスタ.sqlite3"), table)
        row = rng.choice(rows) if rows else {"__行": 1}
        if route == "master_table":
            args, body = {**body, "page": rng.choice(["0", "1", "x", ""]), "sort": rng.choice(["", "管理番号"]), "dir": rng.choice(["asc", "desc"])}, {}
        elif route == "master_frame":
            body = {}
        elif route == "master_insert":
            body["values"] = rng.choice([{"ログインID": rng.choice(["User1", ""]), "PC名": rng.choice([pc.name, ""]), "権限": rng.choice(RIGHT_WORDS), "有効": "1"} if access
                                         else {"管理番号": str(rng.randint(1, 30)), "資材": rng.choice(["紙", ""]), "サイズ": "大"}] * 8 + [None, []])
        else:
            body["row_key"] = rng.choice([row["__行"]] * 9 + [99, None])
            if rng.random() < .6:
                body["key"] = row.get("管理番号")
            if route == "master_update":
                column = rng.choice(["権限", "権限", "有効", "備考"] if access else ["資材", "サイズ", "常設品", ""])
                body.update(column=column, value=rng.choice(RIGHT_WORDS if column == "権限" else ["1", "0", "紙", "木", "", None]))
    if PANEL_ROUTES[route][0] == "GET":
        body = None
    elif rng.random() < .02:
        body = rng.choice([[], {}, None])
    return route, args, body


def panel_rows(path, table):
    if not path.is_file() or not table:
        return []
    with contextlib.closing(sqlite3.connect(path)) as db:
        db.row_factory = sqlite3.Row
        try:
            return [dict(r) for r in db.execute(f"SELECT rowid AS [__行], * FROM [{table}]")]
        except sqlite3.Error:
            return []


def panel_hush(got):
    """版・時計・大きさで変わる値を、形だけにする。"""
    if not isinstance(got, dict):
        return got
    got = dict(got)
    for key in ("admin_unlock_remaining_sec", "shared_db_size", "started_at", "written_at"):
        if key in got:
            got[key] = bool(got[key])
    if "shared_db_copies" in got:                           # 写した回数は、目安
        got["shared_db_copies"] = None
    if "roots" in got:                                      # この PC のドライブ・ホーム
        got["roots"] = bool(got["roots"])
    (got.get("error") or {}).pop("ref", None)
    if isinstance(got.get("plan"), dict):
        got["plan"] = {**got["plan"], "source_facts": None, "dest_facts": None}
    return got


def panel_scene(rng, m, root, length):
    clock, shared, other, past = m.clock, root / "看板マスタ.sqlite3", root / "看板マスタ2.sqlite3", root / "看板履歴.sqlite3"
    rights, fresh = root / "梱包資材マスタ.sqlite3", root / "新しい.sqlite3"
    made = {shared.name: desk_shared(rng, m.config), other.name: desk_shared(rng, m.config), rights.name: master_rights(rng, m.access_control, rng.randint(1, 7)), fresh.name: desk_shared(rng, m.config), "空.sqlite3": [["CREATE TABLE [ほか] ([a])"]]}
    made[fresh.name] = [st for st in made[fresh.name] if "看板_" in st[0]]
    for name, statements in made.items():
        make_db(root / name, statements)
    (root / "字.sqlite3").write_bytes("名前だけ変えたファイル".encode() * 100)
    for name in ("並び/b", "並び/A", "並び/深い/所"):
        (root / name).mkdir(parents=True)
    for name in ("並び/x.sqlite3", "並び/Y.DB", "並び/z.txt", "並び/古い.accdb"):
        (root / name).write_bytes(b"1")
    (root / "出力").mkdir()
    name, steps = "PC-1", []
    mode, line, view = rng.choice([("site", "LVC", False), ("site", "", False), ("warehouse", "", False), ("view", "", False), ("view", "", False), ("view", "LVC", True)])
    env = {"KANBAN_CONFIG": root / name / "config.json", "KANBAN_LOCAL_DIR": root / name / "手元", "KANBAN_SETTINGS_DIR": root / name / "古い", "KANBAN_DISTRIBUTION_DIR": root / "配布設定", "ALLTOOLS_DISTRIBUTION_DIR": root / "一式",
           "KANBAN_LOGIN_ID": "User1", "KANBAN_PC_NAME": "PC-1"}
    sqls = [f"SELECT * FROM {t} ORDER BY rowid" for t in DESK_TABLES]
    sha = lambda text: text if os.environ.get("GOLDEN_FULL") else hashlib.sha256(text.encode("utf-8")).hexdigest()[:16]    # noqa: E731
    seen = {"word": PANEL_WORDS[0]}
    with mock.patch.dict(os.environ, {key: str(v) for key, v in env.items()}):
        m.admin_lock.reset()
        more = {"access_db_path": rng.choice([str(rights), "", str(rights)]), "line": line, "host_name": name}
        pc = DeskPc(m, root, name, mode, line, view, shared, False, more)
        pc.app.config["CONFIG_PATH"] = ""
        first = json.loads(desk_steady(json.loads(pc.conf.read_text(encoding="utf-8")), root))
        grant = pc.app.config["ACCESS_GRANT"]
        facts = {**panel_json(panel_facts(m, pc.app.config), root), "started_at": 1.5, "admin_hash": m.config.DEFAULT_ADMIN_PASSWORD_HASH}
        rights_at = panel_json(grant.path, root)
        given = {"path": f"{PLACE}/{name}/kanban.sqlite3", "host": name, "pc": f"{name}-本体", "mode": mode, "line": line, "view_site": view, "shared": f"{PLACE}/{shared.name}", "history": f"{PLACE}/{past.name}",
                 "busy_ms": 200, "max_retry": 0, "import_every": 30, "export_every": 60, "still": True}
        said_so = [["store", {"name": "set_meta", "args": ["device_view_site", "1"]}]] if view else []
        opening = [["open", given], *said_so, ["facts", facts],
                   *([["panel", {"do": "table", "path": rights_at, "access": True}]] if mode != "view" or view else []), ["begin", {"import_now": True}], ["presence", {"name": m.presence.registered_line(mode, line, view)}]]

        def record(ask, got, logs):
            logs = [[n, lv, t.partition("\n")[0]] for n, lv, t in logs if n in PANEL_LOGS and lv != "DEBUG" and not t.startswith("起動時の取り込み: ")]
            local = dump_db(pc.db, sqls)
            for row in local[0]:
                if row[0] == "last_import_problem":
                    row[1] = panel_plain(row[1], root)[:60]
            files = {n: panel_file(root / n, root) for n in [f"{name}/config.json", "配布設定/設定.json", "配布設定/はじめに読む.txt", "配布設定/config.json"]}
            kept = sorted({re.sub(r"\d{14}", "<時刻>", p.name) for p in pc.home.iterdir() if p.name.startswith("config.json.")})   # 同じ秒のものは重なる
            full = lambda v: panel_mask(desk_steady(v, root))                                                     # noqa: E731
            steps.append([f"{clock.at:%Y-%m-%dT%H:%M:%S}", ask, got, panel_json(logs, root), [pc.app.config["LINE"] or "", bool(pc.app.config["VIEW_SITE"])], files, kept, sha(full(local)),
                          sha(full([desk_tables(p) for p in (shared, other, past, rights, root / "看板履歴2.sqlite3")]))])

        record(["opening", opening], None, [])
        hidden = None
        for _ in range(length):
            clock.at += timedelta(seconds=rng.choice([1, 5, 60]))
            dice = rng.random()
            with pc.on(), heard_kanban() as logs:
                if dice < .8:
                    route, args, body = panel_press(rng, pc, root, seen)
                    steady = panel_json({"route": route, "args": args, "body": body}, root) if body is None or "plan" not in body else json.loads(desk_steady({"route": route, "args": args, "body": body}, root))
                    status, got = pc.call(*PANEL_ROUTES[route], args, body)
                    got = {"err": 500} if status == 500 and (got.get("error") or {}).get("code") not in ("failed", "verify_failed", "not_writable") else {"status": status, "body": panel_json(panel_hush(got), root)}
                    if route == "fs_list" and got["body"].get("parent") and not got["body"]["parent"].startswith(PLACE):
                        got["body"]["parent"] = "<上>"
                    if route == "change_password" and got.get("status") == 200:
                        seen["word"] = body["new_password"]
                    ask = ["settings", {**steady, "at": " ".join(PANEL_ROUTES[route])}]
                elif dice < .88:
                    what = panel_write(rng, pc, root)
                    panel_put(root, *what)
                    ask, got = ["write", json.loads(desk_steady(what, root))], None
                elif dice < .93:
                    route, args, body = desk_press(rng, pc, m.config)
                    if route == "page":
                        continue
                    pc.call(*ROUTES[route], args, body)
                    ask, got = ["board", {"route": route, "args": args, "body": body}], None
                elif dice < .96:
                    pc.kept["exporter"].run_once()
                    ask, got = ["send", {}], None
                else:
                    if hidden:
                        hidden.rename(shared)
                        hidden = None
                    else:
                        hidden = shared.rename(root / "よけた")
                    ask, got = ["hide", bool(hidden)], None
            record(ask, got, logs)
    return {"made": {n: [[st[0], *map(enc, st[1:])] for st in x] for n, x in made.items()}, "first": first, "steps": steps}


PANEL_LOGS = {"kanban.app.routes.settings", "kanban.config", "kanban.distribution", "kanban", "kanban.fs_browse", "kanban.launcher", "kanban.app"}


def panel_facts(m, conf) -> dict:
    """設定画面の答えに要る、この PC の事情(置き場所・版・名前・既定の値)。``conf`` は ``app.config``。"""
    import socket

    access_control, app_config, config, distribution = m.access_control, m.app_config, m.config, m.distribution
    me, whole = access_control.current_identity(), distribution.integrated_path()
    return {
        "config": str(conf.get("CONFIG_PATH") or ""), "settings": str(config.settings_path()),
        "legacy": str(config.legacy_app_settings_path()), "builtin": config.Config().to_dict(),
        "shared": config.Config().resolved_shared_db_path(),
        "admin_env": os.environ.get(config.ADMIN_PASSWORD_ENV, ""), "admin_hash": config.DEFAULT_ADMIN_PASSWORD_HASH,
        "dist": str(distribution.directory()), "dist_whole": str(whole) if whole else None,
        "local": str(app_config.local_root()), "login": me.login_id, "pc": me.pc_name, "host": socket.gethostname(),
        "started_at": conf.get("STARTED_AT", 0),
        "app": {
            "app_id": app_config.app_id(), "version": app_config.version(), "version_label": app_config.version_label(),
            "version_problem": app_config.version_problem(), "path": str(app_config.CONFIG_PATH),
            "error": app_config.load_error(), "level": app_config.monitor_level(),
            "ports": {mode: app_config.port(mode) for mode in config.ALL_MODES},
        },
    }


def kanban_panel(rng, many):
    with kanban_stage(extra=("admin_lock", "access_control", "distribution", "app_config")) as m, mock.patch.object(m.distribution, "datetime", m.Clock), mock.patch.object(m.access_control, "datetime", m.Clock), \
            mock.patch.object(m.distribution.socket, "gethostname", lambda: "この端末"), mock.patch.object(m.app_config, "version", lambda: "9.9.9"), mock.patch.object(m.app_config, "CONFIG_PATH", Path("アプリ設定")), \
            mock.patch.object(m.config, "DEFAULT_ADMIN_PASSWORD_HASH", panel_hash(PANEL_WORDS[0])), mock.patch.object(m.config.time, "sleep", lambda s: None):
        out = []
        for _ in range(100 if many else 8):
            m.count = itertools.count(1)
            m.clock.at = datetime(2026, 7, 14, 9, 5, 3)
            salts = itertools.count(1)
            with tempfile.TemporaryDirectory(dir=WORK) as folder, mock.patch.object(m.config.os, "urandom", lambda n, salts=salts: next(salts).to_bytes(n, "big")):
                out.append(panel_scene(rng, m, Path(folder).resolve(), 90 if many else 45))
        inside = str(m.config.Config().resolved_shared_db_path())
        inside = json.dumps(inside[:inside.index("AIM")], ensure_ascii=False)[1:-1]
        out = json.loads(json.dumps(out, ensure_ascii=False).replace(inside, r"\\\\共有\\部署\\"))          # 社内の共有の場所は、見本に写さない
        return {"scenes": out}


# ==================================================================
# 日2 日報: 月ごとの書き出し
# ==================================================================
MONTH_TABLES = ("daily_header", "packing_report", "packing_report_detail", "packing_stop_detail", "month_rollover")
MONTH_LINES = ["HVC", "機側", "中板", "A/B:1", "[x].y"]
STOPS = {"1": "朝礼", "タ": "段取り, 替え", "a": 'つり "上げ"', "99": "その他", "0": "休憩", "?": ""}


def nippou_parts():
    names = ("db.connection", "db.models", "db.repository", "db.schema", "services.month_rollover", "services.second_output", "services.summary",
             "services.flash_report", "services.agg_exclude", "config", "work_context", "access_bridge.sqlite_backend", "access_bridge.pusher")
    return SimpleNamespace(**{n.split(".")[-1]: importlib.import_module(f"nippou.{n}") for n in names})


def day_text(rng, day) -> str:
    return f"{day.year}年{day.month:02d}月{day.day:02d}日" if rng.random() < 0.06 else f"{day.year}年{day.month}月{day.day}日"


def nippou_page(rng, m, key):
    """1ページの見出しと明細。数・時刻・停止は、空・端・小数を混ぜる。"""
    def num(choices):
        return rng.choice(["", "0", *choices])
    words = ["", "有", "無", "紙, 白", 'x"y', "あ\nい", "1.5t"]
    head = m.models.HeaderRecord(*key, worker=rng.choice(["", "人1", "人1,人2"]), day_shift=rng.choice(["", "有", "無"]), reason=rng.choice(words))
    rows = []
    for n in sorted(rng.sample(range(1, 13), rng.randint(0, 5))):
        d = m.models.DetailRecord(*key, row_no=n, lot=rng.choice(["", "A1", "A2", f"L{n}", "0012"]), zai=rng.choice(words), siz=rng.choice(words), ken=num(["10", "3.5"]),
                                  kz=rng.choice(["", "0", "7", "23"]), kh=rng.choice(["", "0", "5", "59"]), sz=rng.choice(["", "8", "24"]), sh=rng.choice(["", "30"]), hit=num(["2", "1.5"]),
                                  ai=rng.choice(["", "有", "無"]), mai=num(["50", "0.25"]), tut=num(["4"]), vc=rng.choice(words), et=rng.choice(words), con=num(["120", "33", "1e3"]),
                                  wei=num(["1000", "1234.567", "0.1"]), tim=num(["60", "7.5", "480"]), uni=num(["0.505", "12.3456789"]), others1=rng.choice(words), others2=rng.choice(words),
                                  others3=rng.choice(words), others4=rng.choice(words), others5=rng.choice(words), others6=rng.choice(words), keisu=num(["1", "0.5"]), hiki_no=rng.choice(words),
                                  break_range=rng.choice(["", "11:30〜12:30"]))
        for code, minutes in (("s", "th"), ("ss", "ths"), ("sth", "tht"), ("s4", "th4"), ("s5", "th5")):
            if rng.random() < 0.3:
                setattr(d, code, rng.choice(list(STOPS)))
                setattr(d, minutes, num(["10", "15", "7.5", "100"]))
        rows.append(d)
    return head, rows


def table_rows(conn, names):
    out = {}
    for name in names:
        cur = conn.execute(f"SELECT * FROM {name} ORDER BY rowid")
        out[name] = [[c[0] for c in cur.description], [[enc(v) for v in row] for row in cur.fetchall()]]
    return out


def month_edit(rng, m, conn, keys):
    """手元の様子を変える(送った・直した・日付の書き方が違う・テストの直にした)。"""
    out = []
    for _ in range(rng.randint(0, 3)):
        key = rng.choice(keys)
        where = "WHERE report_date=? AND line=? AND shift=? AND page=?"
        out.append(rng.choice([
            ["UPDATE daily_header SET dirty=0"], ["UPDATE daily_header SET dirty=0"], ["UPDATE daily_header SET dirty=0 WHERE line=?", key[1]],
            [f"UPDATE daily_header SET dirty=1 {where}", *key], [f"UPDATE daily_header SET content_hash=? {where}", f"変{rng.randint(0, 9)}", *key],
            [f"UPDATE daily_header SET test_mark=1 {where}", *key], ["DELETE FROM month_rollover WHERE month=?", rng.randint(6, 9)],
            ["INSERT OR REPLACE INTO month_rollover VALUES (?,?,?,?)", 2026, rng.randint(6, 9), "前", ""],
        ]))
    for st in out:
        conn.execute(st[0], st[1:])
    conn.commit()
    return [[enc(v) for v in st] for st in out]


def month_shared(rng, m, keys, root):
    """共有の日報データ(見出しの表だけ)。無い・空・壊れている・頁の列の名前が違う も。"""
    kind = rng.choice(["無い", "無い", "空", "壊れ", "accdb", "フォルダ無し", *["ある"] * 8])
    path = root / ("深い/無い" if kind == "フォルダ無し" else "共有") / ("日報データ.accdb" if kind == "accdb" else "日報データ.sqlite3")
    made = []
    if kind == "ある":
        for line in MONTH_LINES:
            if rng.random() < 0.25:
                continue
            table, page = m.pusher.header_table_name(line), rng.choice([["頁"], ["ページ"], ["頁", "ページ"]])
            made.append([f'CREATE TABLE "{table}" ("報告日" TEXT, "直", {", ".join(chr(34) + p + chr(34) for p in page)})'])
            there = [k for k in keys if k[1] == line and rng.random() < 0.9]
            if rng.random() < 0.4:
                there += [(f"2026年{rng.randint(6, 9)}月{rng.randint(1, 28)}日", line, rng.choice(["1直", "3直", None]), rng.choice([1, 9, "2", "x", None, 3.0])) for _ in range(2)]
            for k in there:
                pages = [k[3]] if len(page) == 1 else rng.choice([[k[3], None], [None, k[3]]])
                made.append([f'INSERT INTO "{table}" VALUES ({",".join("?" * (2 + len(page)))})', k[0], k[2], *pages])
    return {"kind": kind, "path": path, "made": [[enc(v) for v in st] for st in made]}


def month_put(there, root):
    path = there["path"]
    for old in (root / "共有").glob("日報データ*"):
        old.unlink()
    if there["kind"] == "フォルダ無し" or there["kind"] == "無い":
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    if there["kind"] in ("空", "壊れ", "accdb"):
        path.write_bytes(b"" if there["kind"] == "空" else b"x" * 200)
        return
    conn = sqlite3.connect(path)
    for st in there["made"]:
        conn.execute(st[0], [v if not isinstance(v, dict) else float(v["f"]) for v in st[1:]])
    conn.commit()
    conn.close()


def month_told(result, extra, settled, root):
    """exe の答えと同じ形。書けなかったわけは OS で言い方が変わるので、あったかどうかだけ。"""
    other = None if extra is None else {"copies": [{**c.as_dict(), "error": bool(c.error)} for c in extra.copies], "held": extra.held, "ok": extra.ok}
    return no_place({"result": result.as_dict(), "second": other, "settled": settled}, root)


def month_step(rng, m, repo, root, keys):
    mr, so = m.month_rollover, m.second_output
    edit = month_edit(rng, m, repo.conn, keys)
    there = month_shared(rng, m, keys, root)
    month_put(there, root)
    today = date(2026, rng.randint(7, 10), rng.randint(1, 28))
    base = root / rng.choice(["月", "月", "月", "ファイル"])
    extras = [root / n for n in rng.sample(["二", "三", "ファイル"], rng.choice([0, 1, 1, 2]))]
    given = {"own": rng.choice(["", "HVC", "HVC", "機側"]), "shared": str(there["path"]), "placed": rng.random() < 0.6, "table": m.config.SETTINGS.access_header_table_template,
             "base": str(base), "extras": [str(p) for p in extras], "hold": rng.random() < 0.5}
    if rng.random() < 0.3:
        given["month"] = [2026, rng.randint(5, 9)]
    now = datetime(today.year, today.month, today.day, 9, 5, rng.randint(0, 59))
    conf = type(m.config.SETTINGS)
    with (mock.patch.object(conf, "access_db_path", property(lambda _s: there["path"])), mock.patch.object(mr, "_shared_place_set", lambda: given["placed"]),
          mock.patch.object(m.work_context, "terminal_line_decided", lambda: bool(given["own"])), mock.patch.object(m.work_context, "stored_terminal_line", lambda: given["own"]),
          mock.patch.object(so, "extra_dirs", lambda: extras), mock.patch.object(m.repository, "_now_iso", lambda: now.isoformat(timespec="seconds")), heard() as logs):
        found = mr.check(repo, today)
        target = mr.RollDecision(True, *given["month"], reason=f'{given["month"][0]}年{given["month"][1]}月を指定') if "month" in given else found
        ready = []
        if target.due:
            with heard() as _hidden:
                records = repo.month_headers(target.year, target.month)
                off = {}
                lines = sorted({h.line for h, _ in records})
                skip = mr._partial_lines(records, target.year, target.month, lines, unverified=off)
                ready = [ln for ln in lines if ln not in skip and ln not in off]
            logs.clear()
        try:
            if target.due and given["hold"] and repo.month_has_pending(target.year, target.month):
                mr.log.info("月替わり: %s に未送信の直があるので、書き出しを見送ります", target.label)
                told = month_told(mr.RolloverResult(target, held=True), None, False, root)
            else:
                result = mr.run(repo, base, decision=target)
                extra = so.after_rollover(repo, result)
                told = month_told(result, extra, mr.settle(repo, result, extra.ok) if target.due else False, root)
        except OSError:
            told = {"failed": True}
    said_ = [[a, b, no_place(t if "書けませんでした: " not in t else t.split("書けませんでした: ")[0], root)] for a, b, t in logs]
    files = month_files(root)
    return {"edit": edit, "there": {**there, "path": no_place(there["path"], root)}, "now": now.isoformat(), "given": no_place(given, root), "check": found.as_dict(), "ready": ready, "told": told,
            "said": said_, "files": files, "rolled": [list(r) for r in repo.conn.execute("SELECT * FROM month_rollover ORDER BY year, month")]}


def schema_of(m, names):
    """手元DB の表を作る文(説明は落とす)。"""
    conn = m.connection.connect(fresh("schema") / "手元.db")
    try:
        found = dict(conn.execute("SELECT name, sql FROM sqlite_master WHERE type='table'").fetchall())
    finally:
        conn.close()
    return [re.sub(r"\s+", " ", re.sub(r"--[^\n]*", "", found[n])) for n in names]


def nippou_month(rng, many):
    m = nippou_parts()
    scenes = []
    labels = m.summary.StopLabels(STOPS)
    with mock.patch.object(m.summary, "stop_labels", lambda: labels), mock.patch.object(m.flash_report, "write_quietly", lambda *a, **k: None), mock.patch.object(m.agg_exclude, "keep", lambda pages, where="": pages):
        for _ in range(120 if many else 7):
            root = fresh("month")
            (root / "ファイル").write_text("x")
            repo = m.repository.NippouRepository(m.connection.connect(root / "手元.db"))
            keys = []
            for _ in range(rng.choice([0, 3, 12, 30, 60]) if many else rng.choice([0, 6, 12, 18])):
                day = date(2026, rng.choice([6, 7, 7, 8, 8, 9]), rng.choice([1, 2, 28, 30, 30]))
                key = (day_text(rng, day) if rng.random() > 0.01 else "いつか", rng.choice(MONTH_LINES), rng.choice(["1直", "2直", "3直", "日勤", "4直"]), rng.randint(1, 3))
                repo.save(*nippou_page(rng, m, key), test=rng.random() < 0.05)
                keys.append(key)
            m.summary.rebuild(repo, date(2026, 1, 1), date(2026, 12, 31))
            # 保存した時刻と PC の名前は、動かした PC で変わる(月の書き出しは見ない)
            for table, columns in (("daily_header", ("saved_at", "saved_pc")), *((name, ("created_at", "updated_at")) for name in MONTH_TABLES[1:4])):
                for name in columns:
                    repo.conn.execute(f"UPDATE {table} SET {name}=?", ["PC-1" if name == "saved_pc" else "2026-12-01T00:00:00"])
            repo.conn.commit()
            start = table_rows(repo.conn, MONTH_TABLES)
            steps = [month_step(rng, m, repo, root, keys or [("2026年7月1日", "HVC", "1直", 1)]) for _ in range(rng.randint(2, 6))]
            scenes.append({"start": start, "steps": steps})
            repo.conn.close()
    return {"schema": schema_of(m, MONTH_TABLES), "scenes": scenes}


# ==================================================================
# 日3 見るだけの画面(集計・グラフ・内訳番号99)
# ==================================================================
VIEW_TABLES = ("daily_header", "daily_detail", "packing_report", "packing_report_detail", "packing_stop_detail")
VIEW_LINES = ["HVC", "機側", "中板"]
VIEW_PICKS = ["HVC", "HVC", "HVC", "HVC", "機側", "機側", "中板"]
VIEW_NOW = datetime(2026, 8, 20, 9, 5, 0)


def view_date(rng) -> date:
    return date(2026, *rng.choice([(7, 30), (7, 31), (8, 1), (8, 1), (8, 2), (8, 2), (8, 3), (8, 3), (8, 4), (8, 31)]))


def view_asks(rng, mode, target):
    """画面1つずつの頼みごと。`today` は「本日」の日報の日付。"""
    line = rng.choice(VIEW_PICKS)
    start = date(2026, *rng.choice([(8, 1), (8, 1), (8, 1), (8, 2), (7, 31), (7, 1), (8, 5)]))
    end = max(start, date(2026, *rng.choice([(8, 31), (8, 31), (8, 10), (8, 3), (8, 2), (7, 31)])))
    today = view_date(rng)
    return {"line": line, "start": start.isoformat(), "end": end.isoformat(), "report_date": f"{today.year}年{today.month}月{today.day}日" if rng.random() < 0.95 else "",
            "mode": mode, "target": target}


def view_answers(m, reading, copied, ask):
    """同じ頼みごとへの Python の答え。"""
    line, start, end, target = ask["line"], date.fromisoformat(ask["start"]), date.fromisoformat(ask["end"]), ask["target"]
    span = {"line": line, "start": start, "end": end}
    with reading(line) as one:
        out = {"agg": m.agg_admin.build(one, **span).as_dict()}
    with reading(line) as one, mock.patch.object(m.graph, "_target_of", lambda _line: target), mock.patch.object(m.graph, "get_repo", lambda: None if copied else one):
        out["dashboard"] = m.graph._dashboard(start, end, ask["report_date"], line, with_target=True, mode=ask["mode"], repo=one).as_dict()
        out["history"] = m.graph._history(start, end, line, repo=one)
    with reading(line) as one, mock.patch.object(m.graph, "get_repo", lambda: one):
        out["today"] = m.graph._today_shifts(ask["report_date"], line)
    read, unread = [], []
    for name in [*VIEW_LINES, "無い"]:
        if name == "無い":
            unread.append("無い の控えがありません: どこか")
            continue
        with reading(name) as one:
            read.append(m.code99.read_line(one, name, end))
    out["code99"] = m.code99.build(read, line=line, start=None if ask["mode"] == "day" else start, end=end, today=VIEW_NOW.date(), unread=unread).as_dict()
    return out


def nippou_view(rng, many):
    m = nippou_parts()
    for name in ("presenters.agg_admin", "presenters.dashboard", "presenters.code99", "services.line_view", "services.local_backup"):
        setattr(m, name.split(".")[-1], importlib.import_module(f"nippou.{name}"))
    with tool_modules("nippou"):
        m.graph = importlib.import_module("app.routes.graph")
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: VIEW_NOW)})
    clocks = [mock.patch.object(one, "datetime", stopped) for one in (m.agg_admin, m.dashboard, m.code99)]
    scenes = []
    with clocks[0], clocks[1], clocks[2], mock.patch.object(m.flash_report, "write_quietly", lambda *a, **k: None):
        for n in range(90 if many else 8):
            root = fresh("view")
            copied = n % 2 == 1
            fill = {"stops": STOPS, "problem": rng.choice(["", "", "読めない"]) if copied else "", "workers": rng.choice([[], [], ["人2"], ["人1"]]), "teams": rng.choice([[], [], ["A"]]), "roster": {"人1": "A"}}
            if fill["problem"]:
                fill["stops"] = {"1": "朝礼"}
            labels = m.summary.StopLabels(STOPS)
            rules = m.agg_exclude.Rules(set(fill["workers"]), set(fill["teams"]), fill["roster"])
            with mock.patch.object(m.summary, "stop_labels", lambda: labels), mock.patch.object(m.agg_exclude, "load", lambda **_k: rules):
                repo = m.repository.NippouRepository(m.connection.connect(root / "手元.db"))
                keys = []
                for _ in range(rng.choice([0, 6, 15, 25, 60]) if many else rng.choice([14, 20, 26])):
                    key = (day_text(rng, view_date(rng)), rng.choice(VIEW_PICKS), rng.choice(["1直", "2直", "3直", "日勤", "4直", "予備"]), rng.randint(1, 3))
                    head, rows = nippou_page(rng, m, key)
                    for d in rows:
                        if rng.random() < 0.1:
                            d.s, d.th = rng.choice(["99", "９９", " 99 "]), rng.choice(["", "12", "7.5"])
                    repo.save(head, rows, test=rng.random() < 0.05)
                    keys.append(key)
                m.summary.rebuild(repo, date(2026, 1, 1), date(2026, 12, 31))
                edits = []
                if copied and keys:
                    # 控え: 集計の無い直・99 を分ける前の集計・あとから足した列が無い・前のラインの名前・直した日報
                    for key in rng.sample(keys, rng.randint(0, len(keys))):
                        where = "WHERE work_date=? AND line_name=? AND shift=?"
                        edits.append(rng.choice([[f"DELETE FROM packing_report {where}", *key[:3]], ["UPDATE packing_stop_detail SET stop_kind='管理ロス停止' WHERE stop_kind='その他停止' AND detail_id % 2=?", rng.randint(0, 1)],
                                                 ["UPDATE daily_header SET test_mark=1 WHERE report_date=? AND line=? AND shift=? AND page=?", *key], ["UPDATE daily_header SET dirty=0 WHERE line=?", key[1]]]))
                    if rng.random() < 0.3:
                        edits += [["PRAGMA foreign_keys=OFF"], ["UPDATE daily_header SET line='LS' WHERE line='機側'"], ["UPDATE daily_detail SET line='LS' WHERE line='機側'"], ["UPDATE packing_report SET line_name='LS' WHERE line_name='機側'"]]
                        edits.append(["PRAGMA user_version=0"])
                    if rng.random() < 0.3:
                        edits += [["ALTER TABLE packing_report DROP COLUMN other_stop_total"], ["ALTER TABLE packing_stop_detail DROP COLUMN break_range"], ["ALTER TABLE daily_detail DROP COLUMN s5"],
                                  ["ALTER TABLE daily_detail DROP COLUMN th5"], ["ALTER TABLE daily_header DROP COLUMN test_mark"]]
                        edits = [e for e in edits if "test_mark=1" not in e[0]]
            for table, columns in (("daily_header", ("saved_at", "saved_pc")), *((name, ("created_at", "updated_at")) for name in VIEW_TABLES[2:])):
                for name in columns:
                    repo.conn.execute(f"UPDATE {table} SET {name}=?", ["PC-1" if name == "saved_pc" else "2026-12-01T00:00:00"])
            repo.conn.commit()
            start = table_rows(repo.conn, VIEW_TABLES)
            for st in edits:
                repo.conn.execute(st[0], st[1:])
                repo.conn.commit()
            labels = m.summary.StopLabels(fill["stops"])
            labels.problem = fill["problem"]
            path = root / "手元.db"

            @contextlib.contextmanager
            def reading(line, copied=copied, repo=repo, path=path):
                """画面が読む所。手元か、ほかのラインの控え(写して、足りない集計を作る)か。"""
                if not copied:
                    yield repo
                    return
                with (mock.patch.object(m.line_view, "reads_local", lambda *_a: False), mock.patch.object(m.local_backup, "path_for", lambda _line: path),
                      m.line_view.repo_for(line, "", repo) as one):
                    yield one
            with mock.patch.object(m.summary, "stop_labels", lambda: labels), mock.patch.object(m.agg_exclude, "load", lambda **_k: rules):
                asks = []
                for i in range(6 if many else 2):
                    ask = view_asks(rng, ["day", "period"][i % 2], rng.choice([None, None, 120.0, 3500.5, 0.0]))
                    asks.append({"ask": enc(ask), "answers": enc(view_answers(m, reading, copied, ask))})
            scenes.append({"copied": copied, "start": start, "edits": [[enc(v) for v in st] for st in edits], "fill": fill, "asks": asks})
            repo.conn.close()
    return {"schema": schema_of(m, VIEW_TABLES), "now": VIEW_NOW.isoformat(), "scenes": scenes}


# ==================================================================
# 日3 見るだけの画面(標準作業時間・ロットを探す・共有保存の履歴)
# ==================================================================
FIND_TABLES = ("daily_header", "daily_detail", "shift_config", "push_history")
FIND_NOW = datetime(2026, 8, 20, 9, 5, 0)
TIMED_PURPOSES = ["H176", "h176", "K01", "ｋ０１", ""]
TIMED_SPECS = ["1P0001", "1p0001", "2P", "仕様A", ""]
TIMED_SIZES = ["8×1528×3053", "8.00x1528X3053", "0.8*1000＊2000", "特寸", "1.5×特×3", "", "１×2"]
TIMED_WORKERS = ["人1", "人1 人2", "人1・人3", "人2,人4", "人5", "人1(応援)", "", "人3、人4/人2"]
STAFF = [["人1", "A", "AOP"], ["人2", "B", "ＢＯＰ"], ["人3", "A", "abop"], ["人4", "", ""], ["人5", "C", "係長"], ["人6", "C", "x"], ["人7", "A", "?"], ["人8", "A", "1"], ["人9", "A", "AOP2"], ["人10", "A", "B"], ["人11", "A", "C"]]


def sql_rows(path, names=()) -> dict:
    """DB の表ぜんぶ(表の名前 → [作る文, 列, 行])。"""
    if not path.exists():
        return {}
    conn = sqlite3.connect(path)
    try:
        out = {}
        for name, made in conn.execute("SELECT name, sql FROM sqlite_master WHERE type='table'").fetchall():
            if names and name not in names:
                continue
            cur = conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')
            out[name] = [re.sub(r"\s+", " ", re.sub(r"--[^\n]*", "", made)), len(cur.description), [[enc(v) for v in row] for row in cur.fetchall()]]
        return out
    finally:
        conn.close()


def timed_db(rng, m, path, count):
    """標準作業時間の共有DB。日報が送るときの処理で作る。"""
    s, logic = m.standard_service, m.standard_logic
    conn = s._connect(path)
    with conn:
        s.ensure_tables(conn)
        rows = []
        for i in range(count):
            day = date(2026, *rng.choice([(7, 31), (8, 1), (8, 2), (8, 3), (8, 4), (8, 31)]))
            worker = rng.choice(TIMED_WORKERS)
            rows.append(logic.sample_of(
                report_date=rng.choice([day_text(rng, day)] * 15 + ["日付なし"]), line=rng.choice(VIEW_PICKS), shift=rng.choice(["1直", "2直", "3直", "日勤", "4直"]), page=rng.randint(1, 3), row_no=i + 1,
                worker=worker, team=logic.team_of(worker, {n: t for n, t, _ in STAFF if t}), lot_no=f"L{i}", purpose_code=rng.choice(TIMED_PURPOSES[:2] * 3 + TIMED_PURPOSES), purpose_name=rng.choice(["", "箱", "枠"]),
                packing_spec_no=rng.choice(TIMED_SPECS[:2] * 3 + TIMED_SPECS), dimension=rng.choice(TIMED_SIZES[:2] * 3 + TIMED_SIZES), packages=rng.choice([0, 1, 4, 4, 6, 2.5]), sheets=rng.choice([0, 10, 40, 33.5]),
                workers=rng.choice([0, 1, 2, 2, 3, 1.5]), work_minutes=rng.choice([0, 30, 45, 60, 70, 80, 300, 7.5]), stop_minutes=rng.choice([0, 5, 12.5]), break_minutes=rng.choice([0, 0, 45]),
                break_range=rng.choice(["", "11:30〜12:15"]), break_issue=rng.choice([""] * 9 + ["直の外"])))
        conn.executemany(f"INSERT OR REPLACE INTO {s._quote(s.SAMPLE_TABLE)} VALUES ({', '.join('?' * len(s.SAMPLE_COLUMNS))})", [s._sample_values(r, "PC-1", "2026-08-01T00:00:00") for r in rows])
        for line in sorted({r.line for r in rows}):
            s._rebuild_standards(conn, line, "2026-08-01T00:00:00")
        made = rng.random()
        if made < 0.1:
            conn.execute(f"DROP TABLE {s._quote(s.STANDARD_TABLE)}")
        elif made < 0.2:
            conn.execute(f"DROP TABLE {s._quote(s.SAMPLE_TABLE)}")
        elif made < 0.35:
            for name in ("休憩(分)", "休憩の時刻", "休憩の確かめ"):
                conn.execute(f"ALTER TABLE {s._quote(s.SAMPLE_TABLE)} DROP COLUMN {s._quote(name)}")
    conn.close()


def timed_payload(rng) -> dict:
    """画面から来る条件。空・全角・数でない字・型違いも混ぜる。"""
    def some(values):
        return rng.choice([None, *values])
    day = ["", "2026-08-01", "2026-08-02", "2026-08-31", "2026-07-01", "20260803", "2026-W31-6", "2026W311", "2026-W32", "2026-8-1", "x", "2026-02-30", " 2026-08-01 ", "２０２６-08-01", "2026-08-01T00:00", "2026-W54-1"]
    near = ["", "", "2026-08-01", "2026-08-02", "2026-07-01"]
    out = {"purpose_code": some(["", "H176", "h1", "H176、K01", "ｋ０１", 176]), "packing_spec_no": some(["", "1P0001", "1p;2P", "仕様"]), "size": some(["", "8x1528x3053", "0.80×1000×2000，特寸", "1528"]),
           "join": some(["and", "or", "OR", 1]), "team": some(["", "A", "B", "全班", " 混成 ", "不明"]), "packages": some(["", 4, "6", "x", -1, 2.5, "１２", True]), "workers": some([2, "3", "0", None, "1_0"]),
           "formulas": some([True, False, "1", "on", 1, "no"]), "group": some(["team", "worker", "operator", "shift", "date", "line", "x", "operator", "worker", "shift"]), "line": some(["", "HVC", "LS", "中板3", "機側", "x"]),
           "start": some(near * 12 + day), "end": some(["", "2026-08-31", "2026-08-03"] * 20 + day), "include_excluded": some([True, "true", False]), "only_overrun": some([True, False])}
    return {k: v for k, v in out.items() if v is not None}


def timed_answers(m, path, payload, line):
    """同じ条件への Python の答え(標準・同条件の作業・梱包力)。"""
    view, out = m.standard_view, {}
    out["standard"] = {"view": view.build(path, view.Filters.of(payload, line)).as_dict()}
    for name, make, build in (("works", lambda: view.WorkFilters.of(payload, line or "HVC"), view.build_works), ("power", lambda: view.PowerFilters.of(payload, line), view.build_power)):
        try:
            out[name] = {"view": build(path, make()).as_dict()}
        except view.BadRequest as exc:
            out[name] = {"refused": {"message": str(exc), "field": exc.field, "status": exc.status}}
    return out


FOUND_LOTS = ["A12345", "Ａ１２３４５", "a12345", "A1-2345", "A12", "B7", "", " ", "0012", "A999999X", "ア12"]


def found_page(rng, m, key):
    head, rows = nippou_page(rng, m, key)
    for d in rows:
        d.lot = rng.choice(FOUND_LOTS)
    return head, rows


def old_shared(rng, m, path):
    """共有の日報データを、前の版や手で直した形に崩す。"""
    conn = sqlite3.connect(path)
    with conn:
        tables = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE '%HVC%'")]
        for _ in range(rng.randint(0, 3)):
            if not tables:
                break
            table = rng.choice(tables)
            have = [r[1] for r in conn.execute(f'PRAGMA table_info("{table}")')]
            page = next((n for n in ("頁", "ページ") if n in have), "頁")
            conn.execute(rng.choice([
                f'ALTER TABLE "{table}" RENAME COLUMN "{page}" TO "ページ"', f'UPDATE "{table}" SET "{page}"=CAST("{page}" AS TEXT)', f'UPDATE "{table}" SET "{page}"=\'x\' WHERE rowid=1', f'UPDATE "{table}" SET "{page}"="{page}" + 0.0',
                f'UPDATE "{table}" SET "直"=NULL WHERE rowid=2', f'UPDATE "{table}" SET "報告日"=\'いつか\' WHERE rowid=1', f'UPDATE "{table}" SET "ライン"=\'ＨＶＣ\'']))
        if rng.random() < 0.2 and tables:
            conn.execute(f'DROP TABLE "{rng.choice(tables)}"')
    conn.close()


def find_answers(m, rng, repo, shared, backups, root, history):
    """ロットを探す・共有保存の履歴の、条件と答え。"""
    lots, push = m.lot_search, m.push_log
    payload = {"lot": rng.choice(["A1", "A1", "a12345", "Ａ", "Ａ", "B", "0", rng.choice(["", "ア", "A12345678", "Z9", 12])]), "line": rng.choice(["", "HVC", "機側", "*", "*", "*", "*", "*", "中板", rng.choice(["x", "機側 "])]),
               "start": rng.choice(["2026-08-01"] * 8 + ["2026-07-30"] * 4 + ["", "2026-8-1", "20260801"]), "end": rng.choice(["2026-08-31"] * 10 + ["2026-08-02", "2026-08-02", "2026-07-01", "x"])}
    editor, cap, limit = rng.random() < 0.6, rng.choice([2000, 2000, 3]), rng.choice([200, 200, 4])
    try:
        with mock.patch.object(m.shared_reports, "CAP", cap), mock.patch.object(lots, "LIMIT", limit), mock.patch.object(lots.LotSearch, "limit", limit), mock.patch.object(m.local_backup, "path_for", lambda line: backups / f"{line}.db"):
            query = lots.LotQuery.of(payload, lots.pick_line(payload["line"], "HVC"))
            found = {"view": lots.search(repo, query, own_line="HVC", editor=editor, shared_path=shared).as_dict()}
    except lots.BadRequest as exc:
        found = {"refused": {"message": str(exc), "field": exc.field, "status": exc.status}}
    span = {"line": rng.choice([None, "HVC", "機側"]), "start": date(2026, 8, 1), "end": date(2026, 8, rng.choice([3, 31, 1]))}
    pushed = {"view": push.build(repo, **span, db_path=shared).as_dict()} if history else None
    return [{"payload": enc(payload), "editor": editor, "cap": cap, "limit": limit, "answer": placed(enc(found), root)},
            {"line": span["line"], "start": span["start"].isoformat(), "end": span["end"].isoformat(), "answer": placed(enc(pushed), root)}]


def placed(value, root):
    """答えの中の、実行のたびに変わる場所を消す。"""
    return json.loads(json.dumps(value, ensure_ascii=False).replace(json.dumps(str(root))[1:-1], "<場所>"))


def nippou_find(rng, many):
    m = nippou_parts()
    for name, full in (("standard_service", "services.standard_time"), ("standard_logic", "logic.standard_time"), ("standard_view", "presenters.standard_time"), ("lot_search", "presenters.lot_search"), ("push_log", "presenters.push_log"),
                       ("push_history", "services.push_history"), ("shared_reports", "services.shared_reports"), ("local_backup", "services.local_backup"), ("staff_master", "access_bridge.staff_master"), ("staff", "logic.staff"), ("line_names", "logic.line_names")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: FIND_NOW)})
    timed, finds = [], []
    for n in range(60 if many else 6):
        root = fresh("timed")
        path = root / "標準作業時間.sqlite3"
        if n == 1:
            path.write_bytes(b"x" * 5000)
        elif n:
            timed_db(rng, m, path, rng.choice([0, 5, 40, 120, 400]) if many else 60)
        staff = rng.choice([STAFF, STAFF, STAFF[:4], [], [[n, t, ""] for n, t, _ in STAFF]])
        members = [m.staff.StaffMember(name=a, team=b, operator=c) for a, b, c in staff]
        asks = []
        with mock.patch.object(m.staff_master, "read_staff_members", lambda *_a: (members, "")):
            for i in range(25 if many else 6):
                payload, line = timed_payload(rng), rng.choice([None, "HVC", "HVC", "機側"])
                if not i:
                    payload = {"group": ["operator", "worker"][n % 2], "packages": 6, "workers": 2, "formulas": True, "purpose_code": "H176"}
                asks.append({"payload": enc(payload), "line": line, "answers": placed(enc(timed_answers(m, path, payload, line)), root)})
        timed.append({"broken": n == 1, "db": sql_rows(path) if n != 1 else {}, "staff": staff, "asks": asks})
    with mock.patch.object(m.lot_search, "datetime", stopped):
        for n in range(60 if many else 8):
            root = fresh("find")
            repo, count = m.repository.NippouRepository(m.connection.connect(root / "手元.db")), rng.choice([0, 5, 20, 40]) if many else 14
            shared, backups = root / "置き場" / rng.choice(["日報.sqlite3", "日報.db"]), root / "控え"
            backups.mkdir()
            kind = ["ある", "ある", "ある", "無い", "届かない", "壊れた", "Access", "ある"][n % 8]
            if kind == "Access":
                shared = shared.with_suffix(".accdb")
            if kind != "届かない":
                shared.parent.mkdir()
            there = {ln: m.repository.NippouRepository(m.connection.connect(backups / f"{ln}.db")) for ln in ("機側", "HVC")}
            for _ in range(count):
                key = (day_text(rng, view_date(rng)), rng.choice(VIEW_PICKS), rng.choice(["1直", "2直", "3直", "日勤", "4直"]), rng.randint(1, 3))
                where = rng.choice(["手元", "共有", "両方", "控え", "全部"])
                head, rows = found_page(rng, m, key)
                test = rng.random() < 0.1
                if where in ("手元", "両方", "全部"):
                    repo.save(head, rows, test=test)
                if where in ("控え", "全部") and key[1] in there:
                    there[key[1]].save(head, rows, test=test)
                if where in ("共有", "両方", "全部") and kind == "ある":
                    if where != "共有" and rng.random() < 0.5:
                        repo.conn.execute("UPDATE daily_header SET dirty=0 WHERE report_date=? AND line=? AND shift=? AND page=?", key)
                    head.test = test
                    names = m.line_names.by_official(key[1]).old if rng.random() < 0.3 else key[1]
                    done = m.sqlite_backend.push_records(shared, head, rows, m.pusher.header_table_name(names), m.pusher.detail_table_name(names), "2026-08-01T00:00:00")
                    assert done.success, done
            for key, start, end, lines in rng.sample([("1", "07:00", "15:00", ""), ("2@HVC", "14:00", "22:50", "HVC"), ("4@HVC", "8:30", "17:15", "ＨＶＣ、機側"), ("5@機側", "20:00", "05:00", "LS"), ("3", "x", "", ""), ("6@中板", "", "", "中板3")], rng.randint(0, 6)):
                repo.conn.execute("INSERT INTO shift_config VALUES (?,?,?,?,?,?,?)", (key, start, end, "", lines, 0, 0))
            history = []
            for i in range(rng.choice([0, 3, 12]) if many else 6):
                day = view_date(rng)
                result = rng.choice([m.push_history.SENT, m.push_history.PARTIAL, m.push_history.FAILED, m.push_history.BLOCKED, m.push_history.NOTHING, m.push_history.HANDED])
                at = datetime.combine(day, datetime.min.time()) + timedelta(minutes=rng.choice([400, 890, 900, 901, 905, 1000, 1380, 1700, 3000, 9000]), seconds=rng.choice([0, 30, 29]))
                history.append({"id": f"番{i}", "pressed_at": rng.choice([at.isoformat()] * 12 + ["いつか", "2026-08-01", at.isoformat(timespec="milliseconds")]), "report_date": rng.choice([day_text(rng, day)] * 9 + ["x"]), "line": rng.choice(["HVC", "HVC", "機側"]),
                                "shift": rng.choice(["1直", "2直", "3直", "日勤", "4直", "5直", "予備"]), "pages": rng.randint(0, 3), "worker": rng.choice(["", "人1"]), "result": result, "failed_pages": rng.randint(0, 1), "detail": rng.choice(["", "わけ"]),
                                "pressed_key": "", "pressed_by": rng.choice(["", "人2", m.push_history.AUTO_PRESSED_BY]), "via": rng.choice(["", "", m.push_history.VIA_SWEEP]), "terminal": "PC-1"})
            repo.add_push_history(history)
            if kind == "ある" and rng.random() < 0.7:
                m.push_history.share(repo, shared)
                repo.conn.execute("DELETE FROM push_history WHERE rowid % 2=0")
                if history and shared.exists() and rng.random() < 0.3:
                    conn = sqlite3.connect(shared)
                    with conn:
                        conn.execute("ALTER TABLE T_共有保存履歴 DROP COLUMN 通し方")
                    conn.close()
            for one in (repo, *there.values()):
                one.conn.execute("UPDATE daily_header SET saved_at='', saved_pc='', synced_at=NULL")
                one.conn.commit()
            if kind == "ある" and rng.random() < 0.5 and shared.exists():
                old_shared(rng, m, shared)
            if kind == "壊れた":
                shared.write_bytes(b"x" * 5000)
            there.pop("HVC").conn.close()
            (backups / "HVC.db").unlink()
            other = there["機側"]
            lost = rng.random() < 0.2
            if rng.random() < 0.3:
                other.conn.execute("ALTER TABLE daily_header DROP COLUMN test_mark")
                other.conn.execute("ALTER TABLE daily_detail DROP COLUMN s5")
                other.conn.commit()
            other.conn.close()
            kept = sql_rows(backups / "機側.db", FIND_TABLES[:2])
            if lost:
                (backups / "機側.db").unlink()
            start = table_rows(repo.conn, FIND_TABLES)
            asks = [find_answers(m, rng, repo, shared, backups, root, True) for _ in range(10 if many else 3)]
            finds.append({"kind": kind, "shared": shared.name, "db": sql_rows(shared) if kind == "ある" else {}, "start": start, "backup": None if lost else kept, "asks": asks})
            repo.conn.close()
    return {"schema": schema_of(m, FIND_TABLES), "now": FIND_NOW.isoformat(), "tables": [m.config.SETTINGS.access_header_table_template, m.config.SETTINGS.access_detail_table_template],
            "guide": enc(m.standard_view.guide()), "timed": timed, "finds": finds}


# ==================================================================
# 日7 直の紙(印刷)・下見・出力先に残す紙・保存した直と控えの一覧
# ==================================================================
PAPER_TABLES = (*VIEW_TABLES, "backfill")
PAPER_NOW = datetime(2026, 8, 20, 9, 5, 7)
PAPER_TIMES = ["2026-08-01T12:36:23", "2026-08-01T12:36:23", "2026-08-02T00:00:01", "2026-08-03 23:59:59", "2026/08/03 10:00:00", "2026-07-31T01:02:03.456", "x", ""]


def paper_page(rng, m, key):
    """紙に載る欄を、空・端・HTML の記号・12行に入らない行で埋めた1ページ。"""
    head, rows = nippou_page(rng, m, key)
    for name, values in (("count", ["", "10", "x"]), ("weight_kg", ["", "4379.4", "0", " 12 ", "1,234", "x", "５"]), ("lot_count", ["", " ", "3"]), ("coefficient_lot_count", ["", "2.50"])):
        setattr(head, name, rng.choice(values))
    head.worker = rng.choice(["", "人1", "人2", "人1 人3", "<人>&'4\""])
    for d in rows:
        d.siz = rng.choice([d.siz, "<b>1×2</b>", "1&2"])
    if rows and rng.random() < 0.15:
        rows[-1].row_no = rng.choice([13, 20])
    return head, rows


def paper_cut(html, style):
    """長い見た目の決まりと、OS ごとに違う失敗の文を除く。"""
    return re.sub(r"(残せませんでした: |残せなかったページ: ).*?</span>", r"\1…</span>", html.replace(style, "<見た目>"))


def nippou_paper(rng, many):
    from flask import Flask

    m = nippou_parts()
    for name, full in (("paper_files", "services.paper_files"), ("shared_reports", "services.shared_reports"), ("local_backup", "services.local_backup"), ("line_names", "logic.line_names"), ("print_format", "reporting.print_format")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    with tool_modules("nippou"):
        pages = importlib.import_module("app.routes.printing")
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: PAPER_NOW)})
    web, labels, style, scenes = Flask("見本"), m.summary.StopLabels(STOPS), m.print_format._STYLE, []
    rules = m.agg_exclude.Rules({"人2"}, set(), {})
    for n in range(70 if many else 8):
        root = fresh("paper")
        out, shared, backup = root / "出力先", root / "置き場" / "日報.sqlite3", root / "控え.db"
        kind = ["ある", "ある", "ある", "無い", "届かない", "壊れた", "Access", "ある"][n % 8]
        if kind == "Access":
            shared = shared.with_suffix(".accdb")
        if kind != "届かない":
            shared.parent.mkdir()
        repo, other = (m.repository.NippouRepository(m.connection.connect(p)) for p in (root / "手元.db", backup))
        keys = []
        for _ in range(rng.choice([0, 6, 20, 60]) if many else 16):
            key = (day_text(rng, view_date(rng)), rng.choice(["HVC", "HVC", "HVC", "機側"]), rng.choice(["1直", "2直", "3直", "日勤", "4直"]), rng.choice([1, 1, 2, 3]))
            where, test = rng.choice(["手元", "手元", "共有", "控え", "全部"]), rng.random() < 0.1
            head, rows = paper_page(rng, m, key)
            keys.append(key)
            if where in ("手元", "全部"):
                repo.save(head, rows, test=test)
            if where in ("控え", "全部"):
                other.save(head, rows, test=test)
            if where in ("共有", "全部") and kind == "ある":
                head.test = test
                names = m.line_names.by_official(key[1]).old if rng.random() < 0.3 else key[1]
                assert m.sqlite_backend.push_records(shared, head, rows, m.pusher.header_table_name(names), m.pusher.detail_table_name(names), "2026-08-01T00:00:00").success
        for key in rng.sample(keys, min(len(keys), 4)):
            repo.conn.execute("INSERT OR IGNORE INTO backfill (report_date, line, shift, page, opened_at, terminal, note) VALUES (?,?,?,?,?,?,?)", (*key, rng.choice(["2026-08-05T10:00:00", ""]), rng.choice(["PC-1", ""]), rng.choice(["わけ<1>", ""])))
        for one in (repo, other):
            for (number,) in one.conn.execute("SELECT rowid FROM daily_header").fetchall():
                one.conn.execute("UPDATE daily_header SET saved_at=?, dirty=?, saved_pc='', synced_at=NULL WHERE rowid=?", (rng.choice(PAPER_TIMES), rng.choice([0, 0, 1]), number))
            one.conn.commit()
        if kind == "ある" and rng.random() < 0.5 and shared.exists():
            old_shared(rng, m, shared)
        if kind == "壊れた":
            shared.write_bytes(b"x" * 5000)
        if rng.random() < 0.3:
            for column in ("s5", "th5"):
                other.conn.execute(f"ALTER TABLE daily_detail DROP COLUMN {column}")
            other.conn.execute("ALTER TABLE daily_header DROP COLUMN test_mark")
            other.conn.commit()
        other.conn.close()
        kept, lost = sql_rows(backup, VIEW_TABLES[:2]), rng.random() < 0.2
        if lost:
            backup.unlink()
        asks = []
        with (mock.patch.object(m.summary, "stop_labels", lambda: labels), mock.patch.object(m.agg_exclude, "load", lambda **_k: rules), mock.patch.object(pages, "datetime", stopped), mock.patch.object(m.paper_files, "datetime", stopped),
              mock.patch.object(pages, "get_repo", lambda: repo), mock.patch.object(m.shared_reports, "default_path", lambda: shared), mock.patch.object(m.local_backup, "path_for", lambda _line: backup), mock.patch.object(m.local_backup, "_exists", Path.is_file),
              mock.patch.object(pages, "log_button_click", lambda *_a, **_k: None), mock.patch.object(pages, "_missing_text", lambda why="": {"missing": why}), mock.patch.object(pages, "_missing", lambda *a: {"missing": a[3]})):
            for i in range(24 if many else 9):
                date_, line, shift, page = rng.choice(keys) if keys and rng.random() < 0.95 else ("2026年8月9日", "HVC", "1直", 1)
                act, editor = ["report", "report", "preview", "report", "keep", "recent", "shelf", "preview", "report"][i % 9], rng.random() < 0.8
                page = rng.choice([page, page, page, 1, 2]) if act == "preview" or rng.random() < 0.5 else None
                base = root / f"{out.name}{i}" if act == "keep" or (act == "report" and rng.random() < 0.5) else None
                blocked = ""
                if base and rng.random() < 0.15:
                    base.write_text("ふさぐ", encoding="utf-8")
                    blocked = "."
                elif base and rng.random() < 0.2:
                    target = m.print_format.default_output_path(base, SimpleNamespace(report_date=date_, line=line, shift=shift, page=page or 1))
                    target.mkdir(parents=True)
                    blocked = target.relative_to(base).as_posix()
                most = rng.choice([20, 20, 3])
                given = {"act": act, "report_date": date_, "line": line, "shift": shift, "page": page, "editor": editor, "save": base.name if base else "", "blocked": blocked, "most": most}
                context = SimpleNamespace(editor=editor, terminal_line="LVC")
                settings = SimpleNamespace(report_output_dir=base)
                with mock.patch.object(pages.work_context, "get_context", lambda: context), mock.patch.object(m.paper_files, "SETTINGS", settings):
                    asked = {"report_date": date_, "line": line, "shift": shift, "page": page or "all", "save": "1" if base else ""}
                    if act == "report":
                        with web.test_request_context("/report/nippou", query_string=asked):
                            got = pages.report()
                        answer = got if isinstance(got, dict) else {"html": paper_cut(got.get_data(as_text=True), style)}
                    elif act == "preview":
                        with web.test_request_context("/api/print/load", json=asked):
                            answer = pages.load().get_json()
                    elif act == "keep":
                        answer = m.paper_files.save_shift(repo, date_, line, shift)
                        answer["errors"] = [e.split(": ")[0] for e in answer["errors"]]
                    elif act == "recent":
                        answer = pages._recent_shifts(line, most)
                    else:
                        answer = m.local_backup.list_shifts(line, most) if backup.exists() else None
                        for one in answer or []:
                            one["in_local"] = bool(repo.saved_pages(one["report_date"], one["line"], one["shift"]))
                    stamps = m.paper_files.backfill_stamps(repo, date_, line, shift) if act in ("report", "keep") else {}
                    given.update(stamps={str(k): v for k, v in stamps.items()}, test=repo.is_test_shift(date_, line, shift), shared_ok=kind)
                files = {p.relative_to(base).as_posix(): paper_cut(p.read_text(encoding="utf-8"), style) for p in sorted(base.rglob("*.html")) if p.is_file()} if base and base.is_dir() else {}
                asks.append({"given": given, "answer": placed(answer, root), "files": files})
        for table, columns in (("daily_header", ("saved_pc",)), *((name, ("created_at", "updated_at")) for name in VIEW_TABLES[2:])):
            for name in columns:
                repo.conn.execute(f"UPDATE {table} SET {name}=''")
        start = table_rows(repo.conn, PAPER_TABLES)
        scenes.append({"kind": kind, "shared": shared.name, "db": sql_rows(shared) if kind == "ある" else {}, "start": start, "backup": None if lost else kept, "asks": asks})
        repo.conn.close()
    # 同じ時刻に保存したページの並びは、索引の順になる
    indexes = [re.sub(r"\s+", " ", part) for part in re.findall(r"CREATE INDEX[^;]*?ON daily_header[^;]*", m.schema.DDL)]
    return {"schema": schema_of(m, PAPER_TABLES), "indexes": indexes, "now": PAPER_NOW.isoformat(), "at": PAPER_NOW.strftime("%Y-%m-%d %H:%M:%S"), "style": style, "tables": [m.config.SETTINGS.access_header_table_template, m.config.SETTINGS.access_detail_table_template], "scenes": scenes}


# ==================================================================
# 日4 VC計算(計算・早見表・マスタの作成と更新・早見表のマス)
# ==================================================================
VC_NUMBERS = ["5", "8.25", "12", "47.5", "０.１", "0.1", "0.06", "0.125", "87", "95", "83", "198.4", "1e2", "0", "0.004", "-1", "x", "", "", " 20 ", ".5", "3000", "1_0", "٣", "1e30", "2510"]
VC_LISTS = ["5, 8、10", "87", "95 87", "83/94", "12;14\n16", "", "x", "0", "1001", "1 2 3 4 5 6 7 8 9 10 11", "5.5", "8", "１０，20", "nan", "1e-7", "100000", "0.1234567"]
VC_FILMS = ["0.1", "100", "100μm", "60 um", "0.06mm", "", "x", "-1", "1.5", "5μm", "2000", "0.123456789", "nan", "１２０µｍ", "1"]
VC_OLD_BLOCKS = """CREATE TABLE "早見表ブロック" ("表示順" INTEGER NOT NULL DEFAULT 0, "品種名" TEXT NOT NULL UNIQUE, "業者名" TEXT NOT NULL DEFAULT '', "枠色" TEXT NOT NULL DEFAULT 'navy', "有効" INTEGER NOT NULL DEFAULT 1, "更新日時" TEXT)"""
VC_OLD_VALUES = """CREATE TABLE "早見表値" ("品種名" TEXT NOT NULL REFERENCES "早見表ブロック"("品種名") ON UPDATE CASCADE ON DELETE RESTRICT, "内径" REAL NOT NULL, "肉厚" REAL NOT NULL, "長さ" INTEGER NOT NULL, "更新日時" TEXT, UNIQUE ("品種名", "内径", "肉厚"))"""


def vc_old(path, db, seed, version):
    """前の版のマスタ。版1 は、早見表を全部その場の数で持つ。"""
    conn = sqlite3.connect(path, isolation_level=None)
    db.create_schema(conn)
    db.insert_seed(conn)
    conn.execute("UPDATE 枚数定尺 SET 表示名 = 記号 WHERE 記号 <> 'M4'")
    if version == "1":
        conn.execute("DROP TABLE 早見表値")
        conn.execute("DROP TABLE 早見表ブロック")
        conn.execute(VC_OLD_BLOCKS)
        conn.execute(VC_OLD_VALUES)
        for order, name, vendor, tone, _product in seed.QUICK_BLOCKS:
            conn.execute("INSERT INTO 早見表ブロック VALUES (?,?,?,?,1,'前')", [order, name, vendor, tone])
        for name, rows in seed.QUICK_VALUES.items():
            for inside, cells in rows.items():
                conn.executemany("INSERT INTO 早見表値 VALUES (?,?,?,?,'前')", [(name, inside, a, b) for a, b in cells])
        conn.execute("UPDATE アプリ設定 SET 値='0' WHERE キー='肉厚の逆算'")
        conn.execute("DELETE FROM 変更履歴")
    db.meta_set(conn, "schema_version", version)
    conn.close()


def vc_edit(rng, names):
    """ほかの端末・マスタ管理が直した分。"""
    return rng.choice([
        f"UPDATE VC品種 SET VC厚={rng.choice([0.05, 0.2, 0.0875])} WHERE rowid={rng.randint(1, 6)}", "UPDATE アプリ設定 SET 値='四捨五入' WHERE キー='早見表の丸め'", "UPDATE アプリ設定 SET 値='0' WHERE キー='肉厚の逆算'",
        "UPDATE アプリ設定 SET 値=' 1 ' WHERE キー='肉厚の逆算'", "UPDATE VC品種 SET 有効=0 WHERE rowid=2", "UPDATE 早見表ブロック SET 有効=0 WHERE rowid=3", "UPDATE 枚数定尺 SET 長さmm=1234.5, 表示名='' WHERE rowid=1", "UPDATE 枚数定尺 SET 有効=0",
        "UPDATE VC品種 SET 内径=NULL, 備考='め\"も' WHERE rowid=3", "DELETE FROM VC内径選択肢 WHERE rowid=1", "INSERT INTO VC内径選択肢 VALUES ('V325系', 1, '特', 90.25, NULL)", "UPDATE アプリ設定 SET 値='題名, 2' WHERE キー='早見表タイトル'",
        "UPDATE 早見表ブロック SET 計算品種='無い品種' WHERE rowid=2", "UPDATE VC品種 SET VC厚='あ' WHERE rowid=1", "UPDATE 早見表値 SET 長さ=NULL WHERE 品種名='R575B' AND 肉厚 > 10", "UPDATE 早見表値 SET 長さ='あ' WHERE rowid=1", "UPDATE _メタ SET 値='x' WHERE キー='revision'",
        "DROP TABLE 変更履歴", "DELETE FROM アプリ設定", "UPDATE 早見表値 SET 長さ=12.75 WHERE 品種名='R575B' AND 肉厚=5"])


def vc_ask(rng, names, blocks):
    """画面からの頼みごと1つ。"""
    fields = {k: rng.choice(VC_NUMBERS + ["12", "0.1", "87", "198.4"]) for k in ("coatu", "vcatu", "inside", "vclen", "prolen") if rng.random() < 0.85}
    if rng.random() < 0.6:
        fields.update(vcatu=rng.choice(["0.1", "0.06", "0.13"]), inside=rng.choice(["87", "95.04", "83"]))
        fields.update(rng.choice([{"coatu": rng.choice(["5", "12.34", "47", "33.35"]), "vclen": rng.choice(["", "", "150"])}, {"coatu": "", "vclen": rng.choice(["60", "197.25", "0.04"])}]))
    if rng.random() < 0.05:
        fields.update(coatu=rng.choice([12, 5.5, None, True]))
    name, block = rng.choice(names + ["無い品種"]), rng.choice(blocks + blocks + ["無い枠", ""])
    what = rng.choice(["state", "select", "inside", "run", "run", "run", "quick", "settings", "quick-grid", "quick-grid", "quick-block", "quick-block", "quick-block/delete", "quick-block/source", "quick-cells/delete", "quick-cells/delete", "product/delete"])
    body = {}
    if what in ("select", "inside", "run"):
        body = {"fields": fields, "product": rng.choice([name, name, None, 3])}
        if rng.random() < 0.05:
            body["fields"] = None
    if what == "inside":
        body["inside"] = rng.choice(["87", "95", "87.04", "90.3", "x", 95.0, None])
        body["product"] = rng.choice(names[:2] + [name])
    if what == "quick-grid":
        body = {"block": block, "insides": rng.choice(VC_LISTS[:4] + ["88", "98", VC_LISTS[rng.randrange(len(VC_LISTS))]]), "thicknesses": rng.choice(["5, 8", "11 13", "5 11", "12 60", rng.choice(VC_LISTS)]), "length": rng.choice(["none", "product", "value", "value", "??"]),
                "product": name, "vcatu": rng.choice(VC_FILMS[:5] + VC_FILMS), "fill_empty": rng.choice([True, False, 0, None]), "overwrite": rng.choice([True, False, 1])}
        for key in rng.sample(sorted(body), rng.choice([0, 0, 1])):
            del body[key]
    if what == "quick-block":
        fresh_name = rng.choice(["", "", "新しい品種", "新2", " 新 3 ", name])
        body = {"product": name, "new_product": fresh_name, "new_vcatu": rng.choice(VC_FILMS[:5] + VC_FILMS), "new_vendor": rng.choice(["", " 業者 "]), "block": rng.choice(["", "", "枠1", "枠2", "枠 3", block]), "length": rng.choice(["formula", "fixed", None]),
                "insides": rng.choice(["87", "88 90", rng.choice(VC_LISTS)]), "thicknesses": rng.choice(["5, 8", "11 13", rng.choice(VC_LISTS)]), "tone": rng.choice(["", "", "navy", "teal", "紫"])}
    if what == "quick-block/delete":
        body = {"block": rng.choice([block, f" {block} "])}
    if what == "quick-block/source":
        body = {"block": block, "product": rng.choice(["", "", name])}
    if what == "quick-cells/delete":
        body = {"block": block, "insides": rng.choice(["", "", "87", "95", "88", "500", rng.choice(VC_LISTS)]), "thicknesses": rng.choice(["", "5", "8 10", "500", rng.choice(VC_LISTS)])}
    if what == "product/delete":
        body = {"product": name}
    return what, body


def nippou_vc(rng, many):
    from flask import Flask
    db, grid, masters, seed, source_db, route = (importlib.import_module(n) for n in ("nippou.vc.db", "nippou.vc.grid", "nippou.vc.masters", "nippou.vc.seed", "nippou.source_db", "app.routes.vc"))
    shell = Flask("vc")
    shell.register_blueprint(route.bp)
    web, clock, scenes = shell.test_client(), SimpleNamespace(at=datetime(2026, 8, 20, 9, 5, 0), root=None), []
    asked = {"state": "GET", "quick": "GET", "settings": "GET"}
    path_of = lambda: clock.root / "置き場" / "VC計算マスタ.sqlite3"
    with contextlib.ExitStack() as stack:
        for target, name, fake in ((masters, "master_path", path_of), (masters, "cache_path", lambda: clock.root / "控え" / "snap.json"), (source_db, "copy_dir", lambda: clock.root / "写し"), (source_db, "COPY_RETRY_WAIT_SEC", 0),
                                   (db, "now_text", lambda: clock.at.strftime("%Y/%m/%d %H:%M:%S")), (db, "who", lambda: ("PC-1", "使う人")), (db, "date", SimpleNamespace(today=lambda: clock.at.date())), (db, "LOCK_RETRY_WAIT_SEC", 0),
                                   (masters, "time", SimpleNamespace(monotonic=lambda: clock.at.timestamp())), (route, "_unlocked", lambda: True), (route.view, "place_view", lambda: {})):
            stack.enter_context(mock.patch.object(target, name, fake))
        for n in range(80 if many else 10):
            clock.root = root = fresh("vc")
            (root / "写し").mkdir()
            path, kind = path_of(), ["新しい", "ある", "版1", "版2", "表が無い", "壊れた", "フォルダ無し", "ある", "設定だけ", "ある"][n % 10]
            if kind != "フォルダ無し":
                path.parent.mkdir()
            made = []
            if kind in ("ある", "版1", "版2"):
                if kind == "ある":
                    db.ensure_database(path)
                else:
                    vc_old(path, db, seed, kind[1])
                conn = sqlite3.connect(path, isolation_level=None)
                for _ in range(rng.choice([0, 0, 1, 3])):
                    with contextlib.suppress(sqlite3.Error):
                        conn.execute(vc_edit(rng, []))
                conn.close()
            elif kind in ("表が無い", "設定だけ"):
                conn = sqlite3.connect(path)
                conn.execute("CREATE TABLE 一時 (値)" if kind == "表が無い" else 'CREATE TABLE "アプリ設定" ("キー" TEXT PRIMARY KEY, "値" TEXT NOT NULL DEFAULT \'\', "説明" TEXT NOT NULL DEFAULT \'\', "更新日時" TEXT)')
                if kind == "表が無い":
                    conn.execute("DROP TABLE 一時")
                conn.close()
            elif kind == "壊れた":
                path.write_bytes(b"x" * 5000)
            made = sql_rows(path) if kind != "壊れた" else "壊れた"
            db._backed_up.clear()
            masters.reset()
            source_db.forget()
            names, blocks, steps, kept = [p[1] for p in seed.PRODUCTS], [b[1] for b in seed.QUICK_BLOCKS], [], None
            held_of = [None]
            for _ in range(40 if many else 12):
                clock.at += timedelta(seconds=rng.choice([1, 5, 20, 31]))
                edits, moved, fresh_mark = [], "", False
                if rng.random() < 0.15 and path.exists() and kind != "壊れた":
                    conn = sqlite3.connect(path, isolation_level=None)
                    for sql in [vc_edit(rng, names) for _ in range(rng.choice([1, 2]))]:
                        with contextlib.suppress(sqlite3.Error):
                            conn.execute(sql)
                            edits.append(sql)
                    conn.close()
                    source_db.forget()
                    fresh_mark = rng.random() < 0.7
                    if fresh_mark:
                        masters.invalidate()
                elif rng.random() < 0.06 or (path.parent.parent / "よけた").exists():
                    away = root / "よけた"
                    if away.exists():
                        away.rename(path.parent)
                        moved = "戻す"
                    elif path.parent.exists():
                        path.parent.rename(away)
                        moved = "よける"
                what, body = vc_ask(rng, names, blocks)
                with heard() as said:
                    answer = web.open(f"/api/vc/{what}", method=asked.get(what, "POST"), **({} if what in asked else {"json": body}))
                after = None if not path.exists() or kind == "壊れた" else sql_rows(path)
                table = {k: v for k, v in (after or {}).items() if kept is None or kept.get(k) != v}
                gone = sorted(set(kept or {}) - set(after or {}))
                snap = root / "控え" / "snap.json"
                cached, held = placed(json.loads(snap.read_text(encoding="utf-8")), root) if snap.exists() else None, held_of[0]
                kept, held_of[0] = after, cached
                rows = lambda t: {k: [v[0], v[1], v[2]] for k, v in t.items()}
                steps.append({"at": clock.at.isoformat(), "edits": edits, "moved": moved, "fresh": fresh_mark, "what": what, "body": enc(body), "status": answer.status_code, "answer": placed(enc(answer.get_json()), root) if answer.status_code != 500 else None,
                              "logs": placed([s for s in said if s[0] != "nippou.source_db" and s[1] != "ERROR"], root), "tables": rows(table), "gone": gone,
                              "cache": None if cached == held else cached,
                              "backups": sorted(p.name for p in (path.parent / "backup").glob("*")) if path.parent.exists() else []})
            scenes.append({"kind": kind, "start": made, "steps": steps})
    return {"scenes": scenes}


# ==================================================================
# 日4 GW計算(ロット・受注を引く・計算・内訳・図・印刷・記録)
# ==================================================================
GW_LOTS = ["N7131T0", "A123456", "B0", "C77", "G1", "G2", "O'1"]
GW_ORDERS = ["J001", "J002", "J003", "J004", "J'5"]
GW_LOT_COLUMNS = ["ﾛｯﾄ番号", "ｵｰﾀﾞｰ番号", "検査番号", "製造材質", "製造調質", "製造板厚", "製造板幅", "製造板丈", "用途ｺｰﾄﾞ", "設計_設備ｺｰｽ", "取引先名", "納入先名", "送り先名", "用途名", "梱包_合紙", "鋳造番号", "製品単重",
                  *(f"{a}_{b}" for a in ("BOX最終実績", "BOX実績", "BOX設計") for b in ("板厚", "板幅", "板丈", "枚本数"))]
GW_ORDER_COLUMNS = ["受注番号", "VC_表", "VC_裏", "合紙", "製品単重", "取引先名称", "納入先名称", "送り先名称", "包装仕様NO", "EX_輸出区分"]
GW_MATERIALS = ["ダンプレート", "外装紙", "合紙", "帯鉄シール無", "帯鉄シール有", "PETバンド", "ポリシート", "縦バンドアングル", "ハードボード"]
GW_FILMS = ["V325", "B500系", "白 VC", "<&\">", "重さ無し"]
# 輸出の決まり(本物の取引先の名前は書かない): 取引先・納入先・バンド・合紙・縦バンド・覚え書き
GW_RULES = [("得意ｱ(ｶ", "ABC 1", "PETバンド", True, 1, "新しい形"), ("得意ｲ", "納入ﾊ", "PETバンド", False, 1, ""), ("得意ｳ :ｼﾃﾝ", "納入ﾆ", "シール有", None, None, ""), ("得意ｴ", "", "PETバンド", None, 2, "")]
GW_BANDS = ["シール無", "シール有", "PETバンド"]


def gw_table(conn, name, columns, rows):
    conn.execute(f'CREATE TABLE "{name}" ({", ".join(chr(34) + c + chr(34) for c in columns)})')
    conn.executemany(f'INSERT INTO "{name}" VALUES ({",".join("?" * len(columns))})', rows)


def gw_source(rng, path, columns, rows, how):
    """仕掛のファイル1つ。"""
    if how == "無い":
        return
    if how == "壊れた":
        path.write_bytes(b"x" * 3000)
        return
    conn = sqlite3.connect(path)
    gw_table(conn, "別の表" if how == "表が無い" else "仕掛", columns, rows)
    conn.commit()
    conn.close()


def gw_lot_row(rng, lot, second):
    size = lambda: rng.choice([[1.5, 1000, 2000], ["0.8", "1219.5", "2438"], [None, None, None], ["", "0", 0.0], [2, "x", 1500.25], [3.0, 1524.0, 3048.0]])
    row = [lot, rng.choice(GW_ORDERS), "K-1", "A5052P", "H34", *size(), "H176", rng.choice(["GCT-1", "xｇｆｓ", "GSS", "1CL", None, ""]), "取引 1", "納入<1>", "送り1", "用途1", rng.choice(["1", "", None]), 12345.0, rng.choice([" 12.5 ", 8.0, None])]
    for head in ("BOX最終実績", "BOX実績", "BOX設計"):
        row += size() if rng.random() < 0.6 else [None, "", 0]
        row.append(rng.choice(["120", 50.0, None, "0", "x"]))
    return row


def gw_order_row(rng, order):
    customer, delivery = rng.choice([("得意ｱ(ｶ", "ABC 1"), ("得意ｱ(ｶ", "ほか"), ("得意ｲ", " 納入ﾊ "), ("得意ｳ :ｼﾃﾝ", "納入ﾆ"), ("得意ｴ", "どこでも"), ("得意1", "納入1"), ("得意1", None)])
    return [order, rng.choice(["V325", " B500系 ", "", None]), rng.choice(["V325", "", None]), rng.choice(["1", 1, "0", None, " 1"]), rng.choice([12.345, "8", "x", None]), customer, delivery, "送り1", rng.choice(["7P0106", "1P0001", "", None]), "E"]


def gw_payload(rng):
    """画面の「計算する」の中身。"""
    width = rng.choice([1000, 1219.5, "1250", 1524, 600, 1300, 2000])
    vertical = rng.choice([0, 1, 1, 2, "2"])
    out = {"thickness_mm": rng.choice([0.8, "1.5", 3, 12.345]), "width_mm": width, "length_mm": rng.choice([2000, "2438.4", 3048, 1200.5]), "count": rng.choice([100, "55", 7, 1, 1234]), "vertical_bands": vertical,
           "horizontal_bands": 4 if vertical == 1 and rng.random() < 0.8 else rng.choice([2, 3, 4, "5", 4.5]), "pack_height_mm": rng.choice([5000, 20000, "4800.5"]), "pallet_weight_kg": rng.choice([35, "42.5", 60.25]), "stack_pattern": rng.choice([1, 1, 2, 3, "2", 2.7, 9, None]),
           "input_weight_kg": rng.choice(["", 1234.5, "980", 0, None]), "pack_spec_no": rng.choice(["7P0106", "1P0001", ""]), "band_kind": rng.choice(GW_BANDS + GW_BANDS[:1] + ["無いバンド", ""] if rng.random() < 0.15 else GW_BANDS),
           "lot_no": rng.choice(["N7131T0", "", " A1 ", None]), "order_no": rng.choice(["J001", "", '"J,2"']), "use_combined_load": rng.choice([False, False, True, "on", "0"]), "combined_load_kg": rng.choice(["", 12.5, "100", 0])}
    film = rng.random()
    if film < 0.6:
        out.update(use_vc=rng.choice([True, "1"]), vc_side_a=rng.choice([True, True, False]), vc_side_b=rng.choice([True, False, "false"]), vc_name_a=rng.choice(GW_FILMS[:4] + GW_FILMS[:2] + ["", "無い", "重さ無し"]), vc_name_b=rng.choice(GW_FILMS[:3] + ["", None, "無い"]))
    if rng.random() < 0.7:
        out["flags"] = {k: rng.choice([True, True, True, False, "on", 0]) for k in ("dunplate", "outer_paper", "interleaf", "band", "poly_sheet", "angle", "hardboard") if rng.random() < 0.9}
    if rng.random() < 0.3:
        key = rng.choice(["thickness_mm", "width_mm", "length_mm", "count", "vertical_bands", "horizontal_bands", "pack_height_mm", "pallet_weight_kg", "stack_pattern", "combined_load_kg", "flags"])
        out[key] = rng.choice([0, -1, "x", None, 3, 1.5, 100, "１２", True, [1], "1e400", "nan"])
    return out


def gw_args(rng):
    """印刷の URL に付く字。"""
    out = {k: str(v) for k, v in gw_payload(rng).items() if k != "flags" and v is not None}
    for key in ("use_vc", "vc_side_a", "vc_side_b", "use_combined_load"):
        if key in out:
            out[key] = "1" if out[key] in ("True", "1", "on") else "0"
    out.update({k: rng.choice(["", " 値1 ", "<b>&'\""]) for k in ("material", "temper", "customer", "course", "unit_weight_kg") if rng.random() < 0.6})
    if rng.random() < 0.5:
        out["g_course"] = rng.choice(["GCT", "GFS/製造", "GSS/設計", ""])
    if rng.random() < 0.8:
        out["flags"] = ",".join(rng.sample(["dunplate", "outer_paper", "interleaf", "band", "poly_sheet", "angle", " hardboard "], rng.choice([7, 7, 5, 0])))
    if rng.random() < 0.7:
        out["packs"] = rng.choice(["1", "3", "", "2.9", "500", "0", "x", "nan", "inf"])
    if rng.random() < 0.5:
        out["print"] = rng.choice(["1", "0"])
    return out


def gw_hide(v, root):
    """実行のたびに変わるもの(大きさ・時刻の印・OS の言い方)を消す。"""
    if isinstance(v, dict):
        return {k: "<印>" if k in ("stamp", "master_stamp") and isinstance(x, str) and re.fullmatch(r"\d+-\d+", x) else "<大きさ>" if k == "size" and isinstance(x, int) else gw_hide(x, root) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [gw_hide(x, root) for x in v]
    if isinstance(v, str):
        return re.sub(r'"size": \d+', '"size": 0', re.sub(r"\[(Errno|WinError) \d+\][^':]*:", "<理由>:", v.replace(str(root), "<場所>")))
    return v


def nippou_gw(rng, many):
    from flask import Flask
    config, route, master, record, source_db, context = (importlib.import_module(n) for n in ("nippou.config", "app.routes.gw", "nippou.access_bridge.gw_master", "nippou.services.gw_record", "nippou.source_db", "nippou.work_context"))
    auto = importlib.import_module("nippou.logic.gw_autoselect")
    rules, pet = tuple(auto.ExportRule(*r) for r in GW_RULES), ("得意ｱ(ｶ",)
    shell = Flask("gw")
    shell.register_blueprint(route.bp)
    shell.config["STATIC_STAMP"] = "印1"
    web, clock, scenes = shell.test_client(), SimpleNamespace(at=datetime(2026, 8, 30, 9, 5, 7), root=None, line="", form="csv", shared=None, versions={}), []

    class At(datetime):
        @classmethod
        def now(cls, tz=None):
            return clock.at
    with contextlib.ExitStack() as stack:
        for target, name, fake in ((source_db, "copy_dir", lambda: clock.root / "写し"), (source_db, "COPY_RETRY_WAIT_SEC", 0), (master, "READ_RETRY_WAIT_SEC", 0), (record, "datetime", At), (route, "datetime", At), (record, "pc_name", lambda: "PC_1"), (record, "user_name", lambda: "使う人"),
                                   (record, "versions", lambda stamp="": clock.versions), (record, "record_format", lambda: clock.form), (record, "local_folder", lambda: clock.root / "手元" / "GW計算記録"), (record, "shared_folder", lambda line: clock.shared),
                                   (context, "get_context", lambda: SimpleNamespace(line=clock.line)), (auto, "EXPORT_RULES", rules), (auto, "PET_CUSTOMERS", pet)):
            stack.enter_context(mock.patch.object(target, name, fake))
        for n in range(120 if many else 14):
            clock.root = root = fresh("gw")
            for folder in ("写し", "一つ目", "二つ目"):
                (root / folder).mkdir()
            how = lambda good: rng.choice(["ある"] * good + ["無い", "壊れた", "表が無い"])
            pairs = {}
            for name, columns, make in (("SIKALOT", GW_LOT_COLUMNS, lambda second: [gw_lot_row(rng, lot, second) for lot in GW_LOTS if rng.random() < 0.7]),
                                        ("SIKAHIKI", ["ﾛｯﾄ番号", "受注番号", "引当番号", "引当数量", "引当調整NO"], lambda second: [[lot, rng.choice([*GW_ORDERS, " J001 ", "", None]), rng.choice(["2", "10", 1, None]), rng.choice(["5枚", 30.0, None, ""]), rng.choice([None, "", "調1"])]
                                                                                                                 for lot in GW_LOTS for _ in range(rng.choice([0, 1, 1, 2, 3]))]),
                                        ("SIKAODR", GW_ORDER_COLUMNS, lambda second: [gw_order_row(rng, order) for order in GW_ORDERS if rng.random() < 0.8])):
                paths = [root / "一つ目" / f"{name}.sqlite3", root / "二つ目" / f"{name}2.db"][:rng.choice([1, 2, 2, 2])]
                for index, path in enumerate(paths):
                    gw_source(rng, path, columns, make(index > 0), how(6 if index == 0 else 8))
                pairs[name] = paths
            heavy = root / "一つ目" / "梱包資材マスタ.sqlite3"
            if n % 7 != 6:
                conn = sqlite3.connect(heavy)
                kept = [m for m in GW_MATERIALS if rng.random() < (0.97 if n % 7 else 0.8)]
                gw_table(conn, "資材", ["番号", "梱包資材名", "単位質量", "係数"], [] if n % 7 == 5 else [[i, m, rng.choice([0.5, "0.123", 1, 0.0875]), rng.choice([1, 1.05, "1.1"])] for i, m in enumerate(kept)])
                gw_table(conn, "VC", ["品名", "単位質量", "係数"], [[f, 0 if f == "重さ無し" else rng.choice([0.06, "0.0455"]), rng.choice([1, 1, 1.2])] for f in GW_FILMS] + [[None, 1, 1], ["V325", 9, 9]])
                conn.commit()
                conn.close()
                made_at = datetime(2026, 7, 1, 8, 0, 9) + timedelta(seconds=rng.randrange(10 ** 6))
                os.utime(heavy, (made_at.timestamp(), made_at.timestamp()))
            clock.line, clock.form, clock.shared = rng.choice(["", "機側", "A/B"]), rng.choice(["csv", "jsonl", "both"]), root / "共有" / "GW計算記録" if rng.random() < 0.6 else None
            clock.versions = {"nippou": "4.1.0", **({"app": "1.2.3"} if rng.random() < 0.7 else {}), "stamp": "印1"}
            blocked = [name for name in ("手元", "共有") if rng.random() < 0.12]
            for name in blocked:
                (root / name).mkdir()
                (root / name / "GW計算記録").write_bytes(b"")
            files = {str(p.relative_to(root)): sql_rows(p) if p.read_bytes()[:3] == b"SQL" else "壊れた" for p in sorted(root.glob("*つ目/*"))}
            settings = SimpleNamespace(gw_lot_master_paths=pairs["SIKALOT"], gw_hiki_master_paths=pairs["SIKAHIKI"], gw_order_master_paths=pairs["SIKAODR"], gw_material_master_path=heavy, gw_material_master_table="資材", gw_vc_master_table="VC", gw_shared_table_name="仕掛", access_backend="cscript")
            source_db.forget()
            steps, last = [], {}
            with mock.patch.object(config, "SETTINGS", settings), mock.patch.object(master, "SETTINGS", settings):
                for _ in range(25 if many else 9):
                    clock.at += timedelta(seconds=rng.choice([1, 50, 40000]))
                    what = rng.choice(["calculate", "calculate", "calculate", "print", "print", "lot", "lot", "order", "names", "stamp", "records"])
                    body = {"calculate": gw_payload, "print": gw_args, "lot": lambda r: {"lot_no": r.choice([*GW_LOTS, *GW_LOTS, "ｎ７１３１ｔ０", "a-123456789", "", "無い", None, "Z9"])},
                            "order": lambda r: {"order_no": r.choice([*GW_ORDERS, " J001 ", "", "J9", None]), **r.choice([{}, {"vertical_bands": r.choice([0, 1, "2", "x", None])}])}}.get(what, lambda r: {})(rng)
                    # 無限大などは、Rust は答えず日報(Python)に任せる。記録も Python が残す
                    strange = any(w in json.dumps({k: v for k, v in body.items() if k not in ("packs", "flags")}) for w in ("1e400", '"nan"'))
                    with heard() as said, mock.patch.object(record, "append", (lambda *a, **k: {}) if strange else record.append):
                        try:
                            if what == "print":
                                got = web.get("/report/gw", query_string=body)
                                answer, status = {"html": got.get_data(as_text=True)}, got.status_code
                            elif what in ("names", "records"):
                                answer, status = route._vc_names() if what == "names" else record.recent(300), 200
                            else:
                                got = web.open("/api/gw/" + {"stamp": "master"}.get(what, what), method="GET" if what == "stamp" else "POST", **({} if what == "stamp" else {"json": body}))
                                answer, status = got.get_json(), got.status_code
                        except Exception:
                            answer, status = None, 500
                    written = {str(p.relative_to(root)): gw_hide(p.read_bytes().decode("utf-8"), root) for p in sorted(root.glob("*/GW計算記録/*"))}
                    steps.append({"at": clock.at.isoformat(), "what": what, "body": enc(body), "status": status, "strange": strange, "answer": gw_hide(enc(answer), root) if status != 500 and not strange else None,
                                  "logs": gw_hide([s for s in said if s[0] != "nippou.source_db" and s[1] != "ERROR"], root) if status != 500 and not strange else None,
                                  "problems": gw_hide(dict(record._problems), root), "files": {k: v for k, v in written.items() if last.get(k) != v}})
                    last = written
            scenes.append({"files": files, "blocked": blocked, "paths": {k: [str(p.relative_to(root)) for p in v] for k, v in pairs.items()}, "heavy_at": made_at.isoformat() if n % 7 != 6 else "", "line": clock.line, "format": clock.form, "shared": clock.shared is not None, "versions": clock.versions, "steps": steps})
            record._problems.update(local="", shared="")
    return {"rules": [dataclasses.asdict(r) for r in rules], "pet_customers": list(pet), "pet_specs": list(auto.PET_PACK_SPECS), "scenes": scenes}


# ==================================================================
# 日6 共有へ送る(ページ・集計・履歴・標準作業時間)・共有から消す
# ==================================================================
PUSH_TABLES = (*VIEW_TABLES, "push_history", "shift_config")
PUSH_NOW = datetime(2026, 8, 20, 9, 5, 7)
PUSH_KINDS = ["ある", "無い", "ある", "Access", "前の版", "列なし", "届かない", "壊れた", "Access", "空", "Access", "ある"]
PUSH_SHAPES = ["VBA", "読めない", "④⑤あり", "テストあり", "両方", "表なし", "無い"]


def push_access(m, rng, path, how):
    """書き先の Access。表の列だけを作る(書くのは cscript なので、ここでは文だけを見る)。"""
    import base64
    import zlib

    if how == "無い":
        return None
    b, tables = m.sqlite_backend, {}
    for line in ("HVC", "機側"):
        head, rows = list(b.HEADER_COLUMNS), [c for c in b.DETAIL_COLUMNS if c not in b.STOP45_COLUMNS]
        if how in ("④⑤あり", "両方"):
            rows += b.STOP45_COLUMNS
        if how in ("テストあり", "両方"):
            head.append(b.TEST_COLUMN)
        if how == "両方":
            rows.append("ページ")
            head[head.index("頁")] = "ページ"
        tables[m.pusher.header_table_name(line)], tables[m.pusher.detail_table_name(line)] = head, rows
    data = b"x" * 9000 if how == "読めない" else made_accdb(m.reader, True, rng, {} if how == "表なし" else tables)
    path.write_bytes(data)
    return base64.b64encode(zlib.compress(data, 9)).decode()


def push_rest(rng, repo, keys):
    """休憩の時刻が、行・直・ほかの行と合わない集計も作る(写す先の「休憩の確かめ」を見る)。"""
    for (number, sh, sm) in repo.conn.execute("SELECT id, start_hour, start_minute FROM packing_report_detail").fetchall():
        if rng.random() < 0.6:
            start, end = rng.choice([(7, 0), (11, 0), (22, 0), (23, 30)]), rng.choice([(8, 30), (12, 45), (14, 0), (0, 40)])
            repo.conn.execute("UPDATE packing_report_detail SET start_hour=?, start_minute=?, end_hour=?, end_minute=? WHERE id=?", (*start, *end, number))
            repo.conn.execute("DELETE FROM packing_stop_detail WHERE detail_id=?", (number,))
            for no, code in enumerate(rng.sample(["0", "０", "A", "99", "イ"], rng.randint(0, 3)), 1):
                text = rng.choice(["", "11:30〜12:30", "12:00〜12:30", "10:00〜10:10、12:00〜12:50", "23:50〜0:20", "昼", "11:30〜12:30、12:00〜12:20", "1130-1230"]) if code in ("0", "０") else ""
                repo.conn.execute("INSERT INTO packing_stop_detail (detail_id, stop_no, stop_code, stop_reason, stop_kind, stop_minutes, break_range, created_at, updated_at) VALUES (?,?,?,?,?,?,?,'','')",
                                  (number, no, code, "わけ", {"99": "その他停止", "A": "突発停止"}.get(code, "管理ロス停止"), rng.choice([10, 30, 60, 60, 45.5, 300]), text))
    for name, values in (("dimension", ["8.00x1528x3053", "0.80×1000", " 特寸 ", ""]), ("packing_spec_no", ["1P0001", "1P0001", " 2P ", ""]), ("purpose_code", ["H176", "H176", "K01", ""]), ("purpose_name", ["箱", "枠", ""]),
                         ("packing_package_count", [0, 4, 4, 2.5]), ("worker_count", [0, 2, 2, 1.5])):
        for (number,) in repo.conn.execute("SELECT id FROM packing_report_detail").fetchall():
            repo.conn.execute(f"UPDATE packing_report_detail SET {name}=? WHERE id=?", (rng.choice(values), number))


def push_step(m, rng, repo, root, shared, timed, keys, act):
    """1つ頼む。(頼みごと, Python の答え)。"""
    b, p = m.sqlite_backend, m.pusher
    stamp, lite = PUSH_NOW.isoformat(timespec="seconds"), p.is_sqlite_target(shared)
    shifts = sorted({k[:3] for k in keys})
    if act == "pages":
        picked = rng.sample(keys, min(len(keys), rng.choice([1, 3, 12]) if lite else 1)) + ([("2026年8月9日", "HVC", "1直", 9)] if rng.random() < 0.1 else [])
        loaded = [(k, repo.load(*k)) for k in picked]
        sent = [k for k, one in loaded if one]
        given = {"act": act, "keys": picked}
        if not lite:
            scripts, summary = [], p.PushSummary()
            plan = rng.choice(["OK:3", "OK:3", "OK:3", "ERRCODE=-2147217900|ERRDESC=構文エラー", "ERRCODE=3000|ERRDESC=ほか"])
            runner = SimpleNamespace(run=lambda text: scripts.append(text) or m.runner._parse_output(plan))
            p.forget_access_tables()
            for key, one in loaded:
                if one:
                    p._push_one(repo, shared, one[0], runner, summary)
            repo.conn.execute("UPDATE daily_header SET dirty=1, synced_at=NULL, synced_hash=NULL")
            repo.conn.execute("DELETE FROM sync_log")
            repo.conn.commit()
            return {**given, "says": plan}, {"ok": not summary.failed, "error": str(summary.failed[0].error) if summary.failed else "", "dropped": bool(summary.no_stops45), "sent": sent, "scripts": scripts}
        result = b.push_records_batch(shared, [(*one, p.header_table_name(k[1]), p.detail_table_name(k[1])) for k, one in loaded if one], stamp)
        return given, {"ok": result.success, "error": str(result.error) if result.error else "", **({"rows": result.rows} if result.success else {}), "sent": sent}
    if act == "summaries":
        picked = rng.sample(shifts, min(len(shifts), rng.choice([1, 3, 9])))
        reports = [repo.load_packing_report(*k) for k in picked]
        items = [(r, repo.packing_details(r.id), p.summary_table_name(r.line_name), p.agg_detail_table_name(r.line_name), p.stop_detail_table_name(r.line_name)) for r in reports if r]
        result = b.push_summary_batch(shared, items, stamp)
        return {"act": act, "keys": picked}, {"ok": result.success, "error": str(result.error) if result.error else "", **({"rows": result.rows} if result.success else {})}
    if act == "history":
        before = [r["id"] for r in repo.push_history(unshared_only=True)]
        m.push_history.share(repo, shared)
        left = {r["id"] for r in repo.push_history(unshared_only=True)}
        done = [i for i in before if i not in left]
        repo.conn.execute("UPDATE push_history SET shared=0 WHERE id IN (%s)" % ",".join("?" * len(done)), done)
        repo.conn.commit()
        return {"act": act}, {"shared": done}
    if act == "remove":
        picked, gone = rng.sample(keys, min(len(keys), 3)), rng.sample(shifts, min(len(shifts), rng.choice([0, 1, 2])))
        if not lite:
            scripts, plan = [], rng.choice(["OK:3", "ERRCODE=3000|ERRDESC=ほか"])
            ok, error = m.shift_removal._remove_from_access(shared, picked, SimpleNamespace(run=lambda text: scripts.append(text) or m.runner._parse_output(plan)))
            return {"act": act, "keys": picked, "shifts": gone, "says": plan}, {"ok": ok, "error": error, "scripts": scripts}
        got = b.delete_pages(shared, [(k, p.header_table_name(k[1]), p.detail_table_name(k[1])) for k in picked],
                             [(s, p.summary_table_name(s[1]), p.agg_detail_table_name(s[1]), p.stop_detail_table_name(s[1])) for s in gone])
        return {"act": act, "keys": picked, "shifts": gone}, {"ok": got.ok, "missing": got.missing, "error": got.error,
                                                                         **({"header_rows": got.header_rows, "detail_rows": got.detail_rows, "summary_rows": got.summary_rows} if got.ok else {})}
    picked = rng.sample(shifts, min(len(shifts), rng.choice([1, 3, 9]))) + ([("2026年8月9日", "中板", "1直")] if rng.random() < 0.2 else [])
    teams = m.standard_service.Teams({n: t for n, t, _ in STAFF if t} if rng.random() < 0.7 else {})
    teams.problem = "" if teams else rng.choice(["読めない", "読めない", ""])
    windows = [m.standard_service.break_window(repo, line, shift) for _day, line, shift in picked]
    repo.queue_standard_time(picked)
    order = repo.standard_time_pending()
    windows = [windows[picked.index(k)] for k in order]
    with mock.patch.object(m.standard_service, "load_teams", lambda: teams):
        got = m.standard_service.flush(repo, timed)
    repo.clear_standard_time_pending(order)
    return ({"act": "standard", "keys": order, "roster": dict(teams), "roster_unread": bool(teams.problem), "windows": windows},
            {"error": got.error, **({} if got.error else {"rows": got.rows, "standards": got.standards, "kept_teams": got.kept_teams, "lines": got.lines})})


def nippou_push(rng, many):
    m = nippou_parts()
    for name, full in (("push_history", "services.push_history"), ("standard_service", "services.standard_time"), ("shift_removal", "services.shift_removal"), ("runner", "access_bridge.runner"), ("reader", "accdb.reader")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: PUSH_NOW)})
    scenes = []
    for n in range(240 if many else 24):
        root = fresh("push")
        kind = PUSH_KINDS[n % 12]
        folder = root / "置き場"
        shared, timed = folder / ("日報.accdb" if kind == "Access" else "日報.sqlite3"), folder / "標準作業時間.sqlite3"
        if kind != "届かない":
            folder.mkdir()
        repo, keys = m.repository.NippouRepository(m.connection.connect(root / "手元.db")), []
        lines = ["HVC", "HVC", "機側"]
        for _ in range(rng.choice([1, 8, 30]) if many else 10):
            key = (day_text(rng, view_date(rng)), rng.choice(lines), rng.choice(["1直", "2直", "3直", "日勤", "4直"]), rng.choice([1, 1, 2, 3]))
            head, rows = paper_page(rng, m, key)
            if key in keys:
                continue
            head.worker = rng.choice([head.worker, *TIMED_WORKERS])
            repo.save(head, rows, test=rng.random() < 0.15)
            keys.append(key)
        m.summary.rebuild(repo, date(2026, 1, 1), date(2026, 12, 31))
        push_rest(rng, repo, keys)
        for key, start, end, where in rng.sample([("1", "07:00", "15:00", ""), ("2@HVC", "14:00", "22:50", "HVC"), ("4@HVC", "8:30", "17:15", "ＨＶＣ、機側"), ("3", "x", "", "")], rng.randint(0, 4)):
            repo.conn.execute("INSERT INTO shift_config VALUES (?,?,?,?,?,?,?)", (key, start, end, "", where, rng.choice([0, 30]), rng.choice([0, 60])))
        repo.add_push_history([{"id": f"番{i}", "pressed_at": f"2026-08-0{rng.randint(1, 5)}T10:00:00", "report_date": "2026年8月1日", "line": "HVC", "shift": "1直", "pages": i, "worker": "人1", "result": "送れた", "failed_pages": 0, "detail": "",
                                "pressed_key": "", "pressed_by": "", "via": rng.choice(["", "いまの直"]), "terminal": "PC-1"} for i in range(rng.randint(0, 4))])
        repo.conn.execute("UPDATE push_history SET shared=1 WHERE id='番1'")
        for table, columns in (("daily_header", ("saved_at", "saved_pc")), *((name, ("created_at", "updated_at")) for name in VIEW_TABLES[2:])):
            for name in columns:
                repo.conn.execute(f"UPDATE {table} SET {name}=''")
        repo.conn.commit()
        file, how = None, ""
        with mock.patch.object(m.standard_service, "datetime", stopped), mock.patch.object(m.standard_service, "this_pc", lambda: "PC-1"), mock.patch.object(m.pusher, "run_with_retry", lambda build, runner=None: m.runner.run_with_retry(build, runner=runner, sleep=lambda _s: None)):
            if kind in ("ある", "前の版", "列なし"):
                # 先に送ってある分(中身は、いまの手元と違う)
                for act in ("pages", "summaries", "history", "standard", "pages"):
                    push_step(m, rng, repo, root, shared, timed, keys, act)
                conn = sqlite3.connect(shared)
                with conn:
                    for name in [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'")]:
                        column = {"T_日報ヘッ": "担当者", "T_日報明細": "LOT", "T_日報集計": "担当者", "T_共有保存": "担当者"}.get(name[:6])
                        if column and column in [r[1] for r in conn.execute(f'PRAGMA table_info("{name}")')]:
                            conn.execute(f'UPDATE "{name}" SET "{column}"=\'前\' WHERE rowid % 2=0')
                    if kind == "前の版":
                        for table in m.pusher.header_table_name("HVC"), m.pusher.detail_table_name("HVC"), m.pusher.detail_table_name("機側"):
                            if m.sqlite_backend._has_table(conn, table):
                                made = rng.random()
                                if made < 0.4:
                                    conn.execute(f'ALTER TABLE "{table}" RENAME COLUMN "頁" TO "ページ"')
                                elif made < 0.8:
                                    conn.execute(f'ALTER TABLE "{table}" ADD COLUMN "ページ"')
                                    conn.execute(f'UPDATE "{table}" SET "ページ"="頁" WHERE rowid % 2=0')
                        if rng.random() < 0.5 and m.sqlite_backend._has_table(conn, m.push_history.SHARED_TABLE):
                            conn.execute("ALTER TABLE T_共有保存履歴 DROP COLUMN 通し方")
                    elif kind == "列なし":
                        for table, column in (("T_日報ヘッダー_HVC", "理由"), ("T_日報明細_HVC", "S4"), ("T_日報集計_HVC", "稼働率")):
                            if m.sqlite_backend._has_table(conn, table) and rng.random() < 0.7:
                                conn.execute(f'ALTER TABLE "{table}" DROP COLUMN "{column}"')
                conn.close()
                if kind == "前の版" and timed.exists():
                    conn = sqlite3.connect(timed)
                    with conn:
                        conn.execute('ALTER TABLE T_作業実績 DROP COLUMN "休憩の確かめ"')
                        conn.execute("UPDATE T_作業実績 SET 班='B' WHERE ライン='HVC'")
                    conn.close()
            elif kind in ("壊れた", "空"):
                for path in (shared, timed):
                    path.write_bytes(b"x" * 5000 if kind == "壊れた" else b"")
            elif kind == "Access":
                how = PUSH_SHAPES[n // 2 % 7]
                file = push_access(m, rng, shared, how)
            before = [sql_rows(p) if kind in ("ある", "前の版", "列なし") else {} for p in (shared, timed)]
            start, steps, now = table_rows(repo.conn, PUSH_TABLES), [], before
            for i in range(10 if many else 6):
                act = rng.choice(["pages", "remove"]) if kind == "Access" else ["pages", "summaries", "history", "standard", "remove", "pages", "pages", "summaries", "standard", "history"][i]
                given, answer = push_step(m, rng, repo, root, shared, timed, keys, act)
                after = None
                if kind not in ("壊れた", "空", "Access"):
                    # 変わった表だけを残す
                    found = [sql_rows(p) for p in (shared, timed)]
                    after, now = [{k: v for k, v in f.items() if old.get(k) != v} for f, old in zip(found, now)], found
                steps.append({"given": given, "answer": placed(enc(answer), root), "after": after})
        scenes.append({"kind": kind, "shared": shared.name, "file": file, "start": start, "before": before, "steps": steps})
        repo.conn.close()
    s = m.config.SETTINGS
    return {"schema": schema_of(m, PUSH_TABLES), "now": PUSH_NOW.isoformat(), "scenes": scenes,
            "tables": {"header": s.access_header_table_template, "detail": s.access_detail_table_template, "summary": s.access_summary_table_template, "lots": s.access_agg_detail_table_template, "stops": s.access_stop_detail_table_template}}


# ==================================================================
# 日6 日ごとの集計CSV を置く
# ==================================================================
def daily_step(rng, m, repo, root, keys):
    """1日ぶんを置く。集計を直した・前の説明が残っている・置けない も。"""
    edit = []
    for _ in range(rng.randint(0, 2)):
        key = rng.choice(keys)
        where = "WHERE work_date=? AND line_name=? AND shift=?"
        edit.append(rng.choice([
            [f"UPDATE packing_report SET total_quantity=? {where}", rng.choice([0, 12.5, 1e6]), *key[:3]], [f"UPDATE packing_report SET worker_name=? {where}", "前の人", *key[:3]],
            [f"DELETE FROM packing_report {where}", *key[:3]], [f"UPDATE OR IGNORE packing_report SET work_date=? {where}", day_text(rng, m.shift.parse_business_date(key[0])), *key[:3]]]))
    for st in edit:
        repo.conn.execute(st[0], st[1:])
    repo.conn.commit()
    key = rng.choice(keys)
    day, line = rng.choice([(key[0], key[1])] * 6 + [("2026年8月15日", key[1]), (key[0], "N/S:1")])
    base = root / rng.choice(["月", "月", "二", "ファイル"])
    paths = m.csv_export.daily_output_paths(base, day, line)
    month, old = paths["aggregate"].parent.parent, None
    if base.name != "ファイル" and rng.random() < 0.6:
        what = rng.choice(["字", "字", "無", "場所"])
        path = paths["detail"] if what == "場所" else month / rng.choice(["計算内容.csv", "CSVの読み方.txt"])
        if what == "場所" and not path.exists():
            path.mkdir(parents=True)
        elif what == "無":
            path.unlink(missing_ok=True)
        elif what == "字":
            month.mkdir(parents=True, exist_ok=True)
            path.write_text("前の版", encoding="utf-8")
        old = [what, no_place(path, root)]
    with mock.patch.object(m.csv_rust, "make", lambda *_a: None), mock.patch.object(m.summary, "fill_missing", lambda *_a, **_k: 0):
        try:
            done = m.csv_export.write_daily_set(repo, day, line, base)
            told = {"files": {k: [str(p), n] for k, (p, n) in done.files.items()}, "folder": str(done.folder), "legend": str(done.legend), "guide": str(done.guide), "placed": [str(p) for p in done.placed]}
        except OSError:
            told = {"failed": True}
    return {"edit": [[enc(v) for v in st] for st in edit], "given": {"date": day, "line": line, "base": no_place(base, root)}, "old": old, "told": no_place(told, root), "files": month_files(root)}


def month_files(root):
    full = bool(os.environ.get("GOLDEN_FULL"))
    return {p.relative_to(root).as_posix(): p.read_bytes().decode("utf-8") if full else hashlib.sha256(p.read_bytes()).hexdigest()[:16]
            for top in ("月", "二", "三") for p in sorted((root / top).rglob("*")) if p.is_file()}


def nippou_daily(rng, many):
    m = nippou_parts()
    m.csv_export, m.csv_rust = (importlib.import_module(f"nippou.reporting.{n}") for n in ("csv_export", "csv_rust"))
    m.shift = importlib.import_module("nippou.logic.shift")
    scenes, labels = [], m.summary.StopLabels(STOPS)
    with mock.patch.object(m.summary, "stop_labels", lambda: labels), mock.patch.object(m.flash_report, "write_quietly", lambda *a, **k: None), mock.patch.object(m.agg_exclude, "keep", lambda pages, where="": pages):
        for _ in range(160 if many else 8):
            root = fresh("daily")
            (root / "ファイル").write_text("x")
            repo, keys = m.repository.NippouRepository(m.connection.connect(root / "手元.db")), []
            for _ in range(rng.choice([1, 8, 20]) if many else 9):
                key = (day_text(rng, date(2026, 8, rng.choice([1, 2, 3]))), rng.choice(["HVC", "HVC", "機側"]), rng.choice(["1直", "2直", "3直", "日勤", "4直", "5直"]), rng.randint(1, 3))
                repo.save(*nippou_page(rng, m, key), test=rng.random() < 0.05)
                keys.append(key)
            m.summary.rebuild(repo, date(2026, 1, 1), date(2026, 12, 31))
            for name in MONTH_TABLES[1:4]:
                for column in ("created_at", "updated_at"):
                    repo.conn.execute(f"UPDATE {name} SET {column}=''")
            repo.conn.commit()
            start = table_rows(repo.conn, MONTH_TABLES[1:4])
            scenes.append({"start": start, "steps": [daily_step(rng, m, repo, root, keys) for _ in range(rng.randint(3, 7))]})
            repo.conn.close()
    return {"schema": schema_of(m, MONTH_TABLES[1:4]), "scenes": scenes}


# ==================================================================
# 日5 手元DB へ書く・控え(LocalBackup)とそろえる
# ==================================================================
class HandAsked(Exception):
    """exe に頼むところまで来た。"""


HAND_SKIP = ("sqlite_sequence",)


def hand_rows(path) -> dict:
    """表ぜんぶ。写す待ちの印は、入れた時刻だけを見る(後ろの番号は動かすたびに違う)。"""
    out = {k: v for k, v in sql_rows(path).items() if k not in HAND_SKIP}
    if "backup_pending" in out:
        out["backup_pending"][2] = [[*r[:4], r[4].split("#")[0]] for r in out["backup_pending"][2]]
    return out


def hand_step(rng, m, pcs, root):
    """1つの操作。(頼む PC, することの名前, する関数)。"""
    pc = rng.choice([0, 0, 1])
    repo = pcs[pc]
    have = repo.list_keys()
    have.sort()
    day = lambda: day_text(rng, date(2026, 8, rng.choice([1] * 9 + [2])))                                      # noqa: E731
    fresh_key = lambda: (rng.choice([day()] * 9 + ["ついたち"]), rng.choice(["HVC"] * 9 + ["機側", "中';板"]), rng.choice(["1直"] * 5 + ["2直", "4直"]), rng.randint(1, 2))  # noqa: E731
    key = rng.choice(have) if have and rng.random() < 0.7 else fresh_key()
    backup = m.local_backup
    line = rng.choice(["HVC"] * 9 + ["機側", "中';板"])
    act = rng.choice(["save"] * 6 + ["again"] * 3 + ["synced"] * 3 + ["refresh"] * 4 + ["flush"] * 7 + ["pull"] * 7 + ["import"] * 2 + ["delete"] * 2 + ["small"] * 5)
    if act == "save":
        head, rows = nippou_page(rng, m, key)
        if rng.random() < 0.1 and rows:
            rows[0].mai, rows[0].tim = 50, 7.5
        return pc, act, lambda: repo.save(head, rows, test=rng_test), lambda _got: [head.saved_at, head.dirty, head.test]
    if act == "again":
        found = repo.load(*key)
        if found is None:
            return hand_step(rng, m, pcs, root)
        head, rows = found
        if rng.random() < 0.5:
            head.count = rng.choice(["1", "2"])
        return pc, act, lambda: repo.save(head, rows), lambda _got: [head.saved_at, head.dirty, head.test]
    if act == "synced":
        return pc, act, lambda: repo.mark_synced(key), lambda _got: None
    if act == "delete":
        return pc, act, lambda: repo.delete_page(*key), lambda got: got
    if act == "refresh":
        labels = m.summary.StopLabels(STOPS)
        if rng.random() < 0.3:
            labels = m.summary.StopLabels({})
            labels.problem = "読めません"
        return pc, act, lambda: m.summary._refresh_shift(repo, *key[:3], labels=labels), lambda got: [got is not None]
    if act == "flush":
        return pc, act, lambda: backup.flush(repo, force=True), hand_told
    if act == "pull":
        return pc, act, lambda: backup.pull(repo, line), hand_told
    if act == "import":
        return pc, act, lambda: backup.import_shift(repo, key[0], key[1], key[2]), hand_told
    shift, no = key[:3], rng.randint(1, 3)
    return (pc, *rng.choice([
        ("drop_report", lambda: repo.delete_packing_report(*shift), lambda got: got),
        ("report_synced", lambda: repo.mark_packing_report_synced(shift), lambda _g: None),
        ("removal", lambda: repo.add_removal({"id": f"消{no}", "report_date": key[0], "line": key[1], "shift": key[2], "page": key[3], "removed_at": "2026", "rows": 2, "content_hash": hash_of(repo, key)}), lambda _g: None),
        ("removal_state", lambda: repo.set_removal_shared([f"消{no}", "無い"], rng_state, "わけ"), lambda _g: None),
        ("history", lambda: repo.add_push_history([{"id": f"押{no}", "pressed_at": "2026", "report_date": key[0], "line": key[1], "shift": key[2], "pages": "3", "worker": "人1", "result": "送れた"}]), lambda _g: None),
        ("history_shared", lambda: repo.mark_push_history_shared([f"押{no}"]), lambda _g: None),
        ("queue", lambda: repo.queue_backup([key, fresh_one]), lambda _g: None),
        ("time_queue", lambda: repo.queue_standard_time([shift]), lambda _g: None),
        ("time_unqueue", lambda: repo.clear_standard_time_pending([shift]), lambda _g: None),
        ("log", lambda: repo.log_sync("push", "T_x", "success", "わけ"), lambda _g: None),
        ("shift_rows", lambda: repo.replace_shift_rows(rows_of_shifts), lambda _g: None),
        ("closed", lambda: repo.mark_shift_closed("1直", date(2026, 8, no), key[1]), lambda _g: None),
        ("handover", lambda: repo.record_handover(*shift, taken_by="人1", findings=rng_state), lambda _g: None),
        ("backfill", lambda: repo.record_backfill(*key, terminal="PC-1", note=rng_state), lambda _g: None),
        ("owe", lambda: m.day_csv.owe(repo, key[0], key[1], "書けません"), lambda _g: None),
        ("paid", lambda: m.day_csv.paid(repo, key[0], key[1]), lambda _g: None),
    ])) if (rng_state := rng.choice(["done", "local", "pending"]), fresh_one := fresh_key(),
            rows_of_shifts := [m.shift_rows.ShiftRow(k, "07:00", "15:00", where, 30, no) for k, where in rng.sample([("1", ()), ("2", ("HVC",)), ("昼", ("HVC", "機側")), ("4", ())], rng.randint(0, 3))]) else None


def hash_of(repo, key) -> str:
    row = repo.conn.execute("SELECT content_hash FROM daily_header WHERE report_date=? AND line=? AND shift=? AND page=?", key).fetchone()
    return row[0] if row else ""


def hand_told(result):
    return {k: getattr(result, k) for k in ("written", "removed", "pulled", "adopted", "pending", "error")}


def nippou_hand(rng, many):
    global rng_test
    m = nippou_parts()
    for name, full in (("local_backup", "services.local_backup"), ("other_terminal", "services.other_terminal"), ("day_csv", "services.day_csv"), ("shift_rows", "logic.shift_rows"), ("follower", "follower")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    now = {"at": None, "pc": "PC-1", "editing": None, "ask": False, "mode": False}
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: now["at"])})
    asked, settled, replaced = [], [], []

    def order(what, limit=None, **given):
        asked.append((what, given))
        raise HandAsked

    scenes, pages = [], m.repository.NippouRepository
    for n in range(200 if many else 16):
        root = fresh("hand")
        (root / "控え").mkdir()
        kind = ["ふつう", "ふつう", "前の版", "ふつう", "壊れ", "届かない", "ふつう", "空"][n % 8] if n % 2 else "ふつう"
        pcs = [pages(m.connection.connect(root / f"手元{i}.db")) for i in (1, 2)]
        rules = m.agg_exclude.Rules(workers={"人2"} if n % 3 == 0 else set())
        path = root / "控え" / "LocalBackup" / "HVC" / "日報入力データ.sqlite3"
        first = {}
        now["at"] = datetime(2026, 8, 3, 8, 0, 0, 120)
        with (mock.patch.object(m.repository, "datetime", stopped), mock.patch.object(m.repository, "this_pc", lambda: now["pc"]), mock.patch.object(m.other_terminal, "this_pc", lambda: now["pc"]),
              mock.patch.object(m.repository, "_test_mode", lambda: now["mode"]), mock.patch("nippou.test_mode.is_active", lambda: now["mode"]), mock.patch("datetime.datetime", stopped),
              mock.patch.object(m.agg_exclude, "load", lambda **_k: rules), mock.patch.object(type(m.local_backup.SETTINGS), "local_backup_base", property(lambda _s: root / "控え")),
              mock.patch.object(m.local_backup, "editing", lambda: now["editing"]), mock.patch.object(m.local_backup, "_settle_pulled", lambda _r, shifts, csv=None: settled.append([sorted(shifts), sorted(shifts if csv is None else csv & shifts)])),
              mock.patch.object(m.local_backup, "_refresh", lambda _r, shifts: settled.append([sorted(shifts), []])), mock.patch.object(m.other_terminal, "note_replaced", lambda *a: replaced.append(list(a))),
              mock.patch.object(pages, "by_exe", lambda self: now["ask"]), mock.patch.object(m.follower, "order", order), mock.patch.object(m.follower, "homes", lambda p: [str(p)])):
            if kind != "ふつう":
                path.parent.mkdir(parents=True)
            if kind == "前の版":
                old = m.local_backup._open_write(path)
                for _ in range(3):
                    pages(old).save(*nippou_page(rng, m, (f"2026年8月{rng.randint(1, 2)}日", "HVC", "1直", rng.randint(1, 2))), test=False)
                old.execute("DROP TABLE page_removal")
                for column in ("saved_pc", "base_hash", "test_mark"):
                    old.execute(f"ALTER TABLE daily_header DROP COLUMN {column}")
                old.commit()
                old.close()
                first = hand_rows(path)
            elif kind in ("壊れ", "空"):
                path.write_bytes(b"x" * 5000 if kind == "壊れ" else b"")
            last, steps = [hand_rows(root / "手元1.db"), hand_rows(root / "手元2.db"), first], []
            for _ in range(rng.randint(20, 40) if many else 24):
                # 時計は、たまに戻る
                now["at"] += timedelta(seconds=rng.choice([0, 1, 60, 3600, -3600 if rng.random() < 0.3 else 5]), microseconds=7)
                now["mode"], rng_test = rng.random() < 0.1, rng.choice([None, None, None, None, True, False])
                pc, act, work, told = hand_step(rng, m, pcs, root)
                now["pc"] = f"PC-{pc + 1}"
                keys = sorted(pcs[pc].list_keys())
                now["editing"] = rng.choice(keys) if keys and rng.random() < 0.2 else None
                asked.clear(), settled.clear(), replaced.clear()
                now["ask"] = True
                try:
                    work()
                except HandAsked:
                    pass
                finally:
                    now["ask"] = False
                if len(asked) != 1:
                    steps.append({"act": act, "calm": True})
                    answer_ = said(lambda: told(work()))
                else:
                    asked[0][1].pop("places")
                    given = json.loads(json.dumps(enc(no_place({k: v for k, v in asked[0][1].items()}, root))))
                    settled.clear(), replaced.clear()
                    answer_ = said(lambda: told(work()))
                    steps.append({"act": act, "what": asked[0][0], "given": given, "pc": pc + 1, "now": now["at"].isoformat(), "told": no_place(answer_, root), "settled": enc(settled), "replaced": enc(replaced)})
                after = [hand_rows(root / "手元1.db"), hand_rows(root / "手元2.db"), hand_rows(path) if kind not in ("壊れ", "空") else {}]
                steps[-1]["after"] = [{k: v[2] if k in was else v for k, v in one.items() if was.get(k) != v} for one, was in zip(after, last)]
                last = after
        scenes.append({"kind": kind, "first": first, "steps": [s for s in steps if not s.get("calm") or any(s["after"])]})
        for repo in pcs:
            repo.conn.close()
    conn = m.connection.connect(fresh("schema") / "手元.db")
    names = [r[0] for r in conn.execute("SELECT name FROM sqlite_master WHERE type='table'") if r[0] not in HAND_SKIP]
    conn.close()
    return {"schema": schema_of(m, names), "scenes": scenes}


# ==================================================================
# 日5 入力の計算(時間・割り振り・確かめ・欄)
# ==================================================================
def logic(*names):
    return [importlib.import_module(f"nippou.logic.{n}") for n in names]


def entry_row(rng) -> dict:
    """1行。ふつうの字と、打ちまちがい。"""
    pick = lambda *a: rng.choice(a)                                                                     # noqa: E731
    row = {"LOT": pick("", "", "A000001", "A000001", "b000002", "Ｃ000003"), "VC": pick("", "", "V1", "v1", "A:V2"), "ET": pick("", "", "", "EX", "ｅｘ ストア"),
           "MAI": pick("", "10", "50", "7", "1.5", "x", "０"), "TUT": pick("", "1", "2", "3", "0", "x", "2.9"), "KEN": pick("", "100"), "CON": "", "WEI": ""}
    start = rng.randrange(0, 1440, 5)
    end = start + rng.choice([0, 5, 30, 45, 60, 125, 480, 600])
    clock = [start // 60, start % 60, end % 1440 // 60, end % 60]
    for name, value in zip(("KZ", "KH", "SZ", "SH"), clock):
        row[name] = pick(*[f"{value:02}"] * 12, "", "", "99", "x", f" {value} ", "-1", f"{value}.5")
    for code, minutes in (("S", "TH"), ("SS", "THS"), ("STH", "THT"), ("S4", "TH4"), ("S5", "TH5")):
        row[code] = pick(*[""] * 6, "0", "０", "ア", " ", "D", "V", "イ")
        row[minutes] = pick(*[""] * 6 if not row[code].strip() else [""], "10", "60", "30", "7.5", "0", "0.25", "x", "1e1", " 15 ")
    row["break_range"] = pick(*[""] * 8, "12:00〜13:00", "11:30-12:00、12:30-13:00", "x", "18:10〜18:40", "1200〜1230")
    return row


def told_plan(plan):
    return {"ok": plan.ok, "slots": plan.slots, "message": plan.message, "step": plan.step if plan.ok else 0, "breaks": plan.break_indexes, "pinned": plan.pinned}


def entry_split(rng, many):
    nippou_parts()
    (ts, wt, shift) = logic("time_split", "work_time", "shift")
    reason = type("Reason", (), {})
    cases = []
    for _ in range(6000 if many else 120):
        rows = [entry_row(rng) for _ in range(rng.choice([1, 2, 3, 5, 8, 12]))]
        if rng.random() < 0.6:                                                       # ふつうに割り振れる形
            for r in rows:
                for _c, minutes in (("S", "TH"), ("SS", "THS"), ("STH", "THT"), ("S4", "TH4"), ("S5", "TH5")):
                    if rng.random() < 0.8:
                        r[minutes] = ""
        limit = rng.choice([0, 480, 470, 60])
        numbered = dict(enumerate(rows, 1))
        done = wt.compute(numbered, limit_minutes=limit)
        problem = lambda p: p and [p.row, p.reason, p.message, p.field]                                  # noqa: E731
        times = {k: (s, e) for k, s, e in (("1", "07:00", "15:00"), ("2", "15:00", "22:50"), ("3", "22:50", "7:00"), ("4", "8:30", "１７：１５"), ("昼", "08:00", "x" if rng.random() < .2 else "17:00"))}
        name, admin = rng.choice(["1直", "2直", "3直", "4直", "日勤", "昼", "", "5直"]), rng.random() < 0.2
        case = {"rows": rows, "limit": limit, "times": {str(k): v for k, v in done.times.items()}, "problem": problem(done.problem), "problems": [problem(p) for p in wt.problems(numbered, limit_minutes=limit)],
                "shift": name, "admin": admin, "clock": times, "length": wt.shift_limit(times, name, admin=admin)}
        start, total = rng.choice([(420, 480), (900, 470), (1370, 490), (480, 540), (0, 1440), (725, 200), (7 * 60 + 3, 333)])
        s0 = rng.choice([0, 0, 0, 60, 300])
        span = (start + s0, max(0, total - s0 - rng.choice([0, 0, 90, 7])))
        chosen = sorted(rng.sample(range(len(rows)), rng.randint(1, len(rows))))
        window = rng.choice([None, (start, start + total)])
        from_start = rng.random() < 0.3
        plan = ts.plan_breaks(rows, chosen, shift_start=start, shift_total=total, span_start=span[0], span_total=span[1], from_start=from_start, shift_window=window)
        mine = [rows[i] for i in chosen]
        before = rng.choice([None, ("", ""), ("A000001", "V1"), ("b000002", "")])
        kinds = ts.lot_runs(mine, before)
        raw = rng.choice([None, {"ex": "1.3", "setup": 2, "vc": 1}, {"ex": 1, "setup": "１．２５", "vc": "x"}, {"ex": "0.5", "setup": "1.005", "vc": 5}, {"ex": 1.37, "setup": 1.123, "vc": "1e0"}])
        factors = ts.Factors.read(raw)
        reasons = []
        for code, label in rng.choice([[], [("D", "段取り"), ("V", "VC交換"), ("ア", "段取り変更"), ("イ", "ＶＣ　交換")], [("", "段取"), (" d ", "段取り替え")]]):
            one = reason()
            one.code, one.label = code, label
            reasons.append(one)
        stops = ts.stop_kinds({"x": reasons})
        weights, weighted = ts.pack_weights([ts.row_packs(r) for r in mine])
        weights, notes = ts.adjust_weights(weights, mine, kinds, factors, stops)
        costs = [ts.row_stop_minutes(r) for r in mine]
        pins = [(n, a, b) for n, a, b, _r in plan.pins]
        rests = rng.choice([plan.skip, plan.skip, []])
        case |= {"split": {"start": start, "total": total, "span": span, "chosen": chosen, "window": window, "from_start": from_start, "before": before, "factors": raw, "reasons": [[r.code, r.label] for r in reasons], "with_rests": rests is plan.skip,
                           "slots": [[s.begin, s.end, s.at, s.length, len(s.present)] for s in plan.slots], "skip": plan.skip, "pins": pins, "rests": [[r.index, float(r.minutes), r.slot] for r in plan.rests],
                           "kinds": [[k.lot, k.ex, k.change, k.vc_change] for k in kinds], "read": factors.as_dict(), "weights": [str(w) for w in weights], "weighted": weighted, "notes": notes,
                           "plan": told_plan(ts.split(costs, span[1], rests=rests, weights=weights, origin=span[0])),
                           "pinned": told_plan(ts.split_pinned(costs, span[1], pins=pins, rests=rests, weights=weights, origin=span[0])),
                           "filled": [ts.is_filled(r) for r in rows], "free": [ts.free_slot(r) for r in rows], "clock": ts.clock(span[0], 777)}}
        cases.append(case)
    return {"cases": cases, "stamps": [[h, mi, *wt.stamp(datetime(2026, 8, 1, h, mi))] for h in (0, 9, 23) for mi in range(60)]}


# ==================================================================
# 日5 直を確かめる・係数を数え直す
# ==================================================================
def typed_page(rng, m, key, sound):
    """1ページ。`sound` なら、朝から順に打った形。"""
    head = m.models.HeaderRecord(*key, worker="人1", day_shift=rng.choice(["", "", "有", "無"]), lot_count=rng.choice(["", "1"]), coefficient_lot_count=rng.choice(["", "1.0"]))
    rows, clock = [], rng.choice([420, 420, 510, 900, 1370])
    for n in range(1, rng.choice([1, 3, 6, 12]) + 1):
        d = m.models.DetailRecord(*key, row_no=n)
        cells = {k.lower(): v for k, v in entry_row(rng).items()}
        if sound:
            span = rng.choice([5, 30, 60, 90, 480, 500])
            cells |= dict(zip(("kz", "kh", "sz", "sh"), (f"{v:02}" for v in (clock % 1440 // 60, clock % 60, (clock + span) % 1440 // 60, (clock + span) % 60))))
            clock += span
            for k in ("s", "th", "ss", "ths", "sth", "tht", "s4", "th4", "s5", "th5", "break_range"):
                cells[k] = ""
            if rng.random() < 0.3:
                rest = min(span, 60)
                cells |= {"s": rng.choice(["0", "０"]), "th": str(rest), "break_range": rng.choice(["", f"{(clock - rest) % 1440 // 60}:{(clock - rest) % 60:02}〜{clock % 1440 // 60}:{clock % 60:02}"])}
            if rng.random() < 0.3:
                cells |= {"ss": rng.choice(["ア", "D", "無い"]), "ths": rng.choice(["10", "7.5"])}
        for k, v in cells.items():
            setattr(d, k, v)
        d.tim = rng.choice(["", "30", "57.5", "200", "x"])
        d.others1 = rng.choice(["", "U1", " U2 ", "U3"])
        d.keisu = rng.choice(["", "", "1.0", "1.5"])
        d.reason = rng.choice(["", "", "わけ"])
        rows.append(d)
    if rng.random() < 0.1:
        rows = [m.models.DetailRecord(*key, row_no=1, kz="07", kh="00")]
    return head, rows


def entry_shift(rng, many):
    m = nippou_parts()
    for name, full in (("shift_check", "services.shift_check"), ("load_factor", "services.load_factor"), ("local_backup", "services.local_backup"), ("shift_rows", "logic.shift_rows"), ("follower", "follower")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    pages, now, asked = m.repository.NippouRepository, {"ask": False, "at": None}, []
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: now["at"])})

    def order(what, limit=None, wait_sec=None, **given):
        asked.append((what, given))
        raise HandAsked

    row = m.shift_rows.ShiftRow
    scenes = []
    for n in range(120 if many else 12):
        root = fresh("entry")
        line, other = rng.choice(["機側", "機側", "NS1", "AIM", "HVC"]), n % 4 == 3
        now["at"] = datetime(2026, 8, 4, 9, 0, n % 60)
        repo, kept = pages(m.connection.connect(root / "手元.db")), pages(m.connection.connect(root / "控え.db"))
        with (mock.patch.object(m.repository, "datetime", stopped), mock.patch.object(m.repository, "this_pc", lambda: "PC-1"), mock.patch.object(m.load_factor, "this_pc", lambda: "PC-1"),
              mock.patch.object(m.load_factor, "_not_own", lambda _l: other), mock.patch.object(m.local_backup, "path_for", lambda _l: root / ("控え.db" if n % 8 == 3 else "無い.db" if n % 24 == 7 else "壊れ.db")),
              mock.patch.object(pages, "by_exe", lambda self: now["ask"]), mock.patch.object(m.follower, "order", order), mock.patch.object(m.follower, "ask", order), mock.patch.object(m.follower, "homes", lambda p: [str(p)])):
            (root / "壊れ.db").write_bytes(b"x" * 5000)
            shifts = [row("1", "07:00", "15:00"), row("2", "15:00", "22:50"), row("3", "22:50", "7:00"), row("昼", "08:00", "17:00")][:rng.choice([4, 4, 3, 0])]
            shifts += rng.choice([[], [row("4", "8:30", "17:15", (), 30, 90), row("5", "20:30", "05:15", ("機側",), 0, 120)], [row("1", "06:30", "x", (line,)), row("4", "9:00", "18:00", (line,), 10, 0)]])
            repo.replace_shift_rows(shifts)
            keys = [(f"2026年8月{d}日", line, sh, p) for d in (1, 2) for sh in ("1直", "2直", "3直", "4直", "日勤") for p in (1, 2)]
            for key in sorted(rng.sample(keys, rng.randint(3, 9))):
                repo.save(*typed_page(rng, m, key, rng.random() < 0.7), test=rng.random() < 0.05)
            for key in rng.sample(keys, 3):
                kept.save(*typed_page(rng, m, key, True), test=False)
            tables = {"手元": hand_rows(root / "手元.db"), "控え": hand_rows(root / "控え.db")}
            steps = []
            for _ in range(30 if many else 12):
                have = sorted(repo.list_keys())
                key = rng.choice(have) if rng.random() < 0.9 else rng.choice(keys)
                shift, codes = key[:3], rng.choice([None, ["0", "ア", "D", "Ｖ"], []])
                table = rng.choice([{}, {"U1": 1.3, "U2": 0.8}, {"U1": 2, "U3": 0.25}])
                page = typed_page(rng, m, key, rng.random() < 0.5)
                if rng.random() < 0.3 and (saved := repo.load(*key)):
                    page = saved                                                     # 画面が保存したまま
                admin, skip = rng.random() < 0.3, rng.random() < 0.3
                screen = m.shift_check.ScreenPage(key[3], *page)
                act, work = rng.choice([
                    ("run", lambda: m.shift_check.run(repo, *shift, skip=skip, admin=admin, codes=codes).as_dict()),
                    ("run", lambda: m.shift_check.run(repo, *shift, skip=skip, admin=admin, codes=codes, screen=screen).as_dict()),
                    ("save", lambda: m.shift_check.run_for_save(repo, *key, page[1], day_work=page[0].day_shift == "有", admin=admin, codes=codes).as_dict()),
                    ("factor", lambda: (lambda a: [a.as_dict(), a.pages, a.written])(m.load_factor.recalculate(repo, *shift))),
                    ("following", lambda: m.load_factor.recalculate_following(repo, *shift))])
                trouble = "届きません" if rng.random() < 0.15 else ""
                with (mock.patch.object(m.shift_check, "known_stop_codes", lambda: {"0", "ア", "D"}), mock.patch.object(m.load_factor, "_factors_checked", lambda: ({} if trouble else table, trouble))):
                    asked.clear()
                    now["ask"] = True
                    try:
                        work()
                    except HandAsked:
                        pass
                    finally:
                        now["ask"] = False
                    before = hand_rows(root / "手元.db")
                    step = {"act": act, "told": said(work)}
                    if asked:
                        asked[0][1].pop("places")
                        step |= {"what": asked[0][0], "given": json.loads(json.dumps(enc(no_place(asked[0][1], root))))}
                    after = hand_rows(root / "手元.db")
                    step["after"] = {k: v[2] for k, v in after.items() if before[k] != v}
                    steps.append(step)
        scenes.append({"now": now["at"].isoformat(), "tables": tables, "steps": steps})
        repo.conn.close(), kept.conn.close()
    return {"scenes": scenes}


def typed_screen(rng, m, pm, key, rows, head) -> dict:
    """画面から届く形。保存した中身に、打ちかけ・打ちまちがいを混ぜる。"""
    state = pm.from_records(head, rows) if rng.random() < 0.97 else pm.empty_state()
    sheet = {str(r): {k: v for k, v in values.items() if v or rng.random() < 0.2} for r, values in state.rows.items()}
    sheet = {r: v for r, v in sheet.items() if v or rng.random() < 0.5}
    if rng.random() < 0.3:
        cells = sheet.setdefault(str(rng.randint(1, 12)), {})
        for name in rng.sample(list(entry_row(rng)), 3):
            cells[name] = entry_row(rng)[name]
    checks = {**state.hdch, **state.checkbox}
    for name in rng.sample(sorted(checks), 3):
        checks[name] = rng.random() < 0.5
    payload = {"rows": sheet, "header": {k: v for k, v in state.header.items() if v}, "checks": checks}
    if state.day_shift or rng.random() < 0.3:
        payload["day_shift"] = state.day_shift
    return payload


def entry_screen(rng, many):
    """入力画面の要求を、本物の画面の口から送る。頼む中身(given)と、そのときの Python の答え。"""
    with tool_modules("nippou"):
        return _entry_screen(rng, many)


def entry_fill(rng, many):
    """ロットの自動入力・全停入力・「よく使う」停止・自動の割り振り。"""
    with tool_modules("nippou"):
        return _entry_screen(rng, many, more=True)


LOT_COILS = ["ﾛｯﾄ番号", "当工程設計_縦割数", "当工程設計_横割数", "BOX設計_縦割数", "BOX設計_横割数", "BOX実績_作業開始_日付"]
LOT_NOTES = ["包装仕様NO", "コメント", "備考", "形状", "フラグ", "用途コード", "厚下", "厚上", "板幅下", "板幅上", "板丈下", "板丈上", "納入先", "取引先"]


def lot_masters(rng, root):
    """仕掛・コイル割り数・包装仕様の注意。(読む場所の設定, ファイルの中身)"""
    for folder in ("写し", "一つ目", "二つ目"):
        (root / folder).mkdir()
    how = lambda good: rng.choice(["ある"] * good + ["無い", "壊れた", "表が無い"])                          # noqa: E731
    lots, paths = [n for n in GW_LOTS if len(n) == 7], {}
    for name, columns, make in (("SIKALOT", GW_LOT_COLUMNS, lambda: [gw_lot_row(rng, lot, False) for lot in lots if rng.random() < 0.9]),
                                ("SIKAHIKI", ["ﾛｯﾄ番号", "受注番号", "引当番号", "引当数量", "引当調整NO"], lambda: [[lot, rng.choice([*GW_ORDERS, " J1", "AB1", None]), rng.choice(["2", "10", 1, None]), rng.choice(["5枚", 30.0, None]), rng.choice([None, "調1"])] for lot in lots for _ in range(rng.choice([0, 1, 1, 1, 2, 3]))]),
                                ("SIKAODR", GW_ORDER_COLUMNS, lambda: [[*gw_order_row(rng, order)[:-1], rng.choice(["E", "1", "", None])] for order in (*GW_ORDERS, "AB1") if rng.random() < 0.9])):
        paths[name] = [root / "一つ目" / f"{name}.sqlite3", root / "二つ目" / f"{name}2.db"][:rng.choice([1, 2, 2])]
        for index, path in enumerate(paths[name]):
            gw_source(rng, path, columns, make(), how(9))
    paths["コイル"] = [root / "一つ目" / rng.choice(["LS4LOT.sqlite3", "ls4lot.db", "SUB.sqlite3"]), root / "二つ目" / rng.choice(["割り数.sqlite3", "LS4LOT.db"])][:rng.choice([1, 2])]
    for path in paths["コイル"]:
        gw_source(rng, path, LOT_COILS, [[lot, *(rng.choice([1, "2", 3.0, None, " 4 "]) for _ in range(4)), rng.choice(["2026/8/1", "2026-08-03 10:00", "2026-07-31", "2026/08/2", None, "x", "2026.8.3"])] for lot in lots for _ in range(rng.choice([0, 1, 2, 3]))], how(6))
        if path.is_file() and rng.random() < 0.3 and path.read_bytes()[:3] == b"SQL":
            conn = sqlite3.connect(path)
            conn.execute(f'ALTER TABLE "{conn.execute("SELECT name FROM sqlite_master").fetchone()[0]}" RENAME TO "実績"')
            conn.commit()
            conn.close()
    heavy = paths["資材"] = root / "一つ目" / "梱包資材マスタ.sqlite3"
    if rng.random() < 0.9:
        conn = sqlite3.connect(heavy)
        flags = ["", "", "用途コード", "寸法", "納入先", "取引", "納入", "取引先", "用途コード 寸法", "納入先取引先", "寸法納入先", "納入先ほか", "？", None]
        names = ["", "納入", "≠納入", "ABC,≠ほか", "納*1", "*", "得意ｱ", "得意*1,得意ｲ", " , ", "納入ﾊ", None, "≠*"]
        gw_table(conn, "注意_包装仕様", LOT_NOTES, [[number, rng.choice(["上に紙", "角を守る", " 下に板 ", "", None, "上に紙"]), "", rng.choice(["コイル", "板", " コイル ", None]), rng.choice(flags), rng.choice(["H176", "K01", "", None]), *(rng.choice(v) for v in ([0, "0.8", "x", None], [1.5, 9, "3"], [0, 1000, ""], [2000, "1219.5"], [0, 1500.25, None], [3048, "9999"])), rng.choice(names), rng.choice(names)]
                                             for number in ("7P0106", "1P0001") for _ in range(rng.choice([0, 1, 3, 5]))])
        conn.commit()
        conn.close()
    return paths, {str(p.relative_to(root)): sql_rows(p) if p.read_bytes()[:3] == b"SQL" else "壊れた" for p in sorted(root.glob("*つ目/*"))}


def _entry_screen(rng, many, more=False):
    import app as web
    m = nippou_parts()
    (ex, cur, routes, staff, auto) = (importlib.import_module(f"app.{n}") for n in ("entry_exe", "current", "routes.entry", "routes.staff", "auto_time"))
    for name, full in (("shift_rows", "logic.shift_rows"), ("shift_anchor", "logic.shift_anchor"), ("prev", "logic.prev_shift"), ("handover", "services.handover"), ("other", "services.other_terminal"),
                       ("writer", "services.page_writer"), ("stops", "access_bridge.stop_master"), ("users", "user_settings"), ("day_csv", "services.day_csv"), ("nsv", "services.nippou_service"),
                       ("desk", "services.exe_desk"), ("gw_master", "access_bridge.gw_master"), ("note_master", "access_bridge.pack_note_master"), ("source_db", "source_db"), ("pm", "presenters.entry"), ("pushes", "services.push_history"), ("shift_check", "services.shift_check"), ("backup", "services.local_backup"), ("access", "services.access_rights")):
        setattr(m, name, importlib.import_module(f"nippou.{full}"))
    reason = lambda c, n: SimpleNamespace(code=c, label=n)                                               # noqa: E731
    stops = {"停止内訳_1": [reason("0", "休憩"), reason("ア", "段取り"), reason("D", "VC交換")], "停止内訳_2": [reason("V", "清掃"), reason("イ", "その他")]}
    now = {"at": datetime(2026, 8, 4, 9, 0)}
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: now["at"])})
    today = type("today", (date,), {"today": classmethod(lambda cls: now["at"].date())})
    made, row, scenes = web.create_app(token="t", port=0), m.shift_rows.ShiftRow, []
    made.config["READY"] = True
    client = made.test_client()
    held, calls, views, pressed, mark = {}, [], [], [], {}

    def ask(act, payload=None, wait_sec=None, **given):
        calls.append(json.loads(json.dumps({"act": act, "payload": payload or {}, **ex._given(), **given})))

    def snap():
        ctx = ex._context()
        where = held["overdue"]
        return {"ctx": {k: ctx[k] for k in ("line", "maru_sub", "anchor", "recall")}, "pressed": [list(p) for p in pressed],
                "overdue": where.read_text(encoding="utf-8") if where.is_file() else None, "gate": [list(k) for k in m.prev.gate().marked()]}

    def asked_gate(key):
        """保存の前に確かめた「前の直」。Python は要求1つの覚え(`routes._handover`)に置き、同じ返事の画面でも使う。"""
        from flask import g as asked
        found = [getattr(asked, name) for name in asked if name.startswith(f"handover:{tuple(key[:3])}:False:")]
        return {"key": list(key[:3]), "told": found[0].as_dict()} if found else None

    def gate(name, plain, tell):
        def run(*args, **kwargs):
            got = plain(*args, **kwargs)
            if isinstance(got, tuple) and hasattr(got, "_fields"):
                mark.update(go=json.loads(json.dumps(tell(got))), **snap())
            return got
        return mock.patch.object(routes if hasattr(routes, name) else staff, name, run)

    true_view = routes._view

    def view(*args, **kwargs):
        at = len(calls)
        got = true_view(*args, **kwargs)
        views.append({"given": calls[at], "told": json.loads(json.dumps(got)), "late": "go" in mark})
        return got

    with contextlib.ExitStack() as stack:
        put = lambda *a: stack.enter_context(mock.patch.object(*a))                                       # noqa: E731
        stack.enter_context(mock.patch.dict(os.environ, {"COMPUTERNAME": "PC_1"}))                         # 作る計算機の名前を入れない
        numbers = iter(range(1, 10 ** 9))
        put(m.pushes, "uuid", SimpleNamespace(uuid4=lambda: SimpleNamespace(hex=f"{next(numbers):032x}")))    # 履歴の番号を、毎回同じにする
        for name, module in list(sys.modules.items()):
            if name.split(".")[0] in ("app", "nippou") and getattr(module, "datetime", None) is datetime:
                put(module, "datetime", stopped)
        put(m.handover, "date", today), put(ex, "ask", ask), put(routes, "_view", view), put(routes, "_scan_other_terminal", lambda *a: None)
        put(routes, "log_button_click", lambda name, line="", extra="": pressed.append((name, line, extra)))
        put(web, "get_db", lambda: held["conn"]), put(m.repository, "this_pc", lambda: "PC-1"), put(m.stops, "load_all_categories", lambda *a, **k: stops)
        put(m.work_context, "stored_terminal_line", lambda: held["decided"]), put(m.agg_exclude, "load", lambda **k: held["rules"]), put(m.day_csv, "refusal", lambda line: "ほか")
        put(m.work_context, "terminal_line_note", lambda: held["note"]), put(m.access, "is_administrator", lambda: held["right"]), put(routes, "_export_daily_csv", lambda *a: None)
        put(cur, "time_split_button", lambda which: held["buttons"][which]), put(routes, "time_split_button", lambda which: held["buttons"][which]), put(m.handover, "overdue_path", lambda: held["overdue"])
        users, factors = m.users.get, m.config.KEY_TIME_SPLIT_FACTORS
        put(m.users, "get", lambda key, *a: held["factors"] if key == factors else users(key, *a))
        true_take = m.handover.take_over
        put(m.handover, "take_over", lambda repo, **k: (mark.update(go={"worker": k["worker"], "key": list(k["current_key"]), "count": len(m.handover.left_behind(repo, current_key=k["current_key"], admin=k["admin"]))}, **snap()), true_take(repo, **k))[1])
        stack.enter_context(gate("_save_gate", routes._save_gate, lambda g: {"state": ex.state_json(g.state), "key": g.key, "problem": ex.problem_json(g.problem), "current": g.current, "gate": asked_gate(g.key)}))
        stack.enter_context(gate("_new_page_gate", routes._new_page_gate, lambda g: {"state": ex.state_json(g.state), "key": g.key}))
        stack.enter_context(gate("_spread", routes._spread, lambda g: {"key": g.shift, "screen_key": g.screen_key, "state": ex.state_json(g.state), "problem": ex.problem_json(g.problem),
                                                                     "save": [{"page": n, "state": ex.state_json(s)} for n, s in g.save], "summary": g.summary, "message": g.message, "extra": g.extra}))
        stack.enter_context(gate("_all_stop_gate", staff._all_stop_gate, lambda g: {"state": ex.state_json(g.state), "key": g.key}))
        if more:
            base_settings, where, times = m.config.SETTINGS, {}, []
            settings = type("Settings", (), {"__getattr__": lambda self, name: where[name] if name in where else getattr(base_settings, name)})()
            for module in (m.desk, m.gw_master, m.note_master):
                put(module, "SETTINGS", settings)
            put(m.source_db, "copy_dir", lambda: held["root"] / "写し"), put(m.source_db, "COPY_RETRY_WAIT_SEC", 0), put(m.gw_master, "READ_RETRY_WAIT_SEC", 0)
            put(ex, "lot", lambda payload: ask("lot", payload, gw=m.desk.lot_places()))
            true_sum = routes._recalculate
            put(routes, "_recalculate", lambda state, *a, **k: (true_sum(state, *a, **k), times.append(ex.state_json(state)))[0])
        ways = {"open": "/", "lot": "/api/entry/lot", "all-stop": "/api/formstop/execute", "state": "/api/entry/state", "check": "/api/entry/check", "mark": "/api/entry/mark", "save": "/api/entry/save", "newpage": "/api/entry/newpage", "pick-shift": "/api/entry/pick-shift",
                "start-next": "/api/entry/start-next", "handover": "/api/entry/handover", "prev-shift-ack": "/api/entry/prev-shift-ack", "key": "/api/shift/key", "verify": "/api/entry/verify",
                "distribute-times": "/api/entry/distribute-times", "distribute-lot": "/api/entry/distribute-lot"}
        for n in range(160 if many else 14):
            root = fresh("screen")
            files = {}
            if more:
                held["root"] = root
                found, files = lot_masters(rng, root)
                where.update(gw_lot_master_paths=found["SIKALOT"], gw_hiki_master_paths=found["SIKAHIKI"], gw_order_master_paths=found["SIKAODR"], gw_coil_master_paths=found["コイル"], gw_material_master_path=found["資材"], pack_note_table="注意_包装仕様", gw_shared_table_name="仕掛", access_backend="cscript")
                m.source_db.forget()
            held["conn"], held["overdue"] = m.connection.connect(root / "手元.db"), root / "放置.json"
            repo = m.repository.NippouRepository(held["conn"])
            line = ["機側", "L-1", "AIM", "中板", "NS1", "機側", "トット", "LVC"][n % 8]
            shifts = [row("1", "07:00", "15:00"), row("2", "15:00", "22:50"), row("3", "22:50", "7:00"), row("昼", "08:00", "17:00")][:rng.choice([4, 4, 4, 3, 0])]
            shifts += rng.choice([[], [], [row("4", "8:30", "17:15", (line,), 30, 90), row("5", "20:30", "05:15", (line,), 0, 120)], [row("1", "06:30", "x", (line,))]])
            repo.replace_shift_rows(shifts)
            base = now["at"] = datetime(2026, 8, 4, rng.choice([0, 6, 7, 8, 9, 12, 14, 15, 16, 22, 23]), rng.choice([0, 1, 30, 49, 50, 55]), n % 60)
            days = [f"2026年{d.month}月{d.day}日" for d in (base - timedelta(days=k) for k in (0, 1, 2, 5, 20))]
            names = ["1直", "2直", "3直", "4直", "日勤"]
            keys = [(d, line, s, p) for d in days for s in names for p in (1, 2)] + [(days[0], "HVC", "1直", 1)]
            held["decided"] = "" if n % 14 == 9 else line
            m.work_context.reset()
            ctx = m.work_context.get_context()
            ctx.line = ctx.terminal_line = line
            ctx.maru_sub = ctx.terminal_maru_sub = "3" if line == "中板" else ""
            calc = m.shift_rows.calculator_for_line(repo.get_shift_rows(), line)
            at = ctx.current_key(calc)
            full = lambda key: typed_page(rng, m, key, True)                                             # noqa: E731
            for key in rng.sample(keys, rng.randint(2, 7)) + [(*at, p) for p in range(1, rng.choice([1, 2, 3, 6]))]:
                repo.save(*full(key), test=rng.random() < 0.05)
            have = sorted(repo.list_keys())
            for key in rng.sample(have, len(have) // 2):
                repo.conn.execute("UPDATE daily_header SET dirty=0 WHERE report_date=? AND line=? AND shift=? AND page=?", key)
            for key in rng.sample(have, rng.randint(0, min(3, len(have)))):
                for hour in range(rng.randint(1, 3)):
                    repo.conn.execute("INSERT INTO push_history (id, line, report_date, shift, pressed_at, worker, pressed_by, result) VALUES (?,?,?,?,?,?,?,?)",
                                      (f"{key}{hour}", key[1], key[0], key[2], f"2026-08-0{rng.randint(1, 4)}T0{hour}:05:00", "人1", rng.choice(["", "人2　様", "(自動確定)"]), rng.choice(["送れた", "送るもの無し", "一部送れなかった", "送れなかった", "止めた"])))
                if rng.random() < 0.5:
                    repo.record_handover(*key[:3], taken_by="人3", findings="")
            for key in rng.sample(have, rng.randint(0, 2)):
                repo.conn.execute("INSERT OR REPLACE INTO backfill (report_date, line, shift, page, opened_at, terminal, note) VALUES (?,?,?,?,?,?,?)", (*key, "2026-08-04T08:00:00", rng.choice(["PC-1", ""]), rng.choice(["", "出し忘れ"])))
            if more:                                                                            # 前の直から続くロット
                repo.conn.execute("UPDATE daily_detail SET lot=CASE WHEN row_no%3=1 THEN 'N7131T0' WHEN row_no%5=0 THEN 'A123456' ELSE '' END WHERE row_no%2=? OR page=1", (n % 2,))
            repo.conn.commit()
            tables, steps = hand_rows(root / "手元.db"), []
            for _ in range(24 if many else 10):
                now["at"] = base + timedelta(minutes=rng.choice([0, 0, 1, 5, 60, 500]), seconds=rng.randint(0, 30))
                have = sorted(repo.list_keys()) or keys[:1]
                ctx.admin, held["right"] = rng.random() < 0.15, rng.random() < 0.1
                held["note"] = "" if held["decided"] else "まだ決めていません"
                held["buttons"] = {"shift": rng.random() < 0.9, "lot": rng.random() < 0.9}
                held["factors"] = rng.choice([None, {"ex": 2, "setup": "1.25", "vc": "x"}])
                held["rules"] = m.agg_exclude.Rules(**rng.choice([{}, {}, {}, {"workers": {"人1"}}, {"teams": {"甲"}, "roster": {"人1": "甲", "人2": "乙"}}]))
                ctx.line, ctx.maru_sub = ctx.terminal_line, ctx.terminal_maru_sub
                ctx.recall, ctx.anchor = m.nsv.RecallState(), m.shift_anchor.Anchor()
                if rng.random() < 0.2:
                    k = rng.choice(have)
                    ctx.recall = m.nsv.RecallState(True, *k, was_current=rng.random() < 0.3)
                    ctx.line = k[1]
                if rng.random() < 0.5:
                    d, s = rng.choice([at[::2], at[::2], at[::2], (rng.choice(days), rng.choice(names))])
                    ctx.anchor = m.shift_anchor.start_key((d, line, s), base)
                ctx.service_state.last_autosave = rng.choice([None, now["at"] - timedelta(seconds=rng.choice([5, 59, 61]), milliseconds=500)])
                m.prev.gate().forget(), m.other.reset(), m.writer.reset()
                key = ctx.current_key(cur_calc(ctx, repo, m))
                page = ctx.recall.page if ctx.recall.active else (repo.latest_page(*key) or 1)
                if rng.random() < 0.2:
                    m.prev.gate().mark(*key)
                if rng.random() < 0.3:
                    seen = m.other.Seen([m.other.Page(p, "PC-2", f"2026-08-0{rng.choice([3, 4])}T08:0{p}:00") for p in range(rng.randint(0, 2))], m.other.Page(1, "PC-2", "2026-08-04T08:09:00"), rng.choice([1.0, 3.0]))
                    m.other._seen[key] = seen
                if rng.random() < 0.15:
                    m.other._replaced[key] = m.other.Replaced("PC-3", "2026-08-04T07:00:00", {1}, 2.0)
                saved = repo.load(*key, page)
                head, rows = saved if saved and rng.random() < 0.5 else full((*key, page))
                payload = typed_screen(rng, m, m.pm, key, rows, head)
                if rng.random() < 0.2:
                    payload["header"]["worker"] = rng.choice(["", " ", "人2", "人1・人2"])
                if rng.random() < 0.8:
                    spot = {"report_date": key[0], "shift": key[2], "page": page, "line": key[1]}
                    spot |= rng.choice([{}, {}, {}, {}, {"page": page + 1}, {"page": str(page)}, {"page": "x"}, {"shift": rng.choice(names)}, {"report_date": days[1]}, {"line": "HVC"}, {"line": ""}])
                    if rng.random() < 0.4:
                        m.writer._WRITTEN_ASIDE[(*key, page)] = 50.0
                        spot["loaded"] = rng.choice([49.5, "60.25", "x", 50.0, None, ""])
                    payload["opened"] = spot
                act = "" if more else rng.choice(["open", "state", "state", "state", "state", "check", "mark", "save", "save", "save", "save", "save", "newpage", "newpage", "pick-shift", "start-next", "handover", "prev-shift-ack", "key", "verify", "verify",
                                  "distribute-times", "distribute-times", "distribute-lot", "distribute-lot"])
                if act == "newpage" and rng.random() < 0.8:                                    # 12行 打ち終えた紙
                    payload["rows"] = full_sheet(rng)
                    payload["confirm"] = rng.random() < 0.7
                if act == "state":
                    extra = {"row": rng.choice([1, 2, 5, 12, 13, "3"]), "changed": rng.choice(["MAI", "TUT", "CON", "KEN", "WEI", "SH", "LOT", ""]), "carried": [2, "3", 99],
                             "stamp": {"row": rng.choice([1, 3, 12, 0, "2"]), "which": rng.choice(["start", "end", "shift_end", "x"])}, "copy_above": {"row": rng.choice([1, 2, 3, 6])}, "redo_weight": rng.choice([[1, 2], []]),
                             "fill_packs": rng.choice([True, {"row": 2}])}
                    payload |= {k: extra[k] for k in rng.sample(sorted(extra), rng.randint(0, 4))}
                elif act == "check":
                    payload["name"] = rng.choice([*payload["checks"], "無い"])
                elif act == "mark":
                    payload |= {"key": rng.choice(["ear", "ex", "store", "無い"]), "row": rng.choice([1, 2, "3", 12, 13, "x"])}
                elif act == "save":
                    payload |= rng.choice([{}, {}, {}, {"silent": True}, {"draft": True}])
                    if rng.random() < 0.3:
                        payload["shift_choice"] = rng.choice(["opened", "current", "x"])
                    if rng.random() < 0.1:
                        payload["rows"] = {}
                elif act == "pick-shift":
                    found = cur_calc(ctx, repo, m).candidates(now["at"], ctx.force_day_shift())
                    c = rng.choice(found) if found and rng.random() < 0.8 else None
                    payload = {"report_date": m.nsv.format_business_date(c.business_date), "shift": c.shift} if c else {"report_date": days[0], "shift": "1直"}
                elif act == "handover":
                    payload = rng.choice([{}, {"worker": " 人4 "}])
                elif act == "verify" and rng.random() < 0.3:
                    payload |= {"report_date": rng.choice(days), "shift": rng.choice(names)}
                elif act.startswith("distribute"):
                    payload["rows"] = spread_sheet(rng, payload["rows"])
                    payload |= {"dry_run": rng.random() < 0.3, "focus_row": rng.choice([1, 2, 3, "4", "x", None, 12])}
                if more:
                    act, late_key = rng.choice(["lot"] * 7 + ["all-stop", "all-stop", "frequent", "auto", "auto"]), list(rng.choice(have)[:3])
                    if act == "lot":
                        at_row = rng.choice([1, 2, 5, 12, "3", 0, "x"] if rng.random() < 0.2 else [1, 2, 5, 12])
                        payload["row"] = at_row
                        payload["rows"].setdefault(str(at_row), {})["LOT"] = rng.choice(["N7131T0", "N7131T0", " A123456 ", "A123456", "Z999999", "G1", ""])
                        payload |= rng.choice([{}, {}, {"hiki_no": rng.choice(["2", "10", "1", "9", ""])}])
                    elif act == "all-stop":
                        payload = {"reason": rng.choice(["清掃", " 段取り", "無い名前", ""]), "code": rng.choice(["V", "", "ア", "99"]), "worker": rng.choice(["人1", "人1・人2", " 人3 ", "人1", ""])}
                    elif act == "auto":
                        held["rules"] = m.agg_exclude.Rules(workers={"人1", "人2"})
                        if rng.random() < 0.8:
                            repo.conn.execute("UPDATE daily_header SET worker='人1' WHERE report_date=? AND line=? AND shift=?", late_key)
                            repo.conn.commit()
                calls.clear(), views.clear(), pressed.clear(), mark.clear()
                held["overdue"].unlink(missing_ok=True)
                before = hand_rows(root / "手元.db")
                token = {"X-Tool-Token": "t", "Host": "127.0.0.1"}
                args = {k: v for k, v in (payload.get("opened") or {}).items() if v is not None}
                if act in ("frequent", "auto"):
                    with made.test_request_context():
                        if act == "frequent":
                            go = [c["code"] for c in routes._frequent_stops(ctx.line, routes._stop_choices())]
                        else:
                            skip = not auto.shift_is_auto(repo, *late_key)
                            pages_at = repo.saved_pages(*late_key)
                            times.clear()
                            notes = auto.fill([late_key])
                            go = {"skip": True} if skip else {"note": notes[0]} if notes else {}
                            if times:
                                go["save"] = [{"page": p, "state": s} for p, s in zip(pages_at, times, strict=True)]
                    place = lambda v: json.loads(json.dumps(enc(no_place(v, root))))                         # noqa: E731
                    after = hand_rows(root / "手元.db")
                    steps.append({"now": now["at"].isoformat(), "given": place(calls[0]), "told": place({"go": go}), **place(snap()), "views": [], "before": {"daily_header": before["daily_header"][2]} if act == "auto" else {}, "after": {k: v[2] for k, v in after.items() if before[k] != v}})
                    continue
                got = client.get(ways[act], query_string=args if act == "key" else {}, headers=token) if act in ("open", "key") else client.post(ways[act], json=payload, headers=token)
                given = calls[0] if calls and calls[0]["act"] == act else None
                if given is None:
                    raise AssertionError((act, got.status_code, got.get_data(as_text=True)[:300]))
                late = [v for v in views if v.pop("late")]
                if "go" in mark:
                    told = {"go": mark.pop("go")}
                    if act == "newpage" and got.status_code != 200 or got.status_code == 500:
                        raise AssertionError(got.get_data(as_text=True))
                else:
                    mark.update(snap())
                    told = {"status": got.status_code, "body": views[-1]["told"] if act == "open" else got.get_json()}
                    if act == "open":
                        late = []
                after = hand_rows(root / "手元.db")
                place = lambda v: json.loads(json.dumps(enc(no_place(v, root))))                         # noqa: E731
                steps.append({"now": now["at"].isoformat(), "given": place(given), "told": place(told), **place(dict(mark)), "views": [place(v) for v in late], "after": {k: v[2] for k, v in after.items() if before[k] != v}})
            scenes.append({"tables": tables, "steps": steps, **({"files": files} if more else {})})
            held["conn"].close()
    m.work_context.reset(), m.prev.gate().forget(), m.other.reset(), m.writer.reset()
    return {"scenes": scenes}


def cur_calc(ctx, repo, m):
    calc = m.shift_rows.calculator_for_line(repo.get_shift_rows(), ctx.line)
    return calc


def full_sheet(rng) -> dict:
    """12行 打ち終えた紙。たまに穴がある。"""
    sheet, clock = {}, 420
    for n in range(1, 13):
        sheet[str(n)] = {"LOT": f"B{n:06}", "MAI": "10", "TUT": "1", "CON": "10", "KZ": f"{clock // 60:02}", "KH": f"{clock % 60:02}", "SZ": f"{(clock + 20) // 60:02}", "SH": f"{(clock + 20) % 60:02}"}
        clock += 20
    if rng.random() < 0.3:
        sheet[str(rng.randint(2, 12))] = {}
    if rng.random() < 0.15:
        sheet["3"]["LOT"] = "B000002"
    if rng.random() < 0.15:
        sheet["4"]["SZ"] = "06"
    return sheet


def spread_sheet(rng, rows) -> dict:
    """割り振る前の紙。ロットと梱包数があり、時刻は打っていない行が多い。"""
    if rng.random() < 0.3:
        return rows
    sheet, lot = {}, 0
    for n in range(1, rng.choice([2, 4, 7, 12]) + 1):
        lot += rng.random() < 0.5 or n == 1
        cells = {"LOT": f"C{lot:06}" if rng.random() < 0.6 or n == 1 else "", "MAI": rng.choice(["10", "50", ""]), "TUT": rng.choice(["1", "2"]), "VC": rng.choice(["", "V1", "V2"]), "ET": rng.choice(["", "", "EX"])}
        if rng.random() < 0.25:
            cells |= rng.choice([{"S": "0", "TH": "60", "break_range": "12:00〜13:00"}, {"S": "0", "TH": "10"}, {"S": "ア", "TH": "30"}, {"S": "0", "TH": "60"}, {"S": "0", "TH": "30", "SS": "V", "THS": "10", "STH": "V", "THT": "5", "S4": "V", "TH4": "5", "S5": "V", "TH5": "5"}])
        if rng.random() < 0.3:
            hour = rng.randint(7, 14)
            cells |= {"KZ": f"{hour:02}", "KH": "00", "SZ": f"{hour:02}", "SH": "40"}
        sheet[str(n)] = cells
    return sheet


def json_reading(rng, many):
    """`json.loads` の答えと、読めないときの断りの文(3.13 で変わった「余分なカンマ」は見ない)。"""
    words = ['{', '}', '[', ']', ',', ':', '"', '"a"', '"あ\\n"', '"\\u3042"', '"\\ud83d\\ude00"', '"\\u12"', '"\\x"', '1', '-', '-0', '01', '1.50', '1e3', '1.', '12345678901234567890', 'null', 'true', 'tru', ' ', '\n', '\t', '\x01', '"開い']
    texts = ['', '{"a": 1}', '[1, 2.5, "x"]', '\ufeff{}', '{"a": {"b": [1, {"c": null}]}}\n', '{"a": 1} x', "{'a': 1}", '{"a" 1}', '[1 2]', '{"a": 1, "a": 2}', '[1,\n 2,\n x]', '"\\']
    for _ in range(3000 if many else 250):
        text = json.dumps({rng.choice("abcあ"): rng.choice([1, 2.5, None, True, "字\n\"", [1, [2, {"z": ""}]], {"k": -3}]) for _ in range(rng.randint(0, 3))}, ensure_ascii=rng.random() < .5, indent=rng.choice([None, 1]))
        for _ in range(rng.randint(0, 3)):
            at = rng.randint(0, len(text))
            text = text[:at] + rng.choice(words + [""]) + text[at + rng.randint(0, 2):]
        texts.append(text if rng.random() < .8 else "".join(rng.choice(words) for _ in range(rng.randint(1, 6))))
    out = []
    for text in texts:
        if re.search(r",\s*[}\]]", text) or re.search("[\ud800-\udfff]", text):
            continue
        try:
            got = {"ok": enc(json.loads(text))}
        except ValueError as exc:
            got = {"no": str(exc)}
        if "surrog" not in text and not re.search("[\ud800-\udfff]", json.dumps(got, ensure_ascii=False)):
            out.append([text, got])
    raw = []
    for _ in range(600 if many else 80):
        data = bytearray("あaé😀".encode() * 2)
        for _ in range(rng.randint(0, 2)):
            at = rng.randrange(len(data))
            data[at:at + rng.randint(0, 2)] = bytes(rng.randrange(256) for _ in range(rng.randint(0, 2)))
        try:
            raw.append([bytes(data).hex(), {"ok": bytes(data).decode("utf-8")}])
        except UnicodeDecodeError as exc:
            raw.append([bytes(data).hex(), {"no": str(exc)}])
    return {"読む": out, "字": raw}


def stopping(rng, many):
    """管理者以外停止(`remote_stop.py`)。3台ぶんの端末と、中のツール1つを、同じ共有で動かす。"""
    scenes = []
    for number in range(120 if many else 8):
        root = WORK / f"停止{number}"
        scenes.append(stop_scene(rng, root, 60 if many else 45))
        shutil.rmtree(root)
    return {"場面": scenes}


def stop_scene(rng, root, steps):
    share, now, ids, said = root / "共有", {"wall": 1785800000.25 + rng.randint(0, 99999), "awake": 5000.0}, itertools.count(1), []
    share.mkdir(parents=True)
    fake = SimpleNamespace(time=lambda: now["wall"], monotonic=lambda: now["awake"], sleep=lambda s: None, localtime=time.localtime,
                           strftime=lambda form, at=None: time.strftime(form, at or time.localtime(now["wall"])))
    desks = []
    for i, (pc, app_id, hosted) in enumerate((("PC-KANRI", "portal", False), ("PC-1", "portal", False), ("pc-1", "inspection", True), ("ＰＣ/2", "kanban", False))):
        m = load(f"stop_{i}", "portal", "remote_stop.py")
        mine = root / f"端末{min(i, 3) if i != 2 else 1}"
        m.configure(app={"portal": "日報複合ツール", "inspection": "点検表", "kanban": "看板"}[app_id], app_id=app_id, version="9.9", local_root=mine / app_id, hosted=hosted,
                    bundle_root=root / "一式", logger=SimpleNamespace(**{k: (lambda *a, k=k, **_: said.append([k, a[0] % a[1:]])) for k in ("info", "warning", "debug", "exception")}))
        m.time, m.READ_RETRY_SEC, m.ISSUE_SETTLE_SEC = fake, (), 0.0
        m.uuid = SimpleNamespace(uuid4=lambda: SimpleNamespace(hex=f"番号{next(ids)}"))
        desks.append(SimpleNamespace(m=m, pid=100 + i, env={"ALLTOOLS_PC_NAME": pc, "ALLTOOLS_LOGIN_ID": f"使う人{i}", "ALLTOOLS_LOCAL_DIR": str(mine / "AllTools")}, w=None, left=[], hold=False, kept=None, writing=[], stopped=0, app_id=app_id, hosted=hosted,
                                     flush=rng.random() < .5, extra=rng.choice([0.0, 20.0]), leave=rng.choice([None, [], ["打ちかけ"]])))
    (root / "一式" / "config").mkdir(parents=True)
    mode = rng.choice(["env", "大設定", "配布"])
    if mode == "env":
        for d in desks:
            d.env["ALLTOOLS_REMOTE_STOP_DIR"] = str(share)
    elif mode == "大設定":
        for d in desks:
            place = Path(d.env["ALLTOOLS_LOCAL_DIR"]) / "data"
            place.mkdir(parents=True, exist_ok=True)
            (place / "user_settings.json").write_text(json.dumps({"shared_db_dir": str(share)}, ensure_ascii=False), encoding="utf-8-sig")
    else:
        (root / "一式" / "配布設定").mkdir()
        (root / "一式" / "配布設定" / "統合ツール.json").write_text(json.dumps({"settings": {"shared_db_dir": f" {share} "}}, ensure_ascii=False), encoding="utf-8")
    hide = lambda v: json.loads(json.dumps(v, ensure_ascii=False, default=str).replace(json.dumps(str(root), ensure_ascii=False)[1:-1], PLACE))   # noqa: E731
    out = []

    def files():
        return {str(p.relative_to(root)): p.read_bytes().decode("utf-8", "replace").replace(json.dumps(str(root), ensure_ascii=False)[1:-1], PLACE) for p in sorted(root.rglob("*")) if p.is_file()}

    def watcher(d):
        d.w = d.m.Watcher(lambda: setattr(d, "stopped", d.stopped + 1), lambda: list(d.left) if d.left is not None else [][1], kind="desktop" if d.hosted else "browser", hosted=d.hosted, extra_sec=d.extra, hold=lambda: d.hold,
                          before_force=(lambda: list(d.kept)) if d.kept is not None else None, writing=lambda: list(d.writing), on_leave=(lambda: list(d.leave)) if d.leave is not None else None, flush=d.flush, clock=fake.monotonic)
        d.m._watcher = d.w

    before = plain = files()
    request = share / "日報複合ツール_管理者以外停止" / "お願い.json"
    for _ in range(steps):
        i = rng.randrange(4)
        d, m = desks[i], desks[i].m
        act = rng.choices(["tick", "issue", "clear", "進む", "残り", "手で", "overview", "startup", "stop_refusal", "screen", "query", "leave", "watch", "restore", "hosted", "force", "hurry", "spare"],
                          [30, 7, 4, 16, 8, 5, 5, 4, 3, 5, 6, 3, 4, 3, 5, 3, 3, 1])[0]
        arg, got = None, None
        if act == "進む":
            arg = rng.choice([1, 5, 29, 31, 60, 61, 120, 299.5, 300, 301, 2000])
            now["wall"] += arg
            now["awake"] += arg
        elif act == "残り":
            arg = {"left": rng.choice([[], [], ["送っていない操作 3 件"], ["打ちかけ", " ", "取り込み"], None]), "hold": rng.random() < .2, "kept": rng.choice([None, [], ["打ちかけは手元に置きました"]]), "writing": rng.choice([[], [], ["日報を共有へ保存"]])}
            d.left, d.hold, d.writing = arg["left"], arg["hold"], arg["writing"]
            if d.w is None:
                d.kept = arg["kept"]
        elif act == "手で":
            arg = rng.choice(["", "{", "[]", '{"active": true}', '{"active": "はい", "by_pc": "pc-1", "grace_sec": "30"}', '{"active": 1, "id": 5, "reason": null, "created_at": "1785800000"}', '{"active": false}', '{"active": "no"}',
                              '{"active": true, "id": "手", "grace_sec": 600, "by_pc": "ＰＣ-ｋａｎｒｉ", "by_login": "k", "reason": "試し", "created_at": 1e30}', None, "無い共有"])
            if arg is None:
                request.unlink(missing_ok=True)
            elif arg == "無い共有":
                share.rename(root / "隠す") if share.is_dir() else (root / "隠す").rename(share)
            elif share.is_dir():
                request.parent.mkdir(exist_ok=True)
                request.write_text(arg, encoding="utf-8", newline="\n")
        elif act == "watch" or (act in ("tick", "leave", "force", "hurry") and d.w is None):
            act = "watch"
        with mock.patch.dict(os.environ, d.env), mock.patch.object(os, "getpid", lambda: d.pid):
            if act == "watch":
                watcher(d)
            elif act == "tick":
                d.w.tick()
            elif act == "issue":
                arg = [rng.random() < .9, rng.random() < .9, rng.choice(["", "更新", " 入れ替え\n", "長" * 250])]
                r = m.issue(*arg)
                got = [r.ok, r.message, r.reason]
            elif act == "clear":
                arg = [rng.random() < .9, rng.random() < .9]
                r = m.clear(*arg)
                got = [r.ok, r.message, r.reason]
            elif act == "overview":
                arg = rng.random() < .8
                got = m.overview(full=arg).to_dict()
            elif act == "startup":
                got = m.startup_block()
            elif act == "stop_refusal":
                got = m.stop_bat_refusal()
            elif act == "screen":
                arg = [rng.choice(["", "頁1", "頁2"]), rng.choice(["[]", '["設定の打ちかけ", " ", 5]', "そのまま", '{"a": 1}', ["一覧"], None])]
                m.screen_report(*arg)
                got = m.screen_left()
            elif act == "query":
                arg = {k: v for k, v in (("remote_stop", rng.choice(["1", "0"])), ("page", rng.choice(["頁1", "頁3"])), ("unsaved", rng.choice(["[]", '["表の打ちかけ"]']))) if rng.random() < .8}
                got = m.from_query(arg)
            elif act == "leave":
                d.w.leave()
                d.w = m._watcher = None
            elif act == "restore":
                for note in m.restore_keeps():
                    m.user_note(note)
            elif act == "hosted":
                arg = rng.choice(["番号1", "番号2", "手", "5"])
                pending, items = m.hosted_left(arg)
                got = [pending, sorted(items), sorted(m.hosted_writing(arg)), m.hosted_keep_failed(arg)]
            elif act == "force":
                got = m.keep_for_force()
            elif act == "hurry":
                d.w.hurry()
            elif act == "spare":
                arg = rng.choice(["番号1", "手", ""])
                m.spare(arg)
        after = files()
        logs, said[:] = [x for x in said if x[0] != "debug" and "失敗しました" not in x[1]], []
        out.append({"desk": i, "act": act, "arg": arg, "got": hide(got), "state": [d.w.state, d.w.detail] if d.w else None, "screen": hide(d.w.screen_state()) if d.w else None, "stopped": d.stopped,
                    "files": {k: after.get(k) for k in sorted({*before, *after}) if before.get(k) != after.get(k)}, "log": hide(logs), "now": [now["wall"], now["awake"]]})
        before = after
    return {"desks": [{"env": hide(d.env), "pid": d.pid, "app": d.m._setup.app, "app_id": d.app_id, "hosted": d.hosted, "flush": d.flush, "extra": d.extra, "leave": d.leave, "local": hide(str(d.m._setup.local_root))} for d in desks], "files": plain, "steps": out}


def calendar_report(rng, many):
    """カレンダーのログから作る、不具合の一覧と「なぜなぜ分析の材料」。前の形の行・Python の例外・読めない字を含む。"""
    with tool_modules("calendar"):
        from calendar_app import log_report as m
    names = ["calendar.client", "calendar.app.uncaught", "calendar.app.request", "calendar.calendar_app.sync_service", "calendar.launcher", "x"]
    head = "Traceback (most recent call last):"
    frames = ['  File "C:\\一式\\tools\\calendar\\calendar_app\\db.py", line 12, in connect', '  File "/usr/lib/python3/sqlite3.py", line 5, in <module>', '  File "/x/app/routes/settings.py", line 77, in theme ', "    conn = open()", '  File "/a/start_app.py", line 9, in main']
    links = ["The above exception was the direct cause of the following exception:", "During handling of the above exception, another exception occurred:"]
    extras = [head, *frames, *links, "", "sqlite3.OperationalError: locked", "OSError: [Errno 13] 断られた", "    場所: a.js:3:7", "場所: b.js", "種類: error", "\t字下げ", "\ufffd 読めない字"]
    scenes = []
    for number in range(150 if many else 6):
        root = WORK / f"記録{number}"
        folders = [root / "logs", root / "共有" / "PC-1"]
        refs, files = [], {}
        for folder in folders:
            folder.mkdir(parents=True)
            for day in rng.sample(range(1, 12), rng.randint(1, 4)):
                lines = [rng.choice(extras)] if rng.random() < .2 else []
                for _ in range(rng.randint(0, 45)):
                    name, when = rng.choice(names), f"2026/12/{day:02} {rng.randrange(24):02}:{rng.randrange(60):02}:{rng.randrange(60):02}"
                    level, told = rng.choice(["DEBUG", "INFO", "INFO", "WARNING", "ERROR", "CRITICAL", "TRACE"]), rng.choice(["画面でエラー: こわれた", "登録しました | 続き", "", "長" * 230, "読めません: x"])
                    if name.endswith("launcher") and rng.random() < .7:
                        told = rng.choice([*m._BOOT_MARKS, "版: 4.7"]) + rng.choice(["", " …"])
                    if rng.random() < .1:
                        lines.append(f"{when} | {name} | {level} | {told}")
                        continue
                    trace = rng.choice(["-", "-", "", "r=ab12", "r=cd34", "s=77"])
                    if rng.random() < .25:
                        refs.append(f"E202612{day:02}-{rng.randrange(10 ** 6):06}-{rng.choice('ABC')}1Z")
                        trace += f" 記録番号={refs[-1]}"
                    lines.append(f"{when}{rng.choice(['', '.123', '.007'])} | {level} | {name} | {rng.choice(['MainThread', 'sync-1', '', 'waitress-0'])} | {trace} | {told}")
                    lines += rng.sample(extras, rng.randint(0, 7)) if rng.random() < .35 else []
                file = folder / f"calendar_202612{day:02}.log"
                file.write_bytes((rng.choice(["\n", "\r\n"]).join(lines) + rng.choice(["", "\n"])).encode().replace("\ufffd".encode(), b"\xff"))
                files[str(file.relative_to(root))] = file.read_bytes().hex()
        (folders[0] / "calendar_20261399.log").write_bytes(b"x")
        files["logs/calendar_20261399.log"] = b"x".hex()
        hide = lambda v: json.loads(json.dumps(v, ensure_ascii=False).replace(str(root), PLACE))   # noqa: E731
        wanted = [*rng.sample(refs, min(len(refs), 6)), "E20260101-000000-AAA", "", "X"]
        scenes.append({"files": files, "recent": [[n, hide(m.recent_errors(days=36000, limit=n, folders=folders))] for n in (50, 3)],
                       "reports": [[ref, hide(m.report(ref, folders=folders))] for ref in wanted]})
        shutil.rmtree(root)
    return {"場面": scenes}


# ==================================================================
# 日8 設定・管理者の画面まわり
# ==================================================================
def places(rng, many):
    """置き場所の決まり(`config.py`)と、音のファイル。"""
    from nippou import app_config, config, distribution as dist, user_settings as us
    from nippou.logic import sound
    from nippou.services import sound_files
    pick, out = rng.choice, []
    texts = ["", " ", "共有", "共有/奥", "./共有//奥/", "../外", "<場所>/絶対", " <場所>/絶対/a ", '"共有"', "~/家の中", "名前.sqlite3", "名前.accdb", "名前", 3, None]
    names = ["日報データ", "日報管理", "梱包資材マスタ", "VC計算マスタ", "vc_master", "伝送用ファイル", "SIKALOT", "SIKALOTNOW", "SIKAODR", "SIKAODRNOW", "SIKAHIKI", "LS4LOT", "名前"]
    props = ["access_dir", "gw_reference_dir", "monthly_dir", "sound_dir", "wip_master_dir", "wip_master_dir_2", "coil_master_dir", "coil_master_filename", "material_master_dir",
             "transmission_master_path", "access_db_name", "access_db_path", "standard_time_db_path", "sqlite_path", "gw_lot_master_path", "gw_order_master_path", "gw_hiki_master_path",
             "gw_lot_master_paths", "gw_order_master_paths", "gw_hiki_master_paths", "gw_material_master_path", "vc_master_path", "gw_coil_master_paths", "gw_coil_master_path",
             "line_target_path", "stop_reason_csv_path", "log_dir", "default_log_dir", "report_output_dir", "report_output_dir_2", "standard_time_output_dir",
             "local_backup_root", "flash_report_dir", "summary_csv_dirs"]
    for _ in range(600 if many else 40):
        root = fresh("置き場所")
        real = lambda v: v.replace(PLACE, str(root)) if isinstance(v, str) else v                                  # noqa: E731
        mine = {k: pick(texts) for k in rng.sample(config.PATH_KEYS, rng.randrange(0, 12))}
        shared = {k: pick(texts) for k in rng.sample(config.PATH_KEYS, rng.randrange(0, 5))}
        for key in rng.sample(sound.SOUND_KEYS, 3):
            mine[config.sound_file_key(key)] = pick(["鳴らさない", "a.wav", "", "b.txt", " c.mp3 "])
        envs = {k: f"{PLACE}/環境/{k}" for k in ("NIPPOU_ACCESS_DIR", "NIPPOU_GW_REF_DIR", "NIPPOU_MONTHLY_DIR", "NIPPOU_SOUND_DIR", "NIPPOU_APP_DIR") if rng.random() < 0.15}
        files = {f"{pick(['アプリ/共有', 'アプリ/共有/奥', '絶対', '外', '家/NippouGwRef', '家/NippouAccess'])}/{pick(names)}{pick(['.sqlite3', '.db', '.accdb'])}": "x" for _ in range(12)}
        files.update({f"{d}/{n}": "音" for d in ("アプリ/共有", "家/NippouApp/sounds") for n in ("a.wav", "b.txt", "B.WAV", "印刷忘れにご注意.wav") if rng.random() < 0.6})
        plant(root, files)
        user = root / "手元" / "u.json"
        plant(root, {"手元/u.json": json.dumps({k: real(v) for k, v in mine.items()}, ensure_ascii=False)})
        home = {"HOME": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "手元"), **{k: real(v) for k, v in envs.items()}}
        with mock.patch.dict(os.environ, home), mock.patch.object(app_config, "APP_ROOT", root / "アプリ"), mock.patch.object(config, "USER_CONFIG_PATH", user), \
                mock.patch.object(dist, "value", lambda k: real(shared[k]) if us._is_set(shared.get(k)) else None):
            conf = config.Settings()
            got = {}
            for name in props:
                v = getattr(conf, name)
                got[name] = [str(x) for x in v] if isinstance(v, list) else None if v is None else str(v)
            got["候補"] = [str(p) for p in conf.vc_master_candidates()]
            got["相対"] = [[t, config.is_relative_setting(t)] for t in texts if isinstance(t, str) and PLACE not in t]
            with mock.patch.object(sound_files, "SETTINGS", conf):
                listed, problem = sound_files.folder_files()
                got["音"] = [[k, conf.sound_file(k), str(conf.sound_path(k) or "")] for k in sound.SOUND_KEYS]
                got["音の一覧"] = [listed, bool(problem)]
                got["鳴らせる"] = sound_files.playable_keys()
                got["聞いてみる"] = [[n, str(sound_files.file_path(n) or "")] for n in ("a.wav", "b.txt", "../a.wav", "", "無い.wav", "B.WAV")]
                got["言葉"] = [list(sound_files.texts(s)) for s in sound.SOUNDS]
        out.append({"端末": mine, "配布": shared, "環境": envs, "files": files, "got": no_place(got, root)})
    return {"場面": out}


def rights_tables(rng):
    """マスタ1つの中身(無い・壊れている・表が無い・表がある)。"""
    pick, out = rng.choice, [["CREATE TABLE \"ほか\" (\"名前\" TEXT)"]]
    if rng.random() < 0.7:
        rights = ["L-1", "中板3", "中板", "L-1,HVC", "Administrator", "administrator・中板2", "mode: fullaccess", "閲覧;L1", "", "MARU3/知らない", "AIM", "TOT"]
        out.append([f"CREATE TABLE \"{pick(['アクセス権限', 'アクセス権限', 'ｱｸｾｽ権限'])}\" (\"ログインID\" TEXT, \"PC名\" TEXT, \"権限\" TEXT, \"有効\")"])
        name = out[-1][0].split('"')[1]
        for _ in range(rng.randrange(0, 7)):
            out.append([f"INSERT INTO \"{name}\" VALUES (?,?,?,?)", pick([None, None, "user01", "user01", "USER02"]), pick([None, None, "PC-01", "pc-01", "PC-02"]), pick(rights), pick([None, 1, 1, 0])])
    if rng.random() < 0.7:
        more = rng.random() < 0.6
        out.append(["CREATE TABLE \"時間用\" (\"直\" TEXT, \"開始\" TEXT, \"終了\" TEXT" + (", \"対象ライン\" TEXT, \"早出(分)\" TEXT, \"残業\" TEXT)" if more else ")")])
        for _ in range(rng.randrange(0, 7)):
            row = [pick(["1", "２", "3直", "昼", "4", "5直", "", None]), pick(["07:00", "7:00", "15:00", "", "x", "22:50"]), pick(["15:00", "22:50", "07:00:00", "17:00", None])]
            row += [pick([None, "", "L-1", "HVC、AIM", "L1 中板3"]), pick([None, "30", "15分", "-1", "x", "1.5"]), pick([None, "60", "60.0", "2000"])] if more else []
            out.append([f"INSERT INTO \"時間用\" VALUES ({','.join('?' * len(row))})", *row])
    return out


def rights(rng, many):
    """アクセス権限・この端末のライン・直の時間の読み直し・テストモード(`services/access_rights` `work_context` `services/shift_times` `test_mode` `services/line_view`)。"""
    from nippou import app_config, config, distribution as dist, source_db, test_mode, user_settings as us, work_context as wc
    from nippou.db.connection import connect
    from nippou.db.repository import NippouRepository
    from nippou.logic import shift_rows
    from nippou.services import access_rights as ar, line_view, shift_times
    pick, out = rng.choice, []
    masters = ["伝送用ファイル.sqlite3", "梱包資材マスタ.sqlite3", "VC計算マスタ.sqlite3"]
    lines = ["L-1", "L1", "中板", "MARU", "HVC", "知らない", "", None]
    for _ in range(400 if many else 40):
        root = fresh("権限")
        ref = root / "家" / "NippouGwRef"
        ref.mkdir(parents=True)
        mine = {k: v for k, v in (("terminal_line", pick(lines)), ("terminal_maru_sub", pick(["", "3", "9"])), ("access_rights_line", pick(["", "L-1", "L1", "中板:3", "MARU:3", "AIM"]))) if rng.random() < 0.6}
        for line in rng.sample(["L-1", "HVC", "中板", "ほかの所"], rng.randrange(0, 4)):
            plant(root, {f"家/NippouAccess/LocalBackup/{line}/日報入力データ.sqlite3": "x"})
        files = sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file())
        plant(root, {"手元/u.json": json.dumps(mine, ensure_ascii=False)})
        home = {"HOME": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "手元"), "USERNAME": pick(["user01", "user01", "user02"]), "COMPUTERNAME": pick(["PC-01", "PC-01", "PC-02"])}
        steps = []
        with mock.patch.dict(os.environ, home), mock.patch.object(app_config, "APP_ROOT", root / "アプリ"), mock.patch.object(config, "USER_CONFIG_PATH", root / "手元" / "u.json"), \
                mock.patch.object(dist, "value", lambda k: None), mock.patch.object(time, "sleep", lambda s: None), mock.patch.object(test_mode, "_note", lambda *a, **k: steps[-1]["記録"].append([a[0], k.get("action")])):
            source_db.forget()
            ar.reset(); shift_times.reset(); wc.reset()                                                          # noqa: E702
            conn = connect(root / "手元" / "a.sqlite3")
            repo, now, clock = NippouRepository(conn), datetime(2026, 8, 3, 6, 50), 1000.0
            for n in range(rng.randrange(6, 15)):
                act = "マスタ" if n < 2 else pick(["マスタ", "読む", "当てる", "当てる", "当てる", "ライン", "呼出", "戻る", "覚え", "時計", "時計", "直の時間", "直の時間", "テスト", "管理者", "消す"])
                steps.append({"act": act, "記録": []})
                step, ctx = steps[-1], wc.get_context()
                if act == "マスタ":
                    step["name"], step["sql"] = pick(masters[:1] + masters), pick([None] + [rights_tables(rng) for _ in range(6)])
                    path = ref / step["name"]
                    path.unlink(missing_ok=True)
                    if step["sql"] is None:
                        path.write_bytes(b"broken" * rng.randrange(1, 50))
                        step["size"] = path.stat().st_size
                    else:
                        make_db(path, step["sql"])
                elif act == "消す":
                    step["name"] = pick(masters)
                    (ref / step["name"]).unlink(missing_ok=True)
                elif act == "読む":
                    step["said"] = ar.load().as_dict()
                elif act == "当てる":
                    step["said"] = ar.apply().as_dict()
                elif act == "ライン":
                    step["line"], step["sub"] = pick(lines[:5]), pick(["", "3", "9"])
                    ctx.set_terminal_line(step["line"], step["sub"])
                elif act == "呼出":
                    step["line"] = pick(["L-1", "HVC"])
                    ctx.recall = wc.RecallState(active=True, report_date="2026年8月1日", line=step["line"], shift="1直", page=2)
                    ctx.line = step["line"]
                elif act == "戻る":
                    ctx.recall = wc.RecallState()
                    ctx.return_to_terminal_line()
                elif act == "覚え":
                    step["line"] = pick(lines)
                    us.save_many({"terminal_line": step["line"], "terminal_maru_sub": "3"})
                    wc.get_context()
                elif act == "時計":
                    now += timedelta(minutes=pick([1, 200, 480, 900]))
                    step["now"] = now.isoformat()
                    step["said"] = ctx.roll_over(shift_rows.calculator_for_line(repo.get_shift_rows(), ctx.line), now)
                elif act == "直の時間":
                    clock += pick([5.0, 31.0, 31.0, 400.0])
                    step["at"], step["force"] = clock, rng.random() < 0.3
                    got = shift_times.reload(repo) if step["force"] else shift_times.refresh_if_changed(repo, now=clock)
                    step["said"] = None if got is None else shift_times.describe(got)
                elif act == "テスト":
                    step["on"] = rng.random() < 0.6
                    got = test_mode.enter(now=now).as_dict() if step["on"] else test_mode.leave(why="試し").as_dict()
                    step["now"], step["said"] = now.isoformat(), got
                else:
                    ctx.admin, ctx.master_edit = rng.random() < 0.7, rng.random() < 0.5
                    step["admin"], step["edit"] = ctx.admin, ctx.master_edit
                seen = line_view.choices(ctx.line)
                step["後"] = no_place({
                    "ctx": [ctx.line, ctx.maru_sub, ctx.terminal_line, ctx.terminal_maru_sub, ctx.line_from_settings, ctx.admin, ctx.master_edit, ctx.editor, wc.line_known(ctx)],
                    "権限": [ar.current().as_dict(), ar.gate_reason(), ar.all_tabs(), ar.is_administrator()], "知らせ": wc.terminal_line_note(), "選べる": seen.as_dict(),
                    "見る": [[a, line_view.resolve(a, ctx.line), line_view.reads_local(a, ctx.line)] for a in ("", " HVC ", "L-1")],
                    "直": [list(r) for r in conn.execute("SELECT shift_key, start_time, end_time, target_lines, early_min, overtime_min FROM shift_config ORDER BY rowid")],
                    "端末": json.loads((root / "手元" / "u.json").read_text(encoding="utf-8"))}, root)
                if "said" in step:
                    step["said"] = no_place(step["said"], root)
            conn.close()
        out.append({"端末": mine, "環境": {k: home[k] for k in ("USERNAME", "COMPUTERNAME")}, "files": files, "steps": steps})
    ar.reset(); shift_times.reset(); test_mode.reset()                                                           # noqa: E702
    return {"場面": out}


def master_tables(rng, name):
    """日報が読むマスタ1つの中身。"""
    pick, out = rng.choice, [["CREATE TABLE \"ほか\" (\"名前\" TEXT)"]]
    def table(title, columns, count, row):
        cols = ", ".join(f'"{c}"' for c in columns)
        out.append([f'CREATE TABLE "{title}" ({cols})'])
        for _ in range(count):
            out.append([f'INSERT INTO "{title}" VALUES ({",".join("?" * len(columns))})', *row()])
    if name.startswith("伝送"):
        for i, codes in enumerate((["0", "1", "99", " 99 ", "５", None, "A"], ["ア", "ｲ", "カ", "1", ""], ["A", "B", "c", "A"]), 1):
            if rng.random() < 0.85:
                table(f"作業停止時間内訳_{i}", ["内訳番号", "内訳"], rng.randrange(0, 6), lambda: [pick(codes), pick(["休憩", "段取り", " その他 ", "", None, "VC交換"])])
        if rng.random() < 0.7:
            table("用途名負荷係数算出", ["用途コード", "PENAを1とした場合の換算係数"], rng.randrange(0, 7), lambda: [pick(["A1", "B2", " B2 ", "C3", "", None]), pick([1.5, 2, "0.8", " 1.25 ", "x", None, "", "1e1"])])
    else:
        team = rng.random() < 0.8
        if team:
            table("班員名簿", ["名前", "読み", "班", "オペレーター"], rng.randrange(0, 7), lambda: [pick(["作業者A", "作業者B", " 作業者C ", "", None]), pick(["あ", None]), pick(["甲", "乙", "", None, " 丙 "]), pick(["AOP", "bop", "？", None, ""])])
        if rng.random() < 0.7:
            reason = rng.random() < 0.8
            table("集計から除く", ["管理番号", "作業者", "班", *(["理由"] if reason else []), "有効"], rng.randrange(0, 6),
                  lambda: [None, pick(["作業者A", "作業者A・作業者B", "作業者C 作業者D", "", None]), pick(["", "甲", "乙班", None]), *([pick(["応援", "応援", "", None, " "])] if reason else []), pick([1, 1, 1, 0, "無効", "0", None, "×"])])
        if rng.random() < 0.7:
            table("ライン毎目標", ["ライン", "目標"], rng.randrange(0, 7), lambda: [pick(["L-1", "L1", "中板", "中板3", "HVC", "ＨＶＣ", "l 1", "別の所", "", None]), pick([100, "250", "1,200", "x", -5, None, 12.5, "３００"])])
    return out


def masters(rng, many):
    """日報が読むマスタ(停止内訳・用途係数・集計から除く・班員名簿・ライン毎目標)。読めなくなったとき、前に読めた中身を使う所まで。"""
    from nippou import app_config, config, distribution as dist, source_db
    from nippou.access_bridge import factor_master, staff_master, stop_master
    from nippou.services import agg_exclude, month_rollover, shift_check, targets
    from nippou.presenters import entry as presenter
    pick, out = rng.choice, []
    names = ["伝送用ファイル.sqlite3", "梱包資材マスタ.sqlite3"]
    stop_lines = ["1,0,休憩", "1,1,清掃", "1,99,", "1,99", "2,ア,段取り", "突発,イ,待ち", "3,A,包装", "3,B,その他の事", "4,1,だめ", "1,,名なし", "2,1,数字", "2,ア,二重", "# 覚え", "分類,内訳番号,内訳,備考", "", "1", "2\tウ\t部品", '1,2,"あ,い",備']
    goal_lines = ["L-1,100", "L1,200", "中板\t300", "HVC;1", "HVC 50", "x", "AIM,あ", "AIM,-1", ",5", "# 覚え", "L-1,1,200", "", "別の所,7", "トット,0"]
    for _ in range(300 if many else 40):
        root = fresh("マスタ")
        ref = root / "家" / "NippouGwRef"
        ref.mkdir(parents=True)
        home, steps, clock = {"HOME": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "手元")}, [], [1000.0]
        with mock.patch.dict(os.environ, home), mock.patch.object(app_config, "APP_ROOT", root / "アプリ"), mock.patch.object(config, "USER_CONFIG_PATH", root / "手元" / "u.json"), \
                mock.patch.object(dist, "value", lambda k: None), mock.patch.object(time, "sleep", lambda s: None), mock.patch.object(agg_exclude.time, "monotonic", lambda: clock[0]):
            source_db.forget()
            stop_master.forget_last_read()
            agg_exclude.reset()
            for n in range(rng.randrange(6, 14)):
                act = "置く" if n < 3 else pick(["置く", "停止", "停止", "係数", "除く", "除く", "除く", "名簿", "目標", "消す"])
                step = {"act": act}
                steps.append(step)
                if act == "置く":
                    step["name"] = names[n] if n < 2 else pick([*names, "停止内訳.csv", "停止内訳.csv", "ライン毎目標.csv"])
                    path = ref / step["name"]
                    path.unlink(missing_ok=True)
                    if step["name"].endswith(".csv"):
                        lines = stop_lines if step["name"].startswith("停止") else goal_lines
                        raw = pick(["\r\n", "\n"]).join(rng.sample(lines, rng.randrange(0, 9))).encode(pick(["utf-8", "utf-8-sig", "cp932"]))
                        path.write_bytes(raw)
                        step["bytes"] = raw.hex()
                    elif rng.random() < 0.2:
                        step["bytes"] = (b"broken" * rng.randrange(1, 50)).hex()
                        path.write_bytes(bytes.fromhex(step["bytes"]))
                    else:
                        made = master_tables(rng, step["name"])
                        make_db(path, made)
                        step["sql"] = [[sql, *map(enc, values)] for sql, *values in made]
                elif act == "消す":
                    step["name"] = pick([*names, "停止内訳.csv", "ライン毎目標.csv"])
                    (ref / step["name"]).unlink(missing_ok=True)
                elif act == "停止":
                    step["master"] = rng.random() < 0.4
                    got = stop_master.load_sources(read_master=step["master"])
                    flat = lambda d: {k: [[r.code, r.label] for r in v] for k, v in d.items()}                    # noqa: E731
                    labels, problem = month_rollover.read_stop_labels()
                    choices = presenter.stop_choices()
                    step["said"] = {"使う": flat(got.effective), "元": got.origins, "あり": got.csv_exists, "だめ": got.csv_error, "道": got.csv_path, "表": flat(got.master), "表のだめ": got.master_errors,
                                    "直す": [[p.line_no, p.reason, p.level == "skip"] for p in got.csv.problems], "名": dict(sorted(labels.items())), "名のだめ": problem,
                                    "選ぶ": choices, "記号": sorted(presenter.stop_codes(choices)), "その他": sorted(presenter.other_stop_codes(choices)), "知る": sorted(shift_check.known_stop_codes())}
                elif act == "係数":
                    table, why = factor_master.read_factors()
                    step["said"] = [{k: enc(float(v)) for k, v in sorted(table.items())}, why]
                elif act == "除く":
                    clock[0] += pick([5.0, 31.0])
                    step["at"], step["force"] = clock[0], rng.random() < 0.2
                    got = agg_exclude.load(force=step["force"])
                    step["said"] = {"workers": sorted(got.workers), "teams": sorted(got.teams), "roster": got.roster}
                    step["表"] = dump_db(ref / names[1], ['SELECT * FROM "集計から除く"']) if (ref / names[1]).is_file() and (ref / names[1]).read_bytes()[:6] != b"broken" else None
                elif act == "名簿":
                    found, why = staff_master.read_staff_members()
                    step["said"] = [[[m.name, m.team, m.reading, m.operator] for m in found], why]
                elif act == "目標":
                    got = targets.load()
                    step["said"] = {"values": {k: enc(float(v)) for k, v in got.values.items()}, "origins": got.origins, "source": got.source, "problems": [[p.line_no, p.text, p.reason] for p in got.problems],
                                    "of": [[t, enc(got.of(t))] for t in ("L-1", "L1", "中板", "HVC", "トット", "別の所", "")]}
            out.append({"steps": no_place(steps, root)})
    return {"場面": out}


def tabs(rng, many):
    """打てるタブは1つだけ(`logic/tab_lock`)と、止まっていた時間を数えない時計(`awake_clock`)。"""
    from nippou import awake_clock
    from nippou.logic import tab_lock
    pick, out = rng.choice, []
    for _ in range(600 if many else 60):
        desk, now, steps = tab_lock.TabDesk(), 1000.0, []
        for _ in range(rng.randrange(5, 30)):
            now += pick([0.0, 0.5, 4.9, 5.0, 15.0, 15.1, 40.0, 700000.0] if rng.random() < 0.9 else [0.1])
            act, token = pick(["claim", "claim", "ping", "ping", "ping", "take", "hide", "release", "write", "may_edit"]), pick(["a", "b", "c", ""])
            hidden, loaded = rng.random() < 0.25, pick([None, None, now - 1.0, now - 20.0, now + 5.0])
            if act == "claim":
                got = desk.claim(token, now=now, hidden=hidden, loaded=loaded).as_dict()
            elif act == "ping":
                got = desk.ping(token, now=now, hidden=hidden).as_dict()
            elif act == "take":
                got = desk.take(token, now=now).as_dict()
            elif act == "hide":
                got = desk.hide(token, now=now)
            elif act == "release":
                got = desk.release(token, now=now, loaded=loaded)
            elif act == "write":
                got = desk.note_write(token, now=now)
            else:
                got = [desk.may_edit(token, now=now), desk.stale(token, now=now)]
            steps.append([act, token, enc(now), hidden, enc(loaded), enc(got)])
        out.append(steps)
    clocks = []
    for _ in range(200 if many else 30):
        at = [100.0, 5000.0]
        clock, steps = awake_clock.AwakeClock(lambda: at[0], lambda: at[1]), []
        clock.start(thread=False)
        for _ in range(rng.randrange(2, 12)):
            step = pick([0.5, 2.0, 6.0, 6.5, 600.0])
            at[0] += step
            at[1] += step + pick([0.0, 0.0, 5.0, 900.0, -50.0])
            got = clock.now()
            steps.append([enc(at[0]), enc(at[1]), enc(got), enc(clock.last_resume.as_dict() if clock.last_resume else None)])
        clocks.append(steps)
    return {"タブ": out, "時計": clocks}


# マスタを読んだ記録は、読む回数しだいなので比べない
FLOW_QUIET = ("nippou.access_bridge.importer", "nippou.services.agg_exclude")


def flow_files(root):
    """出力先・速報・控えに置いた控え書き。中身は印だけ(`GOLDEN_FULL` で中身そのもの)。"""
    full = bool(os.environ.get("GOLDEN_FULL"))
    found = [p for top in ("出力1", "出力2", "速報", "月") for p in sorted((root / top).rglob("*")) if p.is_file()] + sorted((root / "控え").rglob("*.json")) + sorted(root.glob("PC?/runtime/overdue_errors.json"))
    return {p.relative_to(root).as_posix(): p.read_bytes().decode("utf-8") if full or p.suffix == ".json" else hashlib.sha256(p.read_bytes()).hexdigest()[:16] for p in found}


def flow_scene(rng, n, many, sending=False, closing=False):
    """保存のあとの流れ。控え・負荷係数・集計・集計CSV・ライン速報・2つ目の出力先・書けなかった日・ほかの端末の知らせ。"""
    from nippou import app_config, awake_clock, distribution as dist, source_db
    from nippou.access_bridge import stop_master
    from nippou.services import agg_exclude, csv_check, day_csv, load_factor, local_backup, other_terminal, page_writer
    m = nippou_parts()
    pick = rng.choice
    lines = ["機側", "機側", "機側", "HVC", "AIM"]
    root = fresh("流れ")
    ref = root / "家" / "NippouGwRef"
    ref.mkdir(parents=True)
    (root / "控え").mkdir()
    first = master_sheet(rng)
    if closing and n % 2 and not any('"集計から除く" VALUES' in row[0] for row in first[1]):
        first[1].append(['INSERT INTO "集計から除く" VALUES (?,?,?,?,?)', 1, "人2", "", "試し", 1])
    make_db(ref / "伝送用ファイル.sqlite3", first[0])
    make_db(ref / "梱包資材マスタ.sqlite3", first[1])
    if sending and n % 5:
        people = [["人1", "A", ""], ["人2", "B", ""]]
        conn = sqlite3.connect(ref / "梱包資材マスタ.sqlite3")
        with conn:
            first[1].extend([['CREATE TABLE "班員名簿" ("名前", "班", "読み")'], *(["INSERT INTO \"班員名簿\" VALUES (?,?,?)", *row] for row in people)])
            for sql, *values in first[1][-3:]:
                conn.execute(sql, values)
        conn.close()
    conf = {"local_backup_dir": f"{PLACE}/控え", "report_output_dir": f"{PLACE}/出力1", **({"report_output_dir_2": f"{PLACE}/出力2"} if n % 3 else {}), **({"flash_report_dir": f"{PLACE}/速報"} if n % 4 else {})}
    made = None
    if sending:
        conf |= {"access_dir": f"{PLACE}/共有", "monthly_dir": f"{PLACE}/月"}
        (root / "共有").mkdir()
        m.reader = importlib.import_module("nippou.accdb.reader")
        if n % 5 == 4:
            conf["access_db_filename"] = "日報.accdb"
            made = push_access(m, rng, root / "共有" / "日報.accdb", pick([x for x in PUSH_SHAPES if x != "無い"]))
    own = [pick(["機側", "機側", "HVC", "AIM"]), pick(["機側", "機側", "", "HVC"])]
    confs = [{**conf, **({"terminal_line": line} if line else {})} for line in own]
    for i in (1, 2):
        plant(root, {f"PC{i}/runtime/user_config.json": json.dumps(confs[i - 1], ensure_ascii=False).replace(PLACE, str(root))})
    now = {"at": datetime(2026, 8, 3, 8, 0, 0, 120), "mono": 1000.0, "pc": 1, "mode": False}
    stopped = type("stopped", (datetime,), {"now": classmethod(lambda cls, tz=None: now["at"])})
    kept = {1: {}, 2: {}}
    state = [(local_backup, "_retry_at"), (local_backup, "_editing"), (local_backup, "_pulled_at"), (other_terminal, "_seen"), (other_terminal, "_replaced"), (page_writer, "_WRITTEN_ASIDE")]
    repos, steps = {}, []

    def turn(pc):
        """もう1台の PC にする(プログラムの中で覚えていることも入れ替える)。"""
        kept[now["pc"]] = {(mod, name): getattr(mod, name) for mod, name in state}
        now["pc"] = pc
        for (mod, name), v in kept[pc].items():
            setattr(mod, name, v)
        os.environ["NIPPOU_LOCAL_DIR"] = str(root / f"PC{pc}")
        m.config.USER_CONFIG_PATH = root / f"PC{pc}" / "runtime" / "user_config.json"

    patches = (mock.patch.dict(os.environ, {"HOME": str(root / "家"), "NIPPOU_LOCAL_DIR": str(root / "PC1")}), mock.patch.object(app_config, "APP_ROOT", root / "アプリ"), 
               mock.patch.object(dist, "value", lambda k: None), mock.patch.object(time, "sleep", lambda s: None), mock.patch.object(time, "monotonic", lambda: now["mono"]), mock.patch.object(awake_clock, "now", lambda: now["mono"]), 
               mock.patch.object(m.config, "USER_CONFIG_PATH", None, create=True), 
               mock.patch("datetime.datetime", stopped), mock.patch.object(m.repository, "datetime", stopped), mock.patch.object(other_terminal, "datetime", stopped), mock.patch.object(m.flash_report, "datetime", stopped), 
               mock.patch.object(m.repository, "this_pc", lambda: f"PC-{now['pc']}"), mock.patch.object(other_terminal, "this_pc", lambda: f"PC-{now['pc']}"), mock.patch.object(load_factor, "this_pc", lambda: f"PC-{now['pc']}"), 
               mock.patch.object(m.repository, "_test_mode", lambda: now["mode"]), mock.patch.object(load_factor, "_test_mode", lambda: now["mode"]), mock.patch("nippou.test_mode.is_active", lambda: now["mode"]), 
               mock.patch.object(csv_check, "note", lambda *a, **k: None))
    if sending:
        names = ("services.push_history", "services.standard_time", "services.paper_files")
        today = type("today", (date,), {"today": classmethod(lambda cls: now["at"].date())})
        patches += (*(mock.patch.object(importlib.import_module(f"nippou.{name}"), "datetime", stopped) for name in names), mock.patch.object(m.month_rollover, "date", today),
                    *(mock.patch.object(importlib.import_module(f"nippou.{name}"), "this_pc", lambda: f"PC-{now['pc']}") for name in names[:2]))
    if closing:
        m.follow = None
        gate, rebuild_all, handover = m.shift_close._gate, m.rebuild_all, m.handover
        state += [(gate, "_done"), (rebuild_all, "_checked_at"), (handover, "_overdue_at")]
        patches += (mock.patch.object(handover, "date", today), mock.patch.object(m.access, "is_administrator", lambda: False), mock.patch.object(m.web, "get_db", lambda: repos[now["pc"]].conn),
                    mock.patch.object(rebuild_all, "time", SimpleNamespace(time=lambda: now["at"].replace(tzinfo=timezone.utc).timestamp(), monotonic=lambda: now["mono"])),
                    *(mock.patch.object(module, "datetime", stopped) for name, module in list(sys.modules.items()) if name.split(".")[0] in ("app", "nippou") and getattr(module, "datetime", None) is datetime))
    with contextlib.ExitStack() as stack, heard() as logs:
        for one in patches:
            stack.enter_context(one)
        if closing:
            m.shift_close.reset(), rebuild_all.reset()
            handover._overdue_at = 0.0
        source_db.forget()
        stop_master.forget_last_read()
        agg_exclude.reset()
        for mod in (local_backup, other_terminal, page_writer):
            mod.reset()
        kept[2] = {(mod, name): type(getattr(mod, name))() if isinstance(getattr(mod, name), (dict, set)) else getattr(mod, name) for mod, name in state}
        for pc in (1, 2):
            turn(pc)
            repos[pc] = m.repository.NippouRepository(m.connection.connect(root / f"PC{pc}" / "data" / "nippou_local.sqlite3"))
        turn(1)
        backups = {ln: root / "控え" / "LocalBackup" / ln / "日報入力データ.sqlite3" for ln in ("機側", "HVC", "AIM")}
        seen = lambda: {**{f"PC{i}": hand_rows(root / f"PC{i}" / "data" / "nippou_local.sqlite3") for i in (1, 2)}, **{ln: hand_rows(p) if p.is_file() and p.read_bytes()[:6] not in (b"", b"broken") else {} for ln, p in backups.items()}}   # noqa: E731
        if sending:
            def local(seen=seen):
                out = seen()
                for one in out.values():
                    for row in one.get("push_history", [0, 0, []])[2]:
                        row[0] = "番号"
                return out
            shared = [root / "共有" / name for name in ("日報データ.sqlite3", "標準作業時間.sqlite3")]
            seen = lambda: {**local(), **{p.stem: send_rows(p) for p in shared}}                                                                       # noqa: E731
        last, files = seen(), flow_files(root)
        for _ in range(rng.randrange(20, 45) if many else 26):
            follow = closing and m.follow
            turn(now["pc"] if follow else pick([1, 1, 1, 2]))
            now["at"] += timedelta(seconds=pick([0, 1, 60, 3600, -3600 if rng.random() < 0.2 else 5]), microseconds=7)
            now["mono"] += pick([0.0, 1.0, 61.0, 301.0, 700.0])
            now["mode"] = rng.random() < 0.07
            logs.clear()
            if sending and rng.random() < 0.06:
                now["at"] = pick([datetime(2026, 9, 1, 9), datetime(2026, 8, 20, 9)])
            if follow:
                now["at"] = follow["at"]
            elif closing and rng.random() < 0.75:
                now["at"] = pick(CLOSE_TIMES) + timedelta(seconds=rng.randrange(60))
            step = (close_step if closing else send_step if sending else flow_step)(rng, m, repos[now["pc"]], root, backups, pick(lines), early=len(steps) < 6)
            after, placed_ = seen(), flow_files(root)
            steps.append({"pc": now["pc"], "now": now["at"].isoformat(), "mono": now["mono"], "mode": now["mode"], **step, "logs": no_place([[name, level, text.split("\n")[0]] for name, level, text in logs if level != "DEBUG" and name not in FLOW_QUIET], root),
                          "db": {name: {k: v[2] if k in last[name] else v for k, v in one.items() if last[name].get(k) != v} for name, one in after.items() if one != last[name]},
                          "files": {k: placed_.get(k) for k in sorted({*placed_, *files}) if placed_.get(k) != files.get(k)}})
            last, files = after, placed_
        for repo in repos.values():
            repo.conn.close()
    return ({"masters": [[[sql, *map(enc, values)] for sql, *values in one] for one in first], "confs": confs, **({"file": made} if sending else {}), "steps": json.loads(json.dumps(no_place(steps, root)))})


def after_save(rng, many):
    """保存のあとの流れ。"""
    return {"場面": [flow_scene(rng, n, many) for n in range(160 if many else 14)]}


def after_push(rng, many):
    """共有へ送る流れ。"""
    return {"場面": [flow_scene(rng, n, many, sending=True) for n in range(160 if many else 15)]}


CLOSE_TIMES = [datetime(2026, 8, day, hour, minute) for day in (1, 2, 2, 3) for hour, minute in ((6, 52), (6, 56), (7, 1), (12, 0), (14, 44), (14, 55), (14, 58), (14, 59), (15, 2), (16, 58), (17, 12), (22, 46), (22, 51))] + [datetime(2026, 9, 1, 6, 58)]


def shift_end(rng, many):
    """直の終わりの流れ。自動確定・拾い直し・引き継ぎ・放置の直・時間の自動割り振り・集計の作り直しの頼みごと。本物の画面の口(`close_shift`)を動かす。"""
    with tool_modules("nippou"):
        import app as web
        found = {"web": web, "routes": importlib.import_module("app.routes.entry"), "current": importlib.import_module("app.current"), "made": web.create_app(token="t", port=0),
                 **{name: importlib.import_module(f"nippou.{full}") for name, full in (("shift_close", "services.shift_close"), ("rebuild_all", "services.rebuild_all"), ("handover", "services.handover"), ("access", "services.access_rights"),
                                                                                       ("anchors", "logic.shift_anchor"), ("nsv", "services.nippou_service"))}}
        plain = nippou_parts
        with mock.patch.dict(globals(), {"nippou_parts": lambda: SimpleNamespace(**vars(plain()), **found)}):
            return {"場面": [flow_scene(rng, n, many, sending=True, closing=True) for n in range(160 if many else 15)]}


def close_step(rng, m, repo, root, backups, line, early):
    """直の終わりの流れの、1つの操作と、その答え。"""
    from nippou.access_bridge import pusher, runner
    from nippou.services import page_writer
    pick, have = rng.choice, sorted(repo.list_keys())
    m.work_context.reset()
    ctx = m.work_context.get_context()
    follow, m.follow = m.follow, None
    ctx.admin = rng.random() < 0.15
    if follow:
        ctx.line, ctx.anchor = follow["line"], follow["anchor"]
    elif rng.random() < 0.15:
        ctx.line = line
    if have and not follow and rng.random() < 0.08:
        key = pick(have)
        ctx.recall = m.nsv.RecallState(True, *key, was_current=False)
        ctx.line = key[1]
    if not follow and rng.random() < 0.2:
        ctx.anchor = m.anchors.start_key((f"2026年8月{pick([1, 2, 3])}日", ctx.line, pick(["1直", "2直", "4直", "4直"])), m.repository.datetime.now())
    given = {"line": ctx.line, "admin": ctx.admin, "anchor": ctx.anchor.as_dict(), "recall": {"active": ctx.recall.active, "report_date": ctx.recall.report_date, "line": ctx.recall.line, "shift": ctx.recall.shift, "page": ctx.recall.page, "was_current": ctx.recall.was_current}}
    web = m.made.test_request_context()
    with web:
        calc = m.current.current_calculator()
        current = ctx.current_key(calc)
        act = "閉じる" if follow else pick(["保存"] * 2 + ["直の時間"]) if early else pick(["保存"] * 8 + ["閉じる"] * 10 + ["引き継ぐ", "引き継ぐ", "止まり", "止まり", "頼む", "様子", "直の時間", "後から", "共有こわす"])
        if act == "保存":
            key = (*current, pick([1, 1, 2])) if rng.random() < 0.65 else pick(have) if have and rng.random() < 0.4 else (f"2026年{pick([7, 8, 8, 8])}月{pick([1, 2, 3])}日", line, pick(["1直", "2直", "3直", "日勤", "4直"]), pick([1, 1, 2]))
            head, rows = typed_page(rng, m, key, True) if rng.random() < 0.55 else nippou_page(rng, m, key)
            rows = [] if rng.random() < 0.15 else rows
            head.worker = pick([head.worker, "人1", "人1　人3", "人2", "人2", ""])
            test = pick([None] * 12 + [True])
            if key[:3] == current and rng.random() < 0.7:
                m.follow = {"at": m.repository.datetime.now(), "line": ctx.line, "anchor": ctx.anchor}
            page_writer.save_page(repo, head, rows, by_screen=True, test=test)
            return {"act": act, "given": enc({"head": dict(vars(head)), "rows": [dict(vars(r)) for r in rows], "by_screen": True, "test": test}), "told": [head.saved_at, head.dirty, head.test]}
        if act in ("直の時間", "後から", "共有こわす"):
            return send_step(Chosen(rng, act if act != "共有こわす" else "こわす"), m, repo, root, backups, line, False)
        says = [pick(["OK:3", "OK:3", "OK:3", "ERRCODE=-2147217900|ERRDESC=構文エラー", "ERRCODE=3000|ERRDESC=ほか"]) for _ in range(7)]
        scripts, pressed = [], []
        fake = SimpleNamespace(run=lambda text: scripts.append(text) or runner._parse_output(says[(len(scripts) - 1) % 7]))
        run_once = runner.run_with_retry
        if act == "閉じる":
            def work():
                body = m.routes.close_shift().get_json()
                return [body, pressed, len(web._after_request_functions)]
            with mock.patch.object(pusher, "run_with_retry", lambda build, runner=None: run_once(build, fake)), mock.patch.object(m.routes, "log_button_click", lambda name, line="", extra="": pressed.append([name, line, extra])):
                return {"act": act, "ctx": given, "says": says, "told": said(work), "scripts": scripts}
        if act == "引き継ぐ":
            worker = pick(["人1", "人3", "人1", ""])
            return {"act": act, "ctx": given, "worker": worker, "told": said(lambda: m.handover.take_over(repo, current_key=current, worker=worker, admin=ctx.editor).as_dict())}
        if act == "止まり":
            read_only = rng.random() < 0.2
            return {"act": act, "ctx": given, "read_only": read_only, "told": said(lambda: m.handover.gate(repo, current_key=current, admin=ctx.editor, read_only=read_only).as_dict())}
        if act == "頼む":
            span, by = (date(2026, pick([7, 8]), pick([1, 2])), date(2026, 8, pick([2, 3]))), pick(["", "PC-1 管理者"])
            return {"act": act, "span": [d.isoformat() for d in span], "by": by, "told": said(lambda: m.rebuild_all.request(*span, by))}
        return {"act": act, "told": said(m.rebuild_all.status)}


class Chosen:
    """はじめの1回だけ、決めた物を選ぶくじ。"""
    def __init__(self, rng, act):
        self.rng, self.act = rng, act

    def __getattr__(self, name):
        return getattr(self.rng, name)

    def choice(self, items):
        if self.act in items:
            act, self.act = self.act, None
            return act
        return self.rng.choice(items)


def send_rows(path):
    """共有の DB の表ぜんぶ。壊れていれば空。押した記録の番号は、動かすたびに違う。"""
    if not path.is_file() or path.read_bytes()[:6] in (b"", b"broken"):
        return {}
    out = sql_rows(path)
    for row in out.get("T_共有保存履歴", [0, 0, []])[2]:
        row[0] = "番号"
    return out


def send_step(rng, m, repo, root, backups, line, early):
    """共有へ送る流れの、1つの操作と、その答え。"""
    from nippou import job_progress
    from nippou.access_bridge import pusher, runner
    from nippou.services import page_writer, push_flow, push_history, shift_check
    pick, have = rng.choice, sorted(repo.list_keys())
    act = "保存" if early else pick(["保存"] * 7 + ["送る"] * 9 + ["月", "月", "止めた", "止めた", "印", "印", "読む", "写す", "取り込む", "こわす", "後から", "直の時間"])
    shifts = sorted({k[:3] for k in have})
    shift = pick(shifts) if shifts and rng.random() < 0.9 else ("2026年8月9日", line, "1直")
    if act == "保存":
        month = pick([7, 8, 8, 8])
        key = pick(have) if have and rng.random() < 0.5 else (f"2026年{month}月{pick([1, 2, 2, 3])}日", line, pick(["1直", "2直", "3直", "日勤", "4直"]), pick([1, 1, 2]))
        head, rows = nippou_page(rng, m, key)
        head.worker = pick([head.worker] * 4 + ["人2"])
        given = {"head": dict(vars(head)), "rows": [dict(vars(r)) for r in rows], "by_screen": True, "test": pick([None] * 9 + [True])}
        page_writer.save_page(repo, head, rows, by_screen=True, test=given["test"])
        return {"act": act, "given": enc(given), "told": [head.saved_at, head.dirty, head.test]}
    if act in ("写す", "取り込む"):
        result = lambda r: {**r.as_dict(), "adopted": r.adopted, "shifts": [list(k) for k in r.shifts]}                                                     # noqa: E731
        from nippou.services import local_backup
        return {"act": act, "force": True, "line": line, "told": said(lambda: result(local_backup.flush(repo, force=True) if act == "写す" else local_backup.pull(repo, line)))}
    if act == "送る":
        keys = pick([None, None, None, shifts[:1], shifts[-3:], []])
        stop, auto, by, via = rng.random() < 0.06, pick(["", "", "", push_history.VIA_AUTO_CLOSE]), pick(["", "", " 人3  さん "]), pick(["", "いまの直"])
        says = [pick(["OK:3", "OK:3", "OK:3", "ERRCODE=-2147217900|ERRDESC=構文エラー", "ERRCODE=3000|ERRDESC=ほか"]) for _ in range(7)]
        scripts, told = [], {}
        fake = SimpleNamespace(run=lambda text: scripts.append(text) or runner._parse_output(says[(len(scripts) - 1) % 7]))

        def work():
            pressed = push_history.Pressed.auto(shift, via=auto) if auto else push_history.Pressed.now(repo, shift, via=via, by=by)
            job_progress.start(job="push")
            job_progress.step(phase="send")
            if stop:
                job_progress.request_stop()
            with mock.patch.object(pusher, "run_with_retry", lambda build, runner=None: run_once(build, fake)):
                got = push_flow.send(repo, keys)
            told["送った"] = [got.succeeded, [[o.key, str(o.error), o.error.message] for o in got.failed], got.concurrency_warning, got.summaries, got.stopped, got.notices]
            done = push_flow.after_push(repo, got, history=lambda: push_history.record_push(repo, pressed, got, shift))
            texts, monthly = done.roll_lines()
            told["あと"] = [done.lines(), done.second.as_dict(), texts, monthly.as_dict(), [r.as_dict() for r, _ in done.rolls]]
            told["進み"] = job_progress.snapshot().as_dict()
            job_progress.finish()
            return told
        run_once = runner.run_with_retry
        return {"act": act, "keys": keys, "shift": shift, "stop": stop, "auto": auto, "by": by, "via": via, "says": says, "told": said(work), "scripts": scripts}
    if act == "月":
        from nippou.services import month_rollover
        if rng.random() < 0.5:
            hold = rng.random() < 0.5
            return {"act": act, "hold": hold, "told": said(lambda: (lambda rolls: [*[v if isinstance(v, list) else v.as_dict() for v in push_flow.roll_lines(rolls)], [r.as_dict() for r, _ in rolls]])(push_flow.catch_up_months(repo, hold_pending=hold)))}
        month = (2026, pick([7, 8]))
        two = lambda r, e: [r.as_dict(), e.as_dict()]                                                                                                         # noqa: E731
        return {"act": act, "month": month, "told": said(lambda: two(*month_rollover.redo(repo, m.config.SETTINGS.monthly_dir, month, second=lambda r: push_flow.guarded_second(lambda: m.second_output.after_rollover(repo, r)))))}
    if act == "止めた":
        some = rng.sample(shifts, min(len(shifts), 2))

        def record():
            reports = [shift_check.run(repo, *k, codes=["0", "1"]) for k in some]
            rows = []
            push_flow.keep_history(repo, lambda: rows.extend(push_history.record_blocked(repo, push_history.Pressed.now(repo, shift), reports)))
            return [{**r, "id": "番号"} for r in rows]
        return {"act": act, "keys": some, "shift": shift, "told": said(record)}
    if act == "印":
        return {"act": act, "shift": shift, "told": said(lambda: push_history.mark(repo, *shift).as_dict())}
    if act == "読む":
        return {"act": act, "told": [repo.standard_time_pending(), len(repo.push_history(unshared_only=True))]}
    if act == "後から":
        if not have:
            return {"act": "読む", "told": [repo.standard_time_pending(), len(repo.push_history(unshared_only=True))]}
        key = pick(have)
        note = pick(["", "紙 から"])
        repo.conn.execute("INSERT OR REPLACE INTO backfill (report_date, line, shift, page, opened_at, terminal, note) VALUES (?,?,?,?,?,?,?)", (*key, "2026-08-03T07:08:09", "PC-9", note))
        repo.conn.commit()
        return {"act": act, "key": key, "note": note}
    if act == "直の時間":
        row = pick([["1", "07:00", "15:00", ""], ["2", "14:00", "22:50", "HVC"], ["4", "8:30", "17:15", "ＨＶＣ、機側"]])
        repo.conn.execute("INSERT OR REPLACE INTO shift_config VALUES (?,?,?,?,?,?,?)", (row[0], row[1], row[2], "", row[3], pick([0, 30]), 0))
        repo.conn.commit()
        return {"act": act, "row": [list(r) for r in repo.conn.execute("SELECT * FROM shift_config WHERE shift_key=?", (row[0],))][0]}
    path = root / "共有" / pick(["日報データ.sqlite3", "日報データ.sqlite3", "標準作業時間.sqlite3"])
    if path.is_file():
        path.write_bytes(b"broken" * 800) if path.read_bytes()[:6] != b"broken" else path.unlink()
    return {"act": "共有こわす", "path": path.relative_to(root).as_posix()}


def master_sheet(rng):
    """読める中身の、停止内訳・用途係数と、集計から除く・ライン毎目標。"""
    def table(title, columns, rows):
        cols = ", ".join(f'"{c}"' for c in columns)
        return [[f'CREATE TABLE "{title}" ({cols})'], *([f'INSERT INTO "{title}" VALUES ({",".join("?" * len(columns))})', *row] for row in rows)]
    return ([*table("作業停止時間内訳_1", ["内訳番号", "内訳"], [["0", "休憩"], ["1", "朝礼"], ["99", "その他"]]), *table("作業停止時間内訳_2", ["内訳番号", "内訳"], [["タ", "段取り, 替え"]]), *table("作業停止時間内訳_3", ["内訳番号", "内訳"], [["a", 'つり "上げ"']]),
             *table("用途名負荷係数算出", ["用途コード", "PENAを1とした場合の換算係数"], [["有", 1.5], ["無", 0.8], ["1.5t", 2]])],
            [*table("集計から除く", ["管理番号", "作業者", "班", "理由", "有効"], [[1, "人2", "", "試し", 1]] if rng.random() < 0.3 else []), *table("ライン毎目標", ["ライン", "目標"], [["機側", 100], ["AIM", 12.5]])])


def flow_step(rng, m, repo, root, backups, line, early):
    """1つの操作と、その答え。"""
    from nippou.services import day_csv, local_backup, other_terminal, page_writer
    pick, have = rng.choice, sorted(repo.list_keys())
    key = pick(have) if have and rng.random() < 0.6 else (f"2026年8月{pick([1, 2, 2, 3])}日", line, pick(["1直", "2直", "3直", "日勤", "4直"]), pick([1, 1, 2]))
    some = sorted({k[:3] for k in rng.sample(have, min(len(have), pick([1, 1, 2, 3])))})
    act = "保存" if early else pick(["保存"] * 7 + ["直す"] * 9 + ["写す"] * 7 + ["取り込む"] * 6 + ["ときどき"] * 2 + ["呼び出す", "呼び出す", "消す", "消す", "見る", "見る", "払う", "払う", "送った", "送った", "そろえる", "作り直す", "打つ", "打つ", "様子", "様子", "ふさぐ", "ふさぐ", "ふさぐ", "控えなし", "こわす"])
    result = lambda r: None if r is None else {**r.as_dict(), "adopted": r.adopted, "shifts": [list(k) for k in r.shifts]}                                     # noqa: E731
    if act == "保存":
        if (found := repo.load(*key)) and rng.random() < 0.4:
            head, rows = found
            head.count = pick(["1", "2", "3"])
        else:
            head, rows = nippou_page(rng, m, key)
            head.worker = pick([head.worker] * 4 + ["人2"])
        given = {"head": dict(vars(head)), "rows": [dict(vars(r)) for r in rows], "by_screen": rng.random() < 0.6, "test": pick([None] * 8 + [True, False])}
        page_writer.save_page(repo, head, rows, by_screen=given["by_screen"], test=given["test"])
        return {"act": act, "given": enc(given), "told": [head.saved_at, head.dirty, head.test]}
    if act == "消す":
        return {"act": act, "key": key, "told": said(lambda: page_writer.delete_page(repo, *key))}
    if act == "直す":
        factors = rng.random() < 0.7
        return {"act": act, "shifts": some, "factors": factors, "told": said(lambda: day_csv.settle(repo, [tuple(k) for k in some], factors=factors))}
    if act == "写す":
        force = rng.random() < 0.6
        return {"act": act, "force": force, "told": said(lambda: result(local_backup.flush(repo, force=force)))}
    if act == "取り込む":
        return {"act": act, "line": line, "told": said(lambda: result(local_backup.pull(repo, line)))}
    if act == "ときどき":
        return {"act": act, "line": line, "told": said(lambda: result(local_backup.pull_if_due(repo, line)))}
    if act == "呼び出す":
        return {"act": act, "key": key[:3], "told": said(lambda: result(local_backup.import_shift(repo, *key[:3])))}
    if act == "見る":
        other_terminal.scan(repo, *key[:3])
        return {"act": act, "key": key[:3], "told": enc(other_terminal.as_told())}
    if act == "払う":
        return {"act": act, "told": said(lambda: day_csv.retry_owed(repo))}
    if act == "送った":
        keys = rng.sample(have, min(len(have), 4)) if rng.random() < 0.5 else have
        for k in keys:
            repo.mark_synced(k)
        return {"act": act, "keys": keys, "told": said(lambda: (lambda o: [o.as_dict(), o.text("集計CSV"), o.ok])(m.second_output.after_push(repo, keys)))}
    if act in ("そろえる", "作り直す"):
        span = (date(2026, 8, pick([1, 2])), date(2026, 8, pick([2, 3])))
        where = pick([None, line])
        work = m.summary.fill_missing if act == "そろえる" else lambda *a: m.summary.rebuild(*a).as_dict()
        return {"act": act, "span": [d.isoformat() for d in span], "line": where, "told": said(lambda: work(repo, *span, where))}
    if act == "打つ":
        local_backup.note_editing(key)
        return {"act": act, "key": key}
    if act == "様子":
        listed = said(lambda: local_backup.list_shifts(line))
        return {"act": act, "line": line, "told": [local_backup.status(repo), local_backup.lines_available(), listed, [list(r) for r in day_csv.owed(repo)], day_csv.output_dir_of(line), sorted([list(k), enc(v)] for k, v in page_writer.all_written_aside().items())]}
    if act == "ふさぐ":
        # 出力先に、フォルダではなくファイルがある(書けない)。もう一度で戻す
        path = root / pick(["出力1", "出力1", "出力2", "速報"]) / pick(["", line])
        aside = path.with_name(path.name + "よけ")
        if path.is_file():
            path.unlink()
            if aside.exists():
                aside.rename(path)
        else:
            if path.exists():
                path.rename(aside)
            path.parent.mkdir(exist_ok=True) if not path.parent.is_file() else None
            if not path.parent.is_file():
                path.write_bytes(b"x")
        return {"act": act, "path": path.relative_to(root).as_posix()}
    if act == "控えなし":
        place, aside = root / "控え", root / "控えよけ"
        (aside.rename(place) if aside.exists() else place.rename(aside))
        return {"act": act}
    path = backups[line]
    if path.is_file():
        path.write_bytes(b"broken" * 800) if path.read_bytes()[:6] != b"broken" else path.unlink()
    return {"act": act, "line": line}


def screen_ways(name, steps, lines=None):
    """画面の道(`rust_golden_web.py`)。"""
    def make(rng, many):
        spec = importlib.util.spec_from_file_location("rust_golden_web", Path(__file__).with_name("rust_golden_web.py"))
        web = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(web)
        return web.make(SimpleNamespace(**globals()), rng, many, name, getattr(web, steps), lines)
    return make


def entry_texts(rng, many):
    """入力画面の、動かない中身(列・見出し・案内・打てる字)。Rust は同じ中身の `biz/src/texts/nippou_entry.json` を読む。"""
    with tool_modules("nippou"):
        from nippou import constants
        from nippou.logic import etc_marks, input_rules, input_shortcuts, line_names
        from nippou.presenters import entry as pm
    enter = input_shortcuts.enter_targets(c.family for c in pm.COLUMNS if c.kind != "calc")
    families = [c.family for c in pm.COLUMNS]
    pairs = lambda make: {f: list(map(list, make(f).items())) for f in families}                              # noqa: E731
    return {"columns": [{**dataclasses.asdict(c), "screen_name": c.screen_name} for c in pm.COLUMNS], "column_groups": [list(g) for g in pm.column_groups()], "top_fields": [list(t) for t in pm.TOP_FIELDS],
            "total_fields": {line: [list(t) for t in pm.total_fields(line)] for line in ("", *constants.LINE_NAMES)}, "reason_field": list(pm.REASON_FIELD), "stop_pairs": [list(t) for t in pm.STOP_PAIRS], "stop_slot_of": pm.STOP_SLOT_OF,
            "stop_marks": list(constants.STOP_MARKS), "stop_seed": {"slots": [list(t) for t in constants.STOP_SLOTS], "marks": list(constants.STOP_MARKS)}, "row_count": constants.ROW_COUNT, "marks": etc_marks.choices(),
            "stop_code_families": list(pm.STOP_CODE_FAMILIES), "extra_families": list(pm.EXTRA_FAMILIES), "interleaf_choices": list(pm.INTERLEAF_CHOICES),
            "input_attrs": pairs(input_rules.as_attributes), "enter_attrs": pairs(lambda f: input_shortcuts.enter_attributes(enter.get(f))), "hints": {f: input_shortcuts.hint(f) for f in families}}


def master_texts(rng, many):
    """マスタ管理の、動かない中身(表の説明・直せないわけ)。Rust は同じ中身の `biz/src/texts/nippou_master.json` を読む。"""
    with tool_modules("nippou"):
        from nippou import master_admin as m
        from nippou.presenters import settings as s
    labels = {k: label for k, label, _ in s.PATH_FIELDS}
    pairs = lambda found: [[*key, text] for key, text in found.items()]                                        # noqa: E731
    return {"files": [{"key": key, "label": label, "source_key": s.FILE_SOURCE_KEY[key], "source_label": labels.get(s.FILE_SOURCE_KEY[key], ""), "uses": [{"table": t, "purpose": p} for t, p in s.FILE_USES.get(key, ())], "mark": m.FILE_MARKS.get(key, "表"),
                       "editable": key in m.EDITABLE_FILES, "why": m.view_only_why(key)} for group in s.EXPECTED_FILES.values() for key, label, _ in group],
            "view_only": pairs(m.VIEW_ONLY_TABLES), "fixed_rows": pairs(m.FIXED_ROWS), "notes": m.TABLE_NOTES, "no_column": m.NO_ADD_COLUMN_FILES, "add_column_note": m.ADD_COLUMN_NOTE, "added_note": m.ADDED_COLUMN_NOTE, "default_why": m.DEFAULT_VIEW_ONLY}


def settings_texts(rng, many):
    """設定の、動かない中身(場所の名前と説明・面・表の書き方)。Rust は同じ中身の `biz/src/texts/nippou_settings.json` を読む。"""
    with tool_modules("nippou"):
        from nippou import config, distribution
        from nippou.logic import accdb_copy, line_rename, stop_csv
        from nippou.presenters import settings as s, storage
        from nippou.services import targets
        fields = [{"key": key, "label": label, "note": note, "tab": s.PATH_TAB.get(key, ""), "empty": s.EMPTY_TEXT.get(key), "optional": key in s.OPTIONAL_PATH_KEYS, "fixed": s.FIXED_NAME_KEYS.get(key), "read": key in s.READ_FILE_KEYS, "file": key in s.FILE_KEYS, "second": key in config.WIP2_FILE_KEYS,
                   "off": key in s.OFF_WHEN_EMPTY_KEYS, "name_only": key in s.NAME_ONLY_KEYS} for key, label, note in s.PATH_FIELDS]
        place = lambda all, *names: [{k: getattr(p, k) for k in ("label", "holds", "note", *names)} for p in all]              # noqa: E731
        with mock.patch.object(storage, "_default_output", lambda: True):
            local, shared = place(storage.local_places(), "important"), place(storage.shared_places())
        values = [{}, {"access_dir": "Z:\\共有", "gw_reference_dir": "\\\\ｻｰﾊﾞ\\参照", "report_output_dir": " d:/出力", "admin_password": "x"}, {"access_dir": "C:\\共有", "gw_reference_dir": "~/参照", "log_dir": "~", "sound_dir": "", "coil_master_file": "E:\\x.sqlite3", "wip_master_2_lot_file": "あ.sqlite3", "line_target_file": "q:\\目標.csv"},
                  {"access_dir": 5, "gw_reference_dir": True, "material_master_dir": "相対/下", "vc_master_dir": '"Y:\\VC"'}]
        home = str(WORK / "家")                                  # 道具のフォルダが利用者フォルダの下にある PC でも、同じ答えにする
        with mock.patch.dict(os.environ, {"HOME": home, "USERPROFILE": home}):
            warned = [[v, [{**w, "text": w["text"].replace(home, PLACE)} for w in s.distribution_warnings(v)]] for v in values]
    return {"fields": fields, "tabs": [vars(t) for t in s.TABS], "default_tab": s.DEFAULT_TAB, "groups": [[key, label, list(members)] for key, label, members in s.PATH_GROUPS], "keys": s.PATH_KEY_NAMES, "file_tab": s.FILE_TAB, "created_on_use": sorted(s.CREATED_ON_USE),
            "local": local, "shared": shared, "stop_groups": [{"category": name, "number": no, "call": call, "table": table, "kind": stop_csv.CHAR_TYPE_WORDS[kind]} for no, name, table, call, kind in stop_csv.CATEGORIES], "stop_note": list(stop_csv.NOTE), "stop_header": list(stop_csv.HEADER), "target_note": targets.CSV_NOTE,
            "rename_kinds": list(line_rename.KINDS), "copy_kinds": list(accdb_copy.KINDS), "launchers": list(distribution.LAUNCHERS), "readme": distribution._readme({"created_at": "<日時>", "created_on": "<PC>", "settings": {}}, []), "labels": {k: s.setting_label(k) for k in sorted(distribution.SETTING_KEYS)}, "warned": warned}


def beside(name: str):
    """隣に置いた、見本の部品。"""
    spec = importlib.util.spec_from_file_location(name, Path(__file__).with_name(f"{name}.py"))
    ways = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(ways)
    return ways


def portal_ways(rng, many):
    """入1〜入3 入口の画面の道(`rust_golden_portal.py`)。"""
    return {"場面": beside("rust_golden_portal").make(SimpleNamespace(**globals()), rng, many)}


def portal_exports(rng, many):
    """入2 4ツールの配布設定の書き出し(`rust_golden_exports.py`)。"""
    return beside("rust_golden_exports").exports(SimpleNamespace(**globals()), rng, many)


PARTS = {"入_入口.json": portal_ways, "入_書き出し.json": portal_exports, "土1_丸め.json": rounding, "土2_共有.json": sources, "土3_手元.json": local_store, "土4_ログ.json": logs,
         "土5_設定.json": settings, "土6_アクセス.json": access, "土7_画面.json": screens, "点1_一覧.json": inspection, "点2_印刷.json": office,
         "暦1_印刷.json": calendar, "暦2_同期.json": calendar_sync, "暦3_設定.json": calendar_settings, "暦4_記録.json": calendar_report,
         "看1_決まり.json": kanban_rules, "看2_集計.json": kanban_reports, "看2_読み方.json": kanban_reads, "看3_盤.json": kanban_desk, "看4_マスタ.json": kanban_master, "看4_設定.json": kanban_panel,
         "日2_月.json": nippou_month, "日3_集計.json": nippou_view, "日3_探す.json": nippou_find, "日4_VC.json": nippou_vc, "日4_GW.json": nippou_gw,
         "日5_手元.json": nippou_hand, "日5_割り振り.json": entry_split, "日5_直.json": entry_shift, "日5_画面.json": entry_screen, "日5_自動.json": entry_fill, "土8_JSON.json": json_reading, "土8_停止.json": stopping, "日6_送り.json": nippou_push, "日6_集計CSV.json": nippou_daily, "日7_紙.json": nippou_paper,
         "日8_置き場所.json": places, "日8_権限.json": rights, "日8_タブ.json": tabs, "日8_マスタ.json": masters, "日8_流れ.json": after_save, "日8_締め.json": shift_end, "日8_送信.json": after_push, "日8_画面_字.json": entry_texts, "日8_画面_入力.json": screen_ways("入力", "entry"), "日8_画面_集計.json": screen_ways("集計", "agg"), "日8_画面_計算.json": screen_ways("計算", "calc"), "日8_画面_表の字.json": master_texts, "日8_画面_マスタ.json": screen_ways("マスタ", "master"), "日8_画面_削除.json": screen_ways("削除", "removal"), "日8_画面_場所の字.json": settings_texts, "日8_画面_場所.json": screen_ways("場所", "settings_places"), "日8_画面_仕事.json": screen_ways("仕事", "settings_work"), "日8_画面_取り込み.json": screen_ways("取り込み", "settings_take"), "日8_画面_一覧.json": screen_ways("一覧", "records")}


def text_of(data) -> str:
    """読み比べやすいように、まとまり(上の2段)ごとに改行した JSON。"""
    def dump(v):
        return json.dumps(v, ensure_ascii=False, separators=(",", ":"), allow_nan=False)
    out = []
    for key, value in data.items():
        if isinstance(value, list) and value:
            out.append(f"{dump(key)}:[\n" + ",\n".join(dump(v) for v in value) + "\n]")
        else:
            out.append(f"{dump(key)}:{dump(value)}")
    return "{\n" + ",\n".join(out) + "\n}\n"


def build(many: bool, part: str = "1/1") -> dict:
    """`part` は「何番目/いくつに分けて」。乱数は見本ごとに作るので、分けても中身は同じ。"""
    out, (at, of) = {}, map(int, part.split("/"))
    for name, make in list(PARTS.items())[at - 1::of]:
        out[name] = text_of(make(random.Random(f"{name} 20261203"), many))
    return out


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--many", action="store_true")
    ap.add_argument("--part", default="1/1", help="見本を分けて作るとき。2/4 は、4つに分けた2番目")
    ap.add_argument("--out", type=Path, default=OUT)
    args = ap.parse_args()
    if args.many and args.out == OUT:
        ap.error("--many は --out で別のフォルダに作ってください")
    logging.disable(logging.CRITICAL)                   # 見本を作る間は、何も記録しない
    try:
        texts = build(args.many, args.part)
    finally:
        shutil.rmtree(WORK, ignore_errors=True)
    if args.check:
        stale = [n for n, t in texts.items()
                 if not (args.out / n).is_file() or (args.out / n).read_text(encoding="utf-8") != t]
        for n in stale:
            old = (args.out / n).read_text(encoding="utf-8") if (args.out / n).is_file() else ""
            at = next((i for i, (a, b) in enumerate(zip(old, texts[n])) if a != b), min(len(old), len(texts[n])))
            print(f"{n} の {at} 文字目から\n  見本   {old[max(0, at - 80):at + 80]!r}\n  Python {texts[n][max(0, at - 80):at + 80]!r}")
        print("見本と Python の答えが違います: " + "・".join(stale) if stale else f"見本 {len(texts)} 本は Python の答えと同じです")
        return 1 if stale else 0
    args.out.mkdir(parents=True, exist_ok=True)
    for name, text in texts.items():
        (args.out / name).write_text(text, encoding="utf-8", newline="\n")
        print(f"{name}: {len(text.encode('utf-8')) // 1024} KB")
    return 0


if __name__ == "__main__":
    sys.stdout.reconfigure(errors="replace")
    sys.exit(main())
