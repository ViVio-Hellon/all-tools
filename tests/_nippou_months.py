"""日報の手元DB と共有DB に、終わった月の作り物の日を入れる(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_months.py <2つ目の出力先>       # 置き場所は環境変数で受け取る。値は全部ここで作った字
"""
from __future__ import annotations

import random
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OLD = Path(os.environ.get("ALLTOOLS_TEST_OLD_ROOT", "").strip() or ROOT)           # 前の版の Python で、前の版のデータを作る
sys.path[:0] = [str(ROOT), str(OLD / "tools" / "nippou")]
LINE, OTHER, LACKING = "HVC", "機側", "中板"


def main() -> int:
    from nippou import user_settings
    from nippou.access_bridge import pusher, sqlite_backend
    from nippou.config import KEY_REPORT_OUT_DIR, KEY_REPORT_OUT_DIR2, KEY_TERMINAL_LINE, SETTINGS
    from nippou.db import connection, models
    from nippou.db.repository import NippouRepository
    from nippou.db.schema import ensure_schema
    from nippou.services import summary
    from tests._csv_check_days import page

    user_settings.save(KEY_TERMINAL_LINE, LINE)
    user_settings.save(KEY_REPORT_OUT_DIR, str(Path(sys.argv[1]).with_name("一つ目")))
    user_settings.save(KEY_REPORT_OUT_DIR2, sys.argv[1])
    rng = random.Random(3)
    SETTINGS.sqlite_path.parent.mkdir(parents=True, exist_ok=True)
    repo = NippouRepository(connection.connect(SETTINGS.sqlite_path))
    ensure_schema(repo.conn)
    shared = []
    for month in (8, 9, 10):
        for line in (LINE, OTHER, LACKING):
            for day in (3, 4, 20):
                for shift in ("1直", "2直"):
                    at = f"2026年{month}月{day}日"
                    header, rows = page(rng, models, at, line, shift, 1)
                    repo.save(header, rows)
                    shared.append((line, at, shift))
                    # 10月の2直は集計がまだ無い(書き出す前に日報が作る)
                    if (month, shift) != (10, "2直"):
                        summary.refresh_shift(repo, at, line, shift, summary.StopLabels({"1": "朝礼", "A": "段取り"}))
    repo.conn.execute("UPDATE daily_header SET dirty=0")
    repo.conn.commit()
    repo.conn.close()
    conn = sqlite_backend.sqlite3.connect(SETTINGS.access_dir / "日報データ.sqlite3")
    for line in (LINE, OTHER, LACKING):
        conn.execute(f'CREATE TABLE "{pusher.header_table_name(line)}" ("報告日" TEXT, "直" TEXT, "頁" INTEGER)')
    # 中板の9月は、この端末に無いページが共有にある(書き出さない)
    for line, at, shift in [*shared, (LACKING, "2026年9月9日", "3直")]:
        conn.execute(f'INSERT INTO "{pusher.header_table_name(line)}" VALUES (?,?,1)', (at, shift))
    conn.commit()
    conn.close()
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
