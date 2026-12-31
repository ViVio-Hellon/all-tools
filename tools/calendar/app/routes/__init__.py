"""画面URLとAPIの受付

Blueprint は**入力の形だけ**を見て、判断は presenters / repository へ渡す
(``docs/設計.md`` §1)。

``get_db`` をここに置いてあるのは、テストが1か所を差し替えるだけで
全ルートの接続を握れるようにするため(``tests/_web.py``)。
"""

from __future__ import annotations

from typing import Any, Optional

from flask import jsonify, request

from calendar_app import follower

from .. import get_db  # noqa: F401  (ルートはここから引く)

__all__ = ["get_db", "relay", "relay_posts"]


def relay(what: str) -> Optional[Any]:
    """exe が受け持っていれば、確かめる・書く・答えるまでを頼む。Python が受け持っていれば None。"""
    owner = follower.owner()
    if owner is None:
        return None
    body = request.get_json(silent=True)
    status, answer = owner.screen(what, body if isinstance(body, dict) else {})
    return jsonify(answer), status


def relay_posts() -> Optional[Any]:
    """設定・マスタの変更を、まとめて exe へ回す(Blueprint の ``before_request``)。"""
    return relay(request.path[len("/api/"):]) if request.method == "POST" else None
