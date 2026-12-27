"""決めたフォルダの外へ書かせない番人

正解データは日報の Python をそのまま動かして作ります。日報には、共有のマスタに表を作る・
速報を書く・共有へ送る、といった書き込みがあります。置き場所を一時フォルダへ向けるだけでは、
向け忘れたときに本物へ書いてしまうので、**書こうとした時点で止めます**(Python の監査フック)。

止めるもの: 許したフォルダの外への書き込み・作成・削除・改名、外のプログラムの起動、通信。
sqlite3 は読むだけのつもりでも -journal などを作るので、許したフォルダの外のものは開かせません。
"""
from __future__ import annotations

import os
import sys
from pathlib import Path
from urllib.parse import unquote, urlsplit


class Refused(RuntimeError):
    """許していない書き込み。"""


_allowed: list[str] = []
_installed = False
#: 止めた記録。日報側が例外を飲み込んでも、最後に気づけるように残す
refused: list[str] = []

_WRITE = os.O_WRONLY | os.O_RDWR | os.O_CREAT | os.O_TRUNC | os.O_APPEND
#: 出来事 → ((道の引数の番号, 起点のフォルダの引数の番号), …)。起点が無いものは None
_PATH_EVENTS = {
    "os.mkdir": ((0, 2),), "os.remove": ((0, 1),), "os.rmdir": ((0, 1),), "os.truncate": ((0, None),),
    "os.rename": ((0, 2), (1, 3)), "os.link": ((1, 3),), "os.symlink": ((1, 2),), "os.chmod": ((0, 2),),
    "os.chown": ((0, 3),), "os.utime": ((0, 3),),
}
_NEVER = {"subprocess.Popen", "os.system", "os.startfile", "os.exec", "os.posix_spawn",
          "socket.connect", "socket.bind"}


def _norm(path) -> str:
    return os.path.normcase(os.path.realpath(os.fsdecode(path)))


def _inside(path) -> bool:
    here = _norm(path)
    return any(here == root or here.startswith(root + os.sep) for root in _allowed)


def _from_folder(path, folder_fd) -> str:
    """開いてあるフォルダを起点にした道(`shutil.rmtree` が使う)を、ふつうの道にする。"""
    text = os.fsdecode(path)
    if os.path.isabs(text) or not isinstance(folder_fd, int) or folder_fd < 0:
        return text
    return os.path.join(os.path.realpath(f"/proc/self/fd/{folder_fd}"), text)


def _refuse(what: str) -> None:
    refused.append(what)
    raise Refused(f"許していない書き込みを止めました: {what}")


def _sqlite_path(text: str) -> str:
    if not text.startswith("file:"):
        return text
    path = unquote(urlsplit(text).path)
    if os.name == "nt" and len(path) > 2 and path[0] == "/" and path[2] == ":":
        path = path[1:]
    return path


def _hook(event: str, args) -> None:
    if not _allowed:
        return
    if event == "open":
        path, _mode, flags = args
        if isinstance(path, int) or path is None or not (flags or 0) & _WRITE:
            return
        if os.fsdecode(path) in (os.devnull, "/dev/null") or _inside(path):
            return
        _refuse(f"open {os.fsdecode(path)}")
    elif event == "sqlite3.connect":
        path = _sqlite_path(os.fsdecode(args[0]))
        if path and path != ":memory:" and not _inside(path):
            _refuse(f"sqlite3 {path}")
    elif event in _PATH_EVENTS:
        for index, folder in _PATH_EVENTS[event]:
            if isinstance(args[index], int):
                continue
            path = _from_folder(args[index], args[folder] if folder is not None else None)
            if not _inside(path):
                _refuse(f"{event} {path}")
    elif event in _NEVER:
        _refuse(event)


def protect(*folders) -> None:
    """ここから先、`folders` の中にしか書けなくする。**外せません**(プロセスが終わるまで)。"""
    global _installed
    _allowed[:] = [_norm(Path(folder)) for folder in folders]
    if not _installed:
        sys.addaudithook(_hook)
        _installed = True


def check() -> None:
    """途中で止めたものがあれば、ここで落とす(日報側が飲み込んでいても)。"""
    if refused:
        raise Refused("許していない書き込みがありました: " + " / ".join(refused))
