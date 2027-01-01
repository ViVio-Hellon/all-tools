"""直の紙(印刷用HTML)・下見・一覧を、日報複合ツールの exe(Rust)に頼む(``docs/Rust移行台帳.md`` の 日7)

    exe    … 直のページを 手元 → 控え → 共有の日報データ の順に探して、紙を作る。出力先へ残す。
             下見・手元に保存した直の一覧・控えにある直の一覧も作る。DB には書かない
    ここ   … 足りない集計を先に作る(集計の持ち主は日報)。後日作成・自動・テストの印を決める。
             控えを読んでよい PC かは、呼ぶ側が決める

頼まない・答えが無いときは None(呼んだ側が Python で作る)。紙はいつも同じ名前に上書きするので、作り直しても増えない。
"""
from __future__ import annotations

from typing import Any, Optional

from .. import follower
from ..config import SETTINGS
from ..db.repository import NippouRepository
from ..logging_setup import get_logger
from ..logic.shift import parse_business_date
from . import exe_view, local_backup, paper_files, summary

log = get_logger("services.exe_paper")


def _ask(act: str, repo: NippouRepository, line: str, *, report_date: str = "", shift: str = "", **given: Any) -> Any:
    got = follower.ask("paper", act=act, places=follower.places(repo.conn), report_date=report_date, line=line, shift=shift, **given)
    return None if got is None else got["view"]


def _sheet(act: str, repo: NippouRepository, report_date: str, line: str, shift: str, *, at: str, save: bool, **given: Any) -> Optional[dict[str, Any]]:
    """紙を作る頼み。集計と印を先に用意する。"""
    day = parse_business_date(report_date)
    try:
        if day is not None:
            summary.fill_missing(repo, day, day, line)
    except Exception:                             # noqa: BLE001 - Python で、集計なしの紙を出す
        log.exception("印刷に載せる集計を作れませんでした %s/%s/%s", report_date, line, shift)
        return None
    stamps = {str(page): text for page, text in paper_files.backfill_stamps(repo, report_date, line, shift).items()}
    return _ask(act, repo, line, report_date=report_date, shift=shift, at=at, stamps=stamps, test=paper_files._is_test(repo, report_date, line, shift),
                save=str(SETTINGS.report_output_dir) if save else "", **given)


def _others(line: str, readable: bool) -> dict[str, Any]:
    """手元に無い直を探す所。控えの場所は、読んでよい PC のときだけ渡す。"""
    return {"backup": follower.homes(local_backup.path_for(line)) if readable else [], "shared": exe_view.shared_place()}


def report(repo: NippouRepository, report_date: str, line: str, shift: str, page: Optional[int], *, at: str, save: bool, readable: bool) -> Optional[dict[str, Any]]:
    """紙。``html`` と ``pages``(枚数)。無ければ ``missing``(共有を読めなかったわけ)。``page`` が None なら直ぜんぶ。"""
    if not follower.wanted():
        return None
    return _sheet("report", repo, report_date, line, shift, at=at, save=save, page=page, **_others(line, readable))


def keep(repo: NippouRepository, report_date: str, line: str, shift: str, *, at: str) -> Optional[dict[str, Any]]:
    """手元の直の紙を残すだけ(``paper_files.save_shift`` と同じ答え)。"""
    if not follower.wanted():
        return None
    return _sheet("keep", repo, report_date, line, shift, at=at, save=True)


def preview(repo: NippouRepository, report_date: str, line: str, shift: str, page: int, *, readable: bool) -> Optional[dict[str, Any]]:
    """下見。``message`` が ``missing`` を持つときは、断りの文を呼ぶ側が作る。"""
    if not follower.wanted():
        return None
    return _ask("preview", repo, line, report_date=report_date, shift=shift, page=page, **_others(line, readable))


def recent(repo: NippouRepository, line: str, limit: int) -> Optional[list[dict[str, Any]]]:
    """手元に保存した直(未送信が先)。"""
    return _ask("recent", repo, line, most=limit) if follower.wanted() else None


def shelf(repo: NippouRepository, line: str, limit: int = local_backup.LIST_LIMIT) -> Optional[list[dict[str, Any]]]:
    """控えにある直(新しい順)。控えが無い・開けないときも None(断りの文は Python が出す)。"""
    return _ask("shelf", repo, line, most=limit, backup=follower.homes(local_backup.path_for(line))) if follower.wanted() else None
