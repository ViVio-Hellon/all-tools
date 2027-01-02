#!/usr/bin/env python3
"""現場に置く一式(exe の `--make-dist` が作ったフォルダ)に、欠けた物も余分な物も無いかを確かめる(GitHub Actions)

    python scripts/check_dist.py --make <リポジトリの外の新しいフォルダ> --exe <入れる exe> [--run]     作ってから確かめる
    python scripts/check_dist.py --dist <一式の入ったフォルダ> --exe <入れた exe> [--run]  できている物を確かめる

- このリポジトリにある物のうち、「配らない物」(下の NOT_SHIPPED)以外が**全部入っていて、中身も同じ**こと
- 余分な物(ログ・手元のデータ・開発の道具)が入っていないこと
- `--run`: その一式の exe を、何も無い手元の領域で起こし、入口と4つのツールの画面が出て、止められること
"""
from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = "日報複合ツール.exe"
#: 作るときに足す物(元のリポジトリには無い)
MADE = {EXE, "配布メモ.txt"}
#: 開発にしか使わない物。**ここに無い物が一式に入っていなければ失敗**
NOT_SHIPPED = (".git*", ".github/*", "contract/*", "crates/*", "src-tauri/*", "tests/*", "tools/*/tests/*", "tools/*/.git*", "scripts/trial/*", "scripts/*.py", "scripts/*.mjs", "scripts/*.ps1")
TOOLS = ("nippou", "kanban", "calendar", "inspection")


def wanted(root: Path = ROOT) -> list[str]:
    said = subprocess.run(["git", "-c", "core.quotePath=false", "ls-files", "-z"], cwd=root, capture_output=True, check=True).stdout.decode("utf-8")
    return [name for name in said.split("\0") if name and not any(fnmatch.fnmatchcase(name, p) for p in NOT_SHIPPED)]


def problems(dist: Path, exe: Path, root: Path = ROOT) -> list[str]:
    have = {p.relative_to(dist).as_posix() for p in dist.rglob("*") if p.is_file()} if dist.is_dir() else set()
    want = wanted(root)
    out = [f"入っていません: {n}" for n in sorted({*want, *MADE} - have)]
    out += [f"余分な物です: {n}" for n in sorted(have - {*want, *MADE})]
    out += [f"中身が違います: {n}" for n in want if n in have and (dist / n).read_bytes() != (root / n).read_bytes()]
    if EXE in have and (dist / EXE).read_bytes() != exe.read_bytes():
        out.append(f"中身が違います: {EXE}")
    # この版は exe だけで動く。Python が1つでも入っていたら、作り間違い
    out += [f"Python の物が入っています: {n}" for n in sorted(have) if n.endswith((".py", ".pyc", ".pyw")) or "requirements" in n]
    return out


def run(dist: Path) -> list[str]:
    """一式の exe を起こして、5つの画面を出し、止める。"""
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    with tempfile.TemporaryDirectory(prefix="alltools_dist_", ignore_cleanup_errors=True) as temp:
        home = Path(temp)
        (home / "shared").mkdir()
        env = {k: v for k, v in os.environ.items() if not k.startswith(("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_"))}
        env.update(LOCALAPPDATA=temp, XDG_DATA_HOME=temp, ALLTOOLS_LOCAL_DIR=str(home / "AllTools"), ALLTOOLS_SHARED_DB_DIR=str(home / "shared"), ALLTOOLS_QUIET="1")
        exe = str(dist / EXE)
        proc = subprocess.Popen([exe, "--browser", "--launcher-protocol", "1"], cwd=temp, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        try:
            ready = next((e for e in map(json.loads, filter(None, (raw.strip() for raw in proc.stdout))) if e.get("event") in ("ready", "error")), {})
            if ready.get("event") != "ready":
                return [f"使えるようになりません: {ready}"]
            base = ready["url"].split("?")[0].rstrip("/")
            page = opener.open(base + "/", timeout=60).read().decode("utf-8")
            token = re.search(r'"token": "([^"]+)"', page)[1]
            bad = []
            for tool in TOOLS:
                ask = urllib.request.Request(f"{base}/api/tools/{tool}/open", data=b"{}", method="POST", headers={"X-Tool-Token": token, "Content-Type": "application/json"})
                url, end = json.loads(opener.open(ask, timeout=60).read())["url"], time.monotonic() + 90
                while True:
                    text = opener.open(url, timeout=60).read().decode("utf-8", "replace")
                    if re.search(r"token", text) and "を起動しています" not in text:
                        break
                    if time.monotonic() > end:
                        bad.append(f"{tool} の画面が出ません: {text[:300]}")
                        break
                    time.sleep(0.3)
            return bad
        finally:
            for _ in range(60):                                      # 起きた直後の同期などの最中は 3(処理中)
                if subprocess.run([exe, "--stop"], cwd=temp, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=120).returncode != 3:
                    break
                time.sleep(0.5)
            try:
                proc.wait(60)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(10)
            proc.stdout.close()


def main() -> int:
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    parser = argparse.ArgumentParser()
    place = parser.add_mutually_exclusive_group(required=True)
    place.add_argument("--dist", type=Path)
    place.add_argument("--make", type=Path)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--run", action="store_true")
    args = parser.parse_args()
    dist = (args.dist or args.make).resolve() / "日報複合ツール"
    if args.make:
        made = subprocess.run([str(args.exe.resolve()), "--make-dist", "--no-settings", "--out", str(dist), "--exe", str(args.exe.resolve())], env={**os.environ, "ALLTOOLS_ROOT": str(ROOT)},
                              stdin=subprocess.DEVNULL, capture_output=True, timeout=600)
        if made.returncode:
            print("一式を作れません: " + (made.stdout + made.stderr).decode("utf-8", "replace"))
            return 1
    found = problems(dist, args.exe)
    found += run(dist) if args.run and not found else []
    print("\n".join(found) if found else f"一式に欠けはありません({len(wanted()) + len(MADE)} 個)" + ("。起動 → 5つの画面 → 停止 も確かめました" if args.run else ""))
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
