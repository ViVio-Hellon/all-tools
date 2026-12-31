"""日報複合ツールの exe から来る、内側の口

    POST /api/inner/reply       頼んだ仕事の答え

exe から来たものかは、起動ごとの合言葉で確かめる(``kanban/follower.py``)。
"""

from __future__ import annotations

from flask import Blueprint, abort, jsonify, request

from kanban import follower

bp = Blueprint("inner", __name__)


@bp.post("/api/inner/reply")
def reply():
    if not follower.from_exe(request.headers.get(follower.HEADER, "")):
        abort(404)
    follower.take(request.get_json())
    return jsonify({"ok": True})
