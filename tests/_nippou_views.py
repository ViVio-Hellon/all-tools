"""見るだけの画面の試験のための作り物(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_views.py <2つ目の出力先>

`_nippou_months.py` の日に、今月の日・この PC を Administrator にする表・ほかのライン(機側)の控えを足す。
控えは、10月3日の集計が無く、4日の 99 は「その他停止」に分ける前の形。中板の控えは無い。
"""
from __future__ import annotations

import os
import random
import shutil
import sqlite3
import sys
from datetime import date, timedelta

from _nippou_months import LINE, OTHER
from _nippou_months import main as months


def main() -> int:
    months()
    from nippou.config import SETTINGS
    from nippou.db import connection, models
    from nippou.db.repository import NippouRepository
    from nippou.services import summary
    from tests._csv_check_days import page

    rng = random.Random(5)
    repo = NippouRepository(connection.connect(SETTINGS.sqlite_path))
    today = date.today()
    for day in {max(today.replace(day=1), today - timedelta(days=n)) for n in (0, 1, 2)}:
        for shift in ("1直", "3直", "4直"):
            repo.save(*page(rng, models, f"{day.year}年{day.month}月{day.day}日", LINE, shift, 1))
    labels = summary.StopLabels({"1": "朝礼", "99": "その他"})
    for day in (3, 4, 20):
        for shift in ("1直", "2直"):
            key = (f"2026年10月{day}日", OTHER, shift, 1)
            head, rows = repo.load(*key)
            for row in rows:                      # 99 は、ちょうど25分だけにする
                for code in ("s", "ss", "sth", "s4", "s5"):
                    if getattr(row, code) in ("99", "９９"):
                        setattr(row, code, "1")
            rows[0].s, rows[0].th = "99", "25"
            repo.save(head, rows)
            summary.refresh_shift(repo, *key[:3], labels=labels)
    repo.conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    repo.conn.close()

    kept = SETTINGS.local_backup_root / OTHER / SETTINGS.local_backup_filename
    kept.parent.mkdir(parents=True)
    shutil.copyfile(SETTINGS.sqlite_path, kept)
    conn = sqlite3.connect(kept)
    with conn:
        conn.execute("PRAGMA foreign_keys=ON")
        conn.execute("DELETE FROM packing_report WHERE work_date='2026年10月3日'")
        conn.execute("UPDATE packing_stop_detail SET stop_kind='管理ロス停止' WHERE stop_kind='その他停止' AND detail_id IN"
                     " (SELECT d.id FROM packing_report_detail d JOIN packing_report r ON r.id=d.report_id WHERE r.work_date='2026年10月4日')")
    conn.close()

    # 手元は、この PC のラインだけにする(ほかのラインがあると、日報が起動したときに控えを作り直す)
    conn = sqlite3.connect(SETTINGS.sqlite_path)
    with conn:
        conn.execute("PRAGMA foreign_keys=ON")
        for table, line in (("daily_header", "line"), ("packing_report", "line_name")):
            conn.execute(f"DELETE FROM {table} WHERE {line}<>?", (LINE,))
        conn.execute("DELETE FROM backup_pending")   # 残すと「手元から消えたページ」として、控えからも消される
    conn.close()

    conn = sqlite3.connect(SETTINGS.gw_material_master_path)
    with conn:
        conn.execute('CREATE TABLE "アクセス権限" ("管理番号" INTEGER, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)')
        conn.execute('INSERT INTO "アクセス権限" VALUES (1, ?, ?, 1)', (os.environ["COMPUTERNAME"], "Administrator"))
    conn.close()
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
