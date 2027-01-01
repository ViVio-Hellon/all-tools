"""起動待機画面の HTML (基盤仕様書 2.2 / 2.3)

【なぜ要るのか】
Python モジュールの読込・設定確認・SQLite の初期化・Access からの取り込みは
数秒から数十秒かかる。その間まっ白なら、利用者には「動いていない」としか
見えない。押し直され、二重に起動され、電話がかかってくる。

【この画面が守っていること】

1. **外部への要求を出さない。** CSS も JS もこの1枚に埋め込む。まだ本体が
   立ち上がっていないので、``/static/`` を取りに行っても返ってこない
2. **一定秒数で完了扱いにしない。** ``/api/health`` の ``ready`` を見て
   から切り替える(基盤仕様書 2.3)。時間で切り替えると、遅い端末で
   「接続できません」の画面に飛ばすことになる
3. **失敗したら次の行動を出す。** どこを見ればよいか(ログの場所)まで
   書く。「起動できませんでした」だけでは現場は手の打ちようがない
"""

from __future__ import annotations

import html
from pathlib import Path

#: 起動の段。細かくしすぎない(基盤仕様書 2.2)
STAGES: tuple[tuple[str, str], ...] = (
    ("env", "実行環境を確認中"),
    ("prepare", "アプリを準備中"),
    ("connect", "接続を確認中"),
    ("done", "起動完了"),
)


def _page() -> str:
    """待機画面の中身。日報複合ツールの exe も、同じファイルを読む。"""
    return (Path(__file__).resolve().parent.parent / "app" / "templates" / "boot_screen.html").read_text(encoding="utf-8")


_ITEM = '    <li data-key="{key}" data-state=""><span class="dot"></span>{label}</li>'


def _theme_choice() -> str:
    """この端末で選んだ明るさ。読めなくても待機画面は出す。"""
    try:
        from kanban import app_config

        value = app_config.screen_memory().values().get("kanban.theme_choice", "")
    except Exception:  # noqa: BLE001 - 待機画面は必ず出す
        return ""
    return value if value in ("light", "dark", "auto") else ""


def render(
    *,
    display_name: str,
    version_label: str,
    token: str,
    app_id: str,
    poll_ms: int = 300,
    home_url: str = "/",
) -> str:
    """待機画面を1枚組み立てる。

    値はすべて呼び出し側(``boot_server``)が渡す。この関数は
    ``app_config`` を読まない ── 起動でいちばん早く動く部品なので、
    import を1つでも減らしておく。
    """
    import json

    items = "\n".join(_ITEM.format(key=key, label=html.escape(label)) for key, label in STAGES)
    return _page().format(
        display_name=html.escape(display_name),
        version_label=html.escape(version_label),
        stage_items=items,
        token_js=json.dumps(token),
        app_id_js=json.dumps(app_id),
        home_js=json.dumps(home_url),
        poll_ms=int(poll_ms),
        choice_js=json.dumps(_theme_choice()),
        order_js=json.dumps([key for key, _ in STAGES]),
    )
