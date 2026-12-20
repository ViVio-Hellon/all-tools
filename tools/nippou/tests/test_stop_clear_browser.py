"""停止の記号を消したら組の時間も消す・休憩(0)を消したら休憩の時刻も消す(v4.54.2)

    休憩の番号を消した場合同時に入力した時間も消すようにして下さい
"""
from __future__ import annotations

import sqlite3
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests._web import HAS_FLASK, SKIP_REASON, WebTestCase  # noqa: E402


@unittest.skipUnless(HAS_FLASK, SKIP_REASON)
class StopClearBrowserTests(WebTestCase):
    @classmethod
    def setUpClass(cls) -> None:
        from tests._browser import chromium_or_skip
        cls.pw, cls.browser = chromium_or_skip()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.browser.close()
        cls.pw.stop()

    def setUp(self) -> None:
        super().setUp()
        from tests.test_seq_entry import BrowserTests

        self.ctx = self.browser.new_context(viewport={"width": 1400, "height": 900})
        self.addCleanup(self.ctx.close)
        self.ctx.route("http://app.test/**", lambda route: BrowserTests._forward(self, route))
        self.errors: list[str] = []

    def open(self):
        page = self.ctx.new_page()
        page.on("pageerror", lambda e: self.errors.append(str(e)))
        page.goto("http://app.test/", wait_until="load")
        page.wait_for_selector("#grid-body")
        page.wait_for_timeout(600)
        if page.evaluate("document.body.classList.contains('needs-worker')"):
            page.fill("#hd-worker", "山田")
            page.dispatch_event("#hd-worker", "change")
            page.wait_for_function("!document.body.classList.contains('needs-worker')", timeout=5000)
        return page

    def set(self, page, field: str, value: str) -> None:
        """隠れている組(②〜⑤)にも置けるよう、欄に直に置いて focus → change を起こす。"""
        page.evaluate("""([id, v]) => { const el = document.getElementById(id);
          el.dispatchEvent(new Event('focus')); el.value = v;
          el.dispatchEvent(new Event('input', {bubbles: true}));
          el.dispatchEvent(new Event('change', {bubbles: true})); }""", [field, value])
        page.wait_for_timeout(300)

    @staticmethod
    def brk(page) -> str:
        """休憩の時刻(欄が消えていれば空)。"""
        return page.evaluate("(document.querySelector('[data-break=\"1\"]') || {value: ''}).value")

    def test_休憩の記号を消すと時間も休憩の時刻も消える(self) -> None:
        page = self.open()
        self.set(page, "S1", "0")
        self.set(page, "TH1", "60")
        # 休憩の時刻の欄(画面に出ていればそれ、無ければ値だけ置く)
        page.evaluate("""() => { let el = document.querySelector('[data-break="1"]');
          if (!el) { el = document.createElement('input'); el.dataset.break = '1'; document.body.append(el); }
          el.value = '11:00〜12:00'; }""")
        self.set(page, "S1", "")
        self.assertEqual(page.input_value("#TH1"), "", "記号を消したのに時間が残った")
        self.assertEqual(self.brk(page), "",
                         "休憩を消したのに休憩の時刻が残った")
        self.assertEqual(self.errors, [])

    def test_ほかの組に休憩が残れば休憩の時刻は残す_記号を変えただけなら時間は残す(self) -> None:
        page = self.open()
        self.set(page, "S1", "0")
        self.set(page, "TH1", "30")
        self.set(page, "SS1", "0")
        self.set(page, "THS1", "30")
        page.evaluate("""() => { let el = document.querySelector('[data-break="1"]');
          if (!el) { el = document.createElement('input'); el.dataset.break = '1'; document.body.append(el); }
          el.value = '11:00〜12:00'; }""")
        self.set(page, "S1", "")
        self.assertEqual(page.input_value("#TH1"), "")
        self.assertEqual(self.brk(page), "11:00〜12:00")
        self.set(page, "SS1", "1")                       # 0 → 1(消してはいない)
        self.assertEqual(page.input_value("#THS1"), "30")


if __name__ == "__main__":
    unittest.main()
