"""見るだけの画面の試験のための作り物(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_views.py <2つ目の出力先>

`_nippou_months.py` の日に、今月の日・この PC を Administrator にする表・ほかのライン(機側)の控えを足す。
控えは、10月3日の集計が無く、4日の 99 は「その他停止」に分ける前の形。中板の控えは無い。
ほかに、共有の日報データ(手元より新しい行も)・標準作業時間・押した記録・班員名簿も作る。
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


def shared_files(repo, rng) -> None:
    """共有の日報データ(ほかのラインの行も)と標準作業時間、押した記録。"""
    from nippou.access_bridge import pusher, sqlite_backend
    from nippou.config import SETTINGS
    from nippou.logic import standard_time as logic
    from nippou.services import push_history, standard_time

    SETTINGS.access_db_path.unlink()
    for day, line, shift in [(d, ln, s) for d in (3, 4, 20) for ln in (LINE, OTHER) for s in ("1直", "2直")]:
        head, rows = repo.load(f"2026年10月{day}日", line, shift, 1)
        if (day, line) == (3, OTHER):             # 控えの中で、まだ送っていない
            repo.conn.execute("UPDATE daily_detail SET lot='A000004' WHERE report_date=? AND line=?", (head.report_date, line))
        if (day, line) == (3, LINE):              # 手元で打ち直したページ。共有の古い行は出さない
            rows[0].lot = "A000001"
        if (day, line) == (4, LINE):              # まだ送っていない
            repo.conn.execute("UPDATE daily_detail SET lot='A000002' WHERE report_date=? AND line=?", (head.report_date, line))
            repo.conn.execute("UPDATE daily_header SET dirty=1 WHERE report_date=? AND line=?", (head.report_date, line))
        if (day, line) == (20, OTHER):            # 控えの中で、もう送ってある
            repo.conn.execute("UPDATE daily_detail SET lot='A000003' WHERE report_date=? AND line=?", (head.report_date, line))
            repo.conn.execute("UPDATE daily_header SET dirty=0 WHERE report_date=? AND line=?", (head.report_date, line))
        done = sqlite_backend.push_records(SETTINGS.access_db_path, head, rows, pusher.header_table_name(line), pusher.detail_table_name(line), "2026-10-05T00:00:00")
        assert done.success, done

    conn = standard_time._connect(SETTINGS.standard_time_db_path)
    with conn:
        standard_time.ensure_tables(conn)
        for n in range(60):
            worker = rng.choice(("甲", "乙 丙", "丁・甲", "戊"))
            one = logic.sample_of(report_date=f"2026年10月{rng.randint(1, 20)}日", line=rng.choice((LINE, LINE, OTHER)), shift=rng.choice(("1直", "2直")), page=1, row_no=n + 1, worker=worker,
                                  team=logic.team_of(worker, {"甲": "A", "乙": "A", "丙": "A", "丁": "B"}), lot_no=f"A{n:06}", purpose_code=rng.choice(("H176", "K01")), packing_spec_no="1P0001", dimension="8.0x1528x3053",
                                  packages=rng.choice((0, 4, 6)), sheets=40, workers=rng.choice((2, 3)), work_minutes=rng.choice((45, 60, 75, 400)))
            conn.execute(f"INSERT INTO {standard_time._quote(standard_time.SAMPLE_TABLE)} VALUES ({', '.join('?' * len(standard_time.SAMPLE_COLUMNS))})", standard_time._sample_values(one, "PC-1", "2026-10-21T00:00:00"))
        for line in (LINE, OTHER):
            standard_time._rebuild_standards(conn, line, "2026-10-21T00:00:00")
    conn.close()

    pressed = [{"id": f"番{n}", "pressed_at": f"2026-10-{day:02}T{hour:02}:05:00", "report_date": f"2026年10月{day}日", "line": line, "shift": "1直", "pages": 1, "worker": "甲", "result": result, "failed_pages": 0, "detail": "",
                "pressed_key": "", "pressed_by": by, "via": "", "terminal": "PC-1"}
               for n, (day, hour, line, result, by) in enumerate([(3, 14, LINE, push_history.SENT, "甲"), (3, 15, LINE, push_history.FAILED, "甲"), (4, 15, LINE, push_history.SENT, push_history.AUTO_PRESSED_BY),
                                                                  (4, 23, OTHER, push_history.BLOCKED, ""), (20, 14, OTHER, push_history.HANDED, "")])]
    repo.add_push_history(pressed[:3])
    push_history.share(repo, SETTINGS.access_db_path)
    repo.add_push_history(pressed[3:])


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
    for day in sorted({max(today.replace(day=1), today - timedelta(days=n)) for n in (0, 1, 2)}):          # 並べないと、作るたびに順が変わり、2台で違うデータになる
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
    shared_files(repo, rng)
    # 保存した時刻は、並び順が毎回同じになるように決めておく(続けて保存すると、秒の境目で順が変わる)
    repo.conn.execute("UPDATE daily_header SET saved_at=strftime('%Y-%m-%dT%H:%M:%S', '2026-12-01', '+' || rowid || ' minutes')")
    repo.conn.commit()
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
        conn.execute('CREATE TABLE "班員名簿" ("管理番号" INTEGER, "名前" TEXT, "班" TEXT, "読み" TEXT, "オペレーター" TEXT)')
        conn.executemany('INSERT INTO "班員名簿" VALUES (?,?,?,?,?)', [(1, "甲", "A", "", "AOP"), (2, "乙", "A", "", "ＢＯＰ"), (3, "丙", "A", "", "係長"), (4, "丁", "B", "", "")])
    conn.close()
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
