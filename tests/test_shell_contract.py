"""exe(Rust、`src-tauri/`)と、入口・各ツールの画面(JS)との取り決め

言語をまたぐ取り決めは、片方だけ直すと**黙って**食い違う(既定の値で動いてしまう・
頼みごとが届かない)。ここでソースを突き合わせて見つける。

文中の `test_shell_frames_browser.py`・`test_shell_close_browser.py`・`test_settings_browser.py` は既定ブランチにある
(画面の JS を本物のブラウザで動かす試験)。JS が既定ブランチと同じことは `test_parts.py` が見る。
"""
from __future__ import annotations

import json
import re
import unittest
from pathlib import Path

import tests  # noqa: F401  (一時フォルダへ向ける)

from tests import _tools

ROOT = Path(__file__).resolve().parent.parent
RUST = ROOT / "src-tauri" / "src"
CORE = ROOT / "src-tauri" / "core" / "src"      # 窓を使わない側(ブラウザ版・起動確認・停止)


BIZ = ROOT / "src-tauri" / "biz" / "src"        # 業務の処理


def rust(name: str) -> str:
    path = RUST / name if (RUST / name).is_file() else CORE / name
    return path.read_text(encoding="utf-8")


class NoPythonTests(unittest.TestCase):
    def test_動かすものの中にPythonが無い(self) -> None:
        """この版は Python の無い PC で動く。画面の部品・設定・起動ファイルの中に紛れ込ませない。"""
        left = [str(p.relative_to(ROOT)) for top in ("portal", "tools", "config", "docs") for p in (ROOT / top).rglob("*.py")]
        left += [p.name for p in ROOT.glob("*.py")] + [p.name for p in ROOT.glob("requirements*.txt")]
        self.assertEqual(left, [])

    def test_起動ファイルもexeもPythonを起こさない(self) -> None:
        starts = [*ROOT.glob("*.bat"), *ROOT.glob("*.vbs"), *(ROOT / "scripts").glob("*.bat"), *(ROOT / "scripts").glob("*.vbs"), *(ROOT / "scripts" / "trial").glob("*.bat"), *(ROOT / "tools").glob("*/*.bat"), *(ROOT / "tools").glob("*/*.vbs")]
        self.assertTrue(starts)
        for path in starts:
            with self.subTest(path=path.name):
                text = path.read_bytes().decode("cp932")
                self.assertNotRegex("\n".join(line for line in text.splitlines() if not re.match(r"\s*(rem\b|::|')", line, re.I)), r"(?i)python|\.py\b")
        for path in [*RUST.glob("*.rs"), *CORE.rglob("*.rs"), *BIZ.rglob("*.rs")]:
            with self.subTest(path=path.name):
                self.assertNotRegex(path.read_text(encoding="utf-8"), r'Command::new\([^)]*(python|\bpy\b)|bridge\.py"')


class CatalogTests(unittest.TestCase):
    """`config/tools.json` は外枠と入口が同じものを読む。"""

    def setUp(self) -> None:
        self.raw = _tools.listing()

    def test_各ツールの置き場所に画面と設定がある(self) -> None:
        for tool in _tools.tools():
            with self.subTest(tool=tool.id):
                for name in ("config/app.json", "app/static", "app/templates"):
                    self.assertTrue((tool.dir / name).exists(), f"{tool.dir / name}")

    def test_宛先と名前は英小文字で重ならない(self) -> None:
        entries = [self.raw["portal"], *self.raw["tools"]]
        schemes = [e.get("scheme") or e["id"] for e in entries]
        ids = [e["id"] for e in entries]
        for value in schemes + ids:
            self.assertRegex(value, r"^[a-z0-9]+$")
        self.assertEqual(len(set(schemes)), len(schemes))
        self.assertEqual(len(set(ids)), len(ids))
        self.assertEqual(self.raw["portal"]["id"], "portal")
        self.assertIn('pub const PORTAL: &str = "portal";', rust("catalog.rs"))

    def test_手元の領域の名前はツールの設定と同じ(self) -> None:
        for tool in _tools.tools():
            with self.subTest(tool=tool.id):
                self.assertEqual(tool.local_dir_name, tool.config.get("local_dir_name"))

    def test_手元の領域の名前とアプリIDは前の版から変えない(self) -> None:
        """変えると、前の版で入力したデータが見えなくなる・前の版と同時に動いてしまう。"""
        self.assertEqual({t.id: (t.config["app_id"], t.local_dir_name) for t in _tools.tools()}, {
            "nippou": ("nlm.nippou-tool", "NippouTool"),
            "kanban": ("nlm.kanban-system", "KanbanSystem"),
            "calendar": ("nlm.line-calendar", "LineCalendar"),
            "inspection": ("nlm.inspection-sheet-print", "InspectionSheetPrint"),})
        app = _tools.read(ROOT / "config" / "app.json")
        self.assertEqual((app["app_id"], app["local_dir_name"]), ("nlm.all-tools", "AllTools"))


class ServicesTests(unittest.TestCase):
    """ツールの画面が外枠に頼むこと(`window.__TAURI__.core.invoke`)は、外枠が全部受ける。"""

    def test_ツールの画面が頼む名前は外枠が受け持つ(self) -> None:
        services = rust("services.rs")
        handled = set(re.findall(r'^\s*"([a-z_]+)" =>', services, re.M))
        asked: dict[str, set[str]] = {}
        for js in ROOT.glob("tools/*/app/static/js/**/*.js"):
            text = js.read_text(encoding="utf-8")
            for name in re.findall(r"invoke\(\s*['\"]([a-z_]+)['\"]", text):
                asked.setdefault(name, set()).add(str(js.relative_to(ROOT)))
        self.assertTrue(asked, "ツールの desktop.js が見つからない")
        missing = {name: sorted(where) for name, where in asked.items() if name not in handled}
        self.assertEqual(missing, {}, "外枠(services.rs)が受けない頼みごと")

    def test_入口の画面が呼ぶ命令は外枠に登録されている(self) -> None:
        main = rust("main.rs")
        for js in ("shell.js", "settings.js"):
            text = (ROOT / "portal" / "static" / "js" / js).read_text(encoding="utf-8")
            for name in re.findall(r"invoke\(\s*['\"]([a-z_]+)['\"]", text):
                with self.subTest(js=js, name=name):
                    self.assertRegex(main, rf"(services|drops)::{name}\b")
        # 埋め込みの台本は、ツールの画面の頼みごとを tool_invoke / tool_invoke_raw で取り次ぐ
        embed = (ROOT / "portal" / "static" / "js" / "embed.js").read_text(encoding="utf-8")
        handled = set(re.findall(r'^\s*"([a-z_]+)" =>', rust("services.rs"), re.M))
        for name in re.findall(r"invoke\(\s*['\"]([a-z_]+)['\"]", embed):
            with self.subTest(js="embed.js", name=name):
                self.assertTrue(name in handled or re.search(rf"services::{name}\b", main), name)

    def test_埋め込みの台本の差し込み口(self) -> None:
        embed = (ROOT / "portal" / "static" / "js" / "embed.js").read_text(encoding="utf-8")
        shell_rs = rust("shell.rs")
        for placeholder in ('"__ALLTOOLS_TOOL__"', '"__ALLTOOLS_SHELL__"'):
            self.assertIn(placeholder, embed)
            self.assertIn(placeholder.replace('"', '\\"'), shell_rs)


class VersionTests(unittest.TestCase):
    def test_版は3か所で揃っている(self) -> None:
        """config/app.json・Cargo.toml・tauri.conf.json。食い違うと exe の版がずれる。"""
        app = json.loads((ROOT / "config" / "app.json").read_text(encoding="utf-8"))["version"]
        cargo = (ROOT / "src-tauri" / "Cargo.toml").read_text(encoding="utf-8")
        conf = json.loads((ROOT / "src-tauri" / "tauri.conf.json").read_text(encoding="utf-8"))
        self.assertEqual(re.search(r'^version = "([^"]+)"', cargo, re.M).group(1), app)
        self.assertEqual(conf["version"], app)

    def test_exeの名前(self) -> None:
        cargo = (ROOT / "src-tauri" / "Cargo.toml").read_text(encoding="utf-8")
        self.assertRegex(cargo, r'(?m)^name = "AllTools"$')
        self.assertIn('pub const EXE: &str = "日報複合ツール.exe";', (BIZ / "make_dist.rs").read_text(encoding="utf-8"), "配るときの名前")


class InstanceNameTests(unittest.TestCase):
    def test_錠の名前は前の版と同じ(self) -> None:
        """前の版の窓・ブラウザ版と同時に動かないために、同じ名前の錠を見る。"""
        source = rust("instance.rs")
        for suffix in ("instance", "desktop", "browser"):
            self.assertIn(f'format!("{{base}}.{suffix}")', source)
        self.assertIn('format!("Local\\\\{name}")', source)
        self.assertIn('"nlm.all-tools"', source)



class DialogTests(unittest.TestCase):
    """画面の confirm は**ブラウザのもの(答えを待つ)**のまま。

    tauri-plugin-dialog は window.confirm を答えを待たない版(Promise を返す)に置き換える。
    `if (!confirm("消しますか?")) return;` が訊かずに進む(Windows では各ツールの画面にも入る)。
    外枠の native_dialogs.js が dialog より先に走って、ブラウザのものを固定する。
    """

    def test_ブラウザの確認ダイアログを_dialogより先に固定する(self) -> None:
        """外枠(Rust)が台本を入れる順番。台本そのものが固定できるか(置き換えを断るか)は
        `test_shell_frames_browser.py` の DialogTests が本物のブラウザで確かめる。"""
        main = rust("main.rs")
        guard = main.index('include_str!("native_dialogs.js")')
        self.assertIn("js_init_script_on_all_frames", main[main.rindex(".plugin(", 0, guard):guard + 40])
        self.assertLess(guard, main.index("tauri_plugin_dialog::init()"))

    def test_起動確認がどの画面の確認ダイアログも見る(self) -> None:
        """大きなタブの画面とツールの画面が記録に「[確認ダイアログ: native/replaced]」を残すことは
        `test_shell_frames_browser.py` の DialogTests。ここは起動確認がその記録を読むこと。"""
        self.assertIn("確認ダイアログ", (ROOT / "scripts" / "desktop_smoke.py").read_text(encoding="utf-8"))



# ファイルを送る(FormData)は、embed.js が中身を読んでから1つのバイト列にして送る(WebView2 は
# FormData のファイルを外枠へ渡さない)── `test_shell_frames_browser.py` の UploadTests で確かめる


class DropTests(unittest.TestCase):
    """ファイルのドラッグ&ドロップは外枠が OS の仕組みで受け、落ちた場所のツールの画面へ渡す。

    WebView2 に任せると、大きなタブの枠(iframe)の中の画面へ落としても届かなかった
    (現場の Windows で「ドラッグ&ドロップが効かない」)。
    """

    def test_大きなタブの窓は落下をTauriで受ける(self) -> None:
        main = (ROOT / "src-tauri" / "src" / "main.rs").read_text(encoding="utf-8")
        window = main[main.index('WebviewWindowBuilder::new(app, "main"'):]
        window = window[:window.index(".build()?")]
        self.assertNotIn(".disable_drag_drop_handler()", window, "大きなタブの窓で落下を受けていない")
        self.assertIn("WindowEvent::DragDrop", main)
        self.assertIn("drops::shell_dropped_file", main)

    def test_画面へ渡すのは位置と名前だけで中身は落とされた枠の頼みにだけ(self) -> None:
        """外枠(Rust)が呼ぶ口の名前。大きなタブの画面とツールの画面の動き(位置の割り戻し・
        落とす枠の外では断る・ほかの枠には渡さない)は `test_shell_frames_browser.py` の DropTests。"""
        drops = (ROOT / "src-tauri" / "src" / "drops.rs").read_text(encoding="utf-8")
        self.assertIn("window.__shell.fileDrag", drops)


class ThemeDefaultTests(unittest.TestCase):
    """選んでいなければ、どのツールもライト(以前はツールごとに 自動 / ダーク とバラバラだった)。

    1.5.0 から、大設定の「画面の色の既定」があればそちらに従う(既定はライトのまま)。
    """

    def text(self, *parts: str) -> str:
        return ROOT.joinpath(*parts).read_text(encoding="utf-8")

    def test_入口と説明書はライト(self) -> None:
        self.assertIn('data-theme="{{ theme or \'light\' }}"',
                      self.text("portal", "templates", "shell.html").split("<head>")[0])
        self.assertIn('unwrap_or("light")', self.text("src-tauri", "biz", "src", "portal", "settings.rs"))
        for page in (ROOT / "portal" / "static" / "manual").glob("*.html"):
            with self.subTest(page=page.name):
                self.assertIn('<html lang="ja" data-theme="light">', page.read_text(encoding="utf-8"))

    def test_日報はライト(self) -> None:
        base = self.text("tools", "nippou", "app", "templates", "base.html")
        self.assertIn('<html lang="ja" data-skin="neon" data-theme="light">', base)
        js = self.text("tools", "nippou", "app", "static", "js", "theme.js")
        self.assertIn('return saved() || fallback();', js)
        self.assertIn('return THEMES.includes(value) ? value : DEFAULT;', js, "大設定の既定が無ければライト")
        self.assertIn("const DEFAULT = 'light'", self.text("tools", "nippou", "app", "static", "vc", "coil", "coil-theme.js"))

    def test_看板はライト(self) -> None:
        # 自分で選んでいなければ大設定の既定、それも無ければライト(v3.5.0。選んだものは kanban.theme_choice)
        html = self.text("tools", "kanban", "app", "templates", "base.html")
        self.assertIn("var c = 'default', look = 'light';", html)
        self.assertIn("localStorage.getItem('kanban.theme_default') === 'dark'", html)
        self.assertIn("const DEFAULT = 'light';", self.text("tools", "kanban", "app", "static", "js", "theme.js"))

    def test_カレンダーと点検表はライト(self) -> None:
        self.assertIn('unwrap_or("light")', self.text("src-tauri", "biz", "src", "calendar", "desk.rs"))
        self.assertIn('const DEFAULT = "light";', self.text("tools", "inspection", "app", "static", "js", "theme.js"))


# 大設定の「共有の DB の置き場所」の反映済み/打ちかけの見え方は `test_settings_browser.py` の LocationTests


if __name__ == "__main__":
    unittest.main()


# 説明書の Esc・F1(説明書の中にいても)・開いたままタブを替えてもツールへ入らない は
# `test_shell_frames_browser.py` の ManualTests、終了したら定期の問い合わせを止める は
# `test_shell_close_browser.py` の BrowserQuitTests で確かめる


class PrepareCloseTests(unittest.TestCase):
    """窓の × ・「終了」の前に、各ツールの画面へ打ちかけを置いてもらう。"""

    def test_外枠は訊く前に画面へ頼んで返事を待つ(self) -> None:
        closing = rust("closing.rs")
        run = closing[closing.index("fn run("):]
        self.assertLess(run.index("prepare_screens"), run.index("ask_all"))
        shell_rs = rust("shell.rs")
        self.assertIn("window.__shell.prepareClose()", shell_rs)
        self.assertIn("wait_prepared(&rx, limit, PREPARE_WAITING_LIMIT)", shell_rs)
        self.assertIn("services::shell_prepared", rust("main.rs"))

    # 大きなタブの画面が各枠へ頼む(デスクトップ版の prepareClose・ブラウザ版の「終了」)・
    # 外からの停止もブラウザ版の画面に頼む(先に「置いています」・閉じ際の合図)は
    # `test_shell_close_browser.py`(DesktopPrepareTests・BrowserQuitTests・CloseAskTests)


def js(name: str) -> str:
    return (ROOT / "portal" / "static" / "js" / name).read_text(encoding="utf-8")


def between(text: str, start: str, end: str) -> str:
    at = text.index(start)
    return text[at:text.index(end, at + len(start))]


class CloseWaitTests(unittest.TestCase):
    """「受けた」のあとは短い上限で見切らない。

        打った行が消えることがありました

    日報は打ちかけを置けなかったとき「続けますか?」と訊く。本人が読んでいるあいだに、
    画面は 12 秒・外枠は 15 秒で見切って閉じていた。
    """

    # 画面は受けたあと短い上限で閉じない(10 分待って、来なければ閉じない)は
    # `test_shell_close_browser.py` の BrowserQuitTests

    def test_画面は先に待っていますを外枠へ返す(self) -> None:
        """画面が先に `{ ok: true, waiting: true }` を返すことは `test_shell_close_browser.py` の
        DesktopPrepareTests。ここは外枠(Rust)がその `waiting` を受けること(言語をまたぐ取り決め)。"""
        services = rust("services.rs")
        self.assertIn("waiting: Option<bool>", services)
        self.assertIn("Prepared::Waiting", services)

    def test_外枠は待っていますのあと上限で閉じない(self) -> None:
        """待っていますのあと上限が来たら閉じない動きは Rust の試験(`cargo test`、`shell.rs` の
        `待っていますのあと上限が来たら閉じない`)。ここは上限の長さ(本人が読むあいだ)。"""
        self.assertIn("Duration::from_secs(30 * 60)", rust("shell.rs"))

    def test_確認のあとでもう一度打ちかけを置いてから止める(self) -> None:
        closing = rust("closing.rs")
        run = closing[closing.index("fn run("):]
        first = run.index("confirm_busy(shell, app, &head, &busy)")
        again = run.index("shell.prepare_screens(PREPARE_LIMIT)", first)
        self.assertLess(again, run.index('"/api/shutdown", &json!({"force": force})'))
        self.assertIn("dialog.parent(&window)", closing)

    def test_やめたときに読み直すのは止まったと確かめたツールだけ(self) -> None:
        closing = rust("closing.rs")
        self.assertIn("let stopped = stopped_ids(", closing)
        self.assertNotIn("if !matches!(reply, Ok((409, _)))", closing)


# ブラウザ版の「終了」で各ツールに打ちかけを置く頼みが届く(枠の宛先を覚えて使う)は
# `test_shell_close_browser.py` の BrowserQuitTests


class LostToolTests(unittest.TestCase):
    """処理が止まった・終わったツールの画面を、黙って読み直さない・消さない。"""

    # ツールが落ちても枠は読み直さず知らせを重ねる・ブラウザ版は印が消えるまで終わったとしない は
    # `test_shell_frames_browser.py` の LostToolTests・BrowserEndedTests

    def test_入口を起こし直しても窓ごと読み直さない(self) -> None:
        """入口は exe の中にあるので、ひとりでに落ちて起こし直すことは無い(1つの頼みの中の失敗は、その頼みだけが
        失敗になる ── Rust の試験 `bridge.rs`)。本人が「もう一度開く」を押したときも、全部のタブは読み直さない。"""
        self.assertNotIn('tell_shell("location.reload()")', rust("main.rs"))
        restart = between(rust("shell.rs"), "pub fn restart_portal(", "\n    }\n")
        self.assertIn("finish_restart()", restart)
        self.assertNotIn("location.reload", restart)
        self.assertIn("Some(t) if t.is_portal() =>", rust("services.rs"))


# F5 / Ctrl+R(大きなタブの帯でも、ツールの画面の中でも)は打ちかけを置いてから、その画面だけ
# 読み直す・自分で受けないツールの画面は embed.js が受け皿になる は `test_shell_close_browser.py`
# (ReloadTests・FallbackCloseTests)。大設定の打ちかけ(置き場所・行の窓)を消さない・2重に書かない・
# 古い答えで描き直さない・断られても打った値を残す・やめる/Esc は訊く は `test_settings_browser.py`、
# 閉じる前に大設定の打ちかけも見る は `test_shell_close_browser.py` の BrowserQuitTests で確かめる
