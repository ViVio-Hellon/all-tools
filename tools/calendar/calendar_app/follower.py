"""切り替えた業務を、日報複合ツールの exe(Rust)に受け持ってもらうときの、Python の側

いま exe が受け持つのは**印刷用の1枚**(``GET /print``)だけ(``docs/Rust移行台帳.md`` の 暦1)。
手元DB・設定・カレンダーマスタは exe も読むが、**書くのは Python だけ**。

始まり方: 起動の終わりに ``start()`` が、置き場所を exe に渡して「お願いします」(知らせ ``ask``)と言う。
言わなければ exe は何もせず、``/print`` にもこれまでどおり Python が答える。

Python の処理に戻す: 日報複合ツールの大設定「処理の切り替え」(``python_tools``)。次に開いたときから
頼まなくなる。ブラウザ版の単体(``Start.vbs``)は、いつも Python が答える。
"""

from __future__ import annotations

import hmac
import json
import os
import re
import sys
from pathlib import Path
from typing import Any, Callable, Optional

from . import app_config, config
from .logging_utils import get_logger

#: exe が渡す、1回の起動ごとの合言葉(exe から来た記録か確かめる)
ENV = "CALENDAR_RUST"
HEADER = "X-Alltools-Inner"
KEY_PYTHON_TOOLS = "python_tools"

#: Store 版の Python の置き場所(点検表の ``core/app_config.py`` と同じ読み方)
_STORE_FAMILY = re.compile(
    r"\\WindowsApps\\(PythonSoftwareFoundation\.Python\.[\d.]+)_(?:[^\\]*__)?([a-z0-9]{13})(?:\\|$)",
    re.IGNORECASE)

log = get_logger("follower")

#: 外枠へ知らせを出す口(``bridge.py`` が入れる)
_teller: Optional[Callable[..., None]] = None


def set_teller(func: Optional[Callable[..., None]]) -> None:
    global _teller
    _teller = func


def from_exe(given: str) -> bool:
    secret = os.environ.get(ENV, "")
    return bool(secret) and hmac.compare_digest(given.encode("utf-8"), secret.encode("utf-8"))


def python_chosen() -> bool:
    """大設定で、カレンダーを Python の処理に戻してあるか。読めなければ、戻していないものとする。"""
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
    return isinstance(chosen, list) and "calendar" in chosen


def homes() -> list[str]:
    """手元の ``data`` フォルダの、**ほかのプログラムから見た**場所の候補(先にあるほうを使ってもらう)。

    Store 版の Python は、``%LOCALAPPDATA%`` に書いたものを自分専用の控えへ振り替える。控えに
    まだ無いものは元の場所を読んでいるので、両方を渡す。
    """
    plain = config.app_home()
    base = os.environ.get("LOCALAPPDATA")
    for text in (sys.executable, getattr(sys, "_base_executable", ""), sys.prefix):
        found = _STORE_FAMILY.search(text or "")
        if found and base and plain.is_relative_to(base):
            family = f"{found.group(1)}_{found.group(2)}"
            return [str(Path(base) / "Packages" / family / "LocalCache" / "Local" / plain.relative_to(base)), str(plain)]
    return [str(plain)]


def places() -> dict[str, Any]:
    from .terminals import identity

    who = identity()
    return {"homes": homes(), "app_dir": str(app_config.APP_ROOT), "home": str(Path.home()),
            "data_dir": config.default_data_db_dir(), "master_dir": config.default_master_db_dir(),
            "login": who.login_id, "pc": who.pc_name, "version": app_config.version_label()}


def start() -> bool:
    """exe に受け持ってもらう。頼んだら True。"""
    if not os.environ.get(ENV) or _teller is None:
        return False
    if python_chosen():
        log.info("大設定の「処理の切り替え」により、印刷も Python の処理で動きます")
        return False
    log.info("印刷用の1枚は exe(Rust)が作ります")
    _teller("ask", **places())
    return True
