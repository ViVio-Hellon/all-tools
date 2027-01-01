"""日報入力の画面のことを、日報複合ツールの exe(Rust)に頼むときの、Python の側

exe が受け持つもの(``src-tauri/biz/src/nippou/entry/screen.rs``・``spread.rs``)

    画面1枚の中身(計算・検査・前の直の知らせ・紙の束・いまの直の直すところ …)
    打った値を受けて計算し直す・印・排他のチェック
    保存・新しいページ・時間の割り振りを、してよいか(断る理由と、そのときの画面)
    直を選ぶ・次の直を始める・前の直の知らせを閉じる・1分ごとの見張り・この直をチェック
    ロットの自動入力(仕掛を読むことも)・全停入力・「よく使う」停止・集計から除く直の時間の割り振り(``fill.rs``)

ここに残るもの
    手元DB・控え・集計CSV へ書く順番(書くこと自体は、それぞれの部品が exe に頼む)
    この端末が覚えていること(固定した直・呼出)を持つ。**持ち主はここ1つ**で、exe には毎回渡し、変わったら受け取る

頼めない・答えが無いときは None。呼んだ側が Python で答える。exe はここでは手元DB に書かないので、
途中で答えが切れても、Python で最初からやり直せる。
"""
from __future__ import annotations

from typing import Any, Optional

from nippou import work_context
from nippou.config import SETTINGS
from nippou.logging_setup import get_logger, log_button_click

from . import get_repo

log = get_logger("app.entry_exe")


def _context() -> dict[str, Any]:
    ctx = work_context.get_context()
    recall, last = ctx.recall, ctx.service_state.last_autosave
    return {
        "line": ctx.line, "maru_sub": ctx.maru_sub, "terminal_line": ctx.terminal_line, "terminal_maru_sub": ctx.terminal_maru_sub,
        "decided": work_context.terminal_line_decided(), "admin": ctx.admin, "editor": ctx.editor,
        "anchor": ctx.anchor.as_dict(), "last_autosave": last.isoformat() if last else None,
        "recall": {"active": recall.active, "report_date": recall.report_date, "line": recall.line, "shift": recall.shift,
                   "page": recall.page, "was_current": recall.was_current},
    }


def _auto() -> dict[str, Any]:
    """時間が自動で入る人・班(名前はログに書かない)。"""
    from nippou.services import agg_exclude

    try:
        rules = agg_exclude.load()
    except Exception:                             # noqa: BLE001 - 読めなければ、時間の入力は止めない
        log.exception("集計から除くを読めませんでした(時間の入力は止めません)")
        return {}
    return {"workers": sorted(rules.workers), "teams": sorted(rules.teams), "roster": dict(rules.roster)}


def _given() -> dict[str, Any]:
    """exe が画面を組み立てるのに要る、この端末の中のこと。"""
    from nippou.logic import prev_shift
    from nippou.presenters import entry as presenter
    from nippou.services import handover, other_terminal, page_writer, shift_check

    from .current import time_split_button, time_split_factors, time_split_reasons
    from .routes.entry import _stop_choices

    choices = _stop_choices()
    factors = time_split_factors()
    return {
        "ctx": _context(), "auto": _auto(),
        "settings": {"grace": SETTINGS.shift_grace_minutes, "warn": SETTINGS.print_warning_minutes, "autosave": SETTINGS.autosave_interval_sec},
        "codes": sorted(presenter.stop_codes(choices)), "others": sorted(presenter.other_stop_codes(choices)),
        "known": sorted(shift_check.known_stop_codes()), "reasons": time_split_reasons(),
        "factors": {"ex": str(factors.ex), "setup": str(factors.setup), "vc": str(factors.vc)},
        "buttons": {which: time_split_button(which) for which in ("shift", "lot")},
        "told": [list(key) for key in prev_shift.gate().marked()],
        "aside": [{"key": list(key), "at": at} for key, at in page_writer.all_written_aside().items()],
        "seen": other_terminal.as_told(), "overdue": str(handover.overdue_path()), "line_note": work_context.terminal_line_note(),
    }


def state_json(state) -> dict[str, Any]:
    """画面の中身を、受け渡しの形で。"""
    return {"rows": {str(row): dict(values) for row, values in state.rows.items()}, "header": dict(state.header),
            "day_shift": bool(state.day_shift), "checks": {**state.hdch, **state.checkbox}}


def state_from(told: dict[str, Any]):
    from nippou.presenters import entry as presenter

    state = presenter.empty_state()
    for row, values in told["rows"].items():
        state.rows[int(row)].update(values)
    state.header.update(told["header"])
    state.day_shift = told["day_shift"]
    for name, on in told["checks"].items():
        (state.hdch if name in state.hdch else state.checkbox)[name] = on
    return state


def problem_json(problem) -> Optional[dict[str, Any]]:
    """直すところ(計算したもの・exe から受けたもの)を、受け渡しの形で。"""
    if problem is None or isinstance(problem, dict):
        return problem
    return {"row": problem.row, "reason": problem.reason, "message": problem.message, "field": problem.field, "sound": problem.sounds}


def _take(told: dict[str, Any]) -> None:
    """変わったことを、この端末の状態に入れる。"""
    from nippou.logic import prev_shift, shift_anchor
    from nippou.services.nippou_service import RecallState

    ctx, changed = work_context.get_context(), told.get("ctx") or {}
    if "anchor" in changed:
        ctx.anchor = shift_anchor.Anchor(**changed["anchor"])
    if "recall" in changed:
        ctx.recall = RecallState()
    if changed.get("return_line"):
        ctx.return_to_terminal_line()
    if "told" in changed:
        prev_shift.gate().mark(*changed["told"])
    for name, line, extra in told.get("pressed") or ():
        log_button_click(name, line=line, extra=extra)


def ask(act: str, payload: Optional[dict] = None, *, wait_sec: Optional[float] = None, **given: Any) -> Optional[dict[str, Any]]:
    """exe の答え(``{"status", "body"}`` か ``{"go"}``)。頼まない・答えが無いときは None。"""
    repo = get_repo()
    if not repo.by_exe():
        return None
    wait = {} if wait_sec is None else {"wait_sec": wait_sec}
    told = repo.ask_exe("entry", act=act, payload=payload or {}, **_given(), **given, **wait)
    if told is not None:
        _take(told)
    return told


def reply(act: str, payload: Optional[dict] = None, **given: Any):
    """画面へそのまま返せる応答。頼まない・答えが無いときは None。"""
    from flask import jsonify

    told = ask(act, payload, **given)
    return None if told is None else (jsonify(told["body"]), told["status"])


def view(state, key, message: str, problem) -> Optional[dict[str, Any]]:
    """画面1枚の中身。"""
    told = ask("view", after={"state": state_json(state), "key": list(key) if key else None, "message": message, "problem": problem_json(problem)})
    return None if told is None else told["body"]


def lot(payload: dict):
    """ロットの自動入力の応答。頼まない・答えが無いときは None。"""
    from nippou.services import exe_desk

    places = exe_desk.lot_places() if get_repo().by_exe() else None
    return None if places is None else reply("lot", payload, gw=places, wait_sec=exe_desk.GW_LIMIT_SEC)
