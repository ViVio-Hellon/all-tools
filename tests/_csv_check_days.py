"""日報の手元DB に作り物の日を入れて集計CSV を書き、裏の照合(本物の exe)の結果を出す

`tests/test_exe_csv_check.py` が別のプロセスで動かす。値は全部ここで作った字。

    python tests/_csv_check_days.py <一時フォルダ> <exe> <日数> <種>
"""
from __future__ import annotations

import json
import os
import random
import sys
import time
from datetime import date, timedelta
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SHIFTS = ("1直", "2直", "3直", "日勤", "4直", "5直")
CODES = ("0", "1", "99", "９９", "A", "g", "タ", "ﾀ", "Z9", "Ｂ", "10", " 0 ", "-", 'a"b')
NUMBERS = ("0", "1", "12", "0.5", "2.5", "1188.9", "250.04313999999999", "1,000", "１２", "-3", "abc", " 8 ", "33.333333333333336",
           "0.1", "0.2", "0.7", "1e3", ".5")
TEXTS = ("A000001", "B1", "x,y", 'q"q', "1行目\n2行目", " 前後 ", "①②", "両面", "𠮷")
RANGES = ("11:30〜12:30", "1130-1230", "12:00", "")


def page(rng: random.Random, models, day: str, line: str, shift: str, number: int):
    header = models.HeaderRecord(day, line, shift, number, worker=rng.choice(("甲", "乙・丙", "丁 甲", "")),
                                 day_shift=rng.choice(("有", "無", "")), reason=rng.choice(("", "理由,1", "改\n行")))
    rows = []
    for row in range(1, 13):
        if rng.random() < 0.4:
            continue
        put = {name: rng.choice(TEXTS) for name in ("lot", "zai", "siz", "ai", "vc", "et", "others1", "others2", "others3", "others4",
                                                    "others5", "others6", "reason", "hiki_no", "box_course") if rng.random() < 0.5}
        put.update({name: rng.choice(NUMBERS) for name in ("ken", "hit", "mai", "tut", "con", "wei", "tim", "uni", "keisu")
                    if rng.random() < 0.7})
        put.update({name: rng.choice(("0", "7", "07", "22", "24", "x", "59")) for name in ("kz", "kh", "sz", "sh") if rng.random() < 0.7})
        for code, minutes in (("s", "th"), ("ss", "ths"), ("sth", "tht"), ("s4", "th4"), ("s5", "th5")):
            if rng.random() < 0.35:
                put[code] = rng.choice(CODES)
                put[minutes] = rng.choice(NUMBERS)
        put["break_range"] = rng.choice(RANGES)
        rows.append(models.DetailRecord(day, line, shift, number, row, **put))
    return header, rows


def main() -> int:
    work, exe, count, seed = Path(sys.argv[1]).resolve(), sys.argv[2], int(sys.argv[3]), int(sys.argv[4])
    sys.path.insert(0, str(ROOT / "crates" / "nippou-core" / "golden"))
    import python_side
    python_side.prepare(work)                     # 置き場所を全部 work へ向ける
    os.environ["ALLTOOLS_EXE"] = exe
    from nippou import user_settings
    from nippou.config import KEY_CSV_MAKER, KEY_REPORT_OUT_DIR
    from nippou.db import connection, models
    from nippou.db.repository import NippouRepository
    from nippou.reporting import csv_export, csv_rust
    from nippou.services import agg_exclude, csv_check, day_csv, summary

    user_settings.save(KEY_REPORT_OUT_DIR, str(work / "out"))
    csv_check.SETTLE_SECONDS = 0.0
    rng, rules = random.Random(seed), agg_exclude.Rules(workers={"丙"})
    agg_exclude.load = lambda **_: rules
    repo = NippouRepository(connection.connect(work / "照合.sqlite3"))
    slowest, by_rust, unlike, made_in = 0.0, 0, [], []
    for number in range(count):
        parsed = date(2026, 8, 1) + timedelta(days=number)
        day, line = f"{parsed.year}年{parsed.month}月{parsed.day}日", rng.choice(("HVC", "機側"))
        for shift in rng.sample(SHIFTS, rng.randrange(1, 5)):
            for at in range(1, rng.choice((1, 1, 2, 3)) + 1):
                repo.save(*page(rng, models, day, line, shift, at))
            # 停止の名前は、直ごとに違う時点のマスタで残る
            names = {c.strip(): rng.choice(("休憩", "名前,1", f"{shift}の頃の名前")) for c in CODES if rng.random() < 0.7}
            summary.refresh_shift(repo, day, line, shift, summary.StopLabels(names))
        # 残してある集計から、新しい作り方(exe)と前の作り方で書いて、フォルダごと比べる。
        # 集計のあとで明細が変わっていても、CSV は残してある集計のまま
        if number % 3 == 0:
            repo.save(*page(rng, models, day, line, shift, 1))
        for maker in (csv_rust.RUST, csv_rust.PYTHON):
            user_settings.save(KEY_CSV_MAKER, maker)
            began = time.perf_counter()
            csv_export.write_daily_set(repo, day, line, work / maker)
            if maker == csv_rust.RUST:
                made_in.append(time.perf_counter() - began)
                by_rust += csv_rust.status()["maker"] == csv_rust.RUST
        user_settings.save(KEY_CSV_MAKER, csv_rust.RUST)
        if number % 3 == 0:
            summary.refresh_shift(repo, day, line, shift, summary.StopLabels(names))
        real, taken = csv_check.note, []

        def timed(*args):
            began = time.perf_counter()
            real(*args)
            taken.append(time.perf_counter() - began)

        csv_check.note = timed
        day_csv.write_day(repo, day, line)
        csv_check.note = real
        slowest = max(slowest, *taken)
        if not csv_check.wait_idle(60):
            print("照合が終わりません")
            return 1
    repo.conn.close()
    trees = [{p.relative_to(work / maker).as_posix(): p.read_bytes() for p in (work / maker).rglob("*") if p.is_file()}
             for maker in (csv_rust.RUST, csv_rust.PYTHON)]
    unlike = [name for name in trees[0].keys() | trees[1].keys() if trees[0].get(name) != trees[1].get(name)]
    print(json.dumps({**csv_check.status(), "slowest": slowest, "by_rust": by_rust, "unlike": sorted(unlike),
                      "files": len(trees[0]), "made_in": max(made_in),
                      "reasons": sorted({r["why"] for r in csv_check.records() if r["why"]})}, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
