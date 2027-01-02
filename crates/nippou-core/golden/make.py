"""正解データを作る

    python golden/make.py                         見本の正解を作り、置いてあるものと比べる(書き換えない)
    python golden/make.py --update                見本と正解を作り直して置き換える
    python golden/make.py --books <フォルダ> --out <フォルダ>
                                                  手元の実物のブックから正解を作る

実物のブックと、そこから作ったものは**リポジトリの中に置けません**(作業者名・納入先が入っているため、
指しても断ります)。画面には冊数だけを出し、中身は出しません。
"""
from __future__ import annotations

import argparse
import json
import shutil
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
CASES = HERE / "cases"

import compare                                                     # noqa: E402
import guard                                                       # noqa: E402
import python_side                                                 # noqa: E402
import samples                                                     # noqa: E402


def write_input(case: samples.Case, folder: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    for name, book in case.books.items():
        (folder / name).write_bytes(book if isinstance(book, bytes) else samples.book_bytes(book))
    option = {"title": case.title, "books": sorted(case.books), **case.option}
    if case.stop_csv is not None:
        (folder / "停止内訳.csv").write_bytes(case.stop_csv.encode(case.stop_csv_encoding))
        option["stop_csv"] = "停止内訳.csv"
    (folder / "option.json").write_bytes(
        (json.dumps(option, ensure_ascii=False, indent=1) + "\n").encode("utf-8"))


def make_case(folder: Path, out: Path, work: Path) -> dict:
    """`folder`(入力)から正解を `out` へ。"""
    option = json.loads((folder / "option.json").read_text(encoding="utf-8"))
    return python_side.run([folder / name for name in option["books"]], option, folder, work, out)


def _inside(path: Path, root: Path) -> bool:
    return path == root or root in path.parents


def _own_books(args, work: Path) -> int:
    books, out = Path(args.books).resolve(), Path(args.out).resolve()
    if not books.is_dir():
        print("ブックのフォルダがありません")
        return 2
    for path, what in ((books, "実物のブック"), (out, "実物から作るもの")):
        if _inside(path, python_side.HERE) or _inside(path, python_side.ROOT):
            print(f"{what}はリポジトリの中に置けません。外のフォルダを指してください")
            return 2
    if _inside(out, books) or _inside(books, out):
        print("出力先は、ブックのフォルダと別にしてください")
        return 2
    if out.exists() and any(out.iterdir()):
        print("出力先が空ではありません。空のフォルダを指してください")
        return 2
    found = sorted(p for p in books.rglob("*.xlsx") if not p.name.startswith("~$"))
    if not found:
        print("ブックが1冊もありません")
        return 2
    option: dict = {"line": args.line}
    if args.stop_csv:
        option["stop_csv"] = str(Path(args.stop_csv).resolve())
    if args.stop_master:
        option["stop_master_file"] = str(Path(args.stop_master).resolve())
    out.mkdir(parents=True, exist_ok=True)
    guard.protect(work, out)
    python_side.prepare(work)
    count = python_side.run(found, option, Path("/"), work, out,
                            name_of=lambda p: p.relative_to(books).as_posix())
    guard.check()
    print(f"ブック {count['books']}冊のうち {count['read']}冊を読みました。"
          f"{count['days']}日ぶん・{count['shifts']}直・ファイル {count['csv']}個")
    if count["read"] < count["books"]:
        print("読めなかった理由は、出力先の 2_pages.json の problems にあります")
    return 0


def _samples(update: bool, work: Path) -> int:
    guard.protect(work, CASES) if update else guard.protect(work)
    python_side.prepare(work)
    bad = 0
    if update:
        shutil.rmtree(CASES, ignore_errors=True)
    for name, case in samples.CASES.items():
        if update:
            write_input(case, CASES / name / "input")
            make_case(CASES / name / "input", CASES / name / "expected", work)
            print(f"{name}: 作りました({case.title})")
            continue
        out = work / "out" / name
        make_case(CASES / name / "input", out, work)
        found = compare.trees(CASES / name / "expected", out, show=True)
        bad += bool(found)
        print(f"{name}: {'違います' if found else '一致'}({case.title})")
        for text in found[:20]:
            print(f"    {text}")
    guard.check()
    if bad:
        print("\n日報(tools/nippou)の動きが、置いてある正解と違います。わざと変えたのなら、\n"
              "  1. python crates/nippou-core/golden/make.py --update で正解を作り直し、差分を目で確かめる\n"
              "  2. 部品(crates/nippou-core)も同じ作業で直す")
    return 1 if bad else 0


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--update", action="store_true", help="見本と正解を作り直す")
    parser.add_argument("--books", help="手元の実物のブックのフォルダ(読むだけ)")
    parser.add_argument("--out", help="--books の正解を書く、リポジトリの外の空のフォルダ")
    parser.add_argument("--line", default="", help="ラインを決める(省くとシートの呼び名から)")
    parser.add_argument("--stop-csv", help="停止内訳.csv(写してから読む)")
    parser.add_argument("--stop-master", help="伝送用ファイル.sqlite3(写してから読む)")
    args = parser.parse_args(argv)
    if bool(args.books) != bool(args.out) or (args.books and args.update):
        parser.error("--books と --out は一緒に指します(--update とは別)")
    with tempfile.TemporaryDirectory(prefix="nippou-golden-") as text:
        work = Path(text).resolve()
        return _own_books(args, work) if args.books else _samples(args.update, work)


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
