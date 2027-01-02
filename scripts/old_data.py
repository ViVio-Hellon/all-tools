#!/usr/bin/env python3
"""前の版(Python で動く版)に、5つのツールのデータを書かせる(GitHub Actions だけで使う)

    python scripts/old_data.py --old <前の版の一式> --exe <前の版の exe> --home C:\\genba

Python の無い Windows の試験(`scripts/no_python.mjs`)が、ここでできたフォルダを**同じ場所**に置いて新しい版を起こし、
前の版のデータがそのまま見えるかを確かめる。値は全部ここで作った字。

できるもの: <home>\\Local・Roaming(手元の領域)・共有・日報・点検表・env.json(起こすときの環境変数)・want.json(前の版が答えた中身)
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sqlite3
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOOLS = ("nippou", "kanban", "calendar", "inspection")
DAY = "2026/05/20"
SAID = "前の版で書いた連絡"
CARDS = ("管理番号", "資材", "サイズ", "欲", "不", "更新日", "発送", "倉庫確認日時", "常設品", "保留", "注文中日時")
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def table(conn: sqlite3.Connection, name: str, columns: tuple, rows: list) -> None:
    conn.execute(f'CREATE TABLE "{name}" ({", ".join(chr(34) + c + chr(34) + (" INTEGER PRIMARY KEY" if c == "ID" else " TEXT") for c in columns)})')
    conn.executemany(f'INSERT INTO "{name}" VALUES ({",".join("?" * len(columns))})', rows)


def share(folder: Path) -> None:
    """共有フォルダの作り物(中身の形は現場と同じ)。"""
    folder.mkdir(parents=True)
    with sqlite3.connect(folder / "看板マスタ.sqlite3") as conn:
        table(conn, "看板_LVC", CARDS, [(str(i), f"見本の資材{i}", f"{i * 100}", "", "〇", "", "", "", "〇", "", "") for i in range(1, 7)])
        table(conn, "Form状態管理", ("ライン名", "状態", "更新日時", "ホスト名"), [])
    conn.close()
    with sqlite3.connect(folder / "連絡帳.sqlite3") as conn:
        table(conn, "休み管理", ("ID", "日付", "区分", "登録内容", "識別コード", "直", "残業者", "早出者", "班", "ライン", "記入班", "登録日時"), [])
        table(conn, "削除履歴", ("ID", "削除日時", "削除実行者", "対象日付", "区分", "登録内容", "識別コード", "班", "ライン"), [])
    conn.close()
    with sqlite3.connect(folder / "梱包資材マスタ.sqlite3") as conn:
        table(conn, "班員名簿", ("管理番号", "苗字", "班", "名前", "読み", "担当ライン"), [("9001", "見本", "A", "見本 一", "みほん", "LVC")])
    conn.close()


def write(path: Path, value: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=1), encoding="utf-8")


def prepare(home: Path, old: Path) -> dict:
    """手元の領域と設定。起こすときの環境変数を返す。"""
    local, shared, nippou = home / "Local", home / "共有", home / "日報"
    share(shared)
    for name in ("app", "access", "ref", "monthly", "sound", "配布設定"):
        (nippou / name).mkdir(parents=True)
    for line, kind in (("梱包", "日常点検"), ("梱包", "月例点検")):
        (home / "点検表" / line / kind).mkdir(parents=True)
        (home / "点検表" / line / kind / f"{line}_{kind}_見本.xlsx").touch()
    write(local / "AllTools" / "data" / "user_settings.json", {"shared_db_dir": str(shared), "python_tools": ["portal", *TOOLS]})
    write(local / "LineCalendar" / "data" / "settings.json", {"PCライン": "LVC", "保存用DBフォルダ": str(shared), "マスタDBフォルダ": str(shared)})
    write(home / "Roaming" / "KanbanSystem" / "config.json", {"_形式": 2, "shared_db_path": str(shared / "看板マスタ.sqlite3"), "line": "LVC"})
    sheets = json.loads((old / "tools" / "inspection" / "config" / "inspection.json").read_text(encoding="utf-8"))
    sheets["root_folder"], sheets["excel"]["backend"] = str(home / "点検表"), "dummy"
    write(home / "点検表の設定.json", sheets)
    return {"LOCALAPPDATA": str(local), "APPDATA": str(home / "Roaming"), "XDG_DATA_HOME": str(local), "XDG_CONFIG_HOME": str(home / "Roaming"), "ALLTOOLS_QUIET": "1", "COMPUTERNAME": "PC-1",
            "ALLTOOLS_LOGIN_ID": "user1", "ALLTOOLS_PC_NAME": "PC-1", "KANBAN_LOGIN_ID": "user1", "KANBAN_PC_NAME": "PC-1", "CALENDAR_LOGIN_ID": "user1", "CALENDAR_PC_NAME": "PC-1",
            "INSPECTION_BUSINESS_CONFIG": str(home / "点検表の設定.json"),
            "NIPPOU_APP_DIR": str(nippou / "app"), "NIPPOU_ACCESS_DIR": str(nippou / "access"), "NIPPOU_GW_REF_DIR": str(nippou / "ref"), "NIPPOU_MONTHLY_DIR": str(nippou / "monthly"),
            "NIPPOU_SOUND_DIR": str(nippou / "sound"), "NIPPOU_DIST_DIR": str(nippou / "配布設定")}


def fetch(url: str, token: str = "", body=None) -> str:
    heads = {"X-Tool-Token": token, "Content-Type": "application/json", "X-Screen-Id": "gamen-1"}
    return OPENER.open(urllib.request.Request(url, data=None if body is None else json.dumps(body, ensure_ascii=False).encode("utf-8"), headers=heads, method="GET" if body is None else "POST"), timeout=60).read().decode("utf-8")


def waited(look, why: str):
    end = time.monotonic() + 120
    while True:
        found = look()
        if found:
            return found
        if time.monotonic() > end:
            raise SystemExit(why)
        time.sleep(0.3)


def operate(base: str) -> dict:
    """前の版の画面がするのと同じ頼みを出し、そのあとの答えを控える。"""
    token = re.search(r'"token": "([^"]+)"', fetch(base + "/"))[1]
    at = {}
    for tool in TOOLS:
        url = json.loads(fetch(f"{base}/api/tools/{tool}/open", token, {}))["url"].rstrip("/")

        def key():
            text = fetch(url + "/")
            found = None if "を起動しています" in text else re.search(r'token["\']?\s*(?:[:=]|content=)\s*["\']([^"\']{20,})["\']', text)
            return found and found[1]
        at[tool] = (url, waited(key, f"{tool} の画面が出ません"))
    ask = lambda tool, path, body=None: json.loads(fetch(at[tool][0] + path, at[tool][1], body))                # noqa: E731
    # 看板: 1番を出す
    waited(lambda: ask("kanban", "/api/board").get("board"), "看板の取り込みが終わりません")
    card = next(c for c in cards(ask("kanban", "/api/board")) if str(c["mgmt_no"]) == "1")
    ask("kanban", "/api/board/order", {"line": "LVC", "mgmt_no": "1", "rev": card["rev"]})
    waited(lambda: ask("kanban", "/api/status")["undelivered"] == 0, "看板が共有へ届きません")
    # カレンダー: 連絡と休み
    waited(lambda: ask("calendar", "/api/health")["ready"], "カレンダーの準備が終わりません")
    fetch(at["calendar"][0] + "/api/screen/claim", at["calendar"][1], {"screen_id": "gamen-1", "force": True})
    ask("calendar", "/api/comment", {"date": DAY, "line": "LVC", "group": "A", "text": SAID, "submit_id": "s1"})
    ask("calendar", "/api/rest", {"date": DAY, "code": "9001", "shift": "2"})
    # 点検表と大設定: 画面の色
    ask("inspection", "/api/settings", {"theme": "dark"})
    fetch(f"{base}/api/settings/theme", token, {"theme": "dark"})
    return {"日報": sorted([k["report_date"], k["line"], k["shift"], k["page"]] for k in ask("nippou", "/api/settings/db-keys?all=1")["keys"]),
            "看板": [c for c in cards(ask("kanban", "/api/board")) if str(c["mgmt_no"]) == "1"], "カレンダー": ask("calendar", f"/api/day/{DAY}"),
            "点検表": ask("inspection", "/api/settings")["settings"]["theme"], "大設定": re.search(r'"themeDefault": "(\w+)"', fetch(base + "/"))[1]}


def cards(value) -> list:
    """看板の答えの中の、札の並び(入れ子のどこにあっても)。"""
    if isinstance(value, dict):
        return [value] if "mgmt_no" in value and "rev" in value else [c for v in value.values() for c in cards(v)]
    return [c for v in value for c in cards(v)] if isinstance(value, list) else []


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    for name in ("old", "exe", "home"):
        ap.add_argument(f"--{name}", type=Path, required=True)
    args = ap.parse_args()
    home, old = args.home.resolve(), args.old.resolve()
    env = prepare(home, old)
    clean = {k: v for k, v in os.environ.items() if not k.startswith(("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_"))}
    made = {**clean, **env, "PYTHONIOENCODING": "utf-8", "PYTHONDONTWRITEBYTECODE": "1"}
    subprocess.run([sys.executable, str(ROOT / "tests" / "_nippou_push.py"), str(home / "日報" / "二つ目")], env={**made, "ALLTOOLS_TEST_OLD_ROOT": str(old)}, check=True, timeout=180)
    run = {**made, "ALLTOOLS_ROOT": str(old)}
    proc = subprocess.Popen([str(args.exe.resolve()), "--browser", "--launcher-protocol", "1"], env=run, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    ready = next((e for e in map(json.loads, filter(None, (raw.strip() for raw in proc.stdout))) if e.get("event") in ("ready", "error")), {})
    if ready.get("event") != "ready":
        raise SystemExit(f"前の版が起きません: {ready}")
    try:
        want = operate(ready["url"].split("?")[0].rstrip("/"))
    finally:
        waited(lambda: subprocess.run([str(args.exe.resolve()), "--stop"], env=run, stdin=subprocess.DEVNULL, capture_output=True, timeout=120).returncode != 3, "前の版が止まりません")
        proc.wait(60)
    log = "".join(p.read_text(encoding="utf-8", errors="replace") for p in (home / "Local").rglob("*.log"))
    if "(exe の中)" in log or "exe の中(Rust)" in log:
        raise SystemExit("前の版が Python でなく exe で動きました")
    write(home / "env.json", env)
    write(home / "want.json", want)
    print(json.dumps(want, ensure_ascii=False)[:3000])
    return 0


if __name__ == "__main__":
    sys.exit(main())
