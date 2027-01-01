"""日報複合ツールの exe から来る、内側の口

    POST /api/inner/reply       頼んだ仕事の答え
    POST /api/inner/record      ログに残すこと

exe から来たものかは、起動ごとの合言葉で確かめる(``kanban/follower.py``)。
"""

from __future__ import annotations

from flask import Blueprint, abort, jsonify, request

from kanban import follower

bp = Blueprint("inner", __name__)


@bp.post("/api/inner/<name>")
def receive(name: str):
    status = follower.receive(request.path, request.headers.get(follower.HEADER, ""), request.get_json(silent=True))
    if status != 200:
        abort(status)
    return jsonify({"ok": True})
