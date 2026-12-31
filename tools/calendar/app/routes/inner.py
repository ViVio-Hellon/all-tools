"""日報複合ツールの exe から来る、内側の口

    POST /api/inner/record   exe の記録を、このツールのログに書く

ログのファイルに書くのはこのプロセスだけ(2つのプロセスで書くと、行が欠けることがある)。
exe から来たものかは、起動ごとの合言葉で確かめる(``calendar_app/follower.py``)。
"""

from __future__ import annotations

import logging

from flask import Blueprint, abort, jsonify, request

from calendar_app import follower
from calendar_app.logging_utils import get_logger

bp = Blueprint("inner", __name__)


@bp.before_request
def _only_exe():                                  # noqa: ANN202
    if not follower.from_exe(request.headers.get(follower.HEADER, "")):
        abort(404)


@bp.post("/api/inner/record")
def record():
    data = request.get_json()
    get_logger(data["log"]).log(getattr(logging, data["level"]), "%s", data["text"])
    return jsonify({"ok": True})
