"""日報の Python を、そのまま動かして正解を取り出す

**計算を書き写しません。** xlsx の読み方から CSV まで、全部 `tools/nippou` の関数を呼びます。
変えているのは次の3つだけです。

1. xlsx の**ふりがな(`<rPh>`)を読む前に落とす**。部品はふりがなを入れない約束で、いまの日報は
   値に混ぜてしまうため(「用途」が「用途ヨウト」になる)
2. 「集計から除く」は共有のマスタを見に行かず、**渡された決まり**を使う(渡さなければ除かない)
3. 置き場所はすべて一時フォルダ

使う側は、`nippou` を読み込む**前に** `prepare()` を呼びます。
"""
from __future__ import annotations

import json
import logging
import os
import sqlite3
import sys
from dataclasses import fields
from pathlib import Path

#: この版に Python は無い。正解を作り直すときだけ、前の版の一式を指す(ALLTOOLS_TEST_OLD_ROOT)
HERE = Path(__file__).resolve().parents[3]
ROOT = Path(os.environ.get("ALLTOOLS_TEST_OLD_ROOT", "").strip() or HERE)
NIPPOU = ROOT / "tools" / "nippou"

#: 変換ツールが集計する直(converter/run.py と同じ)
SHIFTS = ("1直", "2直", "3直", "日勤")
#: 分類の確かめに、見本に出てこなくても必ず入れる記号
CODES = ("0", "1", "99", "９９", "099", "10", "A", "Z", "a", "Ｂ", "ア", "ン", "ヲ", "ｱ", "ー", "あ",
         "A1", "アA", "-", "#", " 0 ", "")
_SKIP = {"id", "report_id", "detail_id", "dirty", "synced_at", "created_at", "updated_at"}


class _NoRuby:
    """`xlsx_sheet` の ET の代わり。読んだ木からふりがなを落として渡す。"""

    def __init__(self, real, ns: str) -> None:
        self._real, self._tag = real, f"{ns}rPh"

    def fromstring(self, data):
        root = self._real.fromstring(data)
        for parent in list(root.iter()):
            for child in [c for c in parent if c.tag == self._tag]:
                parent.remove(child)
        return root

    def __getattr__(self, name):
        return getattr(self._real, name)


def prepare(work: Path) -> None:
    """置き場所を全部 `work` へ向け、日報を読み込めるようにする。"""
    for name in list(os.environ):
        if name.startswith(("NIPPOU_", "ALLTOOLS_")):
            del os.environ[name]
    for name in ("app", "local", "access", "ref", "monthly", "sound"):
        (work / name).mkdir(parents=True, exist_ok=True)
    os.environ.update({
        "NIPPOU_APP_DIR": str(work / "app"), "NIPPOU_LOCAL_DIR": str(work / "local"),
        "NIPPOU_ACCESS_DIR": str(work / "access"), "NIPPOU_GW_REF_DIR": str(work / "ref"),
        "NIPPOU_MONTHLY_DIR": str(work / "monthly"), "NIPPOU_SOUND_DIR": str(work / "sound"),
        "NIPPOU_DIST_DIR": str(work / "配布設定"),
        "ALLTOOLS_DISTRIBUTION_DIR": str(work / "配布設定")})
    sys.dont_write_bytecode = True
    if str(NIPPOU) not in sys.path:
        sys.path.insert(0, str(NIPPOU))
    # 日報の記録には、除いた作業者の名前が出る。**どこにも残さない**
    logging.disable(logging.CRITICAL)

    from nippou.logic import xlsx_sheet
    if not isinstance(xlsx_sheet.ET, _NoRuby):
        xlsx_sheet.ET = _NoRuby(xlsx_sheet.ET, xlsx_sheet._NS)


# ------------------------------------------------------------------
# 1 xlsx
# ------------------------------------------------------------------
def read_book(path: Path) -> dict:
    """1冊ぶんのシートとセル。読めなければ理由。"""
    from nippou.logic import xlsx_sheet

    real = xlsx_sheet._first_sheet_path
    try:
        import zipfile
        try:
            with zipfile.ZipFile(path) as book:
                places = _sheet_paths(book, xlsx_sheet)
        except zipfile.BadZipFile:
            places = [None]                       # 断り方は日報に任せる
        sheets = []
        for place in places:
            if place is not None:
                xlsx_sheet._first_sheet_path = lambda _book, here=place: here
            cells = xlsx_sheet.read_cells(path)
            sheets.append({"name": place[0], "cells": cells})
        return {"sheets": sheets}
    except xlsx_sheet.NotXlsx as exc:
        return {"error": str(exc)}
    finally:
        xlsx_sheet._first_sheet_path = real


def _sheet_paths(book, xlsx_sheet) -> list:
    """ブックの中の全シート。1枚目は日報の決め方、2枚目からは同じ関係ファイルをたどる。"""
    first = xlsx_sheet._first_sheet_path(book)
    names = book.namelist()
    workbook = xlsx_sheet.ET.fromstring(book.read("xl/workbook.xml"))
    rels = xlsx_sheet.ET.fromstring(book.read("xl/_rels/workbook.xml.rels"))
    targets = {rel.get("Id"): rel.get("Target") for rel in rels.iter(f"{xlsx_sheet._REL_NS}Relationship")}
    found = []
    for sheet in workbook.iter(f"{xlsx_sheet._NS}sheet"):
        target = targets.get(sheet.get(f"{xlsx_sheet._DOC_REL}id"), "")
        path = target if target.startswith("xl/") else f"xl/{target.lstrip('/')}"
        if path in names:
            found.append((sheet.get("name", ""), path))
    if not found or found[0] != first:
        raise RuntimeError("1枚目のシートの決め方が日報と食い違っています")
    return found


# ------------------------------------------------------------------
# 通し
# ------------------------------------------------------------------
def _plain(record, skip=()) -> dict:
    """dataclass を、空の欄を省いた辞書へ。"""
    out = {}
    for one in fields(record):
        value = getattr(record, one.name)
        if one.name in _SKIP or one.name in skip or value is None or value == "":
            continue
        out[one.name] = value
    return out


def _months(days: list, option: dict) -> list[tuple[int, int, str]]:
    """書き出す月。ブックに出てきた月と、`months`(1日も無い月を確かめるときに足す)。"""
    from nippou.logic.shift import parse_business_date

    found = {(int(y), int(m), line) for y, m, line in option.get("months", [])}
    for report_date, line in days:
        day = parse_business_date(report_date)
        if day is not None:
            found.add((day.year, day.month, line))
    return sorted(found)


def _put_master(work: Path, option: dict, base: Path) -> None:
    """停止内訳(CSV と表)を一時フォルダへ置く。前の回のものは消す。"""
    ref = work / "ref"
    for name in ("停止内訳.csv", "伝送用ファイル.sqlite3"):
        (ref / name).unlink(missing_ok=True)
    if option.get("stop_csv"):
        (ref / "停止内訳.csv").write_bytes((base / option["stop_csv"]).read_bytes())
    if option.get("stop_master_file"):
        (ref / "伝送用ファイル.sqlite3").write_bytes(Path(option["stop_master_file"]).read_bytes())
        return
    from nippou.access_bridge.stop_master import CATEGORY_TABLES
    conn = sqlite3.connect(ref / "伝送用ファイル.sqlite3")
    try:
        for category, table in CATEGORY_TABLES.items():
            conn.execute(f'CREATE TABLE "{table}" ("内訳" TEXT, "内訳番号" TEXT)')
            conn.executemany(f'INSERT INTO "{table}" VALUES (?, ?)',
                             [(label, code) for code, label in
                              (option.get("stop_master") or {}).get(category, [])])
        conn.commit()
    finally:
        conn.close()


def _rules(option: dict, pages: list):
    """除く決まり。**名前は見本にも設定にも書かず**、「この直の作業者」として読んだ見本から取る。"""
    from nippou.services import agg_exclude

    rules = agg_exclude.Rules()
    for page in pages:
        first = agg_exclude.names_of(page.header.worker)[:1]
        if page.header.shift in option.get("exclude_worker_of", []):
            rules.workers.update(first)
        if page.header.shift in option.get("exclude_team_of", []):
            rules.teams.add("1")
            rules.roster.update({name: "1" for name in first})
    return rules


def run(books: list[Path], option: dict, base: Path, work: Path, out: Path, *,
        name_of=lambda path: path.name) -> dict:
    """`books` を通して、`out` に段ごとの正解を書く。戻りは数だけ(中身は出さない)。"""
    from nippou.access_bridge import stop_master
    from nippou.db import connection
    from nippou.db.repository import NippouRepository
    from nippou.logic import nippou_sheet, stop_csv, xlsx_sheet
    from nippou.logic.aggregation import stop_kind_of
    from nippou.reporting import csv_export, month_export
    from nippou.services import agg_exclude, summary

    _put_master(work, option, base)
    starts = option.get("shift_starts") or nippou_sheet.shift_starts()

    cells_out, pages_out, pages, days = [], [], [], []
    for path in books:
        book = read_book(path)
        cells_out.append({"book": name_of(path), **book})
        if "error" in book:
            pages_out.append({"book": name_of(path), "problems": [{"row": 0, "reason": book["error"]}]})
            continue
        sheet = book["sheets"][0]
        rows = xlsx_sheet.rows_of(sheet["cells"])
        head = nippou_sheet.read_head(rows, sheet["name"])
        line = option.get("line") or nippou_sheet.guess_line(head.line_text)
        parsed = nippou_sheet.parse_rows(rows, line, sheet["name"], starts)
        pages_out.append({
            "book": name_of(path), "head": head.as_dict(), "line": line,
            "pages": [{**_plain(p.header, ("report_date", "line")),
                       "details": [_plain(d, ("report_date", "line", "shift", "page")) for d in p.details]}
                      for p in parsed.pages],
            "notes": list(parsed.notes),
            "problems": [{"row": p.row, "reason": p.reason} for p in parsed.problems]})
        if parsed.problems:
            continue                              # 変換ツールと同じく、その1冊は入れない
        pages.extend(parsed.pages)
        for page in parsed.pages:
            key = (page.header.report_date, page.header.line)
            if key not in days:
                days.append(key)

    sources = stop_master.load_sources()
    if sources.csv_error or (option.get("stop_master_file") and sources.master_errors):
        raise RuntimeError("停止内訳を読めませんでした: "
                           + (sources.csv_error or " / ".join(sources.master_errors.values())))
    real_load, rules = agg_exclude.load, _rules(option, pages)
    agg_exclude.load = lambda **_: rules
    db = work / "正解.sqlite3"
    db.unlink(missing_ok=True)
    conn = connection.connect(db)
    summary_out = []
    try:
        repo = NippouRepository(conn)
        for page in pages:
            repo.save(page.header, page.details)
        labels = summary.stop_labels()
        for report_date, line in sorted(days):
            for shift in SHIFTS:
                summary.refresh_shift(repo, report_date, line, shift, labels)
            csv_export.write_daily_set(repo, report_date, line, out / "csv")
            for report in summary.for_date(repo, report_date, line):
                summary_out.append({
                    **_plain(report),
                    "lots": [{**_plain(d, ("stops",)), "stops": [_plain(s) for s in d.stops]}
                             for d in repo.packing_details(report.id)]})
        for year, month, line in _months(days, option):
            month_export.write_month(repo, year=year, month=month, line=line, base_dir=out / "month")
    finally:
        conn.close()
        agg_exclude.load = real_load

    codes = set(CODES) | {s["stop_code"] for r in summary_out for d in r["lots"] for s in d["stops"]}
    _dump(out / "1_cells.json", cells_out)
    _dump(out / "2_pages.json", pages_out)
    _dump(out / "3_summary.json", summary_out)
    _dump(out / "4_stops.json", {
        "kind_of_code": {code: stop_kind_of(code) for code in sorted(codes)},
        "names": {c: [[r.code, r.label] for r in rows] for c, rows in sources.effective.items()},
        "origins": dict(sources.origins),
        "csv_problems": [{"line": p.line_no, "level": p.level, "reason": p.reason}
                         for p in sources.csv.problems]})
    return {"books": len(books), "read": sum(1 for p in pages_out if not p["problems"]),
            "days": len(days), "shifts": len(summary_out),
            "csv": sum(1 for p in (out / "csv").rglob("*") if p.is_file())}


def _dump(path: Path, value) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes((json.dumps(value, ensure_ascii=False, indent=1) + "\n").encode("utf-8"))
