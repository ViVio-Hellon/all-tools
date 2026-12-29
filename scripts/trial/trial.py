"""「試しに起動.bat」の中身。**設定とデータの写しだけ**を使って、日報複合ツールを起動する

- この PC の設定・手元のデータ(%LOCALAPPDATA% の5フォルダと、看板の %APPDATA%\\KanbanSystem)と、
  設定が指している共有のファイルを「試し用データ」フォルダへ**写す**。元のファイルは読むだけで、何も書かない
- 写した設定に入っている道(共有フォルダー・書き出し先・ログの保存先など)は、**全部「試し用データ」の
  中へ書き換える**。決めていない欄(既定の共有を見に行く欄)も埋めるので、試しの操作は共有へ届かない
- 共有に届かない PC では、同梱の見本(看板マスタ・空の点検表)を使う
- ふだんの日報複合ツールとは別のアプリとして動く(アプリID を変えてある)。ふだんのものは止めない
- 2回目からは前の写しをそのまま使う。写し直すときは「試し用データ」フォルダを消してから起動する

標準ライブラリだけで動く。
"""
from __future__ import annotations

import json
import os
import re
import shutil
import site
import sqlite3
import subprocess
import sys
import threading
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
TOP = HERE.parent
TOOL = TOP / "日報複合ツール"
TRIAL = TOP / "試し用データ"
SAMPLE = HERE / "見本データ"
DONE = TRIAL / "写しました.txt"
LOCAL = TRIAL / "手元の写し"
SHARED = TRIAL / "共有の写し"
OUT = TRIAL / "書き出し"

DEFAULT_SHARE = r"\\nlmfangyshrd\各課共有\0130_日軽稲沢\梱包課\AIM\【■】_参照用ファイル"
MASTER = "梱包資材マスタ.sqlite3"

#: 手元の領域の名前。順に、入口・日報・看板・カレンダー・点検表
LOCAL_NAMES = ("AllTools", "NippouTool", "KanbanSystem", "LineCalendar", "InspectionSheetPrint")
#: 写さないもの(その端末の記録・動いている印・翻訳済みの .py・作り直せるもの)
SKIP = ("logs", "pycache", "__pycache__", "cache", "work", "*.lock", "*.log", "*.tmp", "*-shm", "EBWebView")
#: runtime の中で写すもの(ほかは動いている印なので写さない)
RUNTIME_KEEP = ("user_config.json",)

DATA = (".sqlite3", ".db", ".accdb", ".csv", ".json", ".txt")
SOUND = (".wav", ".mp3", ".wma", ".m4a")
SHEET = (".xlsm", ".xlsx", ".xls", ".doc", ".docx", ".docm")

#: 設定の欄のうち、**中身を写すもの**。フォルダーは (写す拡張子, 中のどのフォルダーまで)。
#: ここに無い道の欄は書き出し先とみなし、空のフォルダーへ向ける
FOLDERS = {
    "portal": {"shared_db_dir": (DATA, ())},
    "nippou": {**{k: (DATA, ()) for k in (
        "gw_reference_dir", "wip_master_dir", "wip_master_dir_2", "coil_master_dir", "material_master_dir",
        "transmission_master_dir", "vc_master_dir", "flash_report_dir")},
        "access_dir": (DATA, ("LocalBackup",)), "local_backup_dir": (DATA, ("LocalBackup",)),
        "sound_dir": (SOUND, ())},
    "kanban": {},
    "calendar": {"保存用DBフォルダ": (DATA, ()), "マスタDBフォルダ": (DATA, ())},
    "inspection": {"root_folder": (SHEET, ("*",))},
}
FILES = {
    "nippou": ("line_target_file", "stop_reason_file"),
    "kanban": ("shared_db_path", "access_db_path", "history_db_path", "accdb_path"),
    "calendar": ("Access保存用DBパス", "Accessマスタ DBパス"),
}
#: 点検表のフォルダーを丸ごと写すときの上限(超えたら、そこまでで止めて知らせる)
MAX_FILES, MAX_BYTES = 3000, 2_000_000_000
#: 共有に届くかを確かめる上限(秒)。届かない共有は、Windows が長く待たせる
REACH_SEC = 20
WINDOWS = os.name == "nt"


def say(text: str) -> None:
    print(text, flush=True)


# ---------------------------------------------------------------- 写す
def reach(path: Path) -> bool:
    """届くか。返事が無ければ、上限で諦める。"""
    got: list = []

    def look() -> None:
        try:
            got.append(path.exists())
        except OSError:
            got.append(False)

    thread = threading.Thread(target=look, daemon=True)
    thread.start()
    thread.join(REACH_SEC)
    return bool(got and got[0])


def copy_file(src: Path, dest: Path) -> bool:
    try:
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dest)                 # 読み取り専用の印は写さない
        return True
    except OSError as exc:
        say(f"  写せませんでした({src}): {exc}")
        return False


def sound(db: Path) -> bool:
    try:
        conn = sqlite3.connect(str(db))
        try:
            return conn.execute("PRAGMA quick_check(1)").fetchone()[0] == "ok"
        finally:
            conn.close()
    except sqlite3.Error:
        return False


def copy_local(src: Path, dest: Path) -> None:
    """手元の領域を写す。ふだんのツールが書いている最中でも、壊れた写しを使わない。"""
    def ignore(folder: str, names: list) -> set:
        skip = shutil.ignore_patterns(*SKIP)(folder, names)
        if Path(folder).name == "runtime":
            skip |= {n for n in names if n not in RUNTIME_KEEP}
        return skip

    shutil.copytree(src, dest, ignore=ignore, copy_function=lambda s, d: copy_file(Path(s), Path(d)),
                    dirs_exist_ok=True)
    for db in [p for p in dest.rglob("*") if p.suffix.lower() in (".sqlite3", ".db")]:
        origin = src / db.relative_to(dest)
        for _ in range(5):
            if sound(db):
                break
            time.sleep(0.5)
            for tail in ("", "-wal"):
                if Path(str(origin) + tail).is_file():
                    copy_file(Path(str(origin) + tail), Path(str(db) + tail))
        else:
            say(f"  注意: {db.name} を写せませんでした。この写しは使わず、空から始めます")
            for tail in ("", "-wal", "-shm"):
                Path(str(db) + tail).unlink(missing_ok=True)


class Shares:
    """共有のフォルダーと、その写しの対応。同じフォルダーは同じ写しになる。"""

    def __init__(self) -> None:
        self.made: dict = {}
        self.reached: dict = {}

    def place(self, src: Path) -> Path:
        key = os.path.normcase(os.path.normpath(str(src)))
        if key not in self.made:
            name = re.sub(r'[\\/:*?"<>|]+', "_", src.name).strip(" ._") or "共有"
            self.made[key] = SHARED / f"{len(self.made) + 1:02d}_{name}"
            self.made[key].mkdir(parents=True, exist_ok=True)
            self.reached[key] = reach(src)
            say(f"  共有: {src}" + ("" if self.reached[key] else " … 届かないので写しません"))
        return self.made[key]

    def ok(self, src: Path) -> bool:
        self.place(src)
        return self.reached[os.path.normcase(os.path.normpath(str(src)))]

    def folder(self, src: Path, suffixes: tuple, deep: tuple) -> Path:
        dest = self.place(src)
        if not self.ok(src):
            return dest
        count = size = 0
        for root, dirs, names in os.walk(src):
            here = Path(root)
            if here == src and "*" not in deep:
                dirs[:] = [d for d in dirs if d in deep]
            for name in sorted(names):
                item = here / name
                target = dest / item.relative_to(src)
                if item.suffix.lower() not in suffixes or name.startswith("~$") or target.exists():
                    continue
                try:
                    size += item.stat().st_size
                except OSError:
                    continue
                count += 1
                if count > MAX_FILES or size > MAX_BYTES:
                    say(f"  注意: 多すぎるので、{MAX_FILES} 個(2GB)までで写すのを止めました: {src}")
                    return dest
                copy_file(item, target)
        return dest

    def file(self, src: Path) -> Path:
        dest = self.place(src.parent) / src.name
        if self.ok(src.parent) and not dest.exists() and reach(src):
            copy_file(src, dest)
        return dest


# ---------------------------------------------------------------- 設定を書き換える
def is_path(value) -> bool:
    return isinstance(value, str) and bool(re.match(r'^\s*"?([A-Za-z]:[\\/]|\\\\|/|~|\.\.[\\/]|%)', value))


def read_json(path: Path) -> dict:
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def write_json(path: Path, data: dict) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, ensure_ascii=False, indent=2), encoding="utf-8")


def source_of(value: str) -> Path:
    return Path(os.path.expandvars(value.strip().strip('"'))).expanduser()


def rewrite(tool: str, data: dict, shares: Shares) -> dict:
    """設定の中の道を、全部「試し用データ」の中へ向ける。"""
    def outward(value, key: str):
        """中身を写さない道(書き出し先・ログの保存先・知らない欄)。"""
        if is_path(value):
            folder = OUT / f"{tool}_{re.sub(r'[^0-9A-Za-z_ぁ-んァ-ヶ一-龠ー]+', '_', key)}"
            folder.mkdir(parents=True, exist_ok=True)
            return str(folder / source_of(value).name) if source_of(value).suffix else str(folder)
        if isinstance(value, dict):
            return {k: outward(v, f"{key}_{k}") for k, v in value.items()}
        if isinstance(value, list):
            return [outward(v, key) for v in value]
        return value

    out = {}
    for key, value in data.items():
        if is_path(value) and key in FOLDERS[tool]:
            out[key] = str(shares.folder(source_of(value), *FOLDERS[tool][key]))
        elif is_path(value) and key in FILES.get(tool, ()):
            out[key] = str(shares.file(source_of(value)))
        else:
            out[key] = outward(value, key)
    return out


def settings() -> dict:
    """写した設定の場所(入口と4ツール)。"""
    return {"portal": LOCAL / "AllTools" / "data" / "user_settings.json",
            "nippou": LOCAL / "NippouTool" / "runtime" / "user_config.json",
            "kanban": LOCAL / "Roaming" / "KanbanSystem" / "config.json",
            "calendar": LOCAL / "LineCalendar" / "data" / "settings.json",
            "inspection": LOCAL / "InspectionSheetPrint" / "data" / "user_settings.json"}


def fill_defaults(all_of: dict, env: dict) -> None:
    """決めていない欄に、この PC がふだん見に行く所を入れる(このあと写しへ書き換える)。"""
    share = str(all_of["portal"].get("shared_db_dir") or env.get("ALLTOOLS_SHARED_DB_DIR") or DEFAULT_SHARE)
    all_of["portal"]["shared_db_dir"] = share
    nippou = all_of["nippou"]
    for key, name, fallback in (("access_dir", "NIPPOU_ACCESS_DIR", "NippouAccess"),
                                ("gw_reference_dir", "NIPPOU_GW_REF_DIR", "NippouGwRef"),
                                ("sound_dir", "NIPPOU_SOUND_DIR", "NippouApp/sounds")):
        nippou[key] = str(nippou.get(key) or env.get(name) or Path.home() / fallback)
    if not nippou.get("monthly_dir") and env.get("NIPPOU_MONTHLY_DIR"):
        nippou["monthly_dir"] = env["NIPPOU_MONTHLY_DIR"]
    kanban = all_of["kanban"]
    kanban["shared_db_path"] = str(kanban.get("shared_db_path") or DEFAULT_SHARE + "\\看板マスタ.sqlite3")
    kanban.pop("sqlite_path", None)                # 手元の DB は、写した手元の領域のもの
    for key, name in (("保存用DBフォルダ", "CALENDAR_DATA_DB_DIR"), ("マスタDBフォルダ", "CALENDAR_MASTER_DB_DIR")):
        if not all_of["calendar"].get(key) and env.get(name):
            all_of["calendar"][key] = env[name]
    if not all_of["inspection"].get("root_folder"):
        all_of["inspection"]["root_folder"] = read_json(
            TOOL / "tools" / "inspection" / "config" / "inspection.json").get("root_folder", "")


def prepare() -> None:
    if DONE.is_file():
        say(f"前に写したものを使います: {TRIAL}")
        return
    if TRIAL.exists():
        shutil.rmtree(TRIAL)                       # 途中でやめた写し(この道具が作るフォルダだけ)
    LOCAL.mkdir(parents=True)
    say("この PC の設定と手元のデータを写しています…")
    base = os.environ.get("LOCALAPPDATA", "").strip()
    for name in LOCAL_NAMES:
        own = os.environ.get({"AllTools": "ALLTOOLS_LOCAL_DIR"}.get(name, ""), "").strip()
        src = Path(own) if own else Path(base) / name if base else None
        if src is not None and src.is_dir():
            copy_local(src, LOCAL / name)
            say(f"  写しました: {src}")
    roaming = os.environ.get("APPDATA", "").strip()
    if roaming and (Path(roaming) / "KanbanSystem").is_dir():
        copy_local(Path(roaming) / "KanbanSystem", LOCAL / "Roaming" / "KanbanSystem")
        say(f"  写しました: {Path(roaming) / 'KanbanSystem'}")

    say("共有のファイルを写しています(届かないときは少し時間がかかります)…")
    all_of = {tool: read_json(path) for tool, path in settings().items()}
    fill_defaults(all_of, dict(os.environ))
    if not WINDOWS:                                # 開発機では \\ を区切りとして読む
        for tool, key in (("portal", "shared_db_dir"), ("kanban", "shared_db_path"), ("inspection", "root_folder")):
            all_of[tool][key] = str(all_of[tool][key]).replace("\\", "/")
    shares = Shares()
    board = source_of(all_of["kanban"]["shared_db_path"])
    for near in (MASTER, "看板履歴.sqlite3"):       # 看板は、共有DBと同じフォルダーのこの2つも見る
        shares.file(board.parent / near)
    for tool, path in settings().items():
        write_json(path, rewrite(tool, all_of[tool], shares))
    samples()
    DONE.write_text("このフォルダは「試しに起動.bat」が作った写しです。消すと、次の起動で写し直します。\n",
                    encoding="utf-8-sig")


def samples() -> None:
    """共有に届かず空のままの所へ、見本を置く(看板と点検表は、何か無いと画面を試せない)。"""
    now = {tool: read_json(path) for tool, path in settings().items()}
    board = Path(now["kanban"]["shared_db_path"])
    if not board.exists() and (SAMPLE / "看板マスタ.sqlite3").is_file():
        copy_file(SAMPLE / "看板マスタ.sqlite3", board)
        say("  見本を使います: 看板マスタ")
    sheets = Path(now["inspection"]["root_folder"])
    if not any(sheets.iterdir()) and (SAMPLE / "点検表").is_dir():
        shutil.copytree(SAMPLE / "点検表", sheets, dirs_exist_ok=True)
        say("  見本を使います: 点検表(名前だけの空のファイル。印刷はできません)")


# ---------------------------------------------------------------- 起動
PREFIXES = ("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_")


def trial_env() -> dict:
    env = {k: v for k, v in os.environ.items() if not k.startswith(PREFIXES)}
    dist = TRIAL / "配布設定"
    # APPDATA を替えても、利用者ごとに入れた Flask を見つけられるように
    env.setdefault("PYTHONUSERBASE", site.getuserbase())
    env.update(
        LOCALAPPDATA=str(LOCAL), APPDATA=str(LOCAL / "Roaming"), ALLTOOLS_ROOT=str(TOOL),
        ALLTOOLS_LOCAL_DIR=str(LOCAL / "AllTools"), NIPPOU_LOCAL_DIR=str(LOCAL / "NippouTool"),
        KANBAN_LOCAL_DIR=str(LOCAL / "KanbanSystem"), CALENDAR_LOCAL_DIR=str(LOCAL / "LineCalendar"),
        INSPECTION_LOCAL_DIR=str(LOCAL / "InspectionSheetPrint"),
        KANBAN_CONFIG=str(settings()["kanban"]),
        # 設定を消したときの行き先も、共有ではなく写しの中
        ALLTOOLS_SHARED_DB_DIR=str(SHARED), NIPPOU_ACCESS_DIR=str(SHARED), NIPPOU_GW_REF_DIR=str(SHARED),
        NIPPOU_SOUND_DIR=str(SHARED),
        ALLTOOLS_DISTRIBUTION_DIR=str(dist / "大設定"), NIPPOU_DIST_DIR=str(dist / "日報"),
        KANBAN_DISTRIBUTION_DIR=str(dist / "看板"), CALENDAR_DISTRIBUTION_DIR=str(dist / "カレンダー"),
        INSPECTION_DISTRIBUTION_DIR=str(dist / "点検表"),
        WEBVIEW2_USER_DATA_FOLDER=str(TRIAL / "窓"), ALLTOOLS_PYTHON=sys.executable)
    if os.environ.get("ALLTOOLS_QUIET"):
        env["ALLTOOLS_QUIET"] = os.environ["ALLTOOLS_QUIET"]
    return env


def main() -> int:
    for out in (sys.stdout, sys.stderr):           # この PC の文字コードで出せない字があっても止まらない
        if hasattr(out, "reconfigure"):
            out.reconfigure(errors="replace")
    exe = Path(os.environ.get("ALLTOOLS_TEST_EXE") or TOOL / "日報複合ツール.exe")
    if not exe.is_file():
        say(f"[エラー] {exe} が見つかりません。zip を全部展開してから起動してください。")
        return 1
    args = sys.argv[1:]
    if "--status" in args or "--stop" in args:     # 自動の確認用(写しは作らない)
        # 窓用の exe は、書き先を渡さないと答えの行がどこにも出ない(Windows は黒い窓用にしか引き継がない)
        sys.stdout.flush()
        return subprocess.run([str(exe), *args], env=trial_env(), cwd=str(TOP), stdin=subprocess.DEVNULL,
                              stdout=sys.stdout, stderr=sys.stderr).returncode
    prepare()
    if "--prepare" in args:
        return 0
    subprocess.Popen([str(exe), *args], env=trial_env(), cwd=str(TRIAL), close_fds=True,
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    say("起動しました。この窓は閉じます。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
