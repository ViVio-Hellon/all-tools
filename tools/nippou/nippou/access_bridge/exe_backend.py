"""共有の日報データ・標準作業時間へ書くところを、日報複合ツールの exe(Rust)に頼む(``docs/Rust移行台帳.md`` の 日6)

    exe    … 手元DB のページと集計を読み、共有へ書く(ページ・直ごとの集計・共有保存の履歴・標準作業時間)。共有から消す。
             書き先が Access のときは、exe が cscript → ADODB → ACE で書く
    ここ   … 何を・どの順で送るかを決め、進み具合と「中止」を受け、送れた印と記録を手元DB に付ける(手元DB の持ち主は日報)

**頼むと決めたら、Python では書かない**(同じ所へ2つのプログラムが書かないように)。答えが届かなければ
``ExeFailed`` ── 送れたか分からないので、未送信のまま残す。次に送ると同じ行を入れ替えるので、2行にはならない。
"""
from __future__ import annotations

from pathlib import Path
from typing import Any, Iterable, Optional

from .. import follower
from ..config import SETTINGS
from ..db.repository import NippouRepository
from .errors import AccessBridgeError, ErrorKind
from .runner import ScriptResult

ExeFailed = follower.ExeFailed

PageKey = tuple[str, str, str, int]
ShiftKey = tuple[str, str, str]


def wanted(path: Path) -> bool:
    """共有へ書くのを exe に頼むか。**ODBC で Access へ書く設定のときは Python のまま**(exe に ODBC の道は無い)。"""
    from .pusher import is_sqlite_target

    return (is_sqlite_target(path) or SETTINGS.access_backend != "odbc") and follower.wanted()


def _order(act: str, repo: NippouRepository, path: Path, **given: Any) -> dict[str, Any]:
    tables = {"header": SETTINGS.access_header_table_template, "detail": SETTINGS.access_detail_table_template, "summary": SETTINGS.access_summary_table_template,
              "lots": SETTINGS.access_agg_detail_table_template, "stops": SETTINGS.access_stop_detail_table_template}
    return follower.order("push", act=act, places=follower.places(repo.conn), dest={"places": follower.homes(path), "shown": str(path)}, tables=tables, **given)


def _result(got: dict[str, Any]) -> ScriptResult:
    """exe の答えを、Python で書いたときと同じ形に。"""
    if got["ok"]:
        return ScriptResult(success=True, rows=got.get("rows"))
    if got.get("kind"):
        error = AccessBridgeError(ErrorKind[got["kind"]], got.get("number"), got["message"], got.get("raw") or "")
        return ScriptResult(success=False, err_number=error.err_number, err_desc="" if error.err_number is None else error.message, error=error)
    kind = ErrorKind.LOCK_CONFLICT if got.get("locked") else ErrorKind.UNKNOWN
    return ScriptResult(success=False, error=AccessBridgeError(kind, None, got.get("held") or got["message"]))


class Pages:
    """ページを送った結果。"""

    def __init__(self, got: dict[str, Any]) -> None:
        self.result = _result(got)
        #: 手元にあって、送ろうとしたページ
        self.keys: list[PageKey] = [(k[0], k[1], k[2], int(k[3])) for k in got["sent"]]
        #: わざと送らなかった理由(Access の表に列が無い・開けない)
        self.held: str = got.get("held") or ""
        #: 送れたが、作業停止④⑤は書けなかった(Access の表に列が無い)
        self.dropped = bool(got.get("dropped"))


def pages(repo: NippouRepository, path: Path, keys: Iterable[PageKey], turn: str) -> Pages:
    """ページを1回で送る。**Access へは1ページずつ。** ``turn`` は1回の共有へ保存の番号(Access の表の列を1回だけ読む)。"""
    return Pages(_order("pages", repo, path, keys=[list(k) for k in keys], turn=turn))


def summaries(repo: NippouRepository, path: Path, keys: Iterable[ShiftKey]) -> ScriptResult:
    """直ごとの集計(合計・ロット行・停止)を1回で送る。"""
    return _result(_order("summaries", repo, path, keys=[list(k) for k in keys]))


def remove(repo: NippouRepository, path: Path, keys: Iterable[PageKey], shifts: Iterable[ShiftKey]) -> dict[str, Any]:
    """共有からページと、ページの無くなった直の集計を消す。答えは ``ok`` ``error`` と、消した行の数(sqlite3 のとき)。"""
    got = _order("remove", repo, path, keys=[list(k) for k in keys], shifts=[list(s) for s in shifts])
    if got.get("unread"):
        return {"ok": False, "error": f"共有の日報データ(Access)を開けません: {got['unread']}"}
    if got.get("kind"):
        result = _result(got)
        return {"ok": False, "error": f"共有(Access)から消せませんでした: {result.err_desc or result.error}"}
    return {"error": "", **got}


def history(repo: NippouRepository, path: Path) -> list[str]:
    """まだ写していない共有保存の履歴を、共有へ写す。写せた行の番号。"""
    return list(_order("history", repo, path)["shared"])


def standard(repo: NippouRepository, path: Path, keys: list[ShiftKey], *, roster: dict[str, str], roster_unread: bool,
             windows: list[Optional[tuple[int, int]]], terminal: str) -> dict[str, Any]:
    """実績を標準作業時間に写し、触ったラインの標準を出し直す。"""
    return _order("standard", repo, path, standard=follower.homes(path), keys=[list(k) for k in keys], roster=roster, roster_unread=roster_unread,
                  windows=[list(w) if w else None for w in windows], terminal=terminal)
