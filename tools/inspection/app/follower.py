"""点検表の業務(探す・一覧・設定・配布設定・プレビュー・印刷)を日報複合ツールの exe(Rust)が
受け持つときの、Python の側。

    exe  … 設定ファイル(`user_settings.json`)・一覧・控え・Excel と Word の**ただ1つの持ち主**。
           画面の要求にも exe が答える(`src-tauri/biz/src/inspection/`)
    ここ … 画面の部品・ログ・「終わってよいか」の答えのために、変わるたびに exe から写しを受け取る。
           探さない・設定を書かない・Excel を起こさない

始まり方: 起動の途中で `start()` が exe に「お願いします」(知らせ `ask`)と置き場所を渡し、exe が
配布設定 → 控え → 検索の順に始めて、最初の写し(`first`)を渡すまで待つ。
終わり方: 記録を書けるうちに、exe に印刷を止めて Excel を閉じてもらう(`close()`)。

Python の処理に戻す: 日報複合ツールの大設定「処理の切り替え」(`python_tools`)。次に開いたときから、
この入れ物は作られず、これまでどおり Python が全部を受け持つ。ブラウザ版の単体(`Start.vbs`)もそうなる。
"""
from __future__ import annotations

import hmac
import json
import logging
import os
import platform
import shutil
import threading
import time
from pathlib import Path
from typing import Any, Callable, Dict, Optional

from flask import Blueprint, current_app, jsonify, request

from app.errors import ApiError
from app.services.inspection_service import inventory_from_cache
from core import app_config, event_log, logging_utils
from core.logging_utils import get_logger

ENV = "INSPECTION_RUST"                     # exe が渡す、1回の起動ごとの合言葉(exe から来た写しか確かめる)
HEADER = "X-Alltools-Inner"
STEP_HEADER = "X-Alltools-Step"
KEY_PYTHON_TOOLS = "python_tools"
START_LIMIT_SEC = 120
CLOSE_LIMIT_SEC = 130                       # exe が印刷(60秒まで)と Excel(50秒まで)を待つ分より長く

log = get_logger("app.follower")
bp = Blueprint("follower", __name__)

#: 外枠へ知らせを出す口(`bridge.py` が入れる)
_teller: Optional[Callable[..., None]] = None
#: 外枠が閉じたか(`bridge.py` が入れる)。閉じたら、exe からはもう何も届かない
_gone: Callable[[], bool] = lambda: False


def set_teller(func: Optional[Callable[..., None]]) -> None:
    global _teller
    _teller = func


def set_gone(func: Callable[[], bool]) -> None:
    global _gone
    _gone = func


def python_chosen() -> bool:
    """大設定で、点検表を Python の処理に戻してあるか。読めなければ、戻していないものとする。"""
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
    return isinstance(chosen, list) and "inspection" in chosen


def wanted() -> bool:
    """exe に受け持ってもらうか。"""
    if not os.environ.get(ENV) or _teller is None:
        return False
    if python_chosen():
        log.info("大設定の「処理の切り替え」により、探す・一覧・設定・プレビュー・印刷も Python の処理で動きます")
        return False
    return _shown_dir("data") is not None


def _shown_dir(name: str) -> Optional[Path]:
    """手元の領域の、**ほかのプログラムから見た**場所。exe に渡せないなら None。

    Store 版の Python は書いたものを自分専用の控えへ振り替える(`app_config`)。前から元の場所に
    在った設定は、控えに写してから渡す(exe が「設定が無い」と取り違えて、作り直さないように)。
    """
    mine = app_config.local_dir(name)
    shown = app_config.visible_local_root() / name
    if shown == mine:
        return mine
    try:
        mine.mkdir(parents=True, exist_ok=True)
        if name == "data":
            source = mine / "user_settings.json"
            if source.is_file() and not (shown / source.name).is_file():
                copied = source.with_name(source.name + ".copy")
                shutil.copyfile(source, copied)
                os.replace(copied, source)
                if not (shown / source.name).is_file():
                    log.warning("設定ファイルの場所を exe に渡せないので、Python の処理で動きます: %s", shown)
                    return None
        return shown
    except OSError as exc:
        log.warning("手元の領域を exe に渡せないので、Python の処理で動きます: %s", exc)
        return None


class FollowRepository:
    """設定ファイルを**読みも書きもしない**置き場。書こうとしたら断る(持ち主は exe)。"""

    def load(self) -> Dict[str, Any]:
        return {}

    def save(self, _data: Dict[str, Any]) -> None:
        raise ApiError(503, "NOT_OWNER", "設定は日報複合ツールの exe が受け持っています。画面を開き直してください。")


def _not_owner(*_args: Any, **_kwargs: Any) -> Any:
    raise ApiError(503, "NOT_OWNER", "この操作は日報複合ツールの exe が受け持っています。画面を開き直してください。")


class FollowPreview:
    """プレビューは exe が作る。ここに届いた要求(道の字を変えたものなど)は断る。"""

    get_preview = get_image = get_pdf = staticmethod(_not_owner)


class FollowExcel:
    """exe が使っている Excel・Word の写し(`ExcelService` のうち、見る側だけ)。"""

    backend_name = ""
    activity: Optional[str] = None
    tracked: list = []

    warm_up = staticmethod(_not_owner)

    def shutdown(self, _reason: str) -> None:
        """閉じるのは exe(`Follower.close`)。"""

    def entries(self) -> list:
        return self.tracked


class FollowPrinting:
    """exe の印刷の進みの写し(`PrintService` のうち、見る側だけ)。"""

    def __init__(self) -> None:
        self.now: Dict[str, Any] = {"state": "idle", "active": False}
        self.busy = False

    start = cancel = staticmethod(_not_owner)

    def status(self) -> Dict[str, Any]:
        return self.now

    def is_busy(self) -> bool:
        return self.busy

    def busy_labels(self) -> list:
        return ["印刷"] if self.busy else []


class FollowInspection:
    """exe が渡した一覧の写し。`InspectionService` のうち、見る側だけ。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._inventory: Any = None
        self._status: Dict[str, Any] = {"state": "idle", "scanned": 0, "current": "", "message": "",
                                        "has_inventory": False, "scanned_at": None, "from_cache": False}
        self._done = threading.Event()

    def take_inventory(self, data: Optional[Dict[str, Any]]) -> None:
        inventory = inventory_from_cache(data) if data else None
        with self._lock:
            self._inventory = inventory

    def take_status(self, status: Dict[str, Any]) -> None:
        with self._lock:
            self._status = dict(status)
        if status.get("state") in ("done", "error"):
            self._done.set()
        else:
            self._done.clear()

    def wait(self, timeout: float) -> bool:
        return self._done.wait(timeout)

    def inventory(self) -> Any:
        with self._lock:
            return self._inventory

    def status(self) -> Dict[str, Any]:
        with self._lock:
            return dict(self._status)

    def get_item(self, item_id: str) -> Any:
        inventory = self.inventory()
        return inventory.find(item_id) if inventory else None


class Follower:
    def __init__(self, business: Any) -> None:
        self.business = business
        self._first = threading.Event()
        self._closed = threading.Event()
        self._problem = ""
        self._logs: Any = None

    # ---- 始める -----------------------------------------------------
    def places(self) -> Dict[str, Any]:
        from app.services import distribution
        from app.services.excel_service import WORKER_VBS
        from app.services.settings_service import CONFIG_PATH

        biz = self.business
        folder = biz.distribution.dir
        whole = distribution.integrated_path(folder)
        backup, cache, runtime = (_shown_dir(n) or app_config.local_dir(n) for n in ("backup", "cache", "runtime"))
        return {
            "data_dir": str(_shown_dir("data")), "backup_dir": str(backup), "config": str(CONFIG_PATH),
            "cache_dir": str(cache), "runtime_dir": str(runtime), "worker": str(WORKER_VBS),
            "forced_root": biz.settings.forced_root_folder, "demo": biz.demo, "admin_default": biz.admin.default,
            "distribution": {
                "dir": str(folder), "integrated": str(whole) if whole else "",
                "where": distribution.integrated_where(folder), "app_id": app_config.app_id(),
                "display_name": app_config.display_name(), "version": app_config.version(),
                "node": platform.node(), "pid": os.getpid()},
        }

    def start(self) -> bool:
        """exe に始めてもらい、設定と(在れば)前回の一覧が届くまで待つ。

        待つあいだに外枠が閉じたら False(起動の途中で「終了」を押したとき。待ち続けると、
        日報複合ツールがいつまでも終わらない)。
        """
        log.info("探す・一覧・設定・プレビュー・印刷は exe(Rust)が受け持ちます")
        assert _teller is not None
        _teller("ask", **self.places())
        end = time.monotonic() + START_LIMIT_SEC
        while not self._first.wait(0.1):
            if _gone():
                log.info("起動の途中で外枠が閉じたので、始めずに終わります")
                return False
            if time.monotonic() >= end:
                raise RuntimeError("日報複合ツールの exe から設定が届きません")
        if self._problem:
            raise RuntimeError(self._problem)
        return True

    def close(self, gone: Callable[[], bool]) -> None:
        """終わる前に、exe に印刷を止めて Excel を閉じてもらい、済むまで待つ。

        exe が先に終わろうとしている(`gone`。標準入力が閉じた)なら、もう済んでいる。
        """
        if _teller is None or not self._first.is_set():
            return
        try:
            _teller("ask", closing=True)
        except OSError:
            return
        end = time.monotonic() + CLOSE_LIMIT_SEC
        while not self._closed.wait(0.1):
            if gone():
                return
            if time.monotonic() >= end:
                log.warning("Excel を閉じ終えた知らせが届かないため、待たずに終わります")
                return

    # ---- 写しを受け取る ----------------------------------------------
    def take(self, data: Dict[str, Any]) -> None:
        biz = self.business
        if "settings" in data:
            given = data["settings"]
            biz.settings.take_copy(dict(given["values"]), str(given["load_error"]))
            logs = [given["values"].get(k) for k in (logging_utils.KEY_DIR, logging_utils.KEY_KEEP_DAYS)]
            if self._logs is None or logs != self._logs:
                self._logs = logs
                biz.apply_log_settings()
        if "inventory" in data:
            biz.inspection.take_inventory(data["inventory"])
        if "status" in data:
            biz.inspection.take_status(data["status"])
        if "office" in data:
            now = data["office"]
            biz.excel.backend_name, biz.excel.activity = now["backend"], now["activity"]
            biz.excel.tracked = now["tracked"]
            biz.printing.now, biz.printing.busy = now["printing"], now["busy"]
        if data.get("closed"):
            self._closed.set()
        if data.get("first"):
            self._problem = str(data.get("problem") or "")
            self._first.set()


def _from_exe() -> bool:
    secret = os.environ.get(ENV, "")
    given = request.headers.get(HEADER, "")
    return bool(secret) and hmac.compare_digest(given.encode("utf-8"), secret.encode("utf-8"))


def step() -> str:
    """ログの設定の保存を exe と分けて行うときの、いまの段(`check` / `saved`)。exe からでなければ空。"""
    return request.headers.get(STEP_HEADER, "") if _from_exe() else ""


@bp.before_request
def _only_exe():                                  # noqa: ANN202 - Flaskのフック
    if not _from_exe():
        raise ApiError(404, "not_found", "ページが見つかりません")


@bp.post("/api/inner/follow")
def follow():
    current_app.extensions["inspection"].follower.take(request.get_json())
    return jsonify({"ok": True})


@bp.post("/api/inner/record")
def record():
    """exe の記録を書く。ログのファイルに書くのはこのプロセスだけ(2つで書くと行が欠けうる)。"""
    data = request.get_json()
    if "event" in data:
        fields = dict(data["fields"])
        event_log.record(data["event"], data["result"], ref=data["ref"] or event_log.new_ref(),
                         screen=data["screen"], **fields)
    else:
        get_logger(data["log"]).log(getattr(logging, data["level"]), "%s", data["text"])
    return jsonify({"ok": True})
