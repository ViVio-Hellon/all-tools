"""画面の部品(HTML・CSS・JS・設定・VBScript・説明書の画像)が、前の版と同じか

画面の部品の細かい試験(本物のブラウザで押して確かめる 数百件)は、Python で待ち受けを立てる既定ブランチにある。
この版の部品が既定ブランチと同じなら、その結果はここでも成り立つ。**変えた部品は下に全部書く**(書いていない
違いが1つでもあれば失敗)。変えた所は、exe を起こして押す試験(`test_exe_browser.py`・`test_exe_window.py`)で確かめる。
"""
from __future__ import annotations

import os
import subprocess
import unittest
from pathlib import Path

from tests import _exe

ROOT = _exe.ROOT
#: 変えた部品と、その中で変えた所
CHANGED = {
    "portal/static/js/settings.js": "「処理の切り替え」の欄を外した。「入口の処理(Python)」→「入口の処理」",
    "portal/static/js/shell.js": "「…の処理(Python)」→「…の処理」",
    "portal/templates/settings.html": "「処理の切り替え」の欄を外した",
    "tools/nippou/app/static/js/views/settings.js": "「集計CSVの作り方」「集計CSVの照合」の欄を外した",
    "tools/nippou/app/templates/settings.html": "「集計CSVの作り方」「集計CSVの照合」の欄を外した",
    "config/app.json": "版",
    "config/tools.json": "説明の文",
}
FOLDERS = ("portal/static", "portal/templates", "config", *(f"tools/{t}/{d}" for t in ("nippou", "kanban", "calendar", "inspection") for d in ("app", "config")))


def parts(root: Path) -> dict:
    said = subprocess.run(["git", "-c", "core.quotePath=false", "ls-files", "-z", *FOLDERS], cwd=root, capture_output=True, check=True).stdout.decode("utf-8")
    names = [n for n in said.split("\0") if n and not n.endswith(".py") and not n.startswith("portal/static/manual/") and (root / n).is_file()]
    return {n: (root / n).read_bytes() for n in names}


@unittest.skipUnless(os.environ.get("ALLTOOLS_TEST_OLD_ROOT"), "前の版がありません(ALLTOOLS_TEST_OLD_ROOT)")
class PartsTests(unittest.TestCase):
    def test_変えたと書いた部品のほかは前の版と同じ(self) -> None:
        old, new = parts(_exe.OLD_ROOT), parts(ROOT)
        self.assertGreater(len(new), 150)
        self.assertEqual(sorted(set(old) ^ set(new)), [], "増えた・無くなった部品")
        self.assertEqual(sorted(n for n in old if old[n] != new[n]), sorted(CHANGED))

    def test_変えた部品は消したか言い換えただけ(self) -> None:
        """足した動きが無いこと。言い換えた行は「(Python)」を取ると前と同じになる。"""
        old, new = parts(_exe.OLD_ROOT), parts(ROOT)
        for name in CHANGED:
            if name.startswith("config/"):
                continue
            with self.subTest(name=name):
                before = iter(old[name].decode("utf-8").replace("(Python)", "").splitlines())
                for line in new[name].decode("utf-8").splitlines():
                    self.assertTrue(any(line == b for b in before), f"前の版に無い行: {line}")

    def test_見本と比べるひな形は前の版と同じ(self) -> None:
        """Rust の試験(`nippou_screens.rs`・`portal.rs`)が使う、欄を外す前のひな形。"""
        for kept, name in (("nippou_settings.html", "tools/nippou/app/templates/settings.html"), ("portal_settings.html", "portal/templates/settings.html")):
            with self.subTest(name=name):
                self.assertEqual((ROOT / "src-tauri/biz/tests/before" / kept).read_bytes(), (_exe.OLD_ROOT / name).read_bytes())

    def test_クリップボードの絵の読み方は前の版と同じ(self) -> None:
        """Rust の試験(`windows_parts.rs`)が画素を比べる相手。違うのは、もう1つを読み込む行だけ。"""
        for name in ("clipboard_image.py", "png_encoder.py"):
            with self.subTest(name=name):
                old = (_exe.OLD_ROOT / "tools/inspection/app/services" / name).read_text(encoding="utf-8")
                self.assertEqual((ROOT / "src-tauri/biz/tests/before" / name).read_text(encoding="utf-8"), old.replace("from app.services.png_encoder", "from png_encoder"))


if __name__ == "__main__":
    unittest.main()
