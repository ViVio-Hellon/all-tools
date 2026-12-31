"""切り替えた業務を、日報複合ツールの exe(Rust)に頼むときの、Python の側

exe が受け持つもの(``docs/Rust移行台帳.md`` の 看2): 看板集計(画面・CSV の中身)・記録の検索・帳票。
**どれも読むだけ。** 手元DB・共有DB・設定・記録に書くのは、これまでどおり Python だけ。

    ここ … 画面の鍵・送り元・画面の錠を確かめ、操作の記録を残す。計算は ``ask()`` で exe に頼む
    exe  … 知らせ ``ask`` の仕事の名前(``do``)と番号(``call``)を受け、答えを ``/api/inner/reply`` に届ける

答えが届かない・exe で計算できないときは None を返す。呼んだ側は、そのまま Python で計算する。

Python の処理に戻す: 日報複合ツールの大設定「処理の切り替え」(``python_tools``)。次に開いたときから
頼まなくなる。ブラウザ版の単体(``Start.vbs``)は、いつも Python が答える。
"""

from __future__ import annotations

import hmac
import json
import os
import re
import sys
import threading
import time
from pathlib import Path
from typing import Any, Callable, Optional

from . import applog

#: exe が渡す、1回の起動ごとの合言葉(exe から来た答えか確かめる)
ENV = "KANBAN_RUST"
HEADER = "X-Alltools-Inner"
KEY_PYTHON_TOOLS = "python_tools"
#: 答えを待つ上限。共有フォルダが遅い所では、写すのに時間がかかる
CALL_LIMIT_SEC = 60.0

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


def start(teller: Callable[..., None], gone: Callable[[], bool] = lambda: False) -> bool:
    """外枠につながったとき(``bridge.py``)に1度だけ呼ぶ。頼むことにしたら True。"""
    global _teller, _gone, _active
    _teller, _gone = teller, gone
    _active = bool(os.environ.get(ENV)) and not python_chosen()
    if _active:
        log.info("看板集計・記録の検索・帳票は exe(Rust)が受け持ちます")
    elif os.environ.get(ENV):
        log.info("大設定の「処理の切り替え」により、看板集計・記録の検索・帳票も Python の処理で動きます")
    return _active


def stop() -> None:
    global _teller, _active
    _teller, _active = None, False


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
    """exe に仕事を頼み、答えを待つ。頼まない・答えが無いときは None(Python で計算する)。"""
    global _next
    if not _active or _teller is None or _gone():
        return None
    slot: dict[str, Any] = {"done": threading.Event(), "answer": None}
    with _lock:
        _next += 1
        number = _next
        _waiting[number] = slot
    why = ""
    try:
        _teller("ask", **{"do": what, "call": number, "given": given})
        end = time.monotonic() + CALL_LIMIT_SEC
        while not slot["done"].wait(0.2):
            if _gone() or time.monotonic() >= end:
                why = "答えが届きません"
                break
        else:
            why = str(slot["answer"].get("error") or "")
    except OSError as exc:
        why = str(exc)
    finally:
        with _lock:
            _waiting.pop(number, None)
    if why:
        log.warning("exe で計算できないので、Python で計算します(%s): %s", what, why)
        return None
    return slot["answer"]["value"]


def take(data: dict[str, Any]) -> None:
    """exe からの答えを受け取る(``/api/inner/reply``)。待たせない。"""
    with _lock:
        slot = _waiting.get(data.get("call"))
    if slot is not None:
        slot["answer"] = data
        slot["done"].set()
