"""でたらめなブックを作り、日報(Python)と部品(Rust)の出力を直に比べる

    python golden/random_books.py [--seed 1] [--count 200]

見本(cases)は人が選んだ場面だけなので、選び忘れた組み合わせをここで探します。cargo が要ります。
作るのは一時フォルダの中だけで、値も全部この場で作った字です。
"""
from __future__ import annotations

import argparse
import json
import random
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
sys.dont_write_bytecode = True

import compare                                                     # noqa: E402
import guard                                                       # noqa: E402
import python_side                                                 # noqa: E402
from samples import Error, Formula, Inline, N, Sheet, book_bytes   # noqa: E402

CODES = ("0", "1", "99", "９９", " 0 ", "０", "099", "10", "1.5", "1e1", "A", "Z", "g", "Ｂ", "ア", "ﾀ", "ー", "あ", "A1", "-", "#",
         'a"b', "x,y")
NUMBERS = ("0", "1", "12", "0.1", "0.2", "0.7", "1188.9000000000001", "250.04313999999999", "0.00001234", "1e3", "1E-7",
           "2.5", "0.5", "1.005", "-3", "-0.4", "123456789.123456", "99999999999999999999", "+7", " 8 ", "１２", "1_0",
           "1,000", "12枚", "-", ".5", "5.", "0.1234567", "33.333333333333336", "1440", "2000")
TEXTS = ("A000001", "A000002", "B1", "x,y", 'q"q', "1行目\n2行目", " 前後 ", "\u3000全角\u3000", "", "①②", "有", "無", "両面", "𠮷", "a\tb",
         "0", "&<>")
HOURS = ("0", "7", "07", "8", "14", "15", "21", "22", "23", "24", "6", "22.9", "x", "", "２２")
MINUTES = ("0", "00", "10", "25", "30", "49", "50", "55", "59", "", "x", "50.5", "５０")
WORKERS = ("甲", "乙", "甲・乙", "丙、乙", "", " 丁 甲 ", "戊/己,庚", "・")
LINES = ("HVC", "LS", "機側", "ﾄｯﾄ", "中板3", "中板 3", "L-1", "l-1", "NS1", " AIM ", "コイル", "")
DATES = ("2026年8月26日", "2026年8月3日", "2026年10月1日", "2026年2月29日", "2026/8/26", "２０２７年１月２日", " 2026年8月26日 ")
KINDS = (str, str, str, N, Inline, Formula, Error)


def _cell(rng: random.Random, value: str):
    kind = rng.choice(KINDS)
    if kind is N and (not value.isascii() or set(value) & set("&<\"")):
        kind = str
    return kind(value) if kind is not Error or rng.random() < 0.2 else value


def _number(value) -> float:
    try:
        return 0.0 if value is None or isinstance(value, Error) else float(value)
    except ValueError:
        return 0.0


def book(rng: random.Random) -> bytes:
    cells = {"E1": rng.choice(DATES[:3] * 4 + DATES), "E2": rng.choice(("HVC", "LS") * 6 + LINES), "E3": "班長"}
    if rng.random() < 0.4:
        cells["AA3"], cells["AB3"] = N(rng.choice(NUMBERS[:20])), N(rng.choice(NUMBERS[:20]))
    numbers = [n for n in range(8, 155) if rng.random() < rng.choice((0.05, 0.3, 0.9))]
    for number in numbers:
        fields = {**{c: TEXTS for c in ("D", "E", "F", "O", "R", "AE", "AF", "AG", "AH", "AI", "AP", "AQ", "AR", "C", "S")},
                  **{c: NUMBERS for c in ("I", "N", "P", "Q", "Y", "Z", "AC", "AD", "B", "AK", "AM", "AO")},
                  **{c: CODES for c in ("AJ", "AL", "AN")}, "J": HOURS, "L": HOURS, "K": MINUTES, "M": MINUTES,
                  "AA": WORKERS}
        some = rng.choice((0.05, 0.3, 0.8))
        for column, values in fields.items():
            if rng.random() < some:
                cells[f"{column}{number}"] = _cell(rng, rng.choice(values))
    for number in (8, 56, 104):
        if rng.random() < 0.8:
            cells[f"AA{number}"] = rng.choice(WORKERS)
    if rng.random() < 0.4:                        # 日合計を、行の合計のすぐ近くに置く(許す幅の境目)
        for at, column in (("AA3", "Y"), ("AB3", "Z")):
            total = sum(_number(cells.get(f"{column}{n}")) for n in range(8, 151) if n not in (55, 103))
            cells[at] = N(repr(total + rng.choice((0, 1e-7, 1e-5, 0.04, 0.06, 0.4))))
    sheets = [Sheet("2026年8月26日_HVC", cells)]
    if rng.random() < 0.2:
        sheets.append(Sheet("2枚目 & <x>", {"A1": "x"}))
    return book_bytes(sheets)


def reason_csv(rng: random.Random) -> bytes:
    lines = ["分類,内訳番号,内訳,備考"] if rng.random() < 0.8 else []
    groups = ("1", "2", "3", "_1", "内訳2", "設備停止", "突発・待ち", "ﾊﾝﾄﾞﾘﾝｸﾞ", "4", "", "作業停止時間内訳_3", "管理ロス")
    for _ in range(rng.randrange(14)):
        cells = [rng.choice(groups), rng.choice((*CODES, "")), rng.choice(("休憩", "段取り", "", '"a,b"', '"x""y"', 'z"z', '"開いたまま'))]
        mark = "\t" if rng.random() < 0.15 else ","
        lines.append(mark.join(cells[:rng.choice((1, 2, 3, 3, 3, 3))] + ["備考"] * rng.choice((0, 0, 1))))
        if rng.random() < 0.1:
            lines.append(rng.choice(("# 覚え書き", "", ",,,", "  ", "// x", "'y", "1,99", "1,99,", "表,x,y", "\ufeff1,5,z")))
    text = rng.choice(("\r\n", "\n")).join(lines) + rng.choice(("", "\r\n"))
    return (text or "#").encode(rng.choice(("utf-8", "utf-8-sig", "cp932")), errors="ignore")


def case(rng: random.Random, folder: Path) -> None:
    folder.mkdir(parents=True)
    names = [f"{n}.xlsx" for n in range(1, rng.choice((1, 1, 2, 3)) + 1)]
    for name in names:
        (folder / name).write_bytes(book(rng))
    option: dict = {"title": "でたらめ", "books": names}
    if rng.random() < 0.7:
        (folder / "停止内訳.csv").write_bytes(reason_csv(rng))
        option["stop_csv"] = "停止内訳.csv"
    if rng.random() < 0.5:
        option["stop_master"] = {name: [[rng.choice((*CODES, "")), rng.choice(("表の名前", "", " 空白 "))]
                                        for _ in range(rng.randrange(4))] for name in ("設備停止", "不稼働", "ハンドリング")}
    if rng.random() < 0.3:
        option["shift_starts"] = {s: rng.choice((0, 420, 900, 1320, 1370, 1410)) for s in ("1直", "2直", "3直")}
    if rng.random() < 0.3:
        option["line"] = rng.choice(("HVC", "A/B", "機側", " "))
    if rng.random() < 0.3:
        option["months"] = [[rng.choice((2026, 2027)), rng.randrange(1, 13), rng.choice(("HVC", "A/B"))]]
    for key in ("exclude_worker_of", "exclude_team_of"):
        if rng.random() < 0.2:
            option[key] = [rng.choice(("1直", "2直", "3直"))]
    (folder / "option.json").write_text(json.dumps(option, ensure_ascii=False), encoding="utf-8")


def check(root: Path, seed: int, count: int) -> list[str]:
    """`root`(一時フォルダ)の中で作って比べる。戻りは違い(空なら一致)。"""
    rng = random.Random(seed)
    cases, want, got = root / "cases", root / "want", root / "got"
    for number in range(count):
        case(rng, cases / f"{number:04d}" / "input")
    done = subprocess.run(["cargo", "run", "--quiet", "--locked", "--example", "golden", "--",
                           "--cases", str(cases), "--out", str(got)],
                          cwd=HERE.parent, capture_output=True, text=True, encoding="utf-8")
    if done.returncode:
        return [done.stdout + done.stderr]
    (root / "work").mkdir()
    guard.protect(root)                           # ここから先は、一時フォルダの外へ書けない
    python_side.prepare(root / "work")
    out = []
    for folder in sorted(cases.iterdir()):
        source = folder / "input"
        option = json.loads((source / "option.json").read_text(encoding="utf-8"))
        python_side.run([source / name for name in option["books"]], option, source, root / "work", want / folder.name)
        out += [f"{folder.name}: {text}" for text in compare.trees(want / folder.name, got / folder.name, show=True)]
    guard.check()
    return out


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--seed", type=int, default=1)
    parser.add_argument("--count", type=int, default=200)
    parser.add_argument("--keep", type=Path, help="違いを調べるとき: 作ったものを残す空のフォルダ")
    args = parser.parse_args(argv)
    with tempfile.TemporaryDirectory(prefix="nippou-random-") as folder:
        root = args.keep.resolve() if args.keep else Path(folder).resolve()
        found = check(root, args.seed, args.count)
    for text in found[:40]:
        print(text)
    print(f"{args.count}とおり: " + (f"違い {len(found)}件" if found else "一致しました"))
    return 1 if found else 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
