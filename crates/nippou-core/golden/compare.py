"""2つの出力を比べる

    python golden/compare.py <正解のフォルダ> <比べるフォルダ> [--stage 1_cells] [--show]

CSV と txt は**1バイトまで**、json は値で比べます(数は小数の最後の1桁まで同じ)。
ふだんは**値を出しません** ── 実物で比べた画面の写しに、作業者名や納入先が残らないように。
場所(ファイル・行・列の名前)だけを出します。`--show` を付けると値も出ます。
"""
from __future__ import annotations

import argparse
import csv
import io
import json
import sys
from pathlib import Path

BOM = b"\xef\xbb\xbf"


def _files(root: Path) -> dict[str, Path]:
    return {p.relative_to(root).as_posix(): p for p in sorted(root.rglob("*")) if p.is_file()}


def _values(want, got, show: bool) -> str:
    return f": 正解 {want!r} / こちら {got!r}" if show else ""


def _json(want, got, where: str, show: bool) -> list[str]:
    if isinstance(want, dict) and isinstance(got, dict):
        out = []
        for key in [*want, *(k for k in got if k not in want)]:
            # 記号やセルの番地は場所として要る。ほかの鍵は欄の名前
            here = f"{where}.{key}"
            if key not in got:
                out.append(f"{here} がありません")
            elif key not in want:
                out.append(f"{here} が余分です")
            else:
                out += _json(want[key], got[key], here, show)
        return out
    if isinstance(want, list) and isinstance(got, list):
        out = [f"{where} の数が違います: 正解 {len(want)} / こちら {len(got)}"] if len(want) != len(got) else []
        for index, (a, b) in enumerate(zip(want, got)):
            out += _json(a, b, f"{where}[{index}]", show)
        return out
    number = (int, float)
    same_kind = type(want) is type(got) or (
        isinstance(want, number) and isinstance(got, number)
        and not isinstance(want, bool) and not isinstance(got, bool))
    return [] if same_kind and want == got else [f"{where} が違います{_values(want, got, show)}"]


def _bytes(want: bytes, got: bytes, show: bool) -> str:
    """違うところを1つだけ。"""
    if want.startswith(BOM) != got.startswith(BOM):
        return "先頭の BOM が違います"
    if want.replace(b"\r\n", b"\n") == got.replace(b"\r\n", b"\n"):
        return "改行(CRLF / LF)が違います"
    try:
        rows = [list(csv.reader(io.StringIO(raw.decode("utf-8-sig"), newline=""))) for raw in (want, got)]
    except (UnicodeDecodeError, csv.Error):
        return "中身が違います(文字として読めません)"
    if len(rows[0]) != len(rows[1]):
        return f"行の数が違います: 正解 {len(rows[0])} / こちら {len(rows[1])}"
    head = rows[0][0] if rows[0] else []
    for number, (a, b) in enumerate(zip(*rows), start=1):
        if len(a) != len(b):
            return f"{number}行目の列の数が違います: 正解 {len(a)} / こちら {len(b)}"
        for index, (x, y) in enumerate(zip(a, b)):
            if x != y:
                name = head[index] if index < len(head) else ""
                return f"{number}行目 {index + 1}列目「{name}」が違います{_values(x, y, show)}"
    return "値は同じですが、引用符などの書き方が違います"


def trees(want: Path, got: Path, *, stage: str = "", show: bool = False) -> list[str]:
    """違いの一覧。空なら一致。`stage` を渡すと、名前がそれで始まるものだけ。"""
    a, b = ({k: v for k, v in _files(root).items() if k.startswith(stage)} for root in (want, got))
    out = [] if a else ["正解が1つもありません"]
    for name in [*a, *(k for k in b if k not in a)]:
        if name not in b:
            out.append(f"{name} がありません")
        elif name not in a:
            out.append(f"{name} が余分です")
        elif name.endswith(".json"):
            left, right = (json.loads(p.read_text(encoding="utf-8")) for p in (a[name], b[name]))
            out += [f"{name} {text}" for text in _json(left, right, "", show)]
        elif a[name].read_bytes() != b[name].read_bytes():
            out.append(f"{name} {_bytes(a[name].read_bytes(), b[name].read_bytes(), show)}")
    return out


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("want", type=Path)
    parser.add_argument("got", type=Path)
    parser.add_argument("--stage", default="", help="この名前で始まるものだけ(1_cells / 2_pages / 3_summary / 4_stops / csv)")
    parser.add_argument("--show", action="store_true", help="違った値も出す(実物では作業者名などが画面に出ます)")
    args = parser.parse_args(argv)
    found = trees(args.want, args.got, stage=args.stage, show=args.show)
    for text in found[:100]:
        print(text)
    print(f"違い {len(found)}件" if found else "一致しました")
    return 1 if found else 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
