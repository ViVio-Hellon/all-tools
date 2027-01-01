"""見るだけの画面の計算を、日報複合ツールの exe(Rust)に頼む(``docs/Rust移行台帳.md`` の 日3)

    exe    … 集計・グラフ・内訳番号99・標準作業時間・ロットを探す・共有保存の履歴 の数と表を作る。読むだけで、何も書かない
    ここ   … 誰が・どのラインを・どの期間で見るかを決め、手元の足りない集計を先に作る(集計の持ち主は日報)

ほかのラインの控えに集計の無い直があるときは、exe が控えの写しの中で作る。停止の名前と除く人は、そのときだけ渡す。
頼まない・答えが無いときは None(呼んだ側が Python で計算する)。控えが無いときも None で、断りの文は Python が出す。
"""
from __future__ import annotations

from datetime import date
from typing import Any, Optional

from .. import follower
from ..config import SETTINGS
from ..db.repository import NippouRepository
from ..logging_setup import get_logger
from ..logic.shift import parse_business_date
from . import line_view, local_backup, shared_reports, summary

log = get_logger("services.exe_view")


def _place(line: str, own_line: str, own_repo: NippouRepository, *, local: bool = False) -> dict[str, Any]:
    """読む場所。手元のラインは手元DB、ほかのラインは控え。"""
    if local or line_view.reads_local(line, own_line):
        return {"line": line, "places": follower.places(own_repo.conn), "copied": False}
    path = local_backup.path_for(line)
    return {"line": line, "places": follower.homes(path), "copied": True, "shown": str(path)}


def _fill() -> dict[str, Any]:
    """足りない集計を作る決まり(``summary.refresh_shift`` が使うものと同じ)。"""
    from . import agg_exclude

    labels, rules = summary.stop_labels(), agg_exclude.load()
    return {"stops": dict(labels), "problem": labels.problem, "workers": sorted(rules.workers), "teams": sorted(rules.teams), "roster": dict(rules.roster)}


def _ask(what: str, given: dict[str, Any]) -> Optional[dict[str, Any]]:
    got = follower.ask(what, **given)
    if got is not None and got.get("lacking"):
        got = follower.ask(what, **given, fill=_fill())
    return None if got is None else got.get("view")


def agg(own_repo: NippouRepository, line: str, own_line: str, start: date, end: date) -> Optional[dict[str, Any]]:
    """集計の画面(``agg_admin.build`` の ``as_dict`` と同じ形)。"""
    if not follower.wanted():
        return None
    place = _place(line, own_line, own_repo)
    if not place["copied"]:
        summary.fill_missing(own_repo, start - summary.LOOK_BACK, end, line)
    return _ask("agg", {**place, "start": start.isoformat(), "end": end.isoformat()})


def graph(own_repo: NippouRepository, line: str, own_line: str, start: date, end: date, *parts: str, report_date: str = "", local: bool = False, **given: Any) -> Optional[dict[str, Any]]:
    """グラフの画面。``parts`` は ``dashboard`` ``history`` ``today`` のうち要るもの。答えは 名前 → 中身。

    ``local``: ラインを持たない PC でも、手元DB を読む(締めの画面)。
    """
    if not follower.wanted():
        return None
    place = _place(line, own_line, own_repo, local=local)
    if not place["copied"]:
        summary.fill_missing(own_repo, start, end, line)
        day = parse_business_date(report_date)
        if day is not None:
            summary.fill_missing(own_repo, day, day, line)
    return _ask("graph", {**place, "start": start.isoformat(), "end": end.isoformat(), "parts": list(parts), "report_date": report_date, **given})


def code99(own_repo: NippouRepository, lines: list[str], line: str, own_line: str, start: Optional[date], end: date, today: date) -> Optional[dict[str, Any]]:
    """内訳番号99 の表(``code99.build`` の ``as_dict`` と同じ形)。集計ではなく、日報のページから数える。"""
    if not follower.wanted():
        return None
    return _ask("code99", {"lines": [_place(ln, own_line, own_repo) for ln in lines], "line": line, "start": start.isoformat() if start else "",
                           "end": end.isoformat(), "today": today.isoformat()})


def put_day(repo: NippouRepository, report_date: str, line: str, base_dir: Any) -> dict[str, Any]:
    """日ごとの集計CSV を ``base_dir`` の下に置く。**頼めなければ ``follower.ExeFailed``**(Python では書かない)。

    ``repo`` が控えの写し(メモリー。``line_view.repo_for``)なら、exe もその控えを読む。
    """
    main = next(row[2] for row in repo.conn.execute("PRAGMA database_list") if row[1] == "main")
    if main:
        summary.for_date(repo, report_date, line)              # 足りない集計を作る(集計の持ち主は日報)
        place = {"line": line, "places": follower.homes(main), "copied": False}
    else:
        place = {"line": line, "places": follower.homes(local_backup.path_for(line)), "copied": True}
    given = {**place, "date": report_date, "base": str(base_dir)}
    got = follower.order("csv_day", **given)
    return follower.order("csv_day", **given, fill=_fill()) if got.get("lacking") else got


# ----------------------------------------------------------------------
# 標準作業時間(共有の 標準作業時間.sqlite3 を読む。書くのは、まだ日報)
# ----------------------------------------------------------------------
def _staff() -> list[list[str]]:
    """班員名簿の、名前・班・オペレーター。読めなければ空(「不明」「区分なし」で数える)。"""
    from ..access_bridge import staff_master

    try:
        return [[m.name, m.team, m.operator] for m in staff_master.load_staff_members()]
    except Exception:                             # noqa: BLE001 - 名簿が無くても表は出す
        log.exception("班員名簿を読めませんでした(班は「不明」、オペレーターは「区分なし」で数えます)")
        return []


def timed(what: str, payload: dict[str, Any], line: Optional[str], *, staff: bool) -> Optional[dict[str, Any]]:
    """``standard``(標準の表) ``works``(同条件の作業) ``power``(梱包力)。``payload`` は画面の条件のまま。

    ``presenters/standard_time`` の ``build`` ``build_works`` ``build_power`` の ``as_dict`` と同じ形。
    """
    if not follower.wanted():
        return None
    path = SETTINGS.standard_time_db_path
    return _ask(what, {"places": follower.homes(path), "shown": str(path), "payload": payload, "line": line or "", "staff": _staff() if staff else []})


def guide() -> Optional[dict[str, Any]]:
    """「考え方と計算」の例の数。"""
    return _ask("standard_guide", {}) if follower.wanted() else None


# ----------------------------------------------------------------------
# 共有の日報データを読む画面
# ----------------------------------------------------------------------
def shared_place() -> dict[str, Any]:
    """共有の日報データの場所と、読み方の決まり。"""
    path = shared_reports.default_path()
    return {"places": follower.homes(path), "shown": str(path), "header": SETTINGS.access_header_table_template, "detail": SETTINGS.access_detail_table_template,
            "seconds": shared_reports.SECONDS, "cap": shared_reports.CAP}


def lots(own_repo: NippouRepository, payload: dict[str, Any], own_line: str, editor: bool) -> Optional[dict[str, Any]]:
    """ロットを探す(``lot_search.search`` の ``as_dict`` と同じ形)。控えの場所は、読んでよい PC のときだけ渡す。"""
    from ..presenters import lot_search

    if not follower.wanted():
        return None
    others = [ln for ln in lot_search.known_lines(own_line) if ln != own_line] if editor else []
    return _ask("lots", {"places": follower.places(own_repo.conn), "payload": payload, "own_line": own_line, "editor": bool(editor), "most": lot_search.LIMIT, "shared": shared_place(),
                         "backups": {ln: {"places": follower.homes(local_backup.path_for(ln))} for ln in others}})


def push_log(own_repo: NippouRepository, line: Optional[str], start: date, end: date) -> Optional[dict[str, Any]]:
    """共有保存の履歴(``push_log.build`` の ``as_dict`` と同じ形)。"""
    if not follower.wanted():
        return None
    return _ask("push_log", {"places": follower.places(own_repo.conn), "shared": shared_place(), "line": line or "", "start": start.isoformat(), "end": end.isoformat()})
