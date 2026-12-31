"""書いた集計CSV を、裏で**明細から計算し直した** Rust の部品(nippou-core)の答えと1バイトずつ比べる(v4.55.0)

集計CSV を作る役を Python から Rust へ移す前の確かめとして作った。移したあと(v4.56.0 `reporting/csv_rust`)も、
集計(まだ Python が計算する)と部品の計算が同じかを見続ける。

    1. 日報が3本の CSV を書く(**正式なのはこれだけ**)
    2. 書いた直後に、その日の明細を手元DB から写し取る(`note`。ここだけ書いた側の待ち時間に入る)
    3. 裏のスレッドが `日報複合ツール.exe --csv-check` に渡して3本を作らせ、書いた3本と比べる
    4. 「同じ / 違う / 比べていない」を手元の記録に1行足す

- **どこで失敗しても、日報には影響させない。** 例外は外へ出さず、画面も待たせない
- 記録に**値は書かない**(作業日・ライン・ファイル名・行・列名・理由だけ)
- exe から起こしていないとき(日報だけの Start.vbs・試験)は何もしない
- 止める設定は `config.KEY_CSV_CHECK`(既定は比べる)

【比べていない、になるとき】集計は保存した時点のものを残して読むので、そのあとで明細や「集計から除く」が
変わると、集計CSV は**いまの明細から作ったものと違っていて正しい**。Python の計算でいまの明細から作り直した
ものと CSV が違えば、部品のせいではないので「比べていない」にする。
"""
from __future__ import annotations

import csv
import io
import json
import os
import subprocess
import threading
import time
from dataclasses import dataclass, field, fields
from datetime import datetime
from pathlib import Path
from typing import Optional

from ..logging_setup import get_logger

log = get_logger("services.csv_check")

EXE_ENV = "ALLTOOLS_EXE"
SAME, DIFFERENT, SKIPPED = "同じ", "違う", "比べていない"
#: この日数を比べて違いが0件なら、設定画面で「確かめ済み」と出す
ENOUGH_DAYS = 20
#: 続けて保存したとき、最後の1回だけを比べるための間(秒)
SETTLE_SECONDS = 2.0
TIMEOUT_SECONDS = 60
#: 1日ぶんの記録に残す違いの数
MAX_DIFFS = 50
#: 記録の行の数。超えたら古い方から捨てる
MAX_RECORDS = 5000
#: 部品の答えの鍵と、`csv_export.DailySet.files` の鍵(同じ)
KINDS = ("aggregate", "detail", "stop")
#: 部品へ渡さない欄(どのページのものかは、ページの側に付ける)
_KEYS = {"report_date", "line", "shift", "page", "row_no"}


class CannotCompare(Exception):
    """比べられなかった理由。**値を入れない。**"""


@dataclass
class _Shift:
    shift: str
    pages: list
    names: dict[str, str]


@dataclass
class _Job:
    report_date: str
    line: str
    shifts: list[_Shift]
    #: 種類 → (道, 写し取ったときの大きさと時刻)
    files: dict[str, tuple[Path, tuple]] = field(default_factory=dict)


_lock = threading.Condition()
_waiting: dict[tuple[str, str], tuple[float, _Job]] = {}
_thread: Optional[threading.Thread] = None
_working = False
_file_lock = threading.Lock()


# ------------------------------------------------------------------
# 使うか・何で比べるか・どこに残すか
# ------------------------------------------------------------------
def enabled() -> bool:
    from .. import user_settings
    from ..config import KEY_CSV_CHECK

    return user_settings.get(KEY_CSV_CHECK, True) is not False


def exe() -> Optional[Path]:
    """この日報を起こした exe。exe から起こしていなければ `None`。"""
    text = os.environ.get(EXE_ENV, "").strip()
    return Path(text) if text else None


def record_path() -> Path:
    """比べた結果の記録。**いつもこの PC の中**(「ログの出力パス」が共有でも、そちらへは書かない)。"""
    from .. import app_config, log_names
    from . import event_log

    return (log_names.tool_dir(app_config.local_dir("logs"))
            / f"{log_names.PREFIX}集計CSVの照合_{log_names.safe(event_log.terminal_name())}.jsonl")


# ------------------------------------------------------------------
# 書いた側から呼ぶ口
# ------------------------------------------------------------------
def note(repo, report_date: str, line: str, files: dict) -> None:
    """集計CSV を書いた直後に呼ぶ。明細を写し取って裏へ渡すだけ。**例外は出さない。**

    `files` は種類 → 書いた道。
    """
    try:
        if exe() is None or not enabled():
            return
        job = _copy(repo, report_date, line, files)
        global _thread
        with _lock:
            _waiting[(report_date, line)] = (time.monotonic() + SETTLE_SECONDS, job)
            if _thread is None or not _thread.is_alive():
                _thread = threading.Thread(target=_loop, name="csv-check", daemon=True)
                _thread.start()
            _lock.notify_all()
    except Exception as exc:                      # noqa: BLE001 - 比べられないだけ。CSV はもう書けている
        log.warning("集計CSVの照合を始められませんでした: %s", type(exc).__name__)


def _copy(repo, report_date: str, line: str, files: dict) -> _Job:
    from ..logic.shift import parse_business_date

    job = _Job(report_date, line, [])
    day = parse_business_date(report_date)
    for key in repo.shift_keys_between(day, day, line=line) if day else []:
        pages = [found for found in (repo.load(*key, page) for page in repo.saved_pages(*key)) if found]
        names: dict[str, str] = {}
        report = repo.load_packing_report(*key)
        for detail in repo.packing_details(report.id) if report else []:
            for stop in detail.stops:
                names.setdefault(stop.stop_code, stop.stop_reason)
        job.shifts.append(_Shift(key[2], pages, names))
        if key[0] != report_date:
            raise CannotCompare("同じ日が2通りの書き方で入っています")
    job.files = {kind: (Path(files[kind]), _stamp(Path(files[kind]))) for kind in KINDS}
    return job


def _stamp(path: Path) -> tuple:
    found = path.stat()
    return found.st_size, found.st_mtime_ns


# ------------------------------------------------------------------
# 裏の仕事
# ------------------------------------------------------------------
def _loop() -> None:
    global _working
    while True:
        with _lock:
            while not _waiting:
                _lock.wait()
            key = min(_waiting, key=lambda k: _waiting[k][0])
            left = _waiting[key][0] - time.monotonic()
            if left > 0:
                _lock.wait(left)
                continue
            job = _waiting.pop(key)[1]
            _working = True
        try:
            _one(key, job)
        except Exception as exc:                  # noqa: BLE001 - 次の日の照合は続ける
            log.warning("集計CSVの照合の記録を残せませんでした: %s", type(exc).__name__)
        finally:
            with _lock:
                _working = False
                _lock.notify_all()


def wait_idle(seconds: float) -> bool:
    """裏の仕事が片付くまで待つ(試験用)。"""
    with _lock:
        return _lock.wait_for(lambda: not _waiting and not _working, seconds)


def _one(key: tuple[str, str], job: _Job) -> None:
    core, diffs = "", []
    try:
        core, diffs = _compare(job)
        result, why = (DIFFERENT if diffs else SAME), ""
    except _Rewritten:
        return                                    # 書き直した回が、あらためて比べる
    except CannotCompare as exc:
        result, why = SKIPPED, str(exc)
    except Exception as exc:                      # noqa: BLE001 - 例外の文には値が入ることがある。種類だけ
        result, why = SKIPPED, f"思わぬ失敗({type(exc).__name__})"
    with _lock:
        if key in _waiting:                       # 比べている間に書き直された
            return
    before = status()
    _write_record({"at": datetime.now().isoformat(timespec="seconds"), "date": job.report_date, "line": job.line,
                   "result": result, "why": why, "core": core, "app": _app_version(),
                   "diffs": diffs[:MAX_DIFFS], "count": len(diffs)})
    if not before["ready"] and status()["ready"]:
        log.info("集計CSVの照合: %d日分以上で違いが0件です", ENOUGH_DAYS)


class _Rewritten(Exception):
    pass


def _compare(job: _Job) -> tuple[str, list[dict]]:
    """部品の版と、違うところ。"""
    from . import agg_exclude

    rules = agg_exclude.load()
    for one in job.shifts:
        one.pages = [p for p in one.pages if not rules.why(p[0].worker)]
    written = {}
    for kind, (path, stamp) in job.files.items():
        try:
            written[kind] = path.read_bytes()
            now = _stamp(path)
        except OSError as exc:
            raise CannotCompare("書いた CSV を読めませんでした") from exc
        if now != stamp:
            raise _Rewritten
    if _python_again(job) != written:
        raise CannotCompare("この集計を作ったあとで、明細か「集計から除く」が変わっています"
                            "(「集計を作り直す」で揃います)")
    made = _ask(job)
    diffs: list[dict] = []
    for kind in KINDS:
        diffs += differences(job.files[kind][0].name, written[kind], str(made[kind]).encode("utf-8"))
    return str(made["core"]), diffs


def _python_again(job: _Job) -> dict[str, bytes]:
    """写し取った明細から、いまの Python の計算で3本を作る(どこにも書かない)。"""
    from ..reporting import csv_export as out
    from . import summary

    reports, lots = [], []
    for one in job.shifts:
        if not one.pages:
            continue
        report, details = summary.build(one.pages, job.report_date, job.line, one.shift, one.names)
        reports.append(report)
        lots += [summary._to_lot_row(report, d) for d in details]
    lots.sort(key=lambda r: r.sort_key)
    aggregates = sorted((summary.as_aggregate(r) for r in reports), key=lambda r: out.shift_sort_key(r.shift))
    return {"aggregate": _csv(out.FIELDNAMES, [out.aggregate_row_dict(a) for a in aggregates]),
            "detail": _csv(out.DETAIL_FIELDNAMES, out.detail_rows_of(lots, reports)),
            "stop": _csv(out.STOP_FIELDNAMES, out.stop_rows_of(lots))}


def _csv(names, rows) -> bytes:
    text = io.StringIO(newline="")
    writer = csv.DictWriter(text, fieldnames=names)
    writer.writeheader()
    writer.writerows(rows)
    return text.getvalue().encode("utf-8-sig")


def _ask(job: _Job) -> dict:
    """部品に3本を作らせる。"""
    given = {"date": job.report_date, "line": job.line, "stops": {one.shift: one.names for one in job.shifts},
             "pages": [{"shift": one.shift, "page": head.page, "worker": head.worker or "",
                        "day_shift": head.day_shift or "", "reason": head.reason or "",
                        "details": [_detail(d) for d in details]}
                       for one in job.shifts for head, details in one.pages]}
    flags = 0
    if os.name == "nt":                           # 窓を出さず、画面の仕事より後回しにする
        flags = subprocess.CREATE_NO_WINDOW | subprocess.BELOW_NORMAL_PRIORITY_CLASS
    try:
        done = subprocess.run([str(exe()), "--csv-check"], input=json.dumps(given, ensure_ascii=False).encode("utf-8"),
                              capture_output=True, timeout=TIMEOUT_SECONDS, creationflags=flags)
    except subprocess.TimeoutExpired as exc:
        raise CannotCompare("部品の答えが返りませんでした") from exc
    except OSError as exc:
        raise CannotCompare("日報複合ツール.exe を起こせませんでした") from exc
    try:
        made = json.loads(done.stdout.decode("utf-8"))
    except ValueError as exc:
        raise CannotCompare("部品の答えを読めませんでした") from exc
    if done.returncode or not all(isinstance(made.get(k), str) for k in (*KINDS, "core")):
        raise CannotCompare(f"部品が作れませんでした: {made.get('error', '')}")
    return made


def _detail(record) -> dict:
    out: dict = {"row_no": record.row_no}
    for one in fields(record):
        value = getattr(record, one.name)
        if one.name not in _KEYS and value not in (None, ""):
            out[one.name] = str(value)
    return out


def differences(name: str, want: bytes, got: bytes) -> list[dict]:
    """違うところ(ファイル名・行・列名)。**値は返さない。** 行は見出しを1行目と数える。"""
    if want == got:
        return []
    try:
        left, right = (list(csv.reader(io.StringIO(raw.decode("utf-8-sig"), newline=""))) for raw in (want, got))
    except (UnicodeDecodeError, csv.Error):
        return [{"file": name, "row": 0, "column": "(CSV として読めません)"}]
    head = left[0] if left else []
    found = []
    if len(left) != len(right):
        found.append({"file": name, "row": min(len(left), len(right)) + 1, "column": "(行の数)"})
    for number, (a, b) in enumerate(zip(left, right), start=1):
        if len(a) != len(b):
            found.append({"file": name, "row": number, "column": "(列の数)"})
        found += [{"file": name, "row": number, "column": head[at] if at < len(head) else f"{at + 1}列目"}
                  for at, (x, y) in enumerate(zip(a, b)) if x != y]
    return found or [{"file": name, "row": 0, "column": "(引用符・改行などの書き方)"}]


# ------------------------------------------------------------------
# 記録と、設定画面に出す数
# ------------------------------------------------------------------
def _app_version() -> str:
    from .. import app_config
    return app_config.version()


def _write_record(record: dict) -> None:
    path = record_path()
    with _file_lock:
        path.parent.mkdir(parents=True, exist_ok=True)
        with open(path, "a", encoding="utf-8", newline="\n") as f:
            f.write(json.dumps(record, ensure_ascii=False) + "\n")
        lines = path.read_text(encoding="utf-8").splitlines()
        if len(lines) > MAX_RECORDS:
            fresh = path.with_suffix(".tmp")
            fresh.write_text("\n".join(lines[-MAX_RECORDS * 4 // 5:]) + "\n", encoding="utf-8", newline="\n")
            os.replace(fresh, path)


def records() -> list[dict]:
    """記録(古い順)。壊れた行は飛ばす。"""
    try:
        text = record_path().read_text(encoding="utf-8", errors="replace")
    except OSError:
        return []
    found = []
    for line in text.splitlines():
        try:
            one = json.loads(line)
        except ValueError:
            continue
        if isinstance(one, dict) and one.get("result") in (SAME, DIFFERENT, SKIPPED):
            found.append(one)
    return found


def status() -> dict:
    """設定画面に出す数。**部品の版が変わったら数え直す**(直す前の違いも、直す前の一致も当てにしない)。

    `days` は比べた作業日の数(ラインごとに1日)、`differences` は違った回数。
    """
    found = records()
    compared = [r for r in found if r["result"] != SKIPPED]
    core = compared[-1].get("core", "") if compared else ""
    compared = [r for r in compared if r.get("core", "") == core]
    days = {(r.get("date"), r.get("line")) for r in compared}
    wrong = [r for r in compared if r["result"] == DIFFERENT]
    skipped = {(r.get("date"), r.get("line")): r for r in found if r["result"] == SKIPPED}
    never = [r for key, r in skipped.items() if key not in days]
    return {"enabled": enabled(), "available": exe() is not None, "core": core,
            "days": len(days), "differences": len(wrong), "enough": ENOUGH_DAYS,
            "ready": len(days) >= ENOUGH_DAYS and not wrong,
            "last": compared[-1].get("at", "").replace("T", " ") if compared else "",
            "recent": [_shown(r) for r in reversed(wrong[-5:])],
            "skipped": len(never), "skipped_why": never[-1].get("why", "") if never else "",
            "path": str(record_path())}


def _shown(record: dict) -> dict:
    places = [f"{d.get('file', '')} {d.get('row', '')}行目「{d.get('column', '')}」" for d in record.get("diffs", [])[:3]]
    more = int(record.get("count") or 0) - len(places)
    return {"date": record.get("date", ""), "line": record.get("line", ""),
            "text": "、".join(places) + (f" ほか{more}か所" if more > 0 else "")}
