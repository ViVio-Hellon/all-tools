#!/usr/bin/env python3
"""配る形のフォルダを、人とランチャーが使うとおりに動かして確かめる(GitHub Actions の Windows)

    python scripts/check_windows.py --trial <make_trial.py が作ったフォルダ>

【配る一式(日報複合ツール\\)】いまの Python 版ランチャーと同じ手順 = 起動ファイルを起こし、
launcher_check.bat が 0 を返すまでたずね、launcher_stop.bat で止める。
    1. 日報複合ツール.exe   2. Start.vbs   3. stop.bat の戻り値(人のいない所では質問しない)   4. start.bat --check
【試しの一式】試しに起動.bat をダブルクリックと同じ形で起こし、写しだけを使うことを確かめる。

道には空白・かっこ・日本語を入れる。設定・データは使い捨てのフォルダに置く。
"""
from __future__ import annotations

import argparse
import ctypes
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path[:0] = [str(ROOT / "scripts")]
from desktop_smoke import make_work  # noqa: E402

LIMIT = 90.0                          # いまのランチャーが起動失敗とみなすまで(秒)
URL = re.compile(r"http://(127\.0\.0\.1|localhost):(\d{2,5})/[^\s)」）]*")   # ランチャーの tool_entries と同じ
PREFIXES = ("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_")
results: list = []


def check(label: str, ok, detail="") -> None:
    results.append(bool(ok))
    print(f"  {'OK' if ok else 'NG'}  {label}  {str(detail)[:200]}", flush=True)


def bat(path: Path, env: dict, *args, timeout: float = 90) -> tuple:
    """(終了コード, 最後の行)。出力はランチャーと同じく一時ファイルで受ける。"""
    line = " ".join(['"%s"' % path, *args])
    with tempfile.TemporaryFile() as out:
        proc = subprocess.Popen('cmd.exe /d /s /c "%s"' % line, env=env, cwd=str(path.parent),
                                stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT)
        try:
            code = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(proc.pid)], capture_output=True)
            code = "終わらない"
        out.seek(0)
        data = out.read()
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        text = data.decode("cp932", "replace")
    lines = [x.strip() for x in text.splitlines() if x.strip()]
    return code, (lines[-1] if lines else ""), lines


def wait_ready(folder: Path, env: dict) -> tuple:
    began = time.monotonic()
    seen: list = []
    while time.monotonic() - began < LIMIT:
        code, line, _ = bat(folder / "launcher_check.bat", env, timeout=10)
        if code not in seen:
            seen.append(code)
        if code == 0:
            return True, time.monotonic() - began, line, seen
        time.sleep(0.5)
    return False, time.monotonic() - began, line, seen


def as_launcher(folder: Path, work: Path) -> None:
    env = {**os.environ, **make_work(work)}
    env.pop("ALLTOOLS_ROOT")                            # 配る形では、exe のある所が本体
    env["LOCALAPPDATA"], env["APPDATA"] = str(work / "Local"), str(work / "Roaming")
    exe = folder / "日報複合ツール.exe"
    if ctypes.windll.kernel32.GetACP() != 932:
        # .vbs は PC の文字コード(日本語 Windows は 932)で読まれる。英語版の Windows では日本語の名前が
        # 化けるので、Start.vbs が次に探す英字の名前でも置く(日本語の名前での起動は実機で確かめる)
        shutil.copy2(exe, folder / "AllTools.exe")
        print("  (この PC は日本語 Windows ではないので、Start.vbs は AllTools.exe を起こす)")
    for label, command in (("日報複合ツール.exe", [str(exe)]),
                           ("Start.vbs", ["wscript.exe", str(folder / "Start.vbs")])):
        print(f"■ いまのランチャーの手順: {label}")
        code, line, _ = bat(folder / "launcher_check.bat", env)
        check("起動の前は 1(動いていない)", code == 1, (code, line))
        started = subprocess.Popen(command, env=env, cwd=str(folder))
        ok, sec, line, seen = wait_ready(folder, env)
        check("90秒以内に 0(使える)になる", ok, f"{sec:.1f}秒 {seen} {line}")
        if label == "Start.vbs":
            check("Start.vbs はすぐ戻る", started.poll() == 0, started.poll())
            url = URL.search(line[:80])                 # ランチャーは80字までを見る
            check("答えの行にいまの URL がある(ポートの決め打ちがいらない)", url, line)
            if started.poll() is None:
                started.kill()                          # 自分が起こした wscript(知らせの窓で止まっている)
        end = time.monotonic() + 60
        while True:                                # 起動した直後の同期の最中は 3(処理中)が正しい。終わるのを待つ
            code, line, lines = bat(folder / "launcher_stop.bat", env)
            if code != 3 or not line.startswith("処理中です") or time.monotonic() > end:
                break
            time.sleep(0.5)
        check("launcher_stop.bat は 0 と1行", code == 0 and len(lines) == 1, (code, lines))
        code, line, _ = bat(folder / "launcher_check.bat", env)
        check("止めたあとは 1", code == 1, (code, line))

    print("■ stop.bat・start.bat")
    busy = subprocess.Popen([str(exe), "--browser", "--launcher-protocol", "1"],
                            env=dict(env, LAUNCHER_CONTRACT_TEST_BUSY="1"), cwd=str(folder),
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    ok, sec, line, _ = wait_ready(folder, env)
    check("(準備)処理中の状態で起動", ok, line)
    code, line, lines = bat(folder / "stop.bat", env)
    check("stop.bat: 処理中は 3。キーを押せない所では質問しない",
          code == 3 and not any("強制終了" in x for x in lines), (code, lines))
    code, line, lines = bat(folder / "stop.bat", dict(env, STOP_NOPAUSE="1"), "--force", "/nopause")
    check("stop.bat --force は 0 で止まる", code == 0 and busy.wait(timeout=30) is not None, (code, lines))
    code, line, lines = bat(folder / "start.bat", env, "--check")
    check("start.bat --check は 0", code == 0, lines[-3:])


def digest(root: Path) -> dict:
    return {str(p): (hashlib.sha256(p.read_bytes()).hexdigest(), p.stat().st_mtime_ns)
            for p in root.rglob("*") if p.is_file()}


def as_trial(top: Path, work: Path) -> None:
    """ふだんの設定がある PC で、試しに起動.bat を動かす。"""
    print("■ 試しに起動.bat")
    usual, share = work / "ふだん", work / "共有"
    shutil.copytree(top / "中身" / "見本データ", share)
    conf = usual / "Roaming" / "KanbanSystem" / "config.json"
    conf.parent.mkdir(parents=True)
    conf.write_text(json.dumps({"shared_db_path": str(share / "看板マスタ.sqlite3"), "line": "L1"},
                               ensure_ascii=False), encoding="utf-8")
    portal = usual / "Local" / "AllTools" / "data" / "user_settings.json"
    portal.parent.mkdir(parents=True)
    portal.write_text(json.dumps({"shared_db_dir": str(share)}, ensure_ascii=False), encoding="utf-8")
    before = {**digest(usual), **digest(share)}
    env = {k: v for k, v in os.environ.items() if not k.startswith(PREFIXES)}
    env.update(LOCALAPPDATA=str(usual / "Local"), APPDATA=str(usual / "Roaming"), ALLTOOLS_QUIET="1")
    run = top / "試しに起動.bat"
    for label, args in (("窓", ()), ("ブラウザ版", ("--browser", "--no-browser"))):
        code, line, lines = bat(run, env, *args, timeout=300)
        check(f"{label}: ダブルクリックと同じ形で起動でき、窓を残さず終わる(0)", code == 0, lines)
        began = time.monotonic()
        while True:
            code, line, _ = bat(run, env, "--status", "--text")
            if code == 0 or time.monotonic() - began > LIMIT:
                break
            time.sleep(1)
        check(f"{label}: 使えるようになる", code == 0, (f"{time.monotonic() - began:.0f}秒", line))
        url = URL.search(line)
        check(f"{label}: 宛先は{'ある' if args else '無い(ポートを開かない)'}", bool(url) == bool(args), line)
        if url:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
                    url.group(0) + "api/health", timeout=20) as res:
                health = json.loads(res.read().decode("utf-8"))
            check("ふだんのものとは別のアプリとして動く", health["app_id"] == "nlm.all-tools.trial", health)
        code, line, _ = bat(run, env, "--stop", "--force")
        check(f"{label}: 止まる", code == 0, line)
    check("ふだんの設定・データと共有は1バイトも変わらない", {**digest(usual), **digest(share)} == before,
          sorted(set(digest(usual)) - set(before))[:3])


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--trial", required=True)
    args = ap.parse_args()
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(errors="replace")
    work = Path(tempfile.mkdtemp(prefix="alltools-win-"))
    top = work / "業務 ツール(試し)"
    shutil.copytree(args.trial, top)
    as_launcher(top / "日報複合ツール", work / "launcher")
    as_trial(top, work)
    print(f"結果: {len(results)} 項目中 {results.count(False)} 件 NG")
    return 1 if False in results else 0


if __name__ == "__main__":
    sys.exit(main())
