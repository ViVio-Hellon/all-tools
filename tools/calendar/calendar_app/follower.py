"""切り替えた業務を、日報複合ツールの exe(Rust)に受け持ってもらうときの、Python の側

exe が受け持つもの(``docs/Rust移行台帳.md`` の 暦1〜暦3): 印刷用の1枚・月と日の表示・休みと連絡の登録と削除・
履歴・共有との同期・取り込み・設定・配布設定・マスタ管理。

    exe  … **手元DB・設定ファイル・同期の、ただ1つの持ち主。** 共有(マスタも)へ書くのも exe だけ
    ここ … 画面の鍵・送り元・画面の錠を確かめ、操作の記録を残す。仕事は ``call()`` で exe に頼む。
           ログファイルに書くのは、こちらだけ

始まり方: 起動の終わりに ``start()`` が、置き場所を exe に渡して「お願いします」(知らせ ``ask``)と言い、
用意が済んだ返事(``first``)を待つ。返事に困りごとがあれば exe には退いてもらい、Python が受け持つ。
頼み方: ``ask`` に仕事の名前(``do``)と番号(``call``)を付けて出し、答えは ``/api/inner/reply`` に届く。
答えは待っている要求とは別の道で受け取る(``bridge.py``。待つ要求で手がふさがっていても届く)。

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

from . import app_config, config, logging_utils
from .logging_utils import get_logger

#: exe が渡す、1回の起動ごとの合言葉(exe から来た記録か確かめる)
ENV = "CALENDAR_RUST"
HEADER = "X-Alltools-Inner"
KEY_PYTHON_TOOLS = "python_tools"

#: Store 版の Python の置き場所(点検表の ``core/app_config.py`` と同じ読み方)
_STORE_FAMILY = re.compile(
    r"\\WindowsApps\\(PythonSoftwareFoundation\.Python\.[\d.]+)_(?:[^\\]*__)?([a-z0-9]{13})(?:\\|$)",
    re.IGNORECASE)

#: 始める返事を待つ上限。共有に届かない PC では、探し終えるまで時間がかかる
START_LIMIT_SEC = 120.0
#: ふだんの頼みの答えを待つ上限(手元DB の錠を待つ 5 秒より長く)
CALL_LIMIT_SEC = 60.0
#: 同期・取り込み・共有を見る設定の答えを待つ上限
LONG_LIMIT_SEC = 600.0

log = get_logger("follower")

#: 外枠へ知らせを出す口(``bridge.py`` が入れる)
_teller: Optional[Callable[..., None]] = None


#: 外枠が閉じたか(``bridge.py`` が入れる)。閉じたら、exe からはもう何も届かない
_gone: Callable[[], bool] = lambda: False

_lock = threading.Lock()
_next = 0
_waiting: dict[int, dict[str, Any]] = {}
_first = threading.Event()
_problem = ""
#: 持ち主(exe か Python か)が決まったか。決まる前に Python が自分で処理すると、持ち主が2つになる
_settled = threading.Event()
_settled.set()


class ExeFailed(RuntimeError):
    """exe に頼んだ仕事が、思わぬ理由で終わらなかった。"""


def set_gone(func: Callable[[], bool]) -> None:
    global _gone
    _gone = func


def set_teller(func: Optional[Callable[..., None]]) -> None:
    global _teller
    _teller = func
    if func is not None and os.environ.get(ENV) and not python_chosen():
        _settled.clear()                          # ``start_app._initialize`` が決めるまで
    else:
        _settled.set()


def settle() -> None:
    """持ち主が決まった(または、始められずに終わった)。"""
    _settled.set()


def wait_settled() -> None:
    """持ち主が決まるまで待つ(画面の要求。``app/__init__.py``)。"""
    end = time.monotonic() + START_LIMIT_SEC + CALL_LIMIT_SEC
    while not _settled.wait(0.05):
        if _gone() or time.monotonic() >= end:
            raise ExeFailed("起動が終わっていません")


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


def homes(plain: Optional[Path] = None) -> list[str]:
    """手元の ``data`` フォルダの、**ほかのプログラムから見た**場所の候補(先にあるほうを使ってもらう)。

    Store 版の Python は、``%LOCALAPPDATA%`` に書いたものを自分専用の控えへ振り替える。控えに
    まだ無いものは元の場所を読んでいるので、両方を渡す。
    """
    plain = plain or config.app_home()
    base = os.environ.get("LOCALAPPDATA")
    for text in (sys.executable, getattr(sys, "_base_executable", ""), sys.prefix):
        found = _STORE_FAMILY.search(text or "")
        if found and base and plain.is_relative_to(base):
            family = f"{found.group(1)}_{found.group(2)}"
            return [str(Path(base) / "Packages" / family / "LocalCache" / "Local" / plain.relative_to(base)), str(plain)]
    return [str(plain)]


def places() -> dict[str, Any]:
    from .repository import operator_name
    from .terminals import identity

    who = identity()
    return {"homes": homes(), "backups": homes(app_config.local_dir("backup")), "operator": operator_name(), "app_dir": str(app_config.APP_ROOT), "home": str(Path.home()),
            "data_dir": config.default_data_db_dir(), "master_dir": config.default_master_db_dir(),
            "login": who.login_id, "pc": who.pc_name, "version": app_config.version_label(), "facts": facts()}


def facts() -> dict[str, Any]:
    """設定画面・配布設定・管理者パスワードに要る、決まったこと。**既定のパスワードが入るので、記録に出さない。**"""
    from . import admin_password, distribution

    secret, origin = admin_password.default_secret()
    whole = distribution.integrated_path()
    return {"version": app_config.version(), "display_name": app_config.display_name(),
            "problems": [t for t in (app_config.load_error(), app_config.version_problem()) if t],
            "app_root": str(app_config.APP_ROOT), "data_home": str(config.app_home()), "settings_file": str(config.settings_path()),
            "sqlite_file": str(config.sqlite_path()), "backup": str(app_config.local_dir("backup")), "logs": str(app_config.local_dir("logs")),
            "local_root": str(app_config.local_root()), "config_file": str(app_config.CONFIG_PATH), "dist": str(distribution.DIR),
            "dist_where": distribution.integrated_where(distribution.DIR), "dist_whole": str(whole) if whole else "",
            "admin": secret, "admin_given": origin == admin_password.SOURCE_ENV}


def wanted() -> bool:
    """exe に頼めるか(外枠の中で動いていて、大設定で Python の処理に戻していない)。"""
    if not os.environ.get(ENV) or _teller is None:
        return False
    if python_chosen():
        log.info("大設定の「処理の切り替え」により、登録・同期・設定・印刷も Python の処理で動きます")
        return False
    return True


def start() -> bool:
    """exe に受け持ってもらう。受け持ったら True(配布設定・予約・アクセス権限・同期の始まりも exe が受け持つ)。"""
    global _problem
    if not wanted():
        return False
    _first.clear()
    _problem = ""
    _teller("ask", **places())
    end = time.monotonic() + START_LIMIT_SEC
    while not _first.wait(0.05):
        if _gone():
            log.info("起動の途中で外枠が閉じたので、始めずに終わります")
            return True
        if time.monotonic() >= end:
            _problem = "用意の返事が届きません"
            break
    if _problem:
        # 退いてもらってから Python が受け持つ(持ち主を2つにしない)
        _teller("ask", release=True)
        raise ExeFailed(_problem)
    from . import sync_service

    service = RemoteService()
    sync_service.use(service)
    settle()
    log.info("登録・同期・履歴・設定・印刷は exe(Rust)が受け持ちます")
    try:
        service.start()
    except ExeFailed as exc:
        # もう exe が持ち主になっている。ここで Python が始めると、持ち主が2つになる
        log.warning("起動のときの設定と同期を exe が始めたか確かめられません: %s", exc)
    return True


def owner() -> Optional["RemoteService"]:
    """exe が受け持っていれば、その窓口。Python が受け持っていれば None。"""
    from . import sync_service

    service = sync_service.current()
    return service if isinstance(service, RemoteService) else None


def call(what: str, limit: float = CALL_LIMIT_SEC, **given: Any) -> Any:
    """exe に仕事を頼み、答えを待つ。思わぬ理由で終わらなければ ``ExeFailed``。"""
    global _next
    if _teller is None or _gone():
        raise ExeFailed("日報複合ツールの exe につながっていません")
    slot: dict[str, Any] = {"done": threading.Event(), "answer": None}
    with _lock:
        _next += 1
        number = _next
        _waiting[number] = slot
    try:
        _teller("ask", **{"do": what, "call": number, "trace": logging_utils.current_trace(), "given": given})
        end = time.monotonic() + limit
        while not slot["done"].wait(0.2):
            if _gone():
                raise ExeFailed("日報複合ツールが終わるところです")
            if time.monotonic() >= end:
                raise ExeFailed(f"日報複合ツールの exe から答えが届きません({what})")
    except OSError as exc:
        raise ExeFailed(f"日報複合ツールの exe に頼めません: {exc}") from exc
    finally:
        with _lock:
            _waiting.pop(number, None)
    answer = slot["answer"]
    if "error" in answer:
        raise ExeFailed(str(answer["error"]))
    return answer["value"]


def take(data: dict[str, Any]) -> None:
    """exe からの返事を受け取る(``/api/inner/reply`` ``/api/inner/follow``)。待たせない。"""
    global _problem
    if data.get("first"):
        _problem = str(data.get("problem") or "")
        _first.set()
        return
    with _lock:
        slot = _waiting.get(data.get("call"))
    if slot is not None:
        slot["answer"] = data
        slot["done"].set()


class RemoteService:
    """exe の同期の窓口(``sync_service.SyncService`` と同じ使い方)。"""

    def _now(self) -> dict[str, Any]:
        try:
            return call("sync")
        except ExeFailed as exc:
            log.warning("exe から同期の状態を聞けませんでした: %s", exc)
            return {"state": "OFFLINE", "pending": 0, "message": str(exc), "sent_at": "", "received_at": "",
                    "busy": False, "configured": True, "reachable": False, "enabled": False}

    @property
    def configured(self) -> bool:
        return bool(self._now()["configured"])

    @property
    def enabled(self) -> bool:
        return bool(self._now()["enabled"])

    @property
    def reachable(self) -> bool:
        return bool(self._now()["reachable"])

    def status(self) -> Any:
        from .sync.autosync import SyncState, SyncStatus

        now = self._now()
        return SyncStatus(state=SyncState[now["state"]], pending=now["pending"], last_sent_at=now["sent_at"],
                          last_received_at=now["received_at"], message=now["message"])

    def is_busy(self) -> bool:
        try:
            return bool(call("busy"))
        except ExeFailed:
            return False

    def busy_labels(self) -> list[str]:
        from .sync_service import BUSY_LABEL

        return [BUSY_LABEL] if self.is_busy() else []

    def start(self) -> None:
        call("start", LONG_LIMIT_SEC)

    def stop(self) -> None:
        """止めるのは exe(終わるときに自分で止める)。"""

    def screen(self, what: str, body: Any) -> tuple[int, dict[str, Any]]:
        """画面からの頼み(``/api/`` の後ろの道)。状態の番号と本文。"""
        done = call(what, CALL_LIMIT_SEC if what in ("rest", "comment", "delete") else LONG_LIMIT_SEC, body=body)
        return done["status"], done["body"]

    def send_before_exit(self, timeout: float) -> int:
        try:
            return int(call("before_exit", timeout + CALL_LIMIT_SEC, wait=timeout))
        except ExeFailed as exc:
            # 外枠が先に閉じたときは、exe が自分で送ってから閉じている
            log.info("終わる前の送信は exe に任せました: %s", exc)
            return 0
