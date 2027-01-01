"""起動待機画面 (基盤仕様書 2.2 / 2.3)

【なぜ独立したモジュールなのか】
この画面は **Flask が読み込まれる前に**出さなければならない。
起動でいちばん時間を食うのは Flask とアプリ本体の import で、
そのあとに待機画面を出していたら「待たせるために見せるもの」を
待たせていることになる ── 出す意味がない。

そこでここは **標準ライブラリだけ**で組み、``boot_server`` が最小の
WSGI で先に出せるようにしてある。本体が組み上がったあとも
同じ関数を Flask 側の ``/`` が呼ぶので、**骨格は ``loading.html`` の1枚**
(日報複合ツールの exe も同じファイルを読む)。

【1往復で出す】
外部への要求(CSS・画像・書体)を1つも出さない。色は
``app/static/css/tokens.css`` を読んで**そのまま埋め込む** ──
色の出どころを2つにしないための読み込みで、失敗しても手元の
控えで描ける。

【段】
基盤仕様書 2.2 が挙げる4段(実行環境を確認中 / アプリを準備中 /
接続を確認中 / 起動完了)に合わせてある。進捗率を正確に出すことではなく、
**無反応に見える時間をなくし、失敗時の次の行動を示す**のが目的。
"""

from __future__ import annotations

import html
import json
from pathlib import Path
from typing import Optional

# ``tokens.css`` の場所。**色の出どころはここ1つ**
_TOKENS = Path(__file__).resolve().parent.parent / "app" / "static" / "css" / "tokens.css"

_TEMPLATE = Path(__file__).resolve().parent.parent / "loading.html"

# ``tokens.css`` を読めなかったときの控え。待機画面の色だけを持つ。
# 起動画面が出ないよりは、色が少し違ってでも出るほうがよい
_FALLBACK = """
:root{
  --bar-a:#20344f; --bar-b:#3a5f8a; --bar-ink:#ffffff; --bar-muted:#c6d6e8;
  --bar-face:#ffffff14; --bar-edge:#ffffff33; --bar-focus:#8fc6f0;
  --bar-ok:#9fe6b8; --bar-alert:#ffc4bf;
  --sans:"Yu Gothic UI","Meiryo UI",system-ui,sans-serif;
  --mono:ui-monospace,Consolas,"Courier New",monospace;
}
"""

_tokens_cache: Optional[str] = None


def tokens_css() -> str:
    """色の定義。1度読んで覚える(起動のたびに何度も読まない)。"""
    global _tokens_cache
    if _tokens_cache is None:
        try:
            _tokens_cache = _TOKENS.read_text(encoding="utf-8")
        except OSError:
            _tokens_cache = _FALLBACK
    return _tokens_cache


# 段。**4つだけ**(基盤仕様書 2.2)
STEPS = (
    ("env", "実行環境"),
    ("prepare", "準備"),
    ("sync", "同期"),
    ("done", "完了"),
)

_STEP_ORDER = [key for key, _ in STEPS]

#: ``loading.html`` を読めないときの控え(出ないよりはよい)
_BARE = ("<!doctype html><title>{{DISPLAY_NAME}}</title><p>起動しています...</p>"
         "<script>{{BOOT_OPTIONS}}</script>")


def render(*, display_name: str, version_label: str, token: str, app_id: str,
           poll_ms: int, home_url: str, log_dir: str = "") -> str:
    """待機画面のHTML。

    **呼ぶ側の都合を持たない**ので、起動サーバ(``boot_server``)と
    Flask 側の ``/`` の両方が同じものを出せる。
    """
    steps = "".join(
        f'<li data-step="{key}" data-state="wait">'
        f'<span class="tick"></span><span>{label}</span></li>'
        for key, label in STEPS)
    options = json.dumps({"pollMs": int(poll_ms), "appId": app_id, "token": token,
                          "home": home_url}, ensure_ascii=False).replace("<", "\\u003c")
    try:
        page = _TEMPLATE.read_text(encoding="utf-8")
    except OSError:
        page = _BARE
    for mark, value in (
            ("{{TOKENS_CSS}}", tokens_css()),
            ("{{DISPLAY_NAME}}", html.escape(display_name)),
            ("{{VERSION_LABEL}}", html.escape(version_label)),
            ("{{STEPS}}", steps),
            ("{{HOME}}", html.escape(home_url)),
            ("{{LOG_DIR}}", html.escape(log_dir or "%LOCALAPPDATA%\\LineCalendar\\logs")),
            ("{{BOOT_OPTIONS}}", options),
            ("{{ORDER}}", json.dumps(_STEP_ORDER))):
        page = page.replace(mark, value)
    return page
