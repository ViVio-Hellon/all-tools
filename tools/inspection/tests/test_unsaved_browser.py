"""設定の画面で、保存していない入力があるときの知らせ ── 本物のブラウザで

以前は点検表だけ、閉じる・止めるときに何も言わず、打ったフォルダが黙って消えていた。
日報複合ツールの枠の中で動かし、枠(親)からの「閉じる前の頼み」への答えを見る。
"""
from __future__ import annotations

import unittest

from tests._page_browser import PageBrowserCase

#: 親(大きなタブの画面)の代わり。頼みを送り、返事を溜める
PARENT = """
(url) => {
  document.body.innerHTML = "";
  window.replies = [];
  window.addEventListener("message", (e) => { if (e.data && e.data.seq) window.replies.push(e.data); });
  const f = document.createElement("iframe");
  f.style.cssText = "width:1200px;height:800px;border:0";
  f.name = "tool";
  f.src = url;
  document.body.append(f);
  window.ask = (seq) => f.contentWindow.postMessage({ type: "alltools:before-close", seq }, "*");
}
"""


class UnsavedTests(PageBrowserCase):
    def type_folder(self, target, text: str = "") -> None:
        target.click("#btn-settings")
        target.wait_for_selector("#settings-dialog[open]")
        if text:
            self.put(target, text)

    def put(self, target, text: str) -> None:
        # 鍵(管理者)が掛かっているあいだ欄は打てないので、フォルダの一覧から選んだときと同じく値を入れる
        target.evaluate("(t) => { document.getElementById('settings-folder').value = t; }", text)

    def unsaved(self, target) -> list:
        return target.evaluate("window.__remoteStopUnsaved()")

    def test_打つまでは無く_打つと名前が出て_やめると消える(self) -> None:
        page = self.open("/")
        self.assertEqual(self.unsaved(page), [])
        self.type_folder(page)
        self.assertEqual(self.unsaved(page), [], "開いただけでは出さない")
        self.put(page, "Z:\\\\点検表の新しい場所")
        self.assertEqual(self.unsaved(page), ["設定の「点検表ルートフォルダ」"])
        page.evaluate("document.getElementById('settings-dialog').close()")
        self.assertEqual(self.unsaved(page), [], "画面を閉じたら、残っていない")
        self.assertEqual(self.errors, [])

    def test_ブラウザのタブを閉じるときに確かめる(self) -> None:
        page = self.open("/")
        ask = "() => !window.dispatchEvent(new Event('beforeunload', { cancelable: true }))"
        self.assertFalse(page.evaluate(ask), "何も打っていなければ訊かない")
        self.type_folder(page, "Z:\\\\点検表")
        self.assertTrue(page.evaluate(ask))

    def test_枠の中では_閉じる前に訊き_やめると閉じない(self) -> None:
        page = self.open("/")
        page.evaluate(PARENT, page.url)
        frame = page.wait_for_selector("iframe").content_frame()
        frame.wait_for_selector("#btn-settings")
        frame.wait_for_function("window.__alltoolsHandlesClose === true")

        def ask(seq: int) -> None:
            page.evaluate("(n) => window.ask(n)", seq)
            page.wait_for_function("(n) => window.replies.some((r) => r.seq === n)", arg=seq)

        def done(seq: int):
            page.wait_for_function(
                "(n) => window.replies.some((r) => r.seq === n && r.type === 'alltools:before-close-done')", arg=seq)
            return page.evaluate(
                "(n) => window.replies.find((r) => r.seq === n && r.type === 'alltools:before-close-done').ok", seq)

        ask(1)
        self.assertTrue(done(1), "残っていなければ、訊かずに閉じてよい")

        self.type_folder(frame, "Z:\\\\点検表")
        ask(2)
        button = frame.get_by_role("button", name="保存せずに閉じる")
        button.wait_for()
        self.assertIn("設定の「点検表ルートフォルダ」", frame.inner_text("body"))
        page.keyboard.press("Escape")
        self.assertFalse(done(2), "やめたら閉じない")

        ask(3)
        button.wait_for()
        button.click()
        self.assertTrue(done(3))


if __name__ == "__main__":
    unittest.main()
