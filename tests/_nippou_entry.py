"""日報入力の画面の試験のための作り物(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_entry.py <2つ目の出力先>

共有へ送る試験と同じ日報に、仕掛・包装仕様の注意・集計から除く人(丁)を足す。丁の 4日 2直 は、時刻を打っていない。
"""
from __future__ import annotations

import sqlite3
import sys
from pathlib import Path

from _nippou_desk import table, wip
from _nippou_months import LINE
from _nippou_push import DAY, main as push


def main() -> int:
    push()
    from nippou.config import SETTINGS
    from nippou.db import connection, models
    from nippou.db.repository import NippouRepository

    wip(Path(sys.argv[1]).parent)
    note = {"包装仕様NO": "7P0106", "コメント": "角を守る", "備考": "", "形状": "コイル", "フラグ": "用途コード", "用途コード": "H176", "厚下": "", "厚上": "", "板幅下": "", "板幅上": "", "板丈下": "", "板丈上": "", "納入先": "", "取引先": ""}
    table(SETTINGS.gw_material_master_path, SETTINGS.pack_note_table, [note, {**note, "コメント": "上に紙", "フラグ": "納入先", "納入先": "納入1,≠ほか"}, {**note, "コメント": "出ない", "フラグ": "取引先", "取引先": "≠得意*"}])
    conn = sqlite3.connect(SETTINGS.gw_material_master_path)
    with conn:
        conn.execute('INSERT INTO "集計から除く" ("作業者", "理由", "有効") VALUES (?, ?, 1)', ("丁", "試験"))     # 表は、日報が作ってある
    conn.close()
    repo = NippouRepository(connection.connect(SETTINGS.sqlite_path))
    key = {"report_date": DAY.format(4), "line": LINE, "shift": "2直", "page": 1}
    work = {"siz": "8.0x1528x3053", "mai": "10", "tut": "1", "con": "10", "wei": "100", "hit": "2"}
    repo.save(models.HeaderRecord(**key, worker="丁", day_shift="無"), [models.DetailRecord(**key, row_no=n, lot=f"D4{n:02}", **work) for n in (1, 2, 3)])
    repo.conn.execute("DELETE FROM backup_pending")
    repo.conn.commit()
    repo.conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    repo.conn.close()
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
