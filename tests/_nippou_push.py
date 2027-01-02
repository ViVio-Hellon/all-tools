"""共有へ送る試験のための作り物(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_push.py <2つ目の出力先>

`_nippou_views.py` の上に、まだ送っていない直を足す。12月1日〜3日の 1直・2直 は、そのまま送れる形。
4日の 1直 は、休憩が無くて確かめで止まる。古い直の未送信は、送ったことにしておく。
"""
from __future__ import annotations

import sqlite3
import sys
from datetime import datetime, timedelta

from _nippou_months import LINE
from _nippou_views import main as views

TIMES = {"1": ("07:00", "15:00"), "2": ("15:00", "22:50"), "3": ("22:50", "07:00"), "昼": ("08:00", "17:00")}
DAY = "2026年12月{}日"


def main() -> int:
    views()
    from _nippou_desk import KEY
    from nippou import admin_password, user_settings
    from nippou.config import KEY_ADMIN_PASSWORD, SETTINGS
    from nippou.db import connection, models
    from nippou.db.repository import NippouRepository
    from nippou.services import summary

    user_settings.save(KEY_ADMIN_PASSWORD, admin_password.hashed(KEY))
    SETTINGS.transmission_master_path.parent.mkdir(parents=True, exist_ok=True)
    conn = sqlite3.connect(SETTINGS.transmission_master_path)
    with conn:
        for no, rows in ((1, [("休憩食事", "0"), ("人員不足", "2")]), (2, [("突発停止(機械)", "イ")]), (3, [("段取り変更", "A")])):
            conn.execute(f'CREATE TABLE "作業停止時間内訳_{no}" ("管理番号" INTEGER, "内訳" TEXT, "内訳番号" TEXT, "備考" TEXT)')
            conn.executemany(f'INSERT INTO "作業停止時間内訳_{no}" VALUES (?,?,?,"")', [(i, *r) for i, r in enumerate(rows, 1)])
    conn.close()

    repo = NippouRepository(connection.connect(SETTINGS.sqlite_path))
    repo.conn.execute("UPDATE daily_header SET dirty=0")
    repo.conn.execute("UPDATE packing_report SET dirty=0")
    repo.conn.commit()
    repo.replace_shift_times(TIMES)
    for day, shift, hours in [(d, *s) for d in (1, 2, 3) for s in (("1直", (7, 10, 11, 15)), ("2直", (15, 18, 19, 22)))] + [(4, "1直", (7, 10, 10, 15))]:
        key = {"report_date": DAY.format(day), "line": LINE, "shift": shift, "page": 1}
        last = "50" if shift == "2直" else "00"
        work = {"siz": "8.0x1528x3053", "mai": "10", "tut": "1", "con": "10", "wei": "100", "hit": "2"}
        rows = [models.DetailRecord(**key, row_no=1, lot=f"D{day}01", kz=f"{hours[0]:02}", kh="00", sz=f"{hours[1]:02}", sh="00", **work),
                models.DetailRecord(**key, row_no=2, lot="", kz=f"{hours[1]:02}", kh="00", sz=f"{hours[2]:02}", sh="00", s="0", th="60"),
                models.DetailRecord(**key, row_no=3, lot=f"D{day}02", kz=f"{hours[2]:02}", kh="00", sz=f"{hours[3]:02}", sh=last, **work)]
        if hours[1] == hours[2]:
            del rows[1]
        repo.save(models.HeaderRecord(**key, worker="甲", day_shift="無", reason="it's"), rows)
        summary.refresh_shift(repo, key["report_date"], LINE, shift)
    repo.conn.execute("DELETE FROM backup_pending")
    # 保存した時刻は秒まで。一覧は新しい順に並ぶので、作る途中で秒をまたぐかどうかで並びが変わらないよう、1件ずつ1秒ずらす
    last = datetime.now() - timedelta(minutes=5)
    for i, (row,) in enumerate(repo.conn.execute("SELECT rowid FROM daily_header ORDER BY rowid DESC").fetchall()):
        repo.conn.execute("UPDATE daily_header SET saved_at=? WHERE rowid=?", ((last - timedelta(seconds=i)).isoformat(timespec="seconds"), row))
    repo.conn.commit()
    repo.conn.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    repo.conn.close()
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
