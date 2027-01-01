"""切り替えた業務を、日報複合ツールの exe(Rust)に頼むときの、Python の側

exe が受け持つもの(``docs/Rust移行台帳.md`` の 看2・看3):

    読むだけのもの … 看板集計(画面・CSV の中身)・記録の検索・帳票。``ask()`` で頼む。
                     答えが届かない・計算できないときは None を返し、呼んだ側が Python で計算する
    盤と共有DB     … 看板の操作・コメント・取り込み・書き戻し・状態管理の名乗り。``order()`` で頼む
                     (``kanban/desk.py``)。手元DB の持ち主は exe なので、頼めなければ断る

    ここ … 画面の鍵・送り元・画面の錠を確かめ、操作の記録を残す。設定・ログ・記録に書くのも、ここ
    exe  … 知らせ ``ask`` の仕事の名前(``do``)と番号(``call``)を受け、答えを ``/api/inner/reply`` に、
           ログに残すことを ``/api/inner/record`` に届ける

Python の処理に戻す: 日報複合ツールの大設定「処理の切り替え」(``python_tools``)。次に開いたときから
頼まなくなる。ブラウザ版の単体(``Start.vbs``)は、いつも Python が答える。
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
from collections import OrderedDict
from pathlib import Path
from typing import Any, Callable, Optional

from . import applog

#: exe が渡す、1回の起動ごとの合言葉(exe から来た答えか確かめる)
ENV = "KANBAN_RUST"
HEADER = "X-Alltools-Inner"
KEY_PYTHON_TOOLS = "python_tools"
#: 答えを待つ上限。共有フォルダが遅い所では、写すのに時間がかかる
CALL_LIMIT_SEC = 60.0
#: 盤の仕事の答えを待つ上限。Python が共有DB を待つのと同じく、遅くても待つ
ORDER_LIMIT_SEC = 600.0

#: Store 版の Python の置き場所(カレンダーの ``follower.py`` と同じ読み方)
_STORE_FAMILY = re.compile(
    r"\\WindowsApps\\(PythonSoftwareFoundation\.Python\.[\d.]+)_(?:[^\\]*__)?([a-z0-9]{13})(?:\\|$)",
    re.IGNORECASE)

log = applog.get_logger("follower")

_teller: Optional[Callable[..., None]] = None
_gone: Callable[[], bool] = lambda: False
_active = False
_lock = threading.Lock()
_next = 0
_waiting: dict[int, dict[str, Any]] = {}
#: 頼むことにしたかが決まったか(外枠につながったか)
_ready = threading.Event()
#: 頼んだときの画面の要求(exe から来た記録に添える)。記録番号 → 要求
_requests: OrderedDict[str, dict[str, Any]] = OrderedDict()


class ExeFailed(RuntimeError):
    """exe に頼んだ仕事が、思わぬ理由で終わらなかった。"""


def start(teller: Callable[..., None], gone: Callable[[], bool] = lambda: False) -> bool:
    """外枠につながったとき(``bridge.py``)に1度だけ呼ぶ。頼むことにしたら True。"""
    global _teller, _gone, _active
    _teller, _gone = teller, gone
    _active = bool(os.environ.get(ENV)) and not python_chosen()
    if _active:
        log.info("看板集計・記録の検索・帳票は exe(Rust)が計算します")
    elif os.environ.get(ENV):
        log.info("大設定の「処理の切り替え」により、看板の処理は、すべて Python で動きます")
    _ready.set()
    return _active


def stop() -> None:
    global _teller, _active
    _teller, _active = None, False
    _ready.clear()


def wanted() -> bool:
    """盤と共有DB も exe に頼めるか。外枠につながるまで待つ(ブラウザ版の単体では待たない)。"""
    return bool(os.environ.get(ENV)) and _ready.wait(30) and _active


def gone() -> bool:
    """外枠が閉じたか(もう exe から何も届かない)。"""
    return _teller is None or _gone()


def from_exe(given: str) -> bool:
    secret = os.environ.get(ENV, "")
    return bool(secret) and hmac.compare_digest(given.encode("utf-8"), secret.encode("utf-8"))


def python_chosen() -> bool:
    """大設定で、看板を Python の処理に戻してあるか。読めなければ、戻していないものとする。"""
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
    return isinstance(chosen, list) and "kanban" in chosen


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


def ask(what: str, **given: Any) -> Optional[dict[str, Any]]:
    """読むだけの仕事を頼む。頼まない・答えが無いときは None(Python で計算する)。"""
    if not _active or gone():
        return None
    try:
        return order(what, limit=CALL_LIMIT_SEC, **given)
    except ExeFailed as exc:
        log.warning("exe で計算できないので、Python で計算します(%s): %s", what, exc)
        return None


def order(what: str, *, limit: Optional[float] = None, **given: Any) -> Any:
    """exe に仕事を頼み、答えを待つ。思わぬ理由で終わらなければ ``ExeFailed``。"""
    global _next
    from . import trace

    if gone():
        raise ExeFailed("日報複合ツールの exe につながっていません")
    slot: dict[str, Any] = {"done": threading.Event(), "answer": None}
    asked = trace.current_request() or {}
    ref = str(asked.get("ref") or "")
    with _lock:
        _next += 1
        number = _next
        _waiting[number] = slot
        if ref:
            _requests[ref] = asked
            while len(_requests) > 50:
                _requests.popitem(last=False)
    try:
        _teller("ask", **{"do": what, "call": number, "trace": ref, "given": given})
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


def release() -> None:
    """受け渡しを取り消す(遅れて開いても、exe は受け持たない)。"""
    if not gone():
        try:
            _teller("ask", release=True)
        except OSError as exc:
            log.warning("受け渡しの取り消しを伝えられませんでした: %s", exc)


#: exe から来るもの(``bridge.py`` は本体ができる前から通す)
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
    """exe のログの1件を、看板のログ(と記録)に書く。"""
    from . import trace

    level = logging.getLevelName(str(data.get("level")))
    logger = logging.getLogger(str(data.get("log") or applog.LOGGER_NAME))
    if not isinstance(level, int) or not logger.isEnabledFor(level):
        return
    ref = str(data.get("trace") or "")
    with _lock:
        asked = _requests.get(ref)
    # 記録番号は、頼んだ画面の要求のもの。INFO には付けない(``trace.RefFilter`` と同じ)
    extra = {"trace_ref": ref} if ref and level >= logging.WARNING else None
    with trace.lent(asked):
        logger.handle(logger.makeRecord(logger.name, level, "exe", 0, str(data.get("text") or ""), (), None, "", extra))


def take(data: dict[str, Any]) -> None:
    """exe からの答えを受け取る(``/api/inner/reply``)。待たせない。"""
    with _lock:
        slot = _waiting.get(data.get("call"))
    if slot is not None:
        slot["answer"] = data
        slot["done"].set()
