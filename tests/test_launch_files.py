"""起動ファイル(ブラウザ版の Start.vbs / start.bat / stop.bat、配布の make_dist.bat)

- **CP932(Shift-JIS)・CRLF。** WSH は .vbs をシステムの ANSI コードページ(日本語の
  Windows では 932)で読む。cmd.exe は .bat をコンソールのコードページで読む
- .bat は chcp の行より前を ASCII だけにする(切り替える前に日本語のバイトが来ると崩れる)
- 呼んでいるファイルが同じフォルダにある
"""
from __future__ import annotations

import re
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LAUNCHERS = ("Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat",
             "scripts/make_shortcuts.vbs")


class EncodingTests(unittest.TestCase):
    def test_CP932でCRLF(self) -> None:
        for name in LAUNCHERS:
            with self.subTest(name=name):
                data = (ROOT / name).read_bytes()
                data.decode("cp932")                       # 読めること
                self.assertNotIn(b"\r\r", data)
                self.assertEqual(data.count(b"\n"), data.count(b"\r\n"), "LF だけの行がある")
                self.assertFalse(data.startswith(b"\xef\xbb\xbf"), "BOM を付けない")

    def test_batはchcpより前がASCIIだけ(self) -> None:
        for name in ("start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat"):
            with self.subTest(name=name):
                data = (ROOT / name).read_bytes()
                head, sep, _rest = data.partition(b"chcp 932")
                self.assertTrue(sep, "chcp 932 が無い")
                head.decode("ascii")

    def test_配布のbatは英字だけ(self) -> None:
        data = (ROOT / "scripts" / "make_dist.bat").read_bytes()
        data.decode("ascii")
        self.assertEqual(data.count(b"\n"), data.count(b"\r\n"))

    def test_git_はこれらを書き換えない(self) -> None:
        """.gitattributes で -text(CRLF・CP932 をそのまま残す)。"""
        attrs = (ROOT / ".gitattributes").read_text(encoding="utf-8")
        for pattern in ("*.vbs", "*.bat"):
            self.assertRegex(attrs, rf"(?m)^{re.escape(pattern)}\s+.*-text")


class ContentTests(unittest.TestCase):
    def text(self, name: str) -> str:
        return (ROOT / name).read_bytes().decode("cp932")

    def test_Start_vbsはexeをブラウザ版で起こし_待たずに戻る(self) -> None:
        text = self.text("Start.vbs")
        self.assertIn('fso.BuildPath(here, "日報複合ツール.exe")', text)
        self.assertIn('shell.Run Chr(34) & exe & Chr(34) & " --browser", 1, False', text)
        self.assertIn("見つかりません", text, "このファイルだけを写した PC で理由を出す")

    def test_ショートカットはツールのフォルダにStart_vbsとexeを指して作る(self) -> None:
        """配った先で1回押す。scripts の1つ上に (ブラウザ版)・(デスクトップ版) の2つ。"""
        text = self.text("scripts/make_shortcuts.vbs")
        self.assertIn("fso.GetParentFolderName(fso.GetParentFolderName(WScript.ScriptFullName))", text,
                      "ツールのフォルダは scripts の1つ上(押したときの場所)")
        self.assertIn('BROWSER_LABEL = "(ブラウザ版)"', text)
        self.assertIn('DESKTOP_LABEL = "(デスクトップ版)"', text)
        self.assertIn('fso.BuildPath(root, "Start.vbs")', text)
        self.assertIn('link.IconLocation = icon', text)
        self.assertIn('exe & ",0"', text, "デスクトップ版のアイコンは exe のもの")
        self.assertIn("がありません", text, "exe が無ければ作らずに知らせる")
        code = "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("'"))
        self.assertNotRegex(code, r"(?i)python|\.Run\b|\.Exec\b", "Python も外のプログラムも起こさない")
        # 探す exe は配る名前が先。配布の決まり(make_dist の EXE_NAME)と食い違わない
        import importlib.util
        spec = importlib.util.spec_from_file_location("alltools_make_dist_sc", ROOT / "scripts" / "make_dist.py")
        make_dist = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(make_dist)
        self.assertIn(f'EXE_NAMES = Array("{make_dist.EXE_NAME}"', text)

    def test_ランチャーの入口(self) -> None:
        """業務ツール統合ランチャーの入口。繰り返し・隠れて呼ばれるので pause も質問も置かない(連携契約 v1 §8)。"""
        for name, args in (("launcher_check.bat", "--status --text"), ("launcher_stop.bat", "--stop %*")):
            with self.subTest(name=name):
                text = self.text(name)
                self.assertIn(f'start "" /b /wait "%EXE%" {args}\r\nexit /b %errorlevel%', text,
                              "終了を待ち、終了コードをそのまま返す")
                self.assertNotRegex(text, r"(?mi)^\s*(pause|set /p)\b")

    def test_どの起動ファイルもexeだけを呼ぶ(self) -> None:
        """Python を直に起こす道が残ると、窓とブラウザ版の取り合いの決まりが2つになる。"""
        for name in ("Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat"):
            with self.subTest(name=name):
                code = "\n".join(line for line in self.text(name).splitlines()
                                 if not re.match(r"(?i)\s*(rem\b|')", line))
                self.assertNotRegex(code, r"(?i)pythonw?\b|\.py\b")
                self.assertIn("日報複合ツール.exe", code)
                self.assertIn("AllTools.exe", code, "日本語 Windows 以外で使う英字の名前")
        for name in ("start_app.py", "process_manager.py", "bridge.py", "scripts/make_dist.py"):
            self.assertTrue((ROOT / name).is_file(), name)

    def test_exeが知っている引数だけを渡す(self) -> None:
        cli = (ROOT / "src-tauri" / "core" / "src" / "cli.rs").read_text(encoding="utf-8")
        known = set(re.findall(r'"(--[a-z-]+|/nopause)"', cli[cli.index("const KNOWN"):cli.index("];", cli.index("const KNOWN"))]))
        for name in ("Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat"):
            for line in self.text(name).splitlines():
                if "%EXE%" in line and line.startswith("start ") or line.startswith("shell.Run"):
                    self.assertLessEqual(set(re.findall(r"--[a-z-]+", line)), known, f"{name}: {line}")

    def test_stop_batは止めないとき理由を見せて聞く(self) -> None:
        """0 止めた / 3 止めなかった / 1 失敗。人が居るときだけ聞き、Y のときだけ強制。"""
        text = self.text("stop.bat")
        self.assertIn('start "" /b /wait "%EXE%" --stop %*\r\nset "CODE=%errorlevel%"', text)
        asked = text.index("set /p")
        self.assertLess(text.index('if "%NOPAUSE%"=="1" goto :end'), asked, "ランチャーからは聞かない")
        self.assertLess(text.index("--can-ask"), asked, "キーを押せない所では聞かない")
        self.assertLess(asked, text.index('if /i not "%ANSWER%"=="Y" goto :end'), "Enter だけなら止めない")
        self.assertLess(text.index('if /i not "%ANSWER%"=="Y"'), text.index("--stop --force"))
        self.assertIn('if "%STOP_NOPAUSE%"=="1" set "NOPAUSE=1"', text)
        self.assertIn("endlocal & exit /b %CODE%", text)

    def test_start_batは確かめてからブラウザ版を開く(self) -> None:
        text = self.text("start.bat")
        self.assertLess(text.index('"%EXE%" --check'), text.index('"%EXE%" --browser --console %*'))

    def test_ログの場所は手元の領域の名前と同じ(self) -> None:
        import json
        name = json.loads((ROOT / "config" / "app.json").read_text(encoding="utf-8"))["local_dir_name"]
        self.assertIn(f"%LOCALAPPDATA%\\{name}\\logs", self.text("start.bat"))


if __name__ == "__main__":
    unittest.main()
