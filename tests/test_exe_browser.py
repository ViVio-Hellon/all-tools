"""ブラウザ版の外枠(exe の `--browser`)を本当に動かす通し試験(連携契約 v1)。

配るものと同じ中身の外枠が、入口と4ツールの Python を起こし、本物のブラウザで画面を出す。
"""
from __future__ import annotations

import json
import re
import time
import unittest

from tests._browser import chromium_or_skip
from tests._exe import ExeCase, http


def until(what, timeout: float = 30, step: float = 0.1):
    end = time.monotonic() + timeout
    while True:
        got = what()
        if got or time.monotonic() > end:
            return got
        time.sleep(step)


class Entrance(ExeCase):
    """引数・通知・状態・停止(画面は開かない)。"""

    def test_動いていないとき(self) -> None:
        self.assertEqual((self.status()["state"], self.status()["code"]), ("stopped", 1))
        self.assertEqual(self.call("--stop")[0], 0)
        self.assertEqual(self.call("--stop", "--force")[0], 0)
        code, text = self.call("--stpo")
        self.assertEqual(code, 1)
        self.assertIn("--stpo", text)

    def test_起動から停止まで(self) -> None:
        run = self.start()
        ready = run.wait_for("ready")
        self.assertRegex(ready["url"], r"^http://127\.0\.0\.1:\d+/$")
        self.assertFalse(ready["reused"])
        self.assertEqual(ready["pid"], run.proc.pid)
        self.assertEqual({e["event"] for e in run.events}, {"progress", "ready"})
        self.assertEqual(sum(e["event"] == "ready" for e in run.events), 1)
        base = ready["url"].rstrip("/")

        code, _, body = http(f"{base}/api/health")
        health = json.loads(body)
        self.assertEqual((code, health["app_id"], health["pid"], health["ready"]),
                         (200, "nlm.all-tools", run.proc.pid, True))
        status = self.status()
        self.assertEqual((status["state"], status["code"], status["url"], status["mode"]),
                         ("ready", 0, ready["url"], "browser"))

        with self.subTest("ほかの所からの要求は断る"):
            self.assertEqual(http(f"{base}/", headers={"Host": "evil.example"})[0], 403)
            self.assertEqual(http(f"{base}/api/tabs", headers={"Origin": "http://127.0.0.1:1"})[0], 403)
            self.assertEqual(http(f"{base}/api/tabs")[0], 401, "合言葉が無い")
            for path in ("/api/shutdown", "/__alltools__/restart", "/api/close-answer"):
                self.assertEqual(http(f"{base}{path}", method="POST", body=b"{}")[0], 401, path)

        page = http(f"{base}/")[2].decode("utf-8")
        token = re.search(r'"token": "([^"]+)"', page).group(1)
        mine = {"X-Tool-Token": token, "Content-Type": "application/json"}
        opened = json.loads(http(f"{base}/api/tools/kanban/open", method="POST", headers=mine, body=b"{}")[2])
        tool = opened["url"].rstrip("/")
        self.assertNotEqual(tool, base)
        self.assertNotIn("?", opened["url"], "合言葉を宛先に付けない")
        with self.subTest("ツールを枠に入れてよいのは入口だけ・合言葉は足さない"):
            _, headers, _ = http(f"{tool}/")
            self.assertIn(f"frame-ancestors 'self' {base} ", headers.get("content-security-policy", "") + " ")
            self.assertNotIn("x-frame-options", headers)
            self.assertIn(http(f"{tool}/api/shutdown", method="POST", body=b"{}")[0], (401, 403))

        with self.subTest("2つ目は、動いている方を使う"):
            again = self.start()
            second = again.wait_for("ready")
            self.assertEqual((second["reused"], second["url"], second["pid"]), (True, ready["url"], run.proc.pid))
            self.assertEqual(again.proc.wait(10), 0)

        code, text = self.call("--stop")
        self.assertEqual((code, len(text.splitlines())), (0, 1), text)
        self.assertEqual(run.proc.wait(10), 0)
        self.assertEqual(self.status()["state"], "stopped")

    def test_処理中の見せかけ(self) -> None:
        """契約の試験の入口: 止めない(3)。--force なら止める。"""
        run = self.start(LAUNCHER_CONTRACT_TEST_BUSY="1")
        run.wait_for("ready")
        self.assertEqual((self.status()["state"], self.status()["code"]), ("busy", 0))
        code, text = self.call("--stop")
        self.assertEqual(code, 3, text)
        self.assertEqual(len(text.splitlines()), 1)
        self.assertIsNone(run.proc.poll())
        self.assertEqual(self.call("--stop", "--force")[0], 0)
        self.assertEqual(run.proc.wait(20), 0)


class Screens(ExeCase):
    """画面を本物のブラウザで開く。"""

    def setUp(self) -> None:
        super().setUp()
        pw, self.browser = chromium_or_skip()
        self.addCleanup(pw.stop)
        self.addCleanup(self.browser.close)
        self.context = self.browser.new_context()

    def open(self, *, tool: str = "nippou", **env: str):
        self.run_ = self.start(**env)
        self.url = self.run_.wait_for("ready")["url"]
        page = self.context.new_page()
        page.goto(self.url)
        page.click(f"#tab-{tool}")
        return page

    def frame(self, page, tool: str, selector: str):
        """そのツールの本体の画面が出るまで待つ(起動の途中の画面から移る)。"""
        inside = page.frame_locator(f"#panel-{tool} iframe")
        inside.locator(selector).first.wait_for(timeout=90000)
        return inside

    def wait_page(self, page, done, timeout: float = 30):
        """ページの動きを進めながら待つ。"""
        end = time.monotonic() + timeout
        while time.monotonic() < end:
            got = done()
            if got:
                return got
            page.wait_for_timeout(100)
        return done()

    def test_全部のツールの画面が出て_閉じたら終わる(self) -> None:
        page = self.open()
        for tool in ("nippou", "kanban", "calendar", "inspection"):
            with self.subTest(tool):
                page.click(f"#tab-{tool}")
                self.frame(page, tool, "#quit, [data-quit], nav, header")
        page.reload()                                  # 読み直しでは終わらない
        page.wait_for_selector("#tab-nippou")
        page.wait_for_timeout(11500)
        self.assertIsNone(self.run_.proc.poll(), "読み直しで終わった")
        page.close()
        self.assertEqual(self.run_.proc.wait(40), 0)

    def test_外からの停止_大設定の打ちかけは止めずに知らせる(self) -> None:
        page = self.open()
        page.click("#tab-settings")
        page.fill("#pw-new", "x")
        code, text = self.when_idle(lambda: self.call_with(page, "--stop"))
        self.assertEqual(code, 3, text)
        self.assertIn("大設定", text)
        self.assertIsNone(self.run_.proc.poll())
        page.fill("#pw-new", "")
        code, text = self.when_idle(lambda: self.call_with(page, "--stop"))
        self.assertEqual(code, 0, text)
        page.wait_for_selector("#ended[open]", timeout=8000)
        self.assertEqual(self.run_.proc.wait(20), 0)

    def test_外からの停止は_看板の書きかけを置き終えてから止める(self) -> None:
        page = self.open(tool="kanban")
        inside = self.frame(page, "kanban", "nav")
        inside.locator("body").evaluate("() => window.uiMemory.setItem('kanban.comments.draft/L1/1', '書きかけ')")
        code, text = self.when_idle(lambda: self.call_with(page, "--stop"))
        self.assertEqual(code, 0, text)
        page.wait_for_selector("#ended[open]", timeout=8000)
        kept = [p.read_text(encoding="utf-8") for p in self.dir.rglob("ui_memory.json")]
        self.assertTrue(any("書きかけ" in t for t in kept), kept)

    def call_with(self, page, *args: str) -> tuple:
        """ページを動かしたまま `--stop` を呼ぶ(画面が答えられるように)。"""
        import threading

        out: list = []
        thread = threading.Thread(target=lambda: out.append(self.call(*args)))
        thread.start()
        while thread.is_alive():
            page.wait_for_timeout(50)
        return out[0]

    def test_値を引き取れなかった端末には1回だけ知らせる(self) -> None:
        logs = self.dir / "AllTools" / "logs"
        logs.mkdir(parents=True)
        (logs / "portal_20990101.log").write_text("2020-01-02 03:04:05,000 INFO [portal.web] 前の版\n", encoding="utf-8")
        page = self.open()
        page.wait_for_selector(".toast--stay:has-text('引き継げていない')")
        self.frame(page, "nippou", "#quit, [data-quit], nav, header")
        page.reload()
        page.wait_for_selector("#tab-nippou")
        page.wait_for_timeout(1500)
        self.assertEqual(page.locator(".toast--stay:has-text('引き継げていない')").count(), 0)

    def test_初めての端末には知らせない(self) -> None:
        page = self.open()
        page.wait_for_timeout(1000)
        self.assertEqual(page.locator(".toast--stay:has-text('引き継げていない')").count(), 0)

    def test_看板はその場でモードの切り替えに備えて起こし直せる(self) -> None:
        page = self.open(tool="kanban")
        inside = self.frame(page, "kanban", "nav")
        base = page.eval_on_selector("#panel-kanban iframe", "f => new URL(f.src).origin")
        page.wait_for_timeout(2000)
        before = self._began(base)
        inside.locator("body").evaluate(
            "() => fetch('/__alltools__/restart', {method: 'POST', headers: {'X-Tool-Token': window.APP.token}})"
            ".then(() => { location.href = '/'; })")
        again = lambda: (self._began(base) or 0) > before + 1  # noqa: E731
        self.wait_page(page, again, 60)
        self.assertTrue(again(), "起こし直していない")
        self.frame(page, "kanban", "nav")

    @staticmethod
    def _began(base: str):
        """本体が動き始めた時刻(看板は exe の中で動くので、プロセス番号では見分けられない)。準備中なら None。"""
        try:
            now = json.loads(http(f"{base}/api/health")[2])
            return time.time() - now["uptime_sec"] if now["ready"] else None
        except (ValueError, KeyError):
            return None


if __name__ == "__main__":
    unittest.main()
