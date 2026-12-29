"""日報複合ツール固有の値(`config/app.json`)と、置き場所の決め方

置き場所は**外枠(Rust)の `src-tauri/src/places.rs` と同じ決め方**にする ── ずれると、
外枠が案内するログの場所と、ここが書いている場所が食い違う。

    手元の領域  %LOCALAPPDATA%\\AllTools\\   (`ALLTOOLS_LOCAL_DIR` で変えられる)
      ├ data\\     利用者の設定(`user_settings.json`)・タブ表示権限の手元の写し
      ├ logs\\     入口のログ・外枠の記録(`desktop_shell.log`)
      ├ pycache\\  Python の .py の写し(`sys.pycache_prefix`。一式のフォルダに `__pycache__` を書かない)
      └ runtime\\  錠(Windows 以外)・ブラウザ版の印

**一式のフォルダ(`APP_ROOT`)には、動いているあいだ何も書かない。** 共有サーバーのフォルダは
更新のたびに丸ごと上書きされ(業務ツール統合ランチャー 1.8.9)、何台もの PC が同じフォルダから動く。
例外は管理者が大設定で書き出す `配布設定\\`(配るための物。`distribution.py`)だけ。

Store 版の Python では `%LOCALAPPDATA%` への書き込みが Python 専用の場所へ
振り替えられる。ここ(Python)が書くものは Python からはいつも同じ場所に見える。
"""
from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path
from typing import Any, Optional

APP_ROOT = Path(__file__).resolve().parent.parent
CONFIG_PATH = Path(os.environ.get("ALLTOOLS_APP_CONFIG", str(APP_ROOT / "config" / "app.json")))

_DEFAULTS: dict[str, Any] = {
    "app_id": "nlm.all-tools",
    "display_name": "日報複合ツール",
    "version": "0.0.0",
    "local_dir_name": "AllTools",
    "server": {"host": "127.0.0.1", "port": 8700, "port_retry": 9},
    "monitoring": {"health_poll_seconds": 15, "status_poll_ms": 2000},
}

#: デスクトップ版の窓が読む宛先の名前。外枠がツールへ渡すときに、Host を
#: 単体のデスクトップ版と同じこの名前に揃える(`src-tauri/src/relay.rs`)
BRIDGE_HOSTS = ("app.localhost", "localhost")

LOCAL_SUBDIRS = ("data", "logs", "pycache", "runtime", "work")

_cache: Optional[dict[str, Any]] = None
_error = ""


def load() -> dict[str, Any]:
    """`config/app.json` を読む。読めなければ既定値(理由は `load_error()`)。"""
    global _cache, _error
    if _cache is None:
        data = json.loads(json.dumps(_DEFAULTS))
        try:
            raw = json.loads(CONFIG_PATH.read_text(encoding="utf-8-sig"))
            for key, value in raw.items():
                if isinstance(value, dict) and isinstance(data.get(key), dict):
                    data[key].update(value)
                else:
                    data[key] = value
        except (OSError, ValueError) as exc:
            _error = f"{CONFIG_PATH} を読めません: {exc}"
        _cache = data
    return _cache


def reset() -> None:
    """読み直す(試験用)。"""
    global _cache, _error
    _cache = None
    _error = ""


def load_error() -> str:
    load()
    return _error


def app_id() -> str:
    return str(load()["app_id"])


def display_name() -> str:
    return str(load()["display_name"])


def version() -> str:
    return str(load()["version"])


def host() -> str:
    return str(load()["server"]["host"])


def port_candidates() -> list[int]:
    server = load()["server"]
    base = int(server.get("port", 8700))
    retry = max(0, int(server.get("port_retry", 0)))
    return [base + i for i in range(retry + 1)]


def health_poll_ms() -> int:
    return int(load()["monitoring"].get("health_poll_seconds", 15)) * 1000


def status_poll_ms() -> int:
    return int(load()["monitoring"].get("status_poll_ms", 2000))


# ------------------------------------------------------------------
# 手元の領域
# ------------------------------------------------------------------
def local_root() -> Path:
    """この端末・この利用者の作業領域(`places.rs` の `local_root` と同じ決め方)。"""
    custom = os.environ.get("ALLTOOLS_LOCAL_DIR", "").strip()
    if custom:
        return Path(custom)
    name = str(load().get("local_dir_name") or "AllTools")
    for env in ("LOCALAPPDATA", "XDG_DATA_HOME"):
        base = os.environ.get(env, "").strip()
        if base:
            return Path(base) / name
    return Path.home() / ".local" / "share" / name


def local_dir(name: str) -> Path:
    path = local_root() / name
    path.mkdir(parents=True, exist_ok=True)
    return path


def bytecode_to_local() -> None:
    """Python の .py の写し(`__pycache__`)を、一式のフォルダではなく手元の領域の `pycache` に書く。

    既定では読み込んだ .py の隣に `__pycache__` を作る。一式を共有サーバーに置くと、
    **起動した PC の数だけ共有のフォルダへ書きに行き**、更新の上書きとぶつかる(書きかけの .pyc を
    掴んで上書きが止まる・別の版の写しが残る)。起動の入口(`start_app.py`・`bridge.py`)が、
    このモジュールを写しを作らずに読んでから呼ぶ。子のプロセス(各ツール)にも環境変数で渡す。
    向け先が決まっている(`PYTHONPYCACHEPREFIX`)ならそちらに従う。作れなければ何もしない
    (起動は止めない。入口が写しを書かないまま動く)。
    """
    if not sys.pycache_prefix:
        fresh = _cache is None
        try:
            sys.pycache_prefix = str(local_dir("pycache"))
        except OSError:
            return
        finally:
            if fresh:
                reset()                           # 読んだ app.json は覚えない(いつもどおり使うときに読む)
    os.environ.setdefault("PYTHONPYCACHEPREFIX", sys.pycache_prefix)


def ensure_local_dirs() -> Path:
    root = local_root()
    for name in LOCAL_SUBDIRS:
        (root / name).mkdir(parents=True, exist_ok=True)
    return root


def confirmed_missing(path: Any) -> bool:
    """`path` が**無いと確かめられた**か。

    `FileNotFoundError` だけでは「無い」と決めない(Windows は共有フォルダ・サーバに届かないときも
    同じ例外になる)。いちばん近い**在る親フォルダを一覧でき**、次の名前がその中に無いときだけ True。
    親に届かない・一覧できない・名前が一覧にある(読めないだけ)なら False(= 読めない)。
    """
    child = os.path.abspath(os.fspath(path))
    parent = os.path.dirname(child)
    while True:
        try:
            names = os.listdir(parent)
        except FileNotFoundError:
            up = os.path.dirname(parent)
            if up == parent:
                return False
            child, parent = parent, up
            continue
        except OSError:
            return False
        want = os.path.normcase(os.path.basename(child))
        return all(os.path.normcase(name) != want for name in names)


def is_desktop() -> bool:
    """日報複合ツールの窓(外枠)から起こされたか。"""
    return os.environ.get("ALLTOOLS_SHELL", "") == "1"


def origin_of(scheme: str) -> str:
    """デスクトップ版で、そのツールの画面の宛先(`catalog.rs` の `origin` と同じ)。"""
    if sys.platform == "win32":
        return f"http://{scheme}.localhost"
    return f"{scheme}://localhost"


def describe() -> str:
    """診断用(start.bat --check)。"""
    lines = [
        f"アプリ      : {display_name()} {version()} ({app_id()})",
        f"アプリの場所: {APP_ROOT}",
        f"手元の領域  : {local_root()}",
        f"Python      : {sys.version.split()[0]} ({sys.executable})",
    ]
    if load_error():
        lines.append(f"設定        : {load_error()}(既定値で動きます)")
    return "\n".join(lines)


def screen_memory():
    """画面が覚えておく値(最後に開いていたタブ)の置き場。ブラウザには置かない(`ui_memory.py`)。"""
    from . import ui_memory

    return ui_memory.Memory(lambda: local_dir("data"), ("alltools.lastTab",))


def lost_screen_values(urls: str) -> bool:
    """ブラウザ版の宛先が変わって、前に選んだ見た目と書きかけを引き取れなかった端末か(知らせるのは1回だけ)。

    1.5.139 を通った端末は `ui_memory.json` に移してある。通らずに exe のブラウザ版(ポートが毎回変わる。
    `urls` = 外枠が渡す宛先)へ替えた端末は、元の宛先に残ったまま読めない。前から使っていたかは入口の
    記録の始まりで見る。窓(デスクトップ版)は宛先が変わらないので、開いたときに引き取れる。
    """
    if not urls or screen_memory().path().exists():
        return False
    limit = time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(time.time() - 300))
    for path in (local_root() / "logs").glob("portal_*.log"):
        try:
            with open(path, encoding="utf-8", errors="replace") as fh:
                first = fh.readline(19)
        except OSError:
            continue
        if first[:2] == "20" and first < limit:
            return True
    return False
