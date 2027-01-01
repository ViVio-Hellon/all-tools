"""切り替えた業務を、日報複合ツールの exe(Rust)に頼むときの、Python の側

exe が受け持つもの(``docs/Rust移行台帳.md`` の 日2〜)

    月ごとの書き出し(``services/month_rollover.py``)
    見るだけの画面の計算: 集計・グラフ・内訳番号99・標準作業時間・ロットを探す・共有保存の履歴(``services/exe_view.py``)
    VC長さ計算と、梱包資材の重さ(GW)の計算・マスタへの書き込み・記録(``services/exe_desk.py``)
    直の紙(印刷)・下見・出力先に残す紙・保存した直と控えの一覧(``services/exe_paper.py``)
    日ごとの集計CSV を置く(``reporting/csv_export.py``)
    手元DB へ書く(``db/repository.py``)・控えとそろえる(``services/local_backup.py``)
    日報入力の画面の中身・計算・検査・断り(``app/entry_exe.py``)
    共有の日報データ・標準作業時間へ書く・共有から消す(``access_bridge/exe_backend.py``)

    ここ … 画面の鍵・送り元を確かめ、操作の記録を残す。ログに書くのも、ここ
    exe  … 知らせ ``ask`` の仕事の名前(``do``)と番号(``call``)を受け、答えを ``/api/inner/reply`` に、
           ログに残すことを ``/api/inner/record`` に届ける

Python の処理に戻す: 日報複合ツールの大設定「処理の切り替え」(``python_tools``)。次に開いたときから
頼まなくなる。ブラウザ版の単体(``Start.vbs``)は、いつも Python が答える。
日ごとの集計CSV だけは、日報の設定・管理者の「集計CSVの作り方」で切り替える(``reporting/csv_rust.py``)。
"""

from __future__ import annotations

import hmac
import json
import os
import re
import sys
import logging
import threading
import time
from pathlib import Path
from typing import Any, Callable, Optional

from .logging_setup import get_launch_logger, get_logger

#: exe が渡す、1回の起動ごとの合言葉(exe から来た答えか確かめる)
ENV = "NIPPOU_RUST"
HEADER = "X-Alltools-Inner"
KEY_PYTHON_TOOLS = "python_tools"
#: 答えを待つ上限。共有フォルダが遅い所では、写すのに時間がかかる
CALL_LIMIT_SEC = 60.0
#: exe だけが受け持つ仕事の答えを待つ上限。Python が共有フォルダを待つのと同じく、遅くても待つ
ORDER_LIMIT_SEC = 600.0
#: 起動のとき、外枠につながるのを待つ上限
START_LIMIT_SEC = 30.0

#: Store 版の Python の置き場所(カレンダーの ``follower.py`` と同じ読み方)
_STORE_FAMILY = re.compile(
    r"\\WindowsApps\\(PythonSoftwareFoundation\.Python\.[\d.]+)_(?:[^\\]*__)?([a-z0-9]{13})(?:\\|$)",
    re.IGNORECASE)

log = get_logger("follower")

_teller: Optional[Callable[..., None]] = None
_gone: Callable[[], bool] = lambda: False
_active = False
_lock = threading.Lock()
_next = 0
_waiting: dict[int, dict[str, Any]] = {}
#: 頼むことにしたかが決まったか(外枠につながったか)
_ready = threading.Event()


class ExeFailed(RuntimeError):
    """exe に頼んだ仕事が、思わぬ理由で終わらなかった。"""


def start(teller: Callable[..., None], gone: Callable[[], bool] = lambda: False) -> bool:
    """外枠につながったとき(``bridge.py``)に1度だけ呼ぶ。頼むことにしたら True。"""
    global _teller, _gone, _active
    _teller, _gone = teller, gone
    _active = bool(os.environ.get(ENV)) and not python_chosen()
    # 本体のログは、まだ用意できていない(起動の足跡に残す)
    note = get_launch_logger("follower", filename="guard.log")
    if _active:
        note.info("月ごとの書き出しと、見るだけの画面・VC計算・GW計算・日報の印刷・共有への保存・日ごとの集計CSV・手元DB と控えへの保存・日報入力の画面 は exe(Rust)が受け持ちます")
    elif os.environ.get(ENV):
        note.info("大設定の「処理の切り替え」により、日報の処理は Python で動きます")
    _ready.set()
    return _active


def stop() -> None:
    global _teller, _active
    _teller, _active = None, False
    _ready.clear()


def wanted() -> bool:
    """exe に頼むか。外枠につながるまで待つ(ブラウザ版の単体では待たない)。"""
    return bool(os.environ.get(ENV)) and _ready.wait(START_LIMIT_SEC) and _active


def gone() -> bool:
    """外枠が閉じたか(もう exe から何も届かない)。"""
    return _teller is None or _gone()


def from_exe(given: str) -> bool:
    secret = os.environ.get(ENV, "")
    return bool(secret) and hmac.compare_digest(given.encode("utf-8"), secret.encode("utf-8"))


def python_chosen() -> bool:
    """大設定で、日報を Python の処理に戻してあるか。読めなければ、戻していないものとする。"""
    custom = os.environ.get("ALLTOOLS_SETTINGS_PATH", "").strip()
    try:
        import remote_stop

        path = Path(custom) if custom else remote_stop.alltools_local_root() / "data" / "user_settings.json"
        chosen = json.loads(path.read_text(encoding="utf-8-sig")).get(KEY_PYTHON_TOOLS)
    except FileNotFoundError:
        return False
    except Exception as exc:                      # noqa: BLE001 - 起動を止めない
        log.warning("大設定の「処理の切り替え」を読めません(exe の処理で動きます): %s", exc)
        return False
    return isinstance(chosen, list) and "nippou" in chosen


def homes(plain: str | os.PathLike[str]) -> list[str]:
    """Python が書いた場所の、**ほかのプログラムから見た**候補(先にあるほうを使ってもらう)。

    Store 版の Python は、``%LOCALAPPDATA%`` に書いたものを自分専用の控えへ振り替える。
    """
    target = Path(plain)
    base = os.environ.get("LOCALAPPDATA")
    for text in (sys.executable, getattr(sys, "_base_executable", ""), sys.prefix):
        found = _STORE_FAMILY.search(text or "")
        if found and base and target.is_relative_to(base):
            family = f"{found.group(1)}_{found.group(2)}"
            return [str(Path(base) / "Packages" / family / "LocalCache" / "Local" / target.relative_to(base)), str(target)]
    return [str(target)]


def places(conn: Any) -> list[str]:
    """開いている手元DB の場所の候補。"""
    return homes(next(row[2] for row in conn.execute("PRAGMA database_list") if row[1] == "main"))


def ask(what: str, *, wait_sec: float = CALL_LIMIT_SEC, **given: Any) -> Optional[dict[str, Any]]:
    """読むだけの仕事を頼む。頼まない・答えが無いときは None(Python で計算する)。"""
    if not _active or gone():
        return None
    try:
        return order(what, limit=wait_sec, **given)
    except ExeFailed as exc:
        log.warning("exe に頼めないので、Python で確かめます(%s): %s", what, exc)
        return None


def order(what: str, *, limit: Optional[float] = None, **given: Any) -> Any:
    """exe に仕事を頼み、答えを待つ。思わぬ理由で終わらなければ ``ExeFailed``。"""
    global _next
    if gone():
        raise ExeFailed("日報複合ツールの exe につながっていません")
    slot: dict[str, Any] = {"done": threading.Event(), "answer": None}
    with _lock:
        _next += 1
        number = _next
        _waiting[number] = slot
    try:
        _teller("ask", **{"do": what, "call": number, "given": given})
        end = time.monotonic() + (ORDER_LIMIT_SEC if limit is None else limit)
        while not slot["done"].wait(0.2):
            if _gone() or time.monotonic() >= end:
                raise ExeFailed("答えが届きません")
    except OSError as exc:
        raise ExeFailed(str(exc)) from exc
    finally:
        with _lock:
            _waiting.pop(number, None)
    why = slot["answer"].get("error")
    if why:
        raise ExeFailed(str(why))
    return slot["answer"]["value"]


#: exe から来るもの(``bridge.py`` が、画面の道を通さずにここへ渡す)
INNER = "/api/inner/"


def receive(path: str, given: str, data: Any) -> int:
    """内側の口に届いたもの。戻り値は応答の番号。"""
    if not from_exe(given) or not isinstance(data, dict):
        return 404
    if path == INNER + "reply":
        take(data)
    elif path == INNER + "record":
        record(data)
    else:
        return 404
    return 200


def record(data: dict[str, Any]) -> None:
    """exe のログの1件を、日報のログに書く。"""
    level = logging.getLevelName(str(data.get("level")))
    if isinstance(level, int):
        logging.getLogger(str(data.get("log") or "nippou")).log(level, "%s", str(data.get("text") or ""))


def take(data: dict[str, Any]) -> None:
    """exe からの答えを受け取る(``/api/inner/reply``)。待たせない。"""
    with _lock:
        slot = _waiting.get(data.get("call"))
    if slot is not None:
        slot["answer"] = data
        slot["done"].set()
