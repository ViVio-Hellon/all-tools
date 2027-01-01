#!/usr/bin/env python3
"""デスクトップ版(日報複合ツール.exe)を本当に起動して確かめる(GitHub Actions の Windows でも流す)

確かめること:
    1. 大きなタブの画面が入口の Python から届き、画面の JS が動く
       ── 入口のログに「大きなタブの画面がつながりました(デスクトップ版)」が出る
    2. **4つのツールの画面がそれぞれの Python から届く**(大きなタブの枠の中)
       ── 「<タブ> の画面が出ました: <ツールの画面の題名>」が4つ出る。ツールの待機画面
          (「…を起動しています」)ではなく、本体の画面の題名が出るまで待つ
          (ツールの画面に差し込んだ台本が、大きなタブの画面へ知らせた証拠。
           外枠(Rust)→ ツールの Python → 外枠 → 枠 → 大きなタブの画面 → 入口の Python が1周した)
    3. **どのプロセスもポートで待ち受けていない**(exe・5つの Python・WebView の子プロセス)
    4. ブラウザ版は起動しない(後から開いたほうが止まる): 同じ exe の `--browser`、前の版の Python の
       ブラウザ版(start_app.py)、各ツールのブラウザ版(tools/<ツール>/start_app.py)
    5. **業務ツール統合ランチャーの入口**: 起動確認(`--status`、launcher_check.bat)が
       「使える」と答え、終了の入口(`--stop`、launcher_stop.bat)で exe が自分で終わる。
       そのあと起動確認は「動いていない」
    6. exe が終わると Python も終わる(取り残さない)

使い方:
    python scripts/desktop_smoke.py --exe src-tauri/target/release/AllTools.exe
    (Linux では DISPLAY が要る。例: xvfb-run -a python scripts/desktop_smoke.py --exe ...)

作業用のフォルダ(手元の領域・共有の DB の代わり・各ツールの設定)は一時フォルダに作る。
本番の領域は触らない。
"""
from __future__ import annotations

import argparse
import json
import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
WINDOWS = os.name == "nt"
TABS = {"nippou": "日報", "kanban": "看板", "calendar": "カレンダー", "inspection": "点検表"}
#: まだ Python で動くツール(ほかは exe の中だけで動く。docs/Rust移行台帳.md)
BY_PYTHON = ["nippou"]


def process_pairs() -> list[tuple[int, int]]:
    """いま動いているプロセスの (pid, 親の pid)。"""
    if WINDOWS:
        out = subprocess.run(
            ["powershell", "-NoProfile", "-Command",
             "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ProcessId) $($_.ParentProcessId)\" }"],
            capture_output=True, text=True).stdout
        pairs = [tuple(map(int, line.split())) for line in out.splitlines() if line.strip()]
    else:
        pairs = []
        for name in os.listdir("/proc"):
            if name.isdigit():
                try:
                    stat = Path(f"/proc/{name}/stat").read_text()
                    pairs.append((int(name), int(stat.rsplit(")", 1)[1].split()[1])))
                except (OSError, ValueError, IndexError):
                    pass
    return pairs


def children(pid: int, *, before: frozenset[int] = frozenset()) -> list[int]:
    """pid の子孫(孫も)。

    `before` は exe を起こす前から居たプロセス。**子孫に数えない。** Windows の
    「親の pid」は親が終わったあとも残り、その番号は使い回される。前から居たもの
    (exe を作ったときの vctip.exe など)の親の番号が、たまたま exe の pid と同じに
    なることがある。
    """
    pairs = [(child, ppid) for child, ppid in process_pairs() if child not in before]
    found, frontier = [], [pid]
    while frontier:
        parent = frontier.pop()
        for child, ppid in pairs:
            if ppid == parent and child not in found:
                found.append(child)
                frontier.append(child)
    return found


def listening_ports(pids: set[int]) -> dict[int, list[int]]:
    """その pid たちが待ち受けている TCP ポート。"""
    result: dict[int, list[int]] = {}
    if WINDOWS:
        out = subprocess.run(["netstat", "-ano", "-p", "TCP"], capture_output=True, text=True).stdout
        out += subprocess.run(["netstat", "-ano", "-p", "TCPv6"], capture_output=True, text=True).stdout
        for line in out.splitlines():
            cols = line.split()
            if len(cols) >= 5 and cols[3].upper() == "LISTENING" and cols[4].isdigit():
                pid = int(cols[4])
                if pid in pids:
                    result.setdefault(pid, []).append(int(cols[1].rsplit(":", 1)[1]))
        return result
    inodes: dict[str, int] = {}
    for name in ("/proc/net/tcp", "/proc/net/tcp6"):
        if os.path.exists(name):
            for line in Path(name).read_text().splitlines()[1:]:
                cols = line.split()
                if cols[3] == "0A":
                    inodes[cols[9]] = int(cols[1].split(":")[1], 16)
    for pid in pids:
        try:
            fds = os.listdir(f"/proc/{pid}/fd")
        except OSError:
            continue
        for fd in fds:
            try:
                target = os.readlink(f"/proc/{pid}/fd/{fd}")
            except OSError:
                continue
            if target.startswith("socket:[") and target[8:-1] in inodes:
                result.setdefault(pid, []).append(inodes[target[8:-1]])
    return result


def command_line(pid: int) -> str:
    if WINDOWS:
        out = subprocess.run(["powershell", "-NoProfile", "-Command",
                              f"(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine"],
                             capture_output=True, text=True).stdout
        return out.strip()
    try:
        return Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\0", b" ").decode("utf-8", "replace")
    except OSError:
        return ""


def image_name(pid: int) -> str:
    """その pid のプログラムの名前(msedgewebview2.exe など)。分からなければ空。

    コマンド行は、終わりかけのプロセスでは読めないことがある(CI で「コマンド行を読めない」が
    2つ残って落ちた)。名前は tasklist がプロセスの一覧から出すので、終わり際でも読める。
    """
    if not WINDOWS:
        try:
            return Path(f"/proc/{pid}/comm").read_text().strip()
        except OSError:
            return ""
    done = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH", "/FO", "CSV"],
                          capture_output=True, text=True)
    for line in done.stdout.splitlines():
        cells = [c.strip().strip('"') for c in line.split('","')]
        if len(cells) > 1 and cells[1] == str(pid):
            return cells[0]
    return ""


def is_webview(name: str, cmd: str) -> bool:
    """画面を描く部品(WebView2)のプロセスか。名前かコマンド行で見る。"""
    return "msedgewebview2" in name.lower() or "msedgewebview2" in cmd.lower()


def alive(pid: int) -> bool:
    """その pid のプロセスが居るか。**分からないときは「居る」と答える。**

    以前は tasklist の出力に pid の字が含まれるかだけを見ていたので、tasklist が一瞬失敗して
    何も返さないと「居ない」になり、子が終わるのを待つ(40 秒まで)見張りがその場で打ち切られて
    いた ── 直後に数え直すとまだ終わり際の子が居て、「残ったプロセスがあります」と落ちた。
    はっきり「該当なし」と言われたときだけ「居ない」にし、読めないときは待ち続ける。
    """
    if WINDOWS:
        done = subprocess.run(["tasklist", "/FI", f"PID eq {pid}", "/NH", "/FO", "CSV"],
                              capture_output=True, text=True)
        if done.returncode != 0:
            return True                           # 読めなかった。打ち切らない
        for line in done.stdout.splitlines():
            cells = [c.strip().strip('"') for c in line.split('","')]
            if len(cells) > 1 and cells[1] == str(pid):
                return True                       # 2 列目が PID(ちょうど一致)
        # 該当が無いときは「INFO: …」(日本語の Windows は「情報: …」)が出る。何も出なければ分からない
        return not ("INFO:" in done.stdout or "情報:" in done.stdout or "INFO:" in done.stderr
                    or "情報:" in done.stderr)
    return os.path.exists(f"/proc/{pid}")


def make_work(work: Path) -> dict[str, str]:
    """作業用のフォルダと、各ツールへ渡す環境変数。本番の共有フォルダ・手元の領域は見ない。"""
    share = work / "share"
    share.mkdir(parents=True)
    # 看板の共有の代わり(看板マスタに L1 の看板を 2 枚)
    cols = ("[管理番号] NUMERIC, [資材] TEXT, [サイズ] TEXT, [欲] TEXT, [不] TEXT, [更新日] DATETIME,"
            " [発送] TEXT, [倉庫確認日時] DATETIME, [常設品] TEXT, [保留] TEXT, [注文中日時] DATETIME")
    db = sqlite3.connect(str(share / "看板マスタ.sqlite3"))
    db.execute(f"CREATE TABLE [看板_L1] ({cols})")
    db.executemany("INSERT INTO [看板_L1] VALUES (?, ?, ?, '', '〇', '', '', '', '〇', '', '')",
                   [(1, "外装紙", "2200"), (2, "テープ", "50")])
    db.execute("CREATE TABLE [Form状態管理] ([ライン名] TEXT, [状態] TEXT, [更新日時] DATETIME, [ホスト名] TEXT)")
    db.commit()
    db.close()
    kanban_settings = work / "kanban" / "settings"
    kanban_settings.mkdir(parents=True)
    (kanban_settings / "config.json").write_text(json.dumps({
        "shared_db_path": str(share / "看板マスタ.sqlite3"),
        "sqlite_path": str(work / "kanban" / "local" / "kanban.sqlite3"),
        "log_dir": str(work / "kanban" / "logs"), "line": "L1",
    }), encoding="utf-8")
    env = {
        "ALLTOOLS_ROOT": str(ROOT),
        "ALLTOOLS_LOCAL_DIR": str(work / "portal"),
        # タブ表示権限の共有の DB は空(表が無い)→ 全部のタブが出る
        "ALLTOOLS_SHARED_DB_DIR": str(share),
        "ALLTOOLS_LOGIN_ID": "smoke", "ALLTOOLS_PC_NAME": "SMOKE-PC",
        "NIPPOU_LOCAL_DIR": str(work / "nippou" / "local"),
        "NIPPOU_APP_DIR": str(work / "nippou" / "app"),
        "NIPPOU_DIST_DIR": str(work / "nippou" / "配布設定"),
        "KANBAN_LOCAL_DIR": str(work / "kanban" / "local"),
        "KANBAN_SETTINGS_DIR": str(kanban_settings),
        "KANBAN_CONFIG": str(kanban_settings / "config.json"),
        "KANBAN_DISTRIBUTION_DIR": str(work / "kanban" / "配布設定"),
        "KANBAN_LOGIN_ID": "smoke", "KANBAN_PC_NAME": "SMOKE-PC",
        "CALENDAR_HOME": str(work / "calendar" / "home"),
        "CALENDAR_LOCAL_DIR": str(work / "calendar" / "local"),
        "CALENDAR_PC_NAME": "SMOKE-PC",
        "INSPECTION_LOCAL_DIR": str(work / "inspection" / "local"),
        "INSPECTION_DISTRIBUTION_DIR": str(work / "inspection" / "配布設定"),
        "PYTHONIOENCODING": "utf-8", "ALLTOOLS_QUIET": "1",
    }
    if os.environ.get("SMOKE_PYTHON"):
        env["ALLTOOLS_PYTHON"] = os.environ["SMOKE_PYTHON"]
    return env


def portal_log(work: Path) -> str:
    return "".join(p.read_text(encoding="utf-8", errors="replace")
                   for p in sorted((work / "portal" / "logs").glob("portal_*.log")))


def shell_log_tail(work: Path) -> str:
    path = work / "portal" / "logs" / "desktop_shell.log"
    return ("--- 外枠の記録\n" + path.read_text(encoding="utf-8", errors="replace")[-3000:]) if path.is_file() else ""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", required=True)
    parser.add_argument("--timeout", type=float, default=240)
    args = parser.parse_args()

    exe = args.exe
    work = Path(tempfile.mkdtemp(prefix="alltools_smoke_"))
    env = dict(os.environ, **make_work(work))
    ok = True

    def result(good: bool, text: str) -> None:
        nonlocal ok
        print(("[OK] " if good else "[NG] ") + text, flush=True)
        ok = ok and good

    # ---- 1・2: 起動して、大きなタブと4つのツールの画面が出るのを待つ ----
    started = time.monotonic()
    # --demo: 点検表は模擬の点検表で動く(共有フォルダの Excel を見に行かない)
    before = frozenset(child for child, _ in process_pairs())
    app = subprocess.Popen([str(Path(args.exe).resolve()), "--demo"], env=env, cwd=str(ROOT))
    print(f"起動しました: pid={app.pid} 作業={work}", flush=True)
    joined = re.compile(r"大きなタブの画面がつながりました\(デスクトップ版\): (\S+)")
    shown = {tool: re.compile(rf"画面: {title} の画面が出ました: (.*?)\(") for tool, title in TABS.items()}
    seen: dict[str, str] = {}
    text = ""
    while time.monotonic() - started < args.timeout:
        if app.poll() is not None:
            result(False, f"exe が先に終わりました(終了コード {app.returncode})")
            break
        text = portal_log(work)
        match = joined.search(text)
        if match:
            seen.setdefault("shell", match.group(1))
        for tool, pattern in shown.items():
            for found in pattern.finditer(text):
                title = found.group(1).strip()
                if "起動しています" not in title:      # ツールの待機画面ではなく本体
                    seen.setdefault(tool, title or "(題名なし)")
        if len(seen) == len(TABS) + 1:
            break
        time.sleep(0.5)
    took = time.monotonic() - started
    result("shell" in seen, f"大きなタブの画面がつながりました({took:.1f}秒): {seen.get('shell', '')}")
    for tool, title in TABS.items():
        result(tool in seen, f"{title} の画面が出ました: {seen.get(tool, '(出ていません)')}")
    # 確認ダイアログ(confirm など)がブラウザのもの(答えを待つ)か。置き換えられていると
    # `if (!confirm(..))` が訊かずに進む(Windows では各ツールの画面にも入る)
    kinds = re.findall(r"画面: (.+?) の画面が出ました: .*?\[確認ダイアログ: (\w+)\]", text)
    kinds += [("大きなタブ", k) for k in re.findall(r"つながりました\(デスクトップ版\): .*?\[確認ダイアログ: (\w+)\]", text)]
    bad = sorted({who for who, kind in kinds if kind != "native"})
    result(bool(kinds) and not bad,
           "確認ダイアログはどの画面もブラウザのもの(答えを待つ)" if kinds and not bad
           else f"確認ダイアログが置き換えられています: {bad or '(記録がありません)'}")
    if len(seen) < len(TABS) + 1:
        print("--- 入口のログの末尾")
        print("\n".join(text.splitlines()[-30:]))
        shell_log = work / "portal" / "logs" / "desktop_shell.log"
        if shell_log.is_file():
            print("--- 外枠の記録")
            print(shell_log.read_text(encoding="utf-8", errors="replace")[-3000:])

    if app.poll() is None:
        # ---- 3: 待ち受けが無い ----
        tree = {app.pid, *children(app.pid, before=before)}
        # Python で動くのは入口と、まだ exe の中に移していないツールだけ(py ランチャ経由だと1つが2つに見える)
        lines = [line for line in map(command_line, tree) if "bridge.py" in line]
        running = [tool for tool in TABS if any(re.search(rf"[\\/]{tool}[\\/]", line) for line in lines)]
        result(len(lines) >= len(BY_PYTHON) + 1 and running == BY_PYTHON,
               f"Python で動くのは入口と {BY_PYTHON}(実際: {running}、{len(lines)} 個)")
        ports = listening_ports(tree)
        result(not ports, f"待ち受けはありません(調べたプロセス {len(tree)} 個)" if not ports
               else f"待ち受けているプロセスがあります: {ports}")

        # ---- 4: ブラウザ版は起動しない(後から開いたほうが止まる) ----
        def entry(*args: str) -> subprocess.CompletedProcess:
            return subprocess.run([str(Path(exe).resolve()), *args], env=env, cwd=str(ROOT), capture_output=True,
                                  text=True, encoding="utf-8", errors="replace", timeout=90)

        def last_line(done: subprocess.CompletedProcess) -> str:
            lines = [line for line in done.stdout.splitlines() if line.strip()]
            return lines[-1] if lines else ""

        other = entry("--browser", "--launcher-protocol", "1")
        result(other.returncode != 0 and "already_running_other_mode" in other.stdout,
               f"同じ exe のブラウザ版は起動しません: {last_line(other)}")
        done = subprocess.run([sys.executable, str(ROOT / "start_app.py"), "--no-browser"],
                              env=env, cwd=str(ROOT), capture_output=True, text=True,
                              encoding="utf-8", errors="replace", timeout=120)
        result(done.returncode != 0 and "デスクトップ版" in done.stdout + done.stderr,
               "前の版の Python のブラウザ版も起動しません(デスクトップ版が動いている)")
        for tool, title in TABS.items():
            tool_dir = ROOT / "tools" / tool
            done = subprocess.run([sys.executable, str(tool_dir / "start_app.py"), "--no-browser"],
                                  env=env, cwd=str(tool_dir), capture_output=True, text=True,
                                  encoding="utf-8", errors="replace", timeout=120)
            said = done.stdout + done.stderr
            result("日報複合ツールの窓" in said, f"{title}のブラウザ版は起動しません"
                   + ("" if "日報複合ツールの窓" in said else f": {said[-300:]}"))

        # ---- 5: ランチャーの入口(起動確認・終了。窓の × と同じ流れで閉じる) ----
        checked = entry("--status", "--text")
        result(checked.returncode == 0,
               f"ランチャーの起動確認: 使える(終了コード {checked.returncode}: {last_line(checked)})")
        others = [pid for pid in tree if pid != app.pid]
        # 止める前の名前を覚えておく。**終わったプロセスの番号は、Windows がすぐ別のプロセスに
        # 使い回す**(Windows の CI で、私たちの子が終わったあとの番号を svchost.exe が使っていて
        # 「残った」と言った)。最後に名前が変わっていれば、それは別のプロセス
        names_then = {pid: image_name(pid) for pid in others}
        began = time.monotonic()
        stopped = entry("--stop")
        while stopped.returncode == 3 and last_line(stopped).startswith("処理中です") and time.monotonic() - began < 60:
            time.sleep(0.5)                        # 起動した直後の同期の最中。終わるのを待つ
            stopped = entry("--stop")
        try:
            app.wait(timeout=30)
        except subprocess.TimeoutExpired:
            pass
        closed = app.poll() is not None
        result(stopped.returncode == 0 and closed,
               f"ランチャーの終了の入口で窓が閉じました({time.monotonic() - began:.1f}秒・終了コード "
               f"{stopped.returncode}: {last_line(stopped)}・exe の終了コード {app.poll()})")
        if closed:
            after = entry("--status", "--text")
            result(after.returncode == 1, f"閉じたあとの起動確認: 動いていない(終了コード {after.returncode})")

        # ---- 6: exe が終わると Python も終わる ----
        if app.poll() is None:
            print(shell_log_tail(work), flush=True)
            app.terminate()
            app.wait(timeout=30)
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline and any(alive(p) for p in others):
            time.sleep(0.5)
        left = [p for p in others if alive(p)]
        # **残ったものの名前とコマンド行を出す**(前は pid だけで、何が残ったのか分からなかった)。
        # 確かめたいのは「exe を止めたら Python(と私たちが起こした子)も終わる」こと。画面を描く
        # WebView2(msedgewebview2)は Edge の部品で、終わり際の片付けは OS とその部品が持つ ──
        # それだけが残ったときは知らせるだけにする(Windows の CI で2回、終わり際に1つ残った)
        # 名前はプロセスの一覧から(終わり際でも読める)、コマンド行は読めれば添える。名前も読めず
        # もう一覧に居なければ、名前を調べるあいだに終わったもの(残っていない)
        named = {p: (image_name(p), command_line(p)) for p in left}
        named = {p: v for p, v in named.items() if v[0] or v[1] or alive(p)}
        reused = {p: v for p, v in named.items()
                  if names_then.get(p) and v[0] and v[0].lower() != names_then[p].lower()}
        for p, (name, _cmd) in reused.items():
            print(f"  pid={p} は別のプロセス({names_then[p]} → {name})に使い回されました(残っていません)",
                  flush=True)
        named = {p: v for p, v in named.items() if p not in reused}
        webview = [p for p, (name, cmd) in named.items() if is_webview(name, cmd)]
        ours = [p for p in named if p not in webview]
        for p, (name, cmd) in named.items():
            print(f"  残った pid={p}: {name or '(名前を読めない)'} {cmd[:300] or '(コマンド行を読めない)'}",
                  flush=True)
        if webview and not ours:
            print(f"[注意] 画面の部品(WebView2)だけが終わり際に残りました: {webview}", flush=True)
        result(not ours, "exe を止めたら子プロセス(Python など)も終わりました" if not ours
               else f"exe を止めても残ったプロセスがあります: {ours}")
    print("結果:", "OK" if ok else "NG")
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
