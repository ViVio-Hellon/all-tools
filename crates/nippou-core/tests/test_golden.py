"""正解データの試験

    cd crates/nippou-core
    python -m unittest discover -s tests

- 日報(tools/nippou)の動きが変わったら落ちる
- 比べる道具が、1バイトの違いも見落とさない
- 共有・実データ・リポジトリに書かない。実物のブックをリポジトリに置かせない
"""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import zipfile
from pathlib import Path

CRATE = Path(__file__).resolve().parent.parent
GOLDEN = CRATE / "golden"
CASES = GOLDEN / "cases"
sys.path.insert(0, str(GOLDEN))
sys.dont_write_bytecode = True

import compare                                                     # noqa: E402
import samples                                                     # noqa: E402


def make(*args, env=None) -> subprocess.CompletedProcess:
    """道具を別のプロセスで動かす(番人は一度立てると外せないため)。"""
    return subprocess.run([sys.executable, str(GOLDEN / "make.py"), *map(str, args)], capture_output=True,
                          text=True, encoding="utf-8", env={**os.environ, "PYTHONIOENCODING": "utf-8", **(env or {})})


def fingerprint(root: Path) -> dict:
    return {p.relative_to(root).as_posix(): (p.stat().st_mtime_ns, hashlib.sha256(p.read_bytes()).hexdigest())
            for p in sorted(root.rglob("*")) if p.is_file()}


class TempCase(unittest.TestCase):
    def setUp(self) -> None:
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = Path(folder.name).resolve()


class 正解と日報(TempCase):
    def test_日報の出力が置いてある正解と同じ(self) -> None:
        before = fingerprint(CASES)
        done = make()
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(done.stdout.count(": 一致("), len(samples.CASES))
        self.assertEqual(fingerprint(CASES), before, "確かめるだけなのに正解を書き換えた")

    def test_正解には見本の数だけ全部の段がある(self) -> None:
        self.assertEqual({p.name for p in CASES.iterdir()}, set(samples.CASES))
        for name in samples.CASES:
            with self.subTest(name):
                expected = CASES / name / "expected"
                self.assertEqual(sorted(p.name for p in expected.iterdir()),
                                 ["1_cells.json", "2_pages.json", "3_summary.json", "4_stops.json", "csv", "month"])

    def test_集計のCSVはBOMとCRLFのまま置いてある(self) -> None:
        """git の改行の変換が効くと、ここで落ちる。"""
        found = list(CASES.glob("*/expected/csv/**/集計*.csv"))
        self.assertGreater(len(found), 20)
        for path in found:
            raw = path.read_bytes()
            self.assertTrue(raw.startswith(compare.BOM), path)
            self.assertTrue(raw.endswith(b"\r\n"), path)

    def test_ふりがなは値に混ざらない(self) -> None:
        cells = json.loads((CASES / "02_ruby/expected/1_cells.json").read_text(encoding="utf-8"))
        found = cells[0]["sheets"][0]["cells"]
        self.assertEqual({ref: found[ref] for ref in ("A1", "E2", "AF8", "AG8", "AA8")},
                         {"A1": "集計", "E2": "機側", "AF8": "用途1", "AG8": "納入先1", "AA8": "作業者1"})

    def test_除く直は3本のCSVすべてに出ない(self) -> None:
        folder = CASES / "08_exclude/expected/csv/HVC/集計/2026.08/26"
        files = list(folder.glob("*.csv"))
        self.assertEqual(len(files), 3)
        for path in files:
            text = path.read_text(encoding="utf-8-sig")
            self.assertNotIn(",1直,", text)
            self.assertIn(",2直,", text)


class 見本は作り物だけ(TempCase):
    def test_置いてあるブックは定義から組み立てたものと同じ(self) -> None:
        """**実物のブックが紛れたら、ここで落ちる。**"""
        self.assertEqual({p.relative_to(CASES).as_posix() for p in CASES.rglob("*.xlsx")},
                         {f"{name}/input/{book}" for name, case in samples.CASES.items() for book in case.books})
        for name, case in samples.CASES.items():
            for book, sheets in case.books.items():
                with self.subTest(f"{name}/{book}"):
                    path = CASES / name / "input" / book
                    if isinstance(sheets, bytes):
                        self.assertEqual(path.read_bytes(), sheets)
                        continue
                    with zipfile.ZipFile(path) as found:
                        self.assertEqual({n: found.read(n) for n in found.namelist()}, samples.book_parts(sheets))

    def test_ブックは見本の置き場所にしか無い(self) -> None:
        outside = [p for p in CRATE.rglob("*.xls*") if CASES not in p.parents and "target" not in p.parts]
        self.assertEqual(outside, [])

    def test_除く人は名前でも理由でも書いていない(self) -> None:
        """「どの直の作業者か」だけを持つ。"""
        for path in CASES.glob("*/input/option.json"):
            option = json.loads(path.read_text(encoding="utf-8"))
            self.assertLessEqual(set(option), {"title", "books", "stop_csv", "line", "shift_starts", "stop_master",
                                               "exclude_worker_of", "exclude_team_of", "months"}, path)
            for key in ("exclude_worker_of", "exclude_team_of"):
                self.assertLessEqual(set(option.get(key, [])), {"1直", "2直", "3直"})


class 比べる道具(TempCase):
    def setUp(self) -> None:
        super().setUp()
        self.want = CASES / "01_basic/expected"
        self.got = self.tmp / "got"
        shutil.copytree(self.want, self.got)
        self.csv = next(self.got.glob("csv/HVC/集計/2026.08/26/集計_*.csv"))

    def found(self, **more) -> list[str]:
        return compare.trees(self.want, self.got, **more)

    def test_同じなら空(self) -> None:
        self.assertEqual(self.found(), [])

    def test_BOMと改行と引用符と値の違いを言い分ける(self) -> None:
        raw = self.csv.read_bytes()
        for changed, word in ((raw[3:], "BOM"), (raw.replace(b"\r\n", b"\n"), "改行"),
                              (raw.replace(b",HVC,", b',"HVC",', 1), "引用符"),
                              (raw.replace(b",3.00,", b",3.01,", 1), "合計重量(t)"),
                              (raw.replace(b",3.00,", b",3.00,,", 1), "列の数"),
                              (raw + raw.splitlines(True)[-1], "行の数")):
            with self.subTest(word):
                self.assertNotEqual(raw, changed)
                self.csv.write_bytes(changed)
                self.assertEqual(len(self.found()), 1)
                self.assertIn(word, self.found()[0])

    def test_ファイルの過不足(self) -> None:
        self.csv.rename(self.csv.with_name("別の名前.csv"))
        self.assertEqual(len(self.found()), 2)

    def test_jsonの数は最後の桁まで見る(self) -> None:
        path = self.got / "3_summary.json"
        value = json.loads(path.read_text(encoding="utf-8"))
        value[0]["total_weight"] += 1e-9
        path.write_text(json.dumps(value), encoding="utf-8")
        self.assertEqual(self.found(), ["3_summary.json [0].total_weight が違います"])

    def test_段を選べる(self) -> None:
        self.csv.write_bytes(b"")
        self.assertEqual(self.found(stage="1_cells"), [])
        self.assertTrue(self.found(stage="csv"))

    def test_正解が空なら一致と言わない(self) -> None:
        (self.tmp / "empty").mkdir()
        self.assertTrue(compare.trees(self.tmp / "empty", self.tmp / "empty"))

    def test_値は頼まれたときだけ画面に出す(self) -> None:
        detail = next(self.got.glob("csv/HVC/集計/2026.08/26/集計明細_*.csv"))
        detail.write_bytes(detail.read_bytes().replace("納入先1".encode(), "納入先9".encode()))
        for show in (False, True):
            out = io.StringIO()
            with contextlib.redirect_stdout(out):
                self.assertEqual(compare.main([str(self.want), str(self.got), *(["--show"] if show else [])]), 1)
            self.assertIn("「納入先」が違います", out.getvalue())
            self.assertEqual("納入先1" in out.getvalue(), show)


class 手元のブック(TempCase):
    """実物の代わりに、作り物を外のフォルダへ置いて確かめる。"""

    def setUp(self) -> None:
        super().setUp()
        self.books, self.out = self.tmp / "books", self.tmp / "out"
        (self.books / "下").mkdir(parents=True)
        shutil.copy(CASES / "01_basic/input/1.xlsx", self.books / "下" / "1.xlsx")
        shutil.copy(CASES / "10_refuse/input/1.xlsx", self.books / "2.xlsx")
        shutil.copy(CASES / "01_basic/input/停止内訳.csv", self.tmp / "停止内訳.csv")

    def test_フォルダを指して正解を作れる(self) -> None:
        before = fingerprint(self.books)
        done = make("--books", self.books, "--out", self.out, "--stop-csv", self.tmp / "停止内訳.csv")
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertIn("2冊のうち 1冊", done.stdout)
        self.assertEqual(compare.trees(CASES / "01_basic/expected", self.out, stage="csv"), [])
        self.assertEqual(fingerprint(self.books), before, "ブックを書き換えた")

    def test_画面に中身を出さない(self) -> None:
        done = make("--books", self.books, "--out", self.out)
        self.assertEqual(done.returncode, 0, done.stderr)
        for word in ("作業者", "納入先", "A000001", "班長"):
            self.assertNotIn(word, done.stdout + done.stderr)

    def test_リポジトリの中と使用中の出力先は断る(self) -> None:
        inside = CRATE / "手元"
        self.out.mkdir()
        (self.out / "前の.txt").write_text("x", encoding="utf-8")
        for books, out in ((self.books, inside), (CASES, self.tmp / "o"), (self.books, self.books / "o"),
                           (self.books, self.out)):
            with self.subTest(out=str(out)):
                self.assertEqual(make("--books", books, "--out", out).returncode, 2)
        self.assertFalse(inside.exists())
        self.assertEqual([p.name for p in self.out.iterdir()], ["前の.txt"])


class 共有に触らない(TempCase):
    def test_置き場所が共有を指していても読まず書かない(self) -> None:
        """日報を使っているPCで動かしたときのつもり。設定も環境変数も「共有」を指しておく。"""
        shared, app = self.tmp / "共有", self.tmp / "app"
        shared.mkdir()
        app.mkdir()
        conn = sqlite3.connect(shared / "梱包資材マスタ.sqlite3")
        conn.execute("CREATE TABLE x (y)")
        conn.commit()
        conn.close()
        (shared / "停止内訳.csv").write_text("分類,内訳番号,内訳\n1,0,共有の名前\n", encoding="utf-8")
        keys = ("gw_reference_dir", "material_master_dir", "transmission_master_dir", "access_dir", "flash_report_dir",
                "report_output_dir", "log_dir", "local_backup_dir")
        (app / "user_config.json").write_text(json.dumps({k: str(shared) for k in keys}), encoding="utf-8")
        before = fingerprint(shared)
        # 設定の名前が合っていること(合っていないと、この試験は何も確かめていない)
        config = (Path(os.environ["ALLTOOLS_TEST_OLD_ROOT"]) / "tools/nippou/nippou/config.py").read_text(encoding="utf-8")
        for key in keys:
            self.assertIn(f'= "{key}"', config)
        self.assertIn('"user_config.json"', config)
        done = make(env={"NIPPOU_APP_DIR": str(app), "NIPPOU_LOCAL_DIR": str(shared), "NIPPOU_GW_REF_DIR": str(shared),
                         "NIPPOU_ACCESS_DIR": str(shared), "NIPPOU_DIST_DIR": str(shared)})
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.assertEqual(fingerprint(shared), before)

    def test_番人は外への書き込みを止めて中への書き込みは通す(self) -> None:
        inside, outside = self.tmp / "in", self.tmp / "out"
        inside.mkdir()
        outside.mkdir()
        (outside / "a.txt").write_text("元", encoding="utf-8")
        code = f"""
import os, shutil, socket, sqlite3, subprocess, sys
sys.path.insert(0, {str(GOLDEN)!r})
import guard
inside, outside = {str(inside)!r}, {str(outside)!r}
guard.protect(inside)
a = os.path.join(outside, "a.txt")
tries = [lambda: open(a, "w"), lambda: open(a, "a"), lambda: open(a, "r+"), lambda: os.remove(a),
         lambda: os.rename(a, os.path.join(inside, "b")), lambda: os.mkdir(os.path.join(outside, "d")),
         lambda: shutil.rmtree(outside), lambda: os.utime(a), lambda: shutil.copy(a, os.path.join(outside, "c")),
         lambda: sqlite3.connect(os.path.join(outside, "x.sqlite3")),
         lambda: sqlite3.connect("file:" + a.replace(os.sep, "/") + "?mode=ro", uri=True),
         lambda: open(os.path.join(inside, "..", "out", "e"), "w"),
         lambda: subprocess.run([sys.executable, "-V"]), lambda: socket.create_connection(("127.0.0.1", 9))]
for n, one in enumerate(tries):
    try:
        one()
    except guard.Refused:
        continue
    sys.exit(f"{{n}} が通った")
assert open(a, encoding="utf-8").read() == "元"
os.makedirs(os.path.join(inside, "x", "y"))
open(os.path.join(inside, "x", "y", "z"), "w").close()
sqlite3.connect(os.path.join(inside, "x.sqlite3")).execute("create table t (a)")
shutil.rmtree(os.path.join(inside, "x"))
assert len(guard.refused) == len(tries)
try:
    guard.check()
except guard.Refused:
    print("ok")
"""
        done = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, encoding="utf-8",
                              env={**os.environ, "PYTHONIOENCODING": "utf-8", "PYTHONUTF8": "1"})
        self.assertEqual((done.returncode, done.stdout.strip()), (0, "ok"), done.stderr)
        self.assertEqual([p.name for p in outside.iterdir()], ["a.txt"])


if __name__ == "__main__":
    unittest.main()
