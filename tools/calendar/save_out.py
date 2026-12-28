"""画面で作った表・文を、選んだフォルダーへ直接書く(ブラウザのダウンロードの代わり)

**看板とカレンダーで同じ中身**(`tests/test_save_out.py` が見張る)。直すときは tools/kanban/ を直して写す。

  POST /api/save-out          {name, text, folder}  書く。folder が空なら既定の場所
  POST /api/save-out/folders  {path}                フォルダーの名前だけを返す(ファイル名・中身は返さない)
  POST /api/save-out/open     {path}                **この起動で書いた**フォルダーをエクスプローラーで開く

約束:
  * 同じ名前のファイルがあれば上書きせず、番号を付ける(`名前 (2).csv`)
  * 書けるのは .csv と .txt だけ
  * 届かない共有フォルダーで画面を待たせ続けない(時間で見切り、理由を返して選び直してもらう)

標準ライブラリだけで書く(Flask はツールが既に使っているもの)。
"""
from __future__ import annotations

import os
import re
import string
import threading
from pathlib import Path
from typing import Any, Callable, Optional

REACH_SEC = 8.0
WRITE_SEC = 60.0
MAX_TEXT = 50_000_000
MAX_DIRS = 500
SUFFIXES = (".csv", ".txt")

_RESERVED = re.compile(r"^(con|prn|aux|nul|com\d|lpt\d)(\.|$)", re.I)


class Refused(Exception):
    def __init__(self, code: str, message: str, status: int = 400) -> None:
        super().__init__(message)
        self.code, self.message, self.status = code, message, status


def _within(seconds: float, work: Callable[[], Any]) -> Any:
    """`work` を別の糸で動かし、時間で見切る(切れた共有フォルダーは返事に何十秒もかかる)。"""
    box: dict[str, Any] = {}

    def run() -> None:
        try:
            box["value"] = work()
        except BaseException as exc:  # noqa: BLE001 - 呼んだ側で投げ直す
            box["error"] = exc

    thread = threading.Thread(target=run, daemon=True, name="save-out")
    thread.start()
    thread.join(seconds)
    if thread.is_alive():
        raise TimeoutError
    if "error" in box:
        raise box["error"]
    return box.get("value")


def clean_name(name: object) -> str:
    text = re.sub(r'[\\/:*?"<>|\x00-\x1f]', "_", str(name or "")).strip().rstrip(". ")
    if not text or len(text) > 150 or _RESERVED.match(text) or not text.lower().endswith(SUFFIXES):
        raise Refused("bad_name", "この名前のファイルは書けません")
    return text


def write_new(folder: Path, name: str, content: bytes) -> Path:
    """`folder` に**新しいファイルとして**書く。同じ名前があれば番号を付ける。"""
    stem, dot, ext = name.rpartition(".")
    for number in range(1, 1000):
        target = folder / (name if number == 1 else f"{stem} ({number}){dot}{ext}")
        try:
            handle = open(target, "xb")
        except FileExistsError:
            continue
        try:
            with handle:
                handle.write(content)
        except OSError:
            try:
                target.unlink()          # 途中までのファイルを残さない
            except OSError:
                pass
            raise
        return target
    raise Refused("too_many", "同じ名前のファイルが多すぎます。別のフォルダーを選んでください", 409)


def reason(folder: Path, exc: BaseException) -> str:
    """書けなかったわけを、使う人の言葉で。"""
    if isinstance(exc, TimeoutError):
        return f"フォルダーから返事がありません(共有フォルダーに届いていないようです): {folder}"
    if isinstance(exc, PermissionError):
        return f"このフォルダーに書く権限がありません: {folder}"
    if getattr(exc, "errno", None) == 28 or getattr(exc, "winerror", None) in (39, 112):
        return f"空き容量が足りません: {folder}"
    detail = getattr(exc, "strerror", None) or exc
    return f"このフォルダーに書けませんでした: {folder}({detail})"


def save(folder: Path, name: object, content: bytes, *, create: bool = False) -> Path:
    """書いて、書いた場所を返す。書けなければ :class:`Refused`(画面は選び直しを出す)。"""
    clean = clean_name(name)

    def reach() -> bool:
        if create:
            folder.mkdir(parents=True, exist_ok=True)
        return folder.is_dir()

    try:
        if not folder.is_absolute():
            raise Refused("no_folder", "フォルダーは C:\\ や \\\\ から始まる形で指定してください")
        if not _within(REACH_SEC, reach):
            raise Refused("no_folder", f"フォルダーが見つからないか、共有フォルダーに届きません: {folder}")
        target = _within(WRITE_SEC, lambda: write_new(folder, clean, content))
    except Refused:
        raise
    except (OSError, TimeoutError) as exc:
        raise Refused("not_writable", reason(folder, exc), 409) from exc
    with _opened_lock:
        _written.add(str(folder))
    return target


_opened_lock = threading.Lock()
_written: set[str] = set()


def _roots() -> list[dict[str, str]]:
    if os.name == "nt":
        found = [f"{c}:\\" for c in string.ascii_uppercase if os.path.exists(f"{c}:\\")]
    else:
        found = ["/", str(Path.home())]
    return [{"name": p.rstrip("\\") or p, "path": p} for p in found]


def folders(text: str) -> dict[str, Any]:
    """`text` の中のフォルダーの名前。読めなければ `message` に理由。"""
    text = (text or "").strip()
    out: dict[str, Any] = {"path": text, "parent": "", "dirs": [], "roots": [], "message": ""}
    try:
        out["roots"] = _within(REACH_SEC, _roots)
    except (OSError, TimeoutError):
        pass
    if not text:
        return out
    path = Path(text)
    out["parent"] = str(path.parent) if path.parent != path else ""

    def read() -> list[dict[str, str]]:
        with os.scandir(path) as it:
            found = [e for e in it if e.is_dir()]
        return [{"name": e.name, "path": e.path} for e in sorted(found, key=lambda e: e.name.lower())]

    try:
        dirs = _within(REACH_SEC, read)
    except FileNotFoundError:
        out["message"] = f"フォルダーが見つからないか、共有フォルダーに届きません: {path}"
    except TimeoutError as exc:
        out["message"] = reason(path, exc)
    except OSError as exc:
        out["message"] = f"このフォルダーを開けません: {path}({exc.strerror or exc})"
    else:
        out["dirs"] = dirs[:MAX_DIRS]
        if len(dirs) > MAX_DIRS:
            out["message"] = f"先頭の {MAX_DIRS} 件だけ出しています"
    return out


def open_folder(text: str) -> None:
    with _opened_lock:
        known = text in _written
    if not known:
        raise Refused("not_written", "この起動で書いたフォルダーだけ開けます", 403)
    if os.name != "nt":
        raise Refused("unsupported", f"この環境ではフォルダーを開けません: {text}", 501)
    try:
        os.startfile(text)                            # type: ignore[attr-defined]  # noqa: S606
    except OSError as exc:
        raise Refused("open_failed", f"フォルダーを開けませんでした: {text}({exc})", 500) from exc


def install(app: Any, default_folder: Callable[[], tuple[Path, bool]], *, log: Any = None) -> None:
    """口を足す。`default_folder` は(場所, 無ければ作ってよいか)を返す。"""
    from flask import jsonify, request

    def refuse(exc: Refused):
        return jsonify({"error": {"code": exc.code, "message": exc.message}}), exc.status

    def body() -> dict[str, Any]:
        got = request.get_json(silent=True)
        return got if isinstance(got, dict) else {}

    @app.post("/api/save-out")
    def save_out_write():
        got = body()
        text = got.get("text")
        if not isinstance(text, str) or len(text) > MAX_TEXT:
            return refuse(Refused("bad_text", "書く中身がありません"))
        chosen = str(got.get("folder") or "").strip()
        folder, create = (Path(chosen), False) if chosen else default_folder()
        try:
            # Excel・メモ帳でそのまま読めるよう、BOM 付き UTF-8
            target = save(folder, got.get("name"), ("\ufeff" + text.lstrip("\ufeff")).encode("utf-8"),
                          create=create)
        except Refused as exc:
            if log:
                log.warning("書き出せませんでした: %s", exc.message)
            return refuse(exc)
        if log:
            log.info("書き出しました: %s", target)
        return jsonify({"ok": True, "path": str(target), "folder": str(folder)})

    @app.post("/api/save-out/folders")
    def save_out_folders():
        path = str(body().get("path") or "").strip()
        return jsonify(folders(path or str(default_folder()[0])))

    @app.post("/api/save-out/open")
    def save_out_open():
        try:
            open_folder(str(body().get("path") or ""))
        except Refused as exc:
            return refuse(exc)
        return jsonify({"ok": True})
