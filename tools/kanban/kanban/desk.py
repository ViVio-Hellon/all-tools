"""手元DB・共有DB の看板を exe(Rust)が受け持っているときの、Python の側の窓口

受け渡し(``start_app._prepare_data``): Python が手元DB を閉じる → exe に ``open`` を頼む →
開けたら、そのあと手元DB と共有DB の看板(状態・コメント・看板履歴・状態管理の名乗り)に書くのは exe だけ。
開けなければ ``release`` で取り消し、Python が開き直して、これまでどおり自分で受け持つ。
**受け渡したあとは、Python は代わりをしない**(持ち主が2つになるため)。頼めなければ、断る。
"""
from __future__ import annotations

import threading
from typing import Any, Callable, Optional

from . import app_config, applog, follower
from .db.store import Store, Unsent
from .db.sync import ExportResult, ImportResult, LineImportResult
from .domain.models import KanbanItem

log = applog.get_logger("desk")

#: 手元DB を開く返事を待つ上限。過ぎたら Python が受け持つ
OPEN_LIMIT_SEC = 60.0


class Desk:
    """exe に頼む口。``scene`` は、いまの担当ラインと、倉庫参照で現場を併用するか。"""

    def __init__(self, scene: Callable[[], tuple[str, bool]]) -> None:
        self._scene = scene

    def order(self, what: str, **given: Any) -> Any:
        line, view_site = self._scene()
        return follower.order(what, **{"line": line, "view_site": bool(view_site), **given})

    def screen(self, route: str, args: dict, body: Any) -> tuple[int, dict]:
        """画面の要求(``app/routes/board.py``)の、答えの番号と中身。"""
        done = self.order("board", route=route, args=args, body=body)
        return done["status"], done["body"]

    def settings(self, route: str, args: dict, body: Any, at: str) -> tuple[int, dict, dict]:
        """設定画面の要求(``app/routes/settings.py``)の、答えの番号・中身と、いまの担当ライン・併用。"""
        done = self.order("settings", route=route, args=args, body=body, at=at)
        return done["status"], done["body"], done["scene"]

    def panel(self, do: str, path: str, **given: Any) -> Any:
        """起動したときに、アクセス権限の表を用意する。``path`` は、そのファイル。"""
        from . import access_control

        me = access_control.current_identity()
        return self.order("panel", do=do, path=path, login=me.login_id, pc=me.pc_name, **given)

    def imported(self, what: str, **given: Any) -> ImportResult:
        return _import_result(self.order(what, **given))


def facts(conf: Any) -> dict:
    """設定画面の答えに要る、この PC の事情(置き場所・版・名前・既定の値)。``conf`` は ``app.config``。"""
    import os
    import socket

    from . import access_control, config, distribution

    me, whole = access_control.current_identity(), distribution.integrated_path()
    return {
        "config": str(conf.get("CONFIG_PATH") or ""), "settings": str(config.settings_path()),
        "legacy": str(config.legacy_app_settings_path()), "builtin": config.Config().to_dict(),
        "shared": config.Config().resolved_shared_db_path(),
        "admin_env": os.environ.get(config.ADMIN_PASSWORD_ENV, ""), "admin_hash": config.DEFAULT_ADMIN_PASSWORD_HASH,
        "dist": str(distribution.directory()), "dist_whole": str(whole) if whole else None,
        "local": str(app_config.local_root()), "login": me.login_id, "pc": me.pc_name, "host": socket.gethostname(),
        "started_at": conf.get("STARTED_AT", 0),
        "app": {
            "app_id": app_config.app_id(), "version": app_config.version(), "version_label": app_config.version_label(),
            "version_problem": app_config.version_problem(), "path": str(app_config.CONFIG_PATH),
            "error": app_config.load_error(), "level": app_config.monitor_level(),
            "ports": {mode: app_config.port(mode) for mode in config.ALL_MODES},
        },
    }


def _import_result(got: dict) -> ImportResult:
    lines = [LineImportResult(**row) for row in got["lines"]]
    return ImportResult(**{**{k: got[k] for k in ("status_rows", "started_at", "finished_at", "access_mode")}, "lines": lines})


class RemoteStore:
    """``kanban.db.store.Store`` のうち、画面(設定・帳票・管理者以外停止)が使うものだけ。"""

    same_source = Store.same_source
    source_key = staticmethod(Store.source_key)
    get_device_mode = Store.get_device_mode
    set_device_mode = Store.set_device_mode
    get_view_site = Store.get_view_site
    set_view_site = Store.set_view_site
    view_site_by_admin = Store.view_site_by_admin

    def __init__(self, desk: Desk, path: str, host_name: str) -> None:
        self.desk, self.path, self.host_name = desk, path, host_name
        self.sync_lock = _Writing(desk)

    def _ask(self, name: str, *args: Any) -> Any:
        return self.desk.order("store", name=name, args=list(args))

    def get_meta(self, key: str, default: str = "") -> str:
        return self._ask("get_meta", key) or default

    def set_meta(self, key: str, value: str) -> None:
        self._ask("set_meta", key, value)

    def items(self, line: str) -> list[KanbanItem]:
        return [KanbanItem(**row) for row in self._ask("items", line)]

    def imported_lines(self) -> list[str]:
        return self._ask("imported_lines")

    def pending_count(self) -> int:
        return self._ask("pending_count")

    def pending_details(self) -> list[dict]:
        return self._ask("pending_details")

    def sync_failures(self) -> list[dict]:
        return self._ask("sync_failures")

    def discard_failed(self) -> list[dict]:
        return self._ask("discard_failed")

    def retry_failed(self) -> int:
        return self._ask("retry_failed")

    def unsent(self) -> Unsent:
        return Unsent(**self._ask("unsent"))

    def has_unsent(self, line: str, mgmt_no: str) -> bool:
        return self._ask("has_unsent", line, mgmt_no)

    def close_comments(self, line: str, mgmt_no: str) -> None:
        self._ask("close_comments", line, mgmt_no)

    def close(self) -> None:
        """閉じるのは exe(終わるときに、残りを送ってから自分で閉じる)。"""


class _Writing:
    """``Store.sync_lock`` の代わり。共有DB とやり取りしている最中かを、exe に聞くだけ。"""

    def __init__(self, desk: Desk) -> None:
        self.desk = desk

    def acquire(self, blocking: bool = True) -> bool:
        return not self.desk.order("writing")

    def release(self) -> None:
        pass


class Handle:
    """手元DB の窓口。受け渡すまでは Python の ``Store``、渡したあとは exe。"""

    def __init__(self, store: Store, open_again: Callable[[], Store]) -> None:
        self._inner: Any = store
        self._open_again = open_again
        #: 受け渡したあとの、exe に頼む口
        self.desk: Optional[Desk] = None

    def __getattr__(self, name: str) -> Any:
        inner = self.__dict__.get("_inner")
        if inner is None:
            raise follower.ExeFailed("手元のデータベースを用意しているところです")
        return getattr(inner, name)

    def give(self, desk: Desk, **given: Any) -> bool:
        """exe に渡す。渡せなければ開き直して、Python が受け持つ。"""
        store, self._inner = self._inner, None
        path, host = store.path, store.host_name
        try:
            store.close()
            desk.order("open", limit=OPEN_LIMIT_SEC, places=follower.homes(path), host=host, pc=_pc_name(),
                       cache=str(app_config.local_dir("cache")), **given)
        except follower.ExeFailed as exc:
            log.warning("exe が手元のデータベースを開けないので、Python が受け持ちます: %s", exc)
            follower.release()
            self._inner = self._open_again()
            return False
        self.desk, self._inner = desk, RemoteStore(desk, path, host)
        log.info("看板の操作・取り込み・書き戻し・状態管理は exe(Rust)が受け持ちます")
        return True


def _pc_name() -> str:
    from . import presence

    return presence.host_name()


class _Task:
    """``Importer`` / ``Exporter`` の代わり。回すのは exe。"""

    kind = ""

    def __init__(self, desk: Desk, gateway: Any) -> None:
        self.desk, self.gateway = desk, gateway

    @property
    def last_result(self) -> Any:
        try:
            got = self.desk.order("last")[self.kind]
        except follower.ExeFailed:
            return None
        return self._result(got) if got else None


class RemoteImporter(_Task):
    kind = "import"
    _result = staticmethod(_import_result)

    def run_once(self) -> ImportResult:
        return self.desk.imported("refresh")

    def stop(self, timeout: float = 0) -> None:
        pass


class RemoteExporter(_Task):
    kind = "export"
    _result = staticmethod(lambda got: ExportResult(**got))

    def __init__(self, desk: Desk, gateway: Any, history: Any) -> None:
        super().__init__(desk, gateway)
        self.history_gateway = history

    def request_now(self) -> None:
        self.desk.order("changed")

    def stop(self, final_export: bool = True, timeout: float = 0) -> None:
        # 外枠が先に閉じたときは、exe が自分で送って閉じている
        if not follower.gone():
            self.desk.order("close")
