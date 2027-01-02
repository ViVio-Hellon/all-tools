"""入2 大設定の「4ツールの分もまとめて書き出す」の見本。各ツールの `export_distribution.py` を本物のまま起こす(`rust_golden.py` から使う)。

残すのは、答え(標準出力の1行)・できた `配布設定`・この端末の設定ファイル。作った日時と PC の名前は伏せる。
"""
from __future__ import annotations

import json
import os
import platform
import re
import shutil
import subprocess
import sys
from pathlib import Path

#: ツール → (手元の領域の環境変数, この端末の設定ファイル)
TOOLS = {"nippou": ("NIPPOU_LOCAL_DIR", "日報/runtime/user_config.json"), "kanban": ("KANBAN_LOCAL_DIR", "看板.json"),
         "calendar": ("CALENDAR_LOCAL_DIR", "暦/data/settings.json"), "inspection": ("INSPECTION_LOCAL_DIR", "点検/data/user_settings.json")}
LOCALS = {"NIPPOU_LOCAL_DIR": "日報", "KANBAN_LOCAL_DIR": "看板", "CALENDAR_LOCAL_DIR": "暦", "INSPECTION_LOCAL_DIR": "点検", "KANBAN_CONFIG": "看板.json"}
MADE = re.compile(r"\d{4}[-/]\d\d[-/]\d\d \d\d:\d\d(:\d\d)?")
HASH = "pbkdf2$10$c2FsdA==$9bHsEvsMfAscqivuo+3x9BgGMX8DFSkOE+q37P4SdP4="
VALUES = {
    "nippou": {"gw_reference_dir": ["C:\\マスタ", "", None], "coil_master_file": ["コイル.xlsx"], "access_dir": ["//鯖/共有", " "], "report_output_dir": ["D:\\出力"], "sound_dir": ["C:\\音", "C:\\音"],
               "sound_file_print_reminder": ["鳴.wav", ""], "sound_file_auto_closed": ["閉.mp3"], "time_split_shift_enabled": [True, False, None], "time_split_lot_enabled": ["1", False],
               "admin_password": [HASH, ""], "terminal_line": ["HVC", ""], "terminal_maru_sub": ["NS1"], "log_dir": ["Z:\\ログ"], "ほか": [1]},
    "kanban": {"shared_db_path": ["Z:\\看板\\看板マスタ.sqlite3", ""], "access_db_path": ["//鯖/梱包.sqlite3"], "import_interval_sec": [60, "45", "x", 30], "auto_print": [True, "はい", False],
               "mistake_minutes": [3, 0, "7"], "admin_password_hash": ["abc", ""], "line": ["L-1", "", "HVC"], "csv_dir": ["C:\\csv"], "log_dir": ["Z:\\記録"], "ほか": [1]},
    "calendar": {"保存用DBフォルダ": ["Z:\\暦", "//鯖/暦", ""], "マスタDBフォルダ": ["C:\\暦", None], "管理者パスワード": [HASH, ""], "自動同期": [True, False], "自動同期間隔秒": [60, 45], "ログフォルダ": ["C:\\ログ", ""], "PCライン": ["LVC", "コイル", ""]},
    "inspection": {"root_folder": ["Z:\\点検", "", 3], "theme_choice": ["dark", "x"], "log_dir": ["C:\\ログ", " "], "log_keep_days": [30, 0, "60"], "ほか": [1]}}


def made(g) -> Path:
    """一式の写し(4ツールの Python と設定だけ)。"""
    root = g.fresh("exports") / "一式"
    for name in TOOLS:
        skip = shutil.ignore_patterns("tests", "__pycache__", "static", "docs", "配布設定", "logs", "data", "*.md")
        shutil.copytree(g.ROOT / "tools" / name, root / "tools" / name, ignore=skip)
        conf = root / "tools" / name / "config" / "app.json"          # 版を上げても見本が変わらないように、写しの版を決めておく
        conf.write_bytes(re.sub(rb'("version": ")[^"]*', rb"\g<1>9.8.7", conf.read_bytes()))
    (root / "config").mkdir()
    (root / "config" / "tools.json").write_text("{}", encoding="utf-8")
    return root


def files(at: Path, hide) -> dict:
    return {p.relative_to(at).as_posix(): hide(p.read_bytes().decode("utf-8", "replace")) for p in sorted(at.rglob("*")) if p.is_file()} if at.is_dir() else {}


def exports(g, rng, many: bool) -> dict:
    bundle = made(g)
    home = bundle.parent
    env = {k: v for k, v in os.environ.items() if not k.startswith(("ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_", "COMPUTERNAME"))}
    env.update({k: str(home / v) for k, v in LOCALS.items()}, HOME=str(home), ALLTOOLS_PORTAL="1", PYTHONIOENCODING="utf-8")
    node = platform.node()

    def hide(text: str) -> str:
        return MADE.sub("<日時>", text.replace(str(home), g.PLACE)).replace(node, "<PC>")

    def own_file(tool: str):
        path = home / TOOLS[tool][1]                            # ツールのログと控えは、見本に入れない
        return hide(path.read_bytes().decode("utf-8", "replace")) if path.is_file() else None

    def some(tool: str, odds: float) -> dict:
        return {k: rng.choice(v) for k, v in VALUES[tool].items() if rng.random() < odds}

    def scene(tool: str, mine, before: dict) -> dict:
        folder, own = bundle / "tools" / tool / "配布設定", home / TOOLS[tool][1]
        for old in (folder, *(home / v for v in LOCALS.values())):
            shutil.rmtree(old) if old.is_dir() else old.unlink(missing_ok=True)
        for path, text in [(own, mine)] + [(folder / k, v) for k, v in before.items()]:
            if text is not None:
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(text.encode("utf-8"))
        done = subprocess.run([sys.executable, str(bundle / "tools" / tool / "export_distribution.py")], cwd=folder.parent, env=env, capture_output=True, timeout=120)
        reply = json.loads(done.stdout.decode("utf-8"))
        return {"tool": tool, "mine": mine, "before": before, "answer": json.loads(hide(json.dumps(reply, ensure_ascii=False))), "made": files(folder, hide), "own": own_file(tool)}

    text = lambda v: json.dumps(v, ensure_ascii=False)                                                     # noqa: E731
    out = []
    for tool in TOOLS:
        full = {k: v[0] for k, v in VALUES[tool].items()}
        was = lambda v, **more: {"設定.json": text({"format": 1, "app_id": None, "created_at": "2026/08/01 10:00", "created_on": "PC-9", "settings": v, **more})}     # noqa: E731
        ways = [(None, {}), ("{}", was(full)), (text(full), {}), (text(full), was(full)), (text({}), {"設定.json": "{"}), (text(full), {"設定.json": "{"}), ("{", was(full)), ("[]", {}),
                (text(full), was(full, format=2)), (text(full), {"設定.json": "[]"}), (text(full), {"config.json": text(full)}), (text(full), {"設定.json/中": "x"})]
        if tool == "nippou":
            sounds = {"音/鳴.wav": "a", "音/古い.wav": "b"}
            ways += [(text(full), {**was(full), **sounds}), (None, sounds), (text(full), {**was({}), **sounds}), (text(full), {"音": "x"}), ("{}", {**was({"sound_file_auto_closed": "前.wav"}), **sounds})]
        ways += [(text(some(tool, 0.5)), rng.choice([{}, was(some(tool, 0.5)), {**was(some(tool, 0.7)), **({"音/あ.mp3": "a"} if tool == "nippou" else {})}])) for _ in range(40 if many else 6)]
        out += [scene(tool, *w) for w in ways]
    return {"場面": out}
