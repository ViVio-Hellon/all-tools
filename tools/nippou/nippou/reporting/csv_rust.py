"""日ごとの集計CSV の中身を、`日報複合ツール.exe`(Rust の nippou-core)に作らせる(v4.56.0)

    残してある集計(packing_report ほか) ─→ exe `--csv-day` ─→ 3本と説明2つのバイト列 ─→ 日報が置く

- 渡すのは**画面とグラフが読むのと同じ集計**。CSV だけ明細から計算し直すことはしない
- **置く所・書けないときの扱いは、いままでと同じ**(`csv_export.write_daily_set`)
- 設定(`config.KEY_CSV_MAKER`)で前の作り方(Python)に戻せる
- 日報複合ツールの窓から開いたときは、置く所まで exe がする(v4.63.0。``csv_export._daily_set_by_exe``)。ここを通るのは、それ以外
- exe から起こしていない・答えが返らない・形が違うときは、**前の作り方で書く**(集計CSV を出さないことはしない)。
  exe が動かなかったら、しばらくは頼まない(保存のたびに待たせない)
- ログに中身の値は書かない
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import threading
import time
from pathlib import Path
from typing import Optional

from ..logging_setup import get_logger

log = get_logger("reporting.csv_rust")

RUST, PYTHON = "rust", "python"
EXE_ENV = "ALLTOOLS_EXE"
TIMEOUT_SECONDS = 20
#: だめだったあと、exe に頼まずに前の作り方で書く間(秒)
REST_SECONDS = 600
KINDS = ("aggregate", "detail", "stop", "legend", "guide")

_TEXTS = ("lot_no", "material_condition", "dimension", "interleaf", "vc_type", "etc", "purpose_code", "purpose_name",
          "delivery_destination", "packing_spec_no", "coil_vertical_split", "coil_horizontal_split", "hiki_no")
_NUMBERS = ("incoming_quantity", "worker_count", "packing_quantity", "packing_package_count", "actual_quantity",
            "actual_weight", "work_time", "unit_weight", "coefficient_lot_count")
_CLOCKS = ("start_hour", "start_minute", "end_hour", "end_minute")
_TOTALS = ("total_quantity", "total_weight", "work_time", "equipment_stop_total", "setup_stop_total",
           "handling_stop_total", "other_stop_total")

_lock = threading.Lock()
_rest_until = 0.0
#: 最後に書いたときの作り方と、前の作り方で書いた理由(設定画面に出す)
_last = {"maker": "", "why": ""}


class _CannotMake(Exception):
    """Rust に作らせられなかった理由。**値を入れない。**"""


class _Refused(_CannotMake):
    """exe は動いたが、この日の形を受け取らなかった(ほかの日は頼んでよい)。"""


def chosen() -> str:
    """設定。既定は Rust。"""
    from .. import user_settings
    from ..config import KEY_CSV_MAKER

    return PYTHON if user_settings.get(KEY_CSV_MAKER, RUST) == PYTHON else RUST


def exe() -> Optional[Path]:
    text = os.environ.get(EXE_ENV, "").strip()
    return Path(text) if text else None


def by_exe() -> bool:
    """置く所まで exe に頼むか(日報複合ツールの窓から開いたとき)。"""
    from .. import follower

    if chosen() == PYTHON or not follower.wanted():
        return False
    _done(RUST, "", None)
    return True


def status() -> dict:
    with _lock:
        return {"chosen": chosen(), "available": exe() is not None, **_last}


def forget_failure() -> None:
    """設定を選び直したら、すぐに試す。"""
    global _rest_until
    with _lock:
        _rest_until = 0.0
        _last.update(maker="", why="")


def make(repo, report_date: str, line: str) -> Optional[dict[str, bytes]]:
    """5つの中身。`None` なら前の作り方で書く。**集計を読めない例外は、いままでどおり外へ出す。**"""
    global _rest_until
    if chosen() == PYTHON or exe() is None:
        return _done(PYTHON, "", None)
    with _lock:
        if time.monotonic() < _rest_until:
            return None
    given, why = _given(repo, report_date, line)
    if given is None:
        return _done(PYTHON, why, None)
    try:
        return _done(RUST, "", _ask(given))
    except _CannotMake as exc:
        if not isinstance(exc, _Refused):
            with _lock:
                _rest_until = time.monotonic() + REST_SECONDS
        log.warning("集計CSVを前の作り方(Python)で書きます: %s", exc)
        return _done(PYTHON, str(exc), None)


def _done(maker: str, why: str, made):
    with _lock:
        _last.update(maker=maker, why=why)
    return made


def _given(repo, report_date: str, line: str) -> tuple[Optional[dict], str]:
    from ..logic.aggregation import shift_sort_key
    from ..services import summary

    reports = summary.for_date(repo, report_date, line)
    if any(r.work_date != report_date for r in reports):
        return None, "同じ日が2通りの書き方で入っています"
    shifts = []
    for report in sorted(reports, key=lambda r: shift_sort_key(r.shift)):
        lots = sorted(summary.shift_lot_rows(repo, report), key=lambda r: r.sort_key)
        shifts.append({"shift": report.shift, "worker": _text(report.worker_name),
                       "day_shift": _text(report.daytime_operation), "reason": _text(report.reason),
                       "totals": [_number(getattr(report, name)) for name in _TOTALS],
                       "lots": [_lot(lot) for lot in lots]})
    return {"date": report_date, "line": line, "shifts": shifts}, ""


def _lot(lot) -> dict:
    return {"page": lot.page, "row_no": lot.row_no,
            "texts": [_text(getattr(lot, name)) for name in _TEXTS],
            "numbers": [_number(getattr(lot, name)) for name in _NUMBERS],
            "clocks": [None if getattr(lot, name) in (None, "") else int(getattr(lot, name)) for name in _CLOCKS],
            "stops": [[s.stop_no, _text(s.stop_code), _text(s.stop_reason), _text(s.stop_kind),
                       _number(s.stop_minutes), _text(s.break_range)] for s in lot.stops]}


def _text(value) -> str:
    return "" if value is None else str(value)


def _number(value) -> str:
    number = float(value or 0)
    return repr(number) if math.isfinite(number) else "nan"


def _ask(given: dict) -> dict[str, bytes]:
    flags = subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0
    try:
        done = subprocess.run([str(exe()), "--csv-day"], input=json.dumps(given, ensure_ascii=False).encode("utf-8"),
                              capture_output=True, timeout=TIMEOUT_SECONDS, creationflags=flags)
    except subprocess.TimeoutExpired as exc:
        raise _CannotMake("日報複合ツール.exe の答えが返りませんでした") from exc
    except (OSError, UnicodeEncodeError) as exc:
        raise _CannotMake(f"日報複合ツール.exe に頼めませんでした({type(exc).__name__})") from exc
    try:
        made = json.loads(done.stdout.decode("utf-8"))
    except ValueError as exc:
        raise _CannotMake("日報複合ツール.exe の答えを読めませんでした") from exc
    if done.returncode or not isinstance(made, dict) or not all(isinstance(made.get(k), str) for k in KINDS):
        why = made.get("error", "") if isinstance(made, dict) else ""
        raise (_Refused if why else _CannotMake)(f"日報複合ツール.exe が作れませんでした: {why}")
    return {kind: made[kind].encode("utf-8") for kind in KINDS}
