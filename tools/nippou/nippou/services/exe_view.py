"""見るだけの画面の計算を、日報複合ツールの exe(Rust)に頼む(``docs/Rust移行台帳.md`` の 日3)

    exe    … 集計・グラフ・内訳番号99 の数と表を作る。読むだけで、何も書かない
    ここ   … 誰が・どのラインを・どの期間で見るかを決め、手元の足りない集計を先に作る(集計の持ち主は日報)

ほかのラインの控えに集計の無い直があるときは、exe が控えの写しの中で作る。停止の名前と除く人は、そのときだけ渡す。
頼まない・答えが無いときは None(呼んだ側が Python で計算する)。控えが無いときも None で、断りの文は Python が出す。
"""
from __future__ import annotations

from datetime import date
from typing import Any, Optional

from .. import follower
from ..db.repository import NippouRepository
from ..logic.shift import parse_business_date
from . import line_view, local_backup, summary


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
