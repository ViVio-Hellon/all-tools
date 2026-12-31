"""窓(デスクトップ版)の通し試験。**Windows で、現場と同じ WebView2 の窓を動かす**

窓の画面へは、WebView2 の検査口(試験のときだけ開く。`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`)から
Playwright でつなぐ。Linux の窓は別の部品(WebKitGTK)なので飛ばす ── そちらは scripts/desktop_smoke.py。

    set ALLTOOLS_TEST_EXE=...\\AllTools.exe
    python -m unittest tests.test_exe_window
"""
from __future__ import annotations

import ctypes
import os
import socket
import threading
import time
import unittest

from tests._exe import ExeCase


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def press_close(pid: int) -> int:
    """窓の × を押したときに窓へ届くのと同じ WM_CLOSE を送る。送った窓の数を返す。"""
    from ctypes import wintypes

    user32 = ctypes.windll.user32
    user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.GetWindowTextLengthW.argtypes = [wintypes.HWND]
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    found: list = []

    @ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    def each(hwnd, _param):
        owner = wintypes.DWORD()
        user32.GetWindowThreadProcessId(hwnd, ctypes.byref(owner))
        if owner.value == pid and user32.IsWindowVisible(hwnd) and user32.GetWindowTextLengthW(hwnd):
            found.append(hwnd)
        return True

    user32.EnumWindows(each, 0)
    for hwnd in found:
        user32.PostMessageW(hwnd, 0x0010, 0, 0)
    return len(found)


@unittest.skipUnless(os.name == "nt" and os.environ.get("ALLTOOLS_TEST_EXE"),
                     "Windows で、ALLTOOLS_TEST_EXE に窓の exe があるときだけ")
class WindowTests(ExeCase):
    def open(self):
        from playwright.sync_api import sync_playwright

        port = free_port()
        self.run_ = self.start_window(
            WEBVIEW2_USER_DATA_FOLDER=str(self.dir / "窓"),
            WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=f"--remote-debugging-port={port}")
        ready = self.run_.wait_for("ready", timeout=180)
        self.assertNotIn("url", ready, "窓はポートを開かない(宛先を知らせない)")
        said = self.status()                       # 知らせを受けてすぐ
        self.assertEqual((said["code"], said["pid"]), (0, self.run_.proc.pid), said)
        pw = sync_playwright().start()
        self.addCleanup(pw.stop)
        browser = pw.chromium.connect_over_cdp(f"http://127.0.0.1:{port}")
        page = browser.contexts[0].pages[0]
        self.assertIsNotNone(page.query_selector("#tab-nippou"), "使えると知らせたときには、大きなタブが出ている")
        page.wait_for_selector("#tab-nippou", timeout=60000)
        page.reload()                              # つなぐ前に開いていた枠は Playwright から見えないことがある
        page.wait_for_selector("#tab-nippou", timeout=60000)
        self.asked: list = []
        self.answer = False

        def on_dialog(dialog) -> None:
            self.asked.append(dialog.message)
            dialog.accept() if self.answer else dialog.dismiss()

        page.on("dialog", on_dialog)
        return page

    def call_with(self, page, *args: str) -> tuple:
        out: list = []
        thread = threading.Thread(target=lambda: out.append(self.call(*args)))
        thread.start()
        while thread.is_alive():
            try:
                page.wait_for_timeout(50)
            except Exception:                      # noqa: BLE001 - 止まって窓が閉じた
                thread.join(60)
        return out[0]

    def wait_page(self, page, done, sec: float = 20) -> bool:
        end = time.monotonic() + sec
        while time.monotonic() < end:
            if done():
                return True
            page.wait_for_timeout(100)
        return bool(done())

    def test_4つの画面_打ちかけがあれば止めない_2つ目は開かない(self) -> None:
        page = self.open()
        for tool in ("nippou", "kanban", "calendar", "inspection"):
            with self.subTest(tool):
                page.click(f"#tab-{tool}")
                try:
                    page.frame_locator(f"#panel-{tool} iframe").locator(
                        "#quit, [data-quit], nav, header").first.wait_for(timeout=40000)
                except Exception as exc:           # noqa: BLE001 - 何が出ていたかを残す
                    self.fail(f"{exc}\n枠: {[f.url for f in page.frames]}\n"
                              + "\n".join(f.evaluate("document.body.innerText.slice(0, 300)") for f in page.frames))
        status = self.status()
        self.assertEqual((status["state"], status["mode"], status["code"]), ("ready", "desktop", 0), status)

        with self.subTest("2つ目"):
            second = self.start_window(WEBVIEW2_USER_DATA_FOLDER=str(self.dir / "窓"))
            self.assertTrue(second.wait_for("ready", timeout=60)["reused"])
            self.assertEqual(second.proc.wait(20), 0)
            self.assertIsNone(self.run_.proc.poll())

        page.click("#tab-settings")
        page.fill("#pw-new", "x")
        code, text = self.when_idle(lambda: self.call_with(page, "--stop"))
        self.assertEqual((code, len(text.splitlines())), (3, 1), text)
        self.assertIn("大設定", text)
        self.assertEqual(self.asked, [], "外からの停止では、画面に質問を出さない")
        page.fill("#pw-new", "")
        code, text = self.when_idle(lambda: self.call_with(page, "--stop"))
        self.assertEqual(code, 0, text)
        self.assertEqual(self.run_.proc.wait(30), 0)

    def test_窓の閉じるボタンは打ちかけを確かめる(self) -> None:
        page = self.open()
        page.click("#tab-settings")
        page.fill("#pw-new", "x")
        self.assertEqual(press_close(self.run_.proc.pid), 1)
        self.assertTrue(self.wait_page(page, lambda: self.asked), "確かめの窓が出ない")
        page.wait_for_timeout(2000)
        self.assertIsNone(self.run_.proc.poll(), "「キャンセル」で残る")
        page.fill("#pw-new", "")
        self.answer = True
        press_close(self.run_.proc.pid)
        self.assertEqual(self.run_.proc.wait(60), 0)


if __name__ == "__main__":
    unittest.main()
