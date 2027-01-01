"""起動待機画面 (基盤仕様書 2.2 / 2.3)

【なぜ独立したモジュールなのか】
この画面は **Flask が読み込まれる前に**出さなければならない。起動で
いちばん時間を食うのは Flask とアプリ本体の import で、そのあとに
待機画面を出していたら「待たせるために見せるもの」を待たせている
ことになる ── 出す意味がない。

そこでここは **標準ライブラリだけ**で組み、`boot_server` が最小の WSGI
で先に出せるようにしてある。本体が組み上がったあとも同じ関数を Flask
側の `/` が呼ぶので、**骨格は1か所**しかない(2枚持つと、直したほうと
直していないほうが場面によって出る)。

【1往復で出す】
外部への要求(CSS・画像・書体)を1つも出さない。色は
`app/static/css/tokens.css` を読んで**そのまま埋め込む** ── 色の
出どころを2つにしないための読み込みで、失敗しても手元の控えで描ける。

【段の見せ方】
基盤仕様書 2.2 は「進捗率を正確に計算するための機能ではない」と
断っている。細かくせず4段だけを出し、失敗したときは**次に何を確認
すればよいか**(ログの場所)を出す。
"""
from __future__ import annotations

import html
import json
from pathlib import Path
from typing import Optional

#: 画面の骨。日報を exe の中で動かすときも、同じファイルを読む(src-tauri/biz/src/nippou/doors.rs)
_PAGE = Path(__file__).resolve().parent.parent / "app" / "templates" / "boot_screen.html"
# `tokens.css` の場所。**色の出どころはここ1つ**
_TOKENS = Path(__file__).resolve().parent.parent / "app" / "static" / "css" / "tokens.css"

# `tokens.css` を読めなかったときの控え。起動画面が出ないよりは、
# 色が少し違ってでも出るほうがよい
_FALLBACK_TOKENS = """
:root{
  --bar-a:#1b3a2f; --bar-b:#2f7d5f; --bar-ink:#ffffff; --bar-muted:#c8e3d6;
  --bar-face:#ffffff14; --bar-edge:#ffffff33; --bar-focus:#7fe3c0;
  --bar-ok:#8ff0c4; --bar-alert:#ffc4bf;
  --sans:"Yu Gothic UI","Meiryo UI",system-ui,sans-serif;
  --mono:ui-monospace,Consolas,"Courier New",monospace;
}
"""

# 出す段。**キーで判断し、文言は表示のためだけに使う**
# (文言から段を推し量ると、文言を直した日に判定が壊れる)
STAGES: tuple[tuple[str, str], ...] = (
    ("env", "実行環境を確認中"),
    ("prepare", "アプリを準備中"),
    ("connect", "接続を確認中"),
    ("done", "起動完了"),
)

_tokens_cache: Optional[str] = None


def tokens_css() -> str:
    """色の定義。1度読んで覚える(起動のたびに何度も読まない)。"""
    global _tokens_cache
    if _tokens_cache is None:
        try:
            _tokens_cache = _TOKENS.read_text(encoding="utf-8")
        except OSError:
            _tokens_cache = _FALLBACK_TOKENS
    return _tokens_cache


def render(*, display_name: str, version_label: str, token: str,
           app_id: str, poll_ms: int, home_url: str,
           log_dir: str = "") -> str:
    """待機画面のHTMLを組み立てる。

    `poll_ms` の間隔で `/api/health` を見に行き、`ready` になったら
    `home_url` へ移る。**一定秒数の経過では完了扱いにしない**
    (基盤仕様書 2.3「バックエンドの応答を確認して画面を切り替える」)。
    """
    stages_html = "".join(
        f'<li data-key="{html.escape(key)}"><span class="dot"></span>'
        f'<span class="t">{html.escape(label)}</span></li>'
        for key, label in STAGES
    )
    config = json.dumps({
        "token": token,
        "appId": app_id,
        "pollMs": max(150, int(poll_ms)),
        "homeUrl": home_url,
        "stages": [key for key, _ in STAGES],
    }, ensure_ascii=False)

    return _PAGE.read_text(encoding="utf-8").format(
        display_name=html.escape(display_name), version_label=html.escape(version_label), tokens_css=tokens_css(),
        stages_html=stages_html, home=html.escape(home_url), config=config, log_dir_js=json.dumps(log_dir, ensure_ascii=False))
