"""日報複合ツールの exe から来る、内側の口

    POST /api/inner/record      exe の記録を、このツールのログに書く
    POST /api/inner/logs        ログの書き先を答える(``again`` なら、設定を読み直して決め直す)
    POST /api/inner/follow      用意が済んだ返事
    POST /api/inner/reply       頼んだ仕事の答え

ログのファイルに書くのはこのプロセスだけ(2つのプロセスで書くと、行が欠けることがある)。
exe から来たものかは、起動ごとの合言葉で確かめる(``calendar_app/follower.py``)。
"""

from __future__ import annotations

import logging

from flask import Blueprint, abort, jsonify, request

from calendar_app import follower, logging_utils
from calendar_app.logging_utils import get_logger

bp = Blueprint("inner", __name__)


@bp.before_request
def _only_exe():                                  # noqa: ANN202
    if not follower.from_exe(request.headers.get(follower.HEADER, "")):
        abort(404)


@bp.post("/api/inner/record")
def record():
    data = request.get_json()
    # どの操作・どの同期の記録か(1つの番号で追えるように、exe が頼まれたときの番号を付けてくる)
    token = logging_utils.set_trace(data["trace"]) if data.get("trace") else None
    try:
        get_logger(data["log"]).log(getattr(logging, data["level"]), "%s", data["text"])
    finally:
        if token is not None:
            logging_utils.reset_trace(token)
    return jsonify({"ok": True})


@bp.post("/api/inner/logs")
def logs():
    return jsonify(logging_utils.reconfigure() if request.get_json()["again"] else logging_utils.status())


@bp.post("/api/inner/follow")
@bp.post("/api/inner/reply")
def reply():
    follower.take(request.get_json())
    return jsonify({"ok": True})
