"""通し試験から外枠(`日報複合ツール.exe`)を起こす・止める

Linux では、窓だけを持たない同じ中身の `alltools-headless`(配らない)を使う。Windows の Actions では
作った exe そのもの(環境変数 `ALLTOOLS_TEST_EXE`)。どちらも無ければ試験を飛ばす。

    cd src-tauri && cargo build -p alltools-core        # 先に作っておく
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from typing import Optional

ROOT = Path(__file__).resolve().parent.parent
_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def find() -> str:
    given = os.environ.get("ALLTOOLS_TEST_EXE", "").strip()
    names = [Path(given)] if given else [
        ROOT / "src-tauri" / "target" / kind / f"alltools-headless{ext}"
        for kind in ("debug", "release") for ext in ("", ".exe")]
    found = [p for p in names if p.is_file()]
    if given and not found:
        raise FileNotFoundError(f"ALLTOOLS_TEST_EXE がありません: {given}")
    return str(max(found, key=lambda p: p.stat().st_mtime)) if found else ""


def http(url: str, *, method: str = "GET", headers: Optional[dict] = None, body: Optional[bytes] = None, timeout: float = 30) -> tuple:
    """(状態, ヘッダー(名前は小文字), 本文)。4xx・5xx でも例外にしない。"""
    request = urllib.request.Request(url, data=body, method=method, headers=headers or {})
    try:
        with _OPENER.open(request, timeout=timeout) as reply:
            return reply.status, {k.lower(): v for k, v in reply.headers.items()}, reply.read()
    except urllib.error.HTTPError as exc:
        return exc.code, {k.lower(): v for k, v in exc.headers.items()}, exc.read()


class Running:
    """起こした外枠1つ。`events` は標準出力の通知。"""

    def __init__(self, env: dict, args: tuple) -> None:
        self.events: list = []
        self.proc = subprocess.Popen([find(), *args], cwd=tempfile.gettempdir(), env=env,
                                     stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        self._reader = threading.Thread(target=self._read, daemon=True)
        self._reader.start()

    def _read(self) -> None:
        for raw in self.proc.stdout:
            line = raw.decode("utf-8", "replace").strip()
            if line:
                try:
                    self.events.append(json.loads(line))
                except ValueError:
                    self.events.append({"event": "契約外の行", "line": line})

    def wait_for(self, *names: str, timeout: float = 120) -> dict:
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            got = next((e for e in list(self.events) if e.get("event") in names), None)
            if got:
                return got
            if self.proc.poll() is not None:
                self._reader.join(3)
                got = next((e for e in self.events if e.get("event") in names), None)
                if got:
                    return got
                break
            time.sleep(0.05)
        raise AssertionError(f"{names} の通知が来ません(終了コード {self.proc.poll()}): {self.events}")

    def close(self) -> None:
        self.proc.stdout.close()


class ExeCase(unittest.TestCase):
    """手元の領域を試験ごとに分けて、外枠を起こす。"""

    def setUp(self) -> None:
        if not find():
            self.skipTest("外枠がありません(cd src-tauri && cargo build -p alltools-core)")
        self.dir = Path(tempfile.mkdtemp(prefix="alltools_exe_"))
        self.addCleanup(shutil.rmtree, self.dir, ignore_errors=True)
        self.env = {**os.environ, "ALLTOOLS_LOCAL_DIR": str(self.dir / "AllTools"),
                    "LOCALAPPDATA": str(self.dir), "XDG_DATA_HOME": str(self.dir),
                    "ALLTOOLS_ROOT": str(ROOT), "ALLTOOLS_SHARED_DB_DIR": str(self.dir / "shared"),
                    "ALLTOOLS_QUIET": "1", "PYTHONDONTWRITEBYTECODE": "1"}
        (self.dir / "shared").mkdir()

    def start(self, *extra: str, launcher: bool = True, **env: str) -> Running:
        args = ("--browser", *(("--launcher-protocol", "1") if launcher else ("--no-browser",)), *extra)
        run = Running({**self.env, **env}, args)
        self.addCleanup(run.close)
        self.addCleanup(self._end, run)
        return run

    def _end(self, run: Running) -> None:
        if run.proc.poll() is None:
            self.call("--stop", "--force")
            try:
                run.proc.wait(30)
            except subprocess.TimeoutExpired:
                run.proc.kill()
                run.proc.wait(10)

    def start_window(self, **env: str) -> Running:
        run = Running({**self.env, **env}, ("--launcher-protocol", "1"))
        self.addCleanup(run.close)
        self.addCleanup(self._end, run)
        return run

    @staticmethod
    def when_idle(stop) -> tuple:
        """止める。起動した直後の同期などの最中は 3(処理中)が正しい答えなので、終わるのを待ってもう一度。"""
        end = time.monotonic() + 60
        while True:
            code, text = stop()
            if code != 3 or not text.startswith("処理中です") or time.monotonic() > end:
                return code, text
            time.sleep(0.5)

    def call(self, *args: str, timeout: float = 60) -> tuple:
        """`--status` `--stop` など。(終了コード, 出力)"""
        p = subprocess.run([find(), *args], cwd=tempfile.gettempdir(), env=self.env, stdin=subprocess.DEVNULL,
                           capture_output=True, timeout=timeout)
        return p.returncode, p.stdout.decode("utf-8", "replace").strip()

    def status(self) -> dict:
        code, text = self.call("--status")
        return {**json.loads(text), "code": code}
