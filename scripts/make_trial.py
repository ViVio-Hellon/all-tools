#!/usr/bin/env python3
"""「試しに起動.bat」入りの一式を作る(GitHub Actions の成果物 AllTools-trial)

    python scripts/make_trial.py --exe src-tauri/target/release/AllTools.exe --out <リポジトリの外>

できるもの: <out>\\試しに起動.bat・<out>\\日報複合ツール\\(配布用の一式)・<out>\\中身\\見本データ\\
写しを作って起こすのは exe の `--trial`。できたものに Python は要らない(この道具は Actions だけで使う)。

**アプリID を変える**(末尾に .trial)。ふだんの日報複合ツールが動いている PC でも、互いを「もう動いている」と
取り違えず、止め合わない。版・画面・動きは配るものと同じ。
"""
from __future__ import annotations

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

#: 見本の点検表(名前だけの空のファイル)。{ラインの分類: {点検の種類: [ファイル]}}
SHEETS = {"L1": {"日常点検": ["日常点検表.xlsx"], "月例点検": ["月例点検表.xlsx"]},
          "L2": {"日常点検": ["日常点検表.xlsx"]}}


def rename_app(tool_dir: Path) -> None:
    for path in [tool_dir / "config" / "app.json", *tool_dir.glob("tools/*/config/app.json")]:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
        data["app_id"] += ".trial"
        path.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def make_samples(folder: Path) -> None:
    folder.mkdir(parents=True)
    db = sqlite3.connect(str(folder / "看板マスタ.sqlite3"))
    db.execute("CREATE TABLE [看板_L1] ([管理番号] NUMERIC, [資材] TEXT, [サイズ] TEXT, [欲] TEXT, [不] TEXT,"
               " [更新日] DATETIME, [発送] TEXT, [倉庫確認日時] DATETIME, [常設品] TEXT, [保留] TEXT,"
               " [注文中日時] DATETIME)")
    db.executemany("INSERT INTO [看板_L1] VALUES (?, ?, ?, '', '〇', '', '', '', '〇', '', '')",
                   [(1, "見本 外装紙", "2200"), (2, "見本 テープ", "50")])
    db.execute("CREATE TABLE [Form状態管理] ([ライン名] TEXT, [状態] TEXT, [更新日時] DATETIME, [ホスト名] TEXT)")
    db.commit()
    db.close()
    for line, kinds in SHEETS.items():
        for kind, names in kinds.items():
            (folder / "点検表" / line / kind).mkdir(parents=True)
            for name in names:
                (folder / "点検表" / line / kind / f"{line}_{kind}_{name}").touch()


def build(exe: Path, out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    tool_dir = out / json.loads((ROOT / "config" / "app.json").read_text(encoding="utf-8-sig"))["display_name"]
    done = subprocess.run([str(exe), "--make-dist", "--no-settings", "--out", str(tool_dir), "--exe", str(exe)],
                          env={**os.environ, "ALLTOOLS_ROOT": str(ROOT)}, capture_output=True, stdin=subprocess.DEVNULL)
    if done.returncode:
        raise SystemExit("配布用フォルダを作れません: " + (done.stdout + done.stderr).decode("utf-8", "replace"))
    rename_app(tool_dir)
    shutil.copy2(ROOT / "scripts" / "trial" / "試しに起動.bat", out)
    make_samples(out / "中身" / "見本データ")


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--exe", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args(argv)
    out = Path(args.out).resolve()
    if out.exists() and any(out.iterdir()):
        print(f"{out} はもうあって、中身があります。別の場所を指定してください")
        return 1
    build(Path(args.exe).resolve(), out)
    print("作りました:", out)
    return 0


if __name__ == "__main__":
    sys.exit(main())
