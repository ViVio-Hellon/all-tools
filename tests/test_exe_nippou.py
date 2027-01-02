"""日報(台帳の 日2〜日4・日7)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    月ごとの書き出し → 応答の本文・CSV・「済んだ月」の覚えが同じ。書けなかった月は、済んだことにしない
    見るだけの画面(集計・グラフ・締め・内訳番号99・標準作業時間・ロットを探す・共有保存の履歴)→ 画面の HTML・応答の本文・CSV が同じ。ほかのラインの控えも読む
    日報の紙・下見・出力先に残す紙・保存した直と控えの一覧 → HTML と応答の本文が同じ。手元 → 控え → 共有 の順に探す
    VC計算と GW計算 → 応答の本文・印刷画面・VC計算マスタの中身・計算の記録が同じ
    日報入力の画面(計算・検査・保存・新しいページ・時間の割り振り・見張り)→ HTML・応答の本文・手元DB が同じ
    画面の道(外枠・設定・マスタ・取り込み・記録・音・タブ)→ 応答の番号・見出し・本文・残るファイルが同じ
    起動     Python を起こさない・起こし直すと受け持ち直す・ブラウザ版と同時に動かない
    Python の処理に戻す設定 → Python が全部を動かす
"""
from __future__ import annotations

import json
import re
import sqlite3
import subprocess
import sys
import time
import unittest
from datetime import datetime
from pathlib import Path
from urllib.parse import quote, urlencode

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe, _nippou_desk as desk_data                  # noqa: E402

NATIVE = "動かし方: 日報複合ツールの exe の中(Rust)"


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class NippouTests(_exe.ExeCase):
    maxDiff = 4000
    limit = 60

    def open(self, name: str, python: bool, made: str = "_nippou_months.py") -> None:
        self.place = self.dir / name
        folders = {n: self.place / n for n in ("app", "access", "ref", "monthly", "sound", "配布設定")}
        for folder in (*folders.values(), self.place / "AllTools" / "data"):
            folder.mkdir(parents=True)
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.write_text(json.dumps({"python_tools": ["nippou"] if python else []}), encoding="utf-8")
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal), ALLTOOLS_DISTRIBUTION_DIR=str(folders["配布設定"]),
                        LOCALAPPDATA=str(self.place), XDG_DATA_HOME=str(self.place), NIPPOU_APP_DIR=str(folders["app"]), NIPPOU_ACCESS_DIR=str(folders["access"]),
                        NIPPOU_GW_REF_DIR=str(folders["ref"]), NIPPOU_MONTHLY_DIR=str(folders["monthly"]), NIPPOU_SOUND_DIR=str(folders["sound"]),
                        NIPPOU_DIST_DIR=str(folders["配布設定"]), PYTHONIOENCODING="utf-8", COMPUTERNAME="PC-1")
        done = subprocess.run([sys.executable, str(_exe.ROOT / "tests" / made), str(self.place / "二つ目")],
                              capture_output=True, text=True, encoding="utf-8", timeout=120, env=self.env)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        self.local = Path(done.stdout.splitlines()[-1])
        self.launch()

    def launch(self) -> None:
        self.run_ = self.start()
        base = self.run_.wait_for("ready")["url"].split("?")[0].rstrip("/")
        page = _exe.http(base + "/")[2].decode("utf-8")
        mine = {"X-Tool-Token": re.search(r'"token": "([^"]+)"', page).group(1), "Content-Type": "application/json"}
        self.url = json.loads(_exe.http(f"{base}/api/tools/nippou/open", method="POST", headers=mine, body=b"{}")[2])["url"].rstrip("/")
        self.token = self.waited(self.token_of, "日報の画面が出ない")

    def waited(self, look, why: str):
        end = time.monotonic() + self.limit
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}\n{_exe.http(self.url + '/')[2].decode('utf-8', 'replace')[-3000:]}")

    def token_of(self):
        text = _exe.http(self.url + "/")[2].decode("utf-8")
        found = re.search(r'token["\']?\s*(?:[:=]|content=)\s*["\']([^"\']{20,})["\']', text)
        return found and found.group(1)

    def log(self) -> str:
        return "".join(p.read_text(encoding="utf-8", errors="replace") for p in sorted(self.place.rglob("*.log")))

    def steady(self, text: str) -> str:
        for place in {str(self.place.resolve()), str(self.place)}:                                  # Windows の一時フォルダは、短い名前(RUNNER~1)と長い名前の両方で書かれる
            once = json.dumps(place, ensure_ascii=False)[1:-1]
            for shown in (json.dumps(once, ensure_ascii=False)[1:-1], once, place):                 # 文字の中の JSON では、もう一度逃がしてある
                text = text.replace(shown, "<場所>")
        return text

    def get(self, path: str, body=None) -> list:
        status, _, data = _exe.http(self.url + path, method="GET" if body is None else "POST", body=None if body is None else json.dumps(body).encode(),
                                    headers={"X-Tool-Token": self.token, "Content-Type": "application/json"})
        text = re.sub(r'\d{4}([-/])\d\d\1\d\d[ T]\d\d:\d\d:\d\d', "<日時>", self.steady(data.decode("utf-8")))
        text = re.sub(r'"\d{15,}-\d+"', '"<印>"', text)
        text = re.sub(r'"generated_at": ?"\d\d:\d\d"', '"generated_at": "<時刻>"', text)
        return [path, body, status, json.loads(text)]

    def files(self) -> dict:
        return {p.relative_to(self.place).as_posix(): p.read_bytes() for top in ("monthly", "二つ目") for p in sorted((self.place / top).rglob("*")) if p.is_file()}

    def rolled(self) -> list:
        conn = sqlite3.connect(self.local)
        try:
            return conn.execute("SELECT year, month, fingerprint FROM month_rollover ORDER BY year, month").fetchall()
        finally:
            conn.close()

    def one(self, name: str, python: bool) -> list:
        self.open(name, python)
        try:
            self.assertEqual(NATIVE in self.log(), not python, self.log()[-2000:])
            path = "/api/settings/rollover"
            out = [self.get(path), self.get(path, {"month": "x"})]
            # 書き出し先が使えない → 済んだことにしない
            (self.place / "monthly").rmdir()
            (self.place / "monthly").write_text("ふさぐ", encoding="utf-8")
            status, found = self.get(path, {})[2:]
            self.assertEqual((status, found["error"]["code"] if isinstance(found.get("error"), dict) else found.get("code")), (500, "rollover_failed"), found)
            self.assertEqual(self.rolled(), [])
            (self.place / "monthly").unlink()
            out += [self.get(path, {}), self.files(), self.rolled()]
            out += [self.get(path), self.get(path, {}), self.get(path, {"month": "2026-08"}), self.files(), self.rolled()]
            # 2つ目の出力先が使えない → その月は、次にもう一度
            conn = sqlite3.connect(self.local)
            with conn:
                conn.execute("UPDATE daily_header SET content_hash='直した' WHERE report_date LIKE '2026年8月3日%'")
            conn.close()
            kept = self.place / "二つ目"
            kept.rename(self.place / "よけた")
            kept.write_text("ふさぐ", encoding="utf-8")
            status, found = self.get(path, {})[2:]
            self.assertEqual((status, [m["decision"]["label"] for m in found["months"]], [c["ok"] for c in found["second_output"]["copies"]]), (200, ["2026年8月"], [False]), found)
            kept.unlink()
            (self.place / "よけた").rename(kept)
            out += [self.get(path), self.get(path, {}), self.rolled()]
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def test_月ごとの書き出しが_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.one("p", True), self.one("r", False)
        for want, got in zip(by_python, by_rust, strict=True):
            self.assertEqual(want, got)
        months = by_python[2][3]["months"]
        self.assertEqual([m["decision"]["label"] for m in months], ["2026年8月", "2026年9月", "2026年10月"])
        self.assertEqual(months[1]["skipped"], {"中板": 1}, "共有にあって手元に無いページ")
        self.assertEqual(len(by_python[3]), 2 * 4 * 8, "3本と読み方を、2か所に(3ライン×3か月から中板の9月を除く)")
        self.assertEqual(len(by_python[4]), 3)

    def page(self, path: str, wanted: tuple = (200,)) -> str:
        """画面の HTML(起動ごとに変わる鍵・番号・時刻は消す)。"""
        status, _, data = _exe.http(self.url + path, headers={"X-Tool-Token": self.token})
        text = self.steady(data.decode("utf-8")).replace(self.token, "<鍵>").replace(self.url, "<URL>")
        self.assertIn(status, wanted, text[:500])
        text = re.sub(r'(loaded[^"]{0,9}"|loaded_at[^"]{0,9}")\d+\.\d+', r"\1<時計>", text)
        return re.sub(r"\d{1,2}:\d{2}(:\d{2})?|boot[-_a-z]*[\"'=: ]+[\w-]+", "<時刻>", text)

    def views(self, name: str, python: bool) -> list:
        self.open(name, python, "_nippou_views.py")
        try:
            out = [self.page(path) for path in ("/agg", "/graph", "/graph/review", "/standard-time")]
            whole = {"start": "2026-08-01", "end": "2026-10-31"}
            for more in ({}, {"line": "機側"}, {"line": "中板"}, {"line": "無い"}):
                out += [self.get(path, {**whole, **more, **extra}) for path, extra in (
                    ("/api/agg/tables", {}), ("/api/agg/csv", {}), ("/api/graph/dashboard", {"mode": "period"}), ("/api/graph/dashboard", {"with_target": False}),
                    ("/api/graph/history", {}), ("/api/agg/code99", {}), ("/api/agg/code99", {"start": ""}), ("/api/agg/code99/csv", {}))]
            out += [self.get("/api/agg/tables", {"start": "2026-10-05", "end": "2026-10-04"}), self.get("/api/graph/history", {"start": "x", "end": ""})]
            out += self.found(whole)
            out += [self.get("/api/graph/csv", {**whole, **more}) for more in ({}, {"line": "機側"}, {"line": "無い"}, {"start": "2026-08-15", "end": "2026-08-15"}, {"report_date": "2026年8月1日", "start": ""})]
            out.append({p.relative_to(self.place).as_posix(): p.read_bytes() for p in sorted((self.place / "一つ目").rglob("*")) if p.is_file()})
            kept = self.place / "一つ目"
            kept.rename(self.place / "よけた出力先")
            kept.write_text("ふさぐ", encoding="utf-8")
            status, found = self.get("/api/graph/csv", whole)[2:]
            self.assertEqual((status, found["day_count"], bool(found["failed"])), (200, 0, True), found)
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def found(self, whole: dict) -> list:
        """標準作業時間・ロットを探す・共有保存の履歴。表と CSV の両方。"""
        out = []
        for path, bodies in (
            ("/api/standard-time/standards", ({}, {"scope": "all", "group": "worker"}, {"group": "operator", "formulas": True, "packages": 6, "workers": "2"}, {"team": "A", "purpose_code": "h1", "scope": "all"})),
            ("/api/standard-time/works", ({"purpose_code": "H176", "formulas": True}, {"size": "8x1528x3053", "line": "", "team": "A", "only_overrun": True, **whole}, {}, {"size": "8", "start": "x"})),
            ("/api/standard-time/power", tuple({"group": g, "scope": "all", "formulas": True, **whole} for g in ("team", "operator", "worker", "shift", "date", "line")) + ({"start": "2026-11-01", "end": "2026-10-01"},)),
            ("/api/records/lot-search", tuple({"lot": "a0", **whole, "line": line} for line in ("", "*", "機側", "中板")) + ({"lot": "", **whole}, {"lot": "ZZZ", **whole}, {"lot": "A", "line": "無い", **whole})),
            ("/api/agg/push-log", ({**whole}, {"scope": "all", **whole})),
        ):
            out += [self.get(path + more, body) for body in bodies for more in ("", "/csv")]
        shared = self.place / "access" / "日報データ.sqlite3"
        shared.rename(shared.with_name("よけた"))    # 共有が無い → 手元と控えで探す
        out += [self.get(path, body) for path, body in (("/api/records/lot-search", {"lot": "A", "line": "*", **whole}), ("/api/agg/push-log", {"scope": "all", **whole}))]
        return out

    def test_見るだけの画面が_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.views("p", True), self.views("r", False)
        for want, got in zip(by_python, by_rust, strict=True):
            self.assertEqual(want, got)
        last = [r for r in by_python if isinstance(r, list)]
        for path in ("standards", "works", "power"):
            self.assertTrue([r for r in last if r[0].endswith(path) and r[2] == 200 and r[3]["table"]["rows"]], path)
        lots = [r[3] for r in last if r[0] == "/api/records/lot-search" and r[2] == 200]
        self.assertEqual({h["source"] for found in lots for h in found["hits"]}, {"この端末・未送信", "この端末", "共有", "控え", "控え・未送信"})
        self.assertEqual((lots[0]["shared"], lots[-1]["shared"]), ("ok", "missing"))
        self.assertEqual([c for c in [r for r in last if r[0] == "/api/agg/push-log"][1][3]["counts"] if c[0] in ("押した", "うち自動")], [["押した", 4], ["うち自動", 1]])
        shifts = by_python[4 + 8][3]["tables"][1]["rows"]
        self.assertEqual([r[0] for r in shifts if r[0] in ("2026年10月3日", "2026年10月4日")], ["2026年10月3日"] * 2 + ["2026年10月4日"] * 2, "控えに無い集計も作って見せる")
        self.assertEqual([r[13] for r in shifts if r[0] == "2026年10月4日"], ["25", "25"], "分ける前の 99 も、その他に数える")
        self.assertEqual([r[2] for r in by_python[4 + 16:4 + 20]], [404] * 4, "控えの無いライン")
        self.assertGreater(len(by_python[-1]), 8)

    def desk(self, name: str, python: bool) -> list:
        """VC計算(マスタを作る・書く)と GW計算(引く・計算・印刷・記録)。"""
        self.open(name, python, "_nippou_desk.py")
        try:
            out = [self.page(path) for path in ("/vc", "/gw")]
            fields = {"fields": {"thickness": "1.5", "total": "5000"}, "product": "V700"}
            lock = {"password": desk_data.KEY}
            block = {"block": "ためし", "new_product": "新しい品", "new_vcatu": "0.06", "new_vendor": "業者", "insides": "76, 88", "thicknesses": "1, 2"}
            out += [self.get("/api/vc/state"), self.get("/api/vc/quick"), self.get("/api/vc/settings")]
            first = out[2][3]["state"]["products"][0]["name"]
            out += [self.get("/api/vc/" + path, body) for path, body in (
                ("select", {**fields, "product": first}), ("select", fields), ("run", {**fields, "product": first}), ("run", {"fields": {}}), ("run", {"fields": 1}), ("inside", {**fields, "product": first, "inside": "1"}),
                ("quick-block", block), ("quick-block", {**block, "password": "違う"}), ("quick-block", {**block, **lock}), ("quick-block", {**block, **lock}), ("quick-grid", {"block": "ためし", "insides": "99", "thicknesses": "3", **lock}),
                ("quick-grid", {"block": "ためし", "insides": "x", "thicknesses": "3", **lock}), ("quick-block/source", {"block": "ためし", "product": "", **lock}), ("quick-cells/delete", {"block": "ためし", "insides": "99", **lock}),
                ("product/delete", {"product": "新しい品", **lock}), ("quick-block/delete", {"block": "ためし", **lock}))]
            out += [self.get("/api/vc/state"), self.get("/api/vc/settings")]
            out += [self.get("/api/gw/lot", {"lot_no": lot}) for lot in ("a000001", "A000002", "B000001", "Z9", "")]
            out += [self.get("/api/gw/order", {"order_no": order, "vertical_bands": 2}) for order in ("J1", "J2", "J9", "")]
            sheet = {"thickness_mm": 1.5, "width_mm": 1000, "length_mm": 2000, "count": 100, "vertical_bands": 2, "horizontal_bands": 3, "pack_height_mm": 20000, "pallet_weight_kg": 35, "stack_pattern": 1, "band_kind": "シール無", "lot_no": "A000001"}
            def after_second(ask):
                """一覧は秒までの時刻で並ぶ。同じ秒に入るかどうかで並びが変わらないように、次の秒まで待ってから頼む。"""
                time.sleep(1.05 - time.time() % 1)
                return ask()
            out += [after_second(lambda: self.get("/api/gw/calculate", {**sheet, **more})) for more in ({}, {"input_weight_kg": 900, "use_vc": True, "vc_side_a": True, "vc_name_a": "V1"}, {"count": 0}, {"band_kind": "無い"}, {"use_vc": True, "vc_side_a": True, "vc_name_a": "無い"})]
            asked = "&".join(f"{k}={v}" for k, v in sheet.items() if k != "band_kind")
            out += [after_second(lambda: self.page("/report/gw?packs=3&print=1&" + asked)), self.page("/report/gw?count=0"), self.page("/gw/records")]
            out.append(self.get("/api/gw/master"))
            out.append(self.masters())
            out += [re.sub(r"\d\d:\d\d:\d\d", "<時刻>", self.steady(p.read_text(encoding="utf-8-sig"))) for p in sorted(self.place.rglob("GW計算記録*.csv"))]
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def masters(self) -> dict:
        """VC計算マスタの中身(書いた時刻は消す)。"""
        path, = self.place.rglob("VC計算マスタ.sqlite3")
        conn = sqlite3.connect(path)
        try:
            self.assertEqual(conn.execute("PRAGMA integrity_check").fetchone()[0], "ok")
            made = conn.execute("SELECT name, sql FROM sqlite_master ORDER BY name").fetchall()
            return {"形": made, **{name: [[re.sub(r"\d{4}[-/]\d\d[-/]\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?", "<時刻>", str(v)) for v in row] for row in conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')] for name, sql in made if sql and sql.startswith("CREATE TABLE")}}
        finally:
            conn.close()

    def test_VC計算とGW計算が_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.desk("p", True), self.desk("r", False)
        for want, got in zip(by_python, by_rust, strict=True):
            self.assertEqual(want, got)
        answers = [r for r in by_python if isinstance(r, list)]
        self.assertEqual([r[2] for r in answers if r[0].startswith("/api/vc/quick-block")], [403, 403, 200, 400, 200, 200])
        self.assertEqual([r[2] for r in answers if r[0] == "/api/gw/calculate"], [200, 200, 422, 422, 422])
        self.assertEqual(len([t for t in by_python if isinstance(t, str) and t.startswith("時刻")]), 2, "手元と、出力先の記録")

    def papers(self, name: str, python: bool) -> list:
        """紙(見るだけ・残す)・下見・一覧。控えと共有を、順に見えなくする。"""
        self.open(name, python, "_nippou_views.py")
        try:
            day, late = "2026年10月3日", "2026年10月20日"
            sheet = lambda line, shift="1直", on=day, **more: self.page("/report/nippou?" + urlencode({"report_date": on, "line": line, "shift": shift, **more}), (200, 404))  # noqa: E731
            look = lambda line, page=1, on=day: self.get("/api/print/load", {"report_date": on, "line": line, "shift": "1直", "page": page})  # noqa: E731
            out = [self.page("/records"), self.page("/records?" + urlencode({"line": "機側"})), sheet("HVC", page=1), sheet("HVC", page="all"), sheet("HVC", page=9), sheet("HVC", on="x"), look("HVC"), look("HVC", 9)]
            out.append(self.sheets())                                              # 見るだけでは、残さない
            out += [sheet("HVC", page=1, save=1), sheet("HVC", "2直", page="all", save=1), self.sheets()]
            out += [self.get("/api/records/backup?" + urlencode({"line": line})) for line in ("機側", "HVC", "中板")]
            out += [sheet("機側", page="all"), sheet("機側", page=1, save=1, on=late), look("機側"), look("機側", 9), look("中板"), self.sheets()]
            kept, = self.place.rglob("LocalBackup/機側")
            kept.rename(kept.with_name("よけた"))
            out += [sheet("機側", page="all"), look("機側"), self.get("/api/records/backup?" + urlencode({"line": "機側"}))]   # 共有から
            shared = self.place / "access" / "日報データ.sqlite3"
            shared.rename(shared.with_name("よけた"))
            out += [sheet("機側", page=1), look("機側")]                            # どこにも無い
            shared.with_name("よけた").rename(shared)
            (self.place / "一つ目").rename(self.place / "よけた出力先")
            (self.place / "一つ目").write_text("ふさぐ", encoding="utf-8")
            out.append(sheet("HVC", page=1, save=1))                               # 残せなくても、紙は出る
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def sheets(self) -> dict:
        return {p.relative_to(self.place).as_posix(): re.sub(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d", "<日時>", p.read_text(encoding="utf-8")) for p in sorted((self.place / "一つ目").rglob("*.html"))}

    def test_日報の紙と一覧が_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.papers("p", True), self.papers("r", False)
        # 直の終わりまでの残り(あとN分)は、2つの版を順に動かす間に進む
        left = lambda v: re.sub(r"あと\d+分", "あと<分>", v) if isinstance(v, str) else v  # noqa: E731
        for number, (want, got) in enumerate(zip(by_python, by_rust, strict=True)):
            self.assertEqual(left(want), left(got), number)
        by = by_python
        self.assertEqual(["該当するデータが見つかりません" in by[n] for n in (2, 3, 4, 5)], [False, False, True, True])
        self.assertEqual((by[6][3]["found"], by[7][3]["found"], by[8]), (True, False, {}), "見るだけでは残さない")
        self.assertEqual((len(by[11]), len(by[20])), (2, 3), "残すと頼んだ3つだけ")
        self.assertEqual([r[2] for r in by[12:15]], [200, 200, 200])
        self.assertTrue(by[12][3]["shifts"])
        where = [(r[3]["found"], r[3].get("from_backup"), r[3].get("from_shared")) for r in (by[17], by[22], by[25])]
        self.assertEqual(where, [(True, True, False), (True, False, True), (False, None, None)], "控え → 共有 → どこにも無い")


    def books(self) -> dict:
        """共有の日報データ・標準作業時間の中身と、手元DB の送った印・記録(時刻と番号は消す)。"""
        out = {}
        for path, wanted in ((self.place / "access" / "日報データ.sqlite3", ()), (self.place / "access" / "標準作業時間.sqlite3", ()),
                             (self.local, ("daily_header", "packing_report", "sync_log", "push_history", "standard_time_pending", "page_removal"))):
            if not path.exists():
                continue
            conn = sqlite3.connect(path)
            try:
                made = [n for n, in conn.execute("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name") if not wanted or n in wanted]
                for name in made:
                    rows = [[re.sub(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?|\b[0-9a-f]{32}\b|\b[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\b|\d{8}-\d{6}(?=_)", "<毎回>", self.steady(str(v))) for v in row] for row in conn.execute(f'SELECT * FROM "{name}"')]
                    out[f"{path.name}/{name}"] = sorted(rows)
            finally:
                conn.close()
        return out

    def sends(self, name: str, python: bool) -> list:
        """共有へ保存・もう一度・過去ぶんの標準作業時間・直を消す。共有が使えないときは、手元に残す。"""
        self.open(name, python, "_nippou_push.py")
        try:
            push, shared = "/api/settings/push", self.place / "access" / "日報データ.sqlite3"
            out = [self.get(push, {"scope": "previous"}), self.books(), self.get(push, {"scope": "previous"})]
            conn = sqlite3.connect(self.local)
            with conn:                                                             # 同じ物を、もう一度送る
                conn.execute("UPDATE daily_header SET dirty=1, synced_hash=NULL WHERE report_date LIKE '2026年12月%'")
                conn.execute("UPDATE packing_report SET dirty=1, synced_hash=NULL WHERE work_date LIKE '2026年12月%'")
            conn.close()
            shared.rename(shared.with_name("よけた"))                              # 共有が壊れている → 手元に残し、あとで送れる
            shared.write_bytes(b"x" * 5000)
            out.append(self.get(push, {"scope": "previous"}))
            shared.unlink()
            shared.with_name("よけた").rename(shared)
            out += [self.get(push, {"scope": "previous"}), self.books()]
            out += [self.get("/api/standard-time/backfill", {"start": "2026-08-01", "end": "2026-12-31"}), self.books()]
            listed = self.get("/api/settings/removal?" + urlencode({"day": "2026-12-02"}))
            found = self.raw("/api/settings/removal?" + urlencode({"day": "2026-12-02"}))
            self.assertTrue(self.raw("/api/settings/admin", {"enable": True, "password": desk_data.KEY})["admin"])
            gone = self.raw("/api/settings/removal/delete", {"items": found["pages"]})
            ids = gone["ids"]
            shared.rename(shared.with_name("よけた"))
            out += [listed[2], self.raw("/api/settings/removal/shared", {"ids": ids, "remove": True})["error"].replace(str(self.place), "<場所>")]
            shared.with_name("よけた").rename(shared)
            done = self.raw("/api/settings/removal/shared", {"ids": ids, "remove": True})
            out += [{k: done[k] for k in ("done", "skipped", "pending", "error", "rows", "message")}, self.books()]
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def raw(self, path: str, body=None) -> dict:
        return json.loads(_exe.http(self.url + path, method="GET" if body is None else "POST", body=None if body is None else json.dumps(body).encode(),
                                    headers={"X-Tool-Token": self.token, "Content-Type": "application/json"})[2])

    def test_共有へ送るのと消すのが_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.sends("p", True), self.sends("r", False)
        for number, (want, got) in enumerate(zip(by_python, by_rust, strict=True)):
            self.assertEqual(want, got, number)
        by = by_python
        count = lambda book, table: len(book[table])                                # noqa: E731
        self.assertEqual([(r[2], r[3]["failed"], len(r[3]["held"])) for r in (by[0], by[3], by[4])], [(200, 0, 1), (200, 6, 1), (200, 0, 1)], "止まる1直は送らない。壊れた共有へは6ページとも送れない")
        head, rows, works = "日報データ.sqlite3/T_日報ヘッダー_HVC", "日報データ.sqlite3/T_日報明細_HVC", "標準作業時間.sqlite3/T_作業実績"
        for table in (head, rows, works):
            self.assertEqual(by[1][table], by[5][table], "2回送っても増えない")
        self.assertEqual(sum("2026年12月" in str(r) for r in by[1][head]), 6)
        self.assertEqual((by[8], "共有の日報データ" in by[9]), (200, True), by[9])
        self.assertEqual((len(by[10]["done"]), count(by[5], head) - count(by[11], head)), (2, 2), "頼んだ2ページだけ消す")


    def hands(self, name: str, python: bool) -> list:
        """手元DB へ書く: 直す・打ちかけ・直の全部を作り直す・直を消す。控えへ写す・ほかの PC のページを受け取る。"""
        self.open(name, python, "_nippou_push.py")
        try:
            out = [self.hand()]
            self.assertTrue(self.raw("/api/settings/admin", {"enable": True, "password": desk_data.KEY})["admin"])
            key = {"report_date": "2026年12月3日", "line": "HVC", "shift": "1直", "page": 1}
            sheet = lambda lot: {"rows": {"1": {"LOT": lot, "KEN": "10", "CON": "10", "KZ": "07", "KH": "00", "SZ": "10", "SH": "00"}}, "header": {"worker": "乙"}, "checks": {}}  # noqa: E731
            out.append(self.raw("/api/settings/recall", key)["message"])
            for body in (sheet("E0001"), {**sheet("E0002"), "draft": True}):
                found = self.raw("/api/entry/save", body)
                out.append([found.get(k) for k in ("saved", "message", "skipped", "error")])
                self.settled()                     # 1回ずつ写す(続けて直すと、1回にまとまることがある)
            out += [self.raw("/api/settings/rebuild-all", {}).get("message"), self.settled(), self.kept()]
            found = self.raw("/api/settings/removal?" + urlencode({"day": "2026-12-02"}))
            gone = self.raw("/api/settings/removal/delete", {"items": found["pages"][:1]})
            told = re.sub(r"\d{8}-\d{6}", "<毎回>", self.steady(gone["message"]))
            out += [told, self.settled(), self.kept()]
            # 閉じているあいだに、ほかの PC が直した・足した・消した → 次に開いたとき、受け取る
            self._end(self.run_)
            conn = sqlite3.connect(next(self.place.rglob("LocalBackup/HVC/日報入力データ.sqlite3")))
            page = "WHERE report_date='2026年12月3日' AND line='HVC' AND shift='2直'"
            with conn:
                conn.execute(f"UPDATE daily_header SET worker='丙', saved_at='2099-01-01T00:00:00', saved_pc='PC-2', content_hash='よそ' {page}")
                conn.execute(f"UPDATE daily_detail SET lot='F0001' {page} AND row_no=1")
                conn.execute("INSERT INTO page_removal (id, report_date, line, shift, page, removed_at, terminal, rows, content_hash) SELECT 'よそ', report_date, line, shift, page, '2099', 'PC-2', 1, content_hash FROM daily_header WHERE report_date='2026年12月1日' AND line='HVC' AND shift='1直'")
                conn.execute("DELETE FROM daily_header WHERE report_date='2026年12月1日' AND line='HVC' AND shift='1直'")
            conn.close()
            self.launch()
            self.waited(lambda: "'丙'" in str(self.hand()["packing_report"]), "ほかの PC のページが入らない")
            out += [self.settled(), self.kept()]
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False))
            return out
        finally:
            self._end(self.run_)

    def typed(self, name: str, python: bool) -> list:
        """日報入力の画面: 開く・打つ・保存・新しいページ・割り振り・見張り・直の始末・ロットの自動入力・全停入力。いまの直へ書く。"""
        self.open(name, python, "_nippou_entry.py")
        try:
            def sheet(rows, **more):
                cells = lambda n: {"LOT": f"G{n:06}", "KEN": "10", "MAI": "10", "TUT": "1", "CON": "10"}        # noqa: E731
                return {"rows": {str(at): cells(n) for at, n in enumerate(rows, 1)}, "header": {"worker": "乙"}, "checks": {}, **more}

            def even(text):
                return re.sub(r"(あと|から)\d+(分|秒)", r"\1<数>\2", text)      # 2回のあいだに、時計が進む

            def top():
                return even(self.page("/"))

            def shift_key(path):
                answer = self.get(path)
                answer[3]["anchor_standing"].update(minutes_left=0, minutes_over=0)           # 2回のあいだに、時計が進む
                return answer

            def post(what, body):
                path, _, status, found = self.get(f"/api/entry/{what}", body)
                text = re.sub(r"\d{1,2}:\d{2}(:\d{2})?", "<時刻>", json.dumps(found, ensure_ascii=False, sort_keys=True))
                return [path, status, json.loads(even(re.sub(r'("minutes_(?:left|over)": )-?\d+', r"\g<1>0", text)))]

            out = [top(), post("state", sheet([1], row=1, changed="MAI")), post("state", {**sheet([1, 1]), "header": {}}), post("check", sheet([1], name="HdCh1")), post("check", sheet([1], name="無い")),
                   post("mark", sheet([1], key="ex", row=1)), post("save", {**sheet([1]), "silent": True}), post("handover", {"worker": ""}), post("save", sheet([1])), post("handover", {"worker": "乙"}), post("prev-shift-ack", {})]
            out += [post("save", sheet([1])), self.settled(), post("save", {**sheet([1, 2]), "draft": True}), post("save", sheet([])), post("newpage", sheet([1]))]
            times = [f"{n * 10 // 60:02}{n * 10 % 60:02}" for n in range(13)]
            full = sheet(range(1, 13))
            start = {"1直": 7, "2直": 15, "3直": 23}[out[1][2]["shift"]]
            for n, cells in enumerate(full["rows"].values()):
                (a, b), (c, d) = ((f"{(start + int(x[:2])) % 24:02}", x[2:]) for x in times[n:n + 2])
                cells.update(KZ=a, KH=b, SZ=c, SH=d)
            out += [post("newpage", {**full, "confirm": True}), shift_key("/api/shift/key?shift=1%E7%9B%B4&page=2"), top()]
            key = {k: out[1][2][k] for k in ("report_date", "line", "shift")}
            out += [post("save", sheet([20, 21], opened={**key, "page": 1})), post("save", sheet([20, 21], opened={**key, "page": 2})), post("verify", {}), post("verify", sheet([20], opened={**key, "page": 2}))]
            self.assertTrue(self.raw("/api/settings/admin", {"enable": True, "password": desk_data.KEY})["admin"])
            self.assertTrue(self.raw("/api/settings/time-split", {"enabled": True})["enabled"])
            ended = sheet([20], focus_row=1)
            ended["rows"]["1"].update(SZ=f"{(start + 4) % 24:02}", SH="00")       # 最後のロットは、終わりの時刻を打ってから
            out += [post("distribute-lot", ended), post("distribute-times", {"dry_run": True, **sheet([20, 21])}), post("distribute-times", sheet([20, 21]))]
            out += [self.raw("/api/settings/recall", {"report_date": "2026年12月3日", "line": "HVC", "shift": "1直", "page": 1})["message"], post("state", {}), post("newpage", {}), post("start-next", {}), post("pick-shift", {}), top()]
            self.raw("/api/settings/back", {})
            out += [post("lot", {**sheet([1, 2]), "row": at, **more, "rows": {str(at): {"LOT": number}}}) for at, number, more in ((3, "A000001", {}), (1, "A000002", {}), (1, "A000002", {"hiki_no": "1"}), (2, "B000001", {}), (1, "Z999999", {}), (1, "A1", {}), (0, "A000001", {}))]
            out += [self.get("/api/staff/members"), self.get("/api/staff/preselect", {"current": "甲 丙　無", "roster": ["丙", "甲"]}), self.get("/api/staff/apply", {"current": "甲 助", "names": ["丙"], "roster": ["丙", "甲"]}), self.get("/api/formstop/reasons")]
            stop = {"reason": "段取り変更", "worker": "乙"}
            out += [self.get("/api/formstop/execute", body) for body in ({}, {**stop, "worker": ""}, {**stop, "reason": "無い"}, stop, {"code": "イ", "worker": "乙"})]
            out += [post("close", {}), top()]
            out.append(self.settled())
            self.assertEqual((NATIVE in self.log(), "Python で確かめます" in self.log()), (not python, False), self.log()[-3000:])
            return out
        finally:
            self._end(self.run_)

    def test_日報入力の画面が_Rust_と_Python_で同じ(self) -> None:
        # 2回とも同じ直で動くように、直の変わり目のすぐ前なら、過ぎるまで待つ
        now = datetime.now()
        left = min((h * 60 + m - now.hour * 60 - now.minute) % 1440 for h, m in ((0, 0), (7, 0), (15, 0), (22, 50)))
        if left <= 3:
            time.sleep(left * 60 + 5)
        by_python, by_rust = self.typed("p", True), self.typed("r", False)
        for number, (want, got) in enumerate(zip(by_python, by_rust, strict=True)):
            if want != got and isinstance(want, dict):
                want, got = ({k: v for k, v in a.items() if b.get(k) != v} for a, b in ((want, got), (got, want)))
            self.assertEqual(want, got, number)
        codes = [(x[0].rsplit("/", 1)[-1], x[1]) for x in by_python if isinstance(x, list) and isinstance(x[1], int)]
        self.assertEqual([c for c in codes if c[1] != 200], [("check", 400), ("newpage", 422), ("save", 409), ("newpage", 422), ("pick-shift", 409), ("lot", 400)], "断るところは断る")
        self.assertEqual([x[2]["lot"]["state"] for x in by_python if isinstance(x, list) and x[0].endswith("/lot") and "lot" in x[2]], ["filled", "choose", "filled", "filled", "no_lot", "short"])
        self.assertEqual([x[2] for x in by_python if isinstance(x, list) and x[0].endswith("/execute")], [422, 422, 422, 200, 422], "全停は、直に1回だけ")
        self.assertEqual([r[9:13] for r in by_python[-1]["daily_detail"] if r[:3] == ["2026年12月4日", "HVC", "2直"]][:3], [["15", "00", "17", "15"], ["17", "15", "20", "35"], ["20", "35", "22", "50"]], "集計から除く人の直は、時刻が入る")
        self.assertEqual([c for c in codes if "distribute" in c[0]], [("distribute-lot", 200)] + [("distribute-times", 200)] * 2)
        self.assertIn("G000020", str(by_python[-1]["daily_detail"]), "打った行が手元DB に残る")

    def settled(self) -> dict:
        """控えへ写し終わるのを待って、手元DB を読む。"""
        def done():
            conn = sqlite3.connect(self.local)
            try:
                return not conn.execute("SELECT COUNT(*) FROM backup_pending").fetchone()[0]
            finally:
                conn.close()
        self.waited(done, "控えへ写し終わらない")
        return self.hand()

    def hand(self) -> dict:
        return self.tables(self.local)

    def kept(self) -> dict:
        return {p.parent.name: self.tables(p) for p in sorted(self.place.rglob("LocalBackup/*/日報入力データ.sqlite3"))}

    def tables(self, path: Path) -> dict:
        conn = sqlite3.connect(path)
        try:
            made = {name: [[re.sub(r"\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(\.\d+)?(#[\w-]+)?|\b[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}\b|\d{8}-\d{6}(?=_)", "<毎回>", self.steady(str(v))) for v in row]
                           for row in conn.execute(f'SELECT * FROM "{name}" ORDER BY rowid')]
                    for name, in conn.execute("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite%' ORDER BY name").fetchall()}
            return {**made, **{name: [r[1:] for r in made[name]] for name in ("page_removal", "push_history")}}         # 番号は毎回違う
        finally:
            conn.close()

    def test_手元へ書くのと控えが_Rust_と_Python_で同じ(self) -> None:
        by_python, by_rust = self.hands("p", True), self.hands("r", False)
        for number, (want, got) in enumerate(zip(by_python, by_rust, strict=True)):
            if want != got and isinstance(want, dict):
                want, got = ({k: v for k, v in a.items() if b.get(k) != v} for a, b in ((want, got), (got, want)))
            self.assertEqual(want, got, number)
        told, last = [x for x in by_python if not isinstance(x, dict)], by_python[-2]
        self.assertEqual([x[0] for x in told[1:3]], [True, True], told)
        self.assertIn("1ページを消しました", told[-1])
        self.assertIn("E0002", str(last["daily_detail"]))
        self.assertIn("F0001", str(last["packing_report_detail"]), "受け取った直の集計も作り直す")
        self.assertEqual([r[:3] for r in last["daily_header"] if r[0] in ("2026年12月1日", "2026年12月2日")], [["2026年12月1日", "HVC", "2直"], ["2026年12月2日", "HVC", "1直"]], "消した直は、どちらの PC でも戻らない")

    # ---------------------------------------------------------------- 日8: 画面の道
    def plain(self, text: str) -> str:
        """実行のたびに変わる値(時刻・番号・合言葉・宛先)を、決まった字に替える。"""
        text = self.steady(text).replace(self.token, "<合言葉>").replace(self.url, "<宛先>").replace(self.url.split("//")[1], "<宛先>")
        for pattern, to in ((r"\b[A-Z]\d{4}-\d{4}-[0-9A-Z]{3}\b", "<番号>"), (r"_[0-9a-f]{8}\.sqlite3", "_<置き場所の印>.sqlite3"), (r'("created_on": ?")[^"]*', r"\g<1><PC>"), (r"(\d+\$)[\w+/=]{20,}\$[\w+/=]{30,}", r"\1<塩と値>"), (rf'"{self.place.name}"', '"<置き場所>"'), (r"\d{4}([-/年])\d{1,2}([-/月])\d{1,2}日?[ T]\d{1,2}:\d\d(:\d\d)?(\.\d+)?", "<日時>"), (r"(loaded[^\d]{0,12})\d+\.\d+", r"\1<時計>"),
                            (r"\b\d{1,2}:\d\d(:\d\d)?\b", "<時刻>"), (r"(あと|から)\d+(分|秒)", r"\1<数>\2"), (r'("(?:ms|pid|minutes_left|minutes_over|seconds|age_sec|elapsed|uptime_sec)": ?)-?[\d.]+', r"\g<1>0"),
                            (r"(127\.0\.0\.1|localhost):\d+", r"\1:<口>"), (r"_\d{8}_\d{6}", "_<時刻>"), (r"[\d.,]+ ?(KB|MB|秒|ms)", r"<数>\1"), (r'"\d{15,}-\d+"', '"<印>"'),
                            (r"[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}|\b[0-9a-f]{32}\b", "<毎回>")):
            text = re.sub(pattern, to, text)
        return text

    def screens(self, name: str, python: bool) -> tuple:
        """外枠の道・設定・マスタ・取り込み・記録・音・タブ。応答の番号・見出し・本文を、そのまま並べる。"""
        self.open(name, python, "_nippou_push.py")
        out: list = []
        try:
            def do(method: str, path: str, body=None, raw=None, **headers) -> dict:
                head = {"X-Tool-Token": self.token, "X-Tab": "tab-1", "Content-Type": "application/json", **headers}
                status, got, data = _exe.http(self.url + quote(path, safe="/?&=%+"), method=method, headers={k.replace("_", "-"): v for k, v in head.items() if v is not None},
                                              body=raw if raw is not None else None if body is None else json.dumps(body).encode())
                seen = {k: got.get(k) and self.plain(got[k]) for k in ("content-type", "cache-control", "referrer-policy", "x-content-type-options", "location", "content-security-policy", "allow")}
                seen["allow"] = sorted((seen["allow"] or "").split(", "))                                     # Python は並びが毎回違う
                out.append([method, self.plain(path), body and self.plain(json.dumps(body, ensure_ascii=False)), headers, status, seen, self.plain(data.decode("utf-8", "replace"))])
                try:
                    return json.loads(data)
                except ValueError:
                    return {}

            quiet = {"X_Tool_Token": None}
            for path in ("/", "/settings", "/?t=x", "/print", "/nope", "/api/nope", "/settings/", "/api/ui-memory", "/api/health", "/static/js/nope.js", "/static/js/api.js", "/static/js/api.js?v=x", "/sound/無い", "/sound/preview?name=x",
                         "/api/settings/push", "/api/entry/save", "/api/log/event/無い"):
                do("GET", path)
            for path in ("/", "/settings", "/api/settings/state", "/report/nippou?line=HVC", f"/report/nippou?line=HVC&t={self.token}", "/api/settings/state?t=x", "/api/health", "/api/ui-memory", "/static/css/base.css", "/api/alive"):
                do("GET", path, **quiet)
            for path in ("/api/settings/state", "/", "/report/gw?count=0"):
                do("GET", path, Sec_Fetch_Site="cross-site")
                do("GET", path, Host="example.com")
            do("HEAD", "/settings")
            do("HEAD", "/api/settings/state")
            do("OPTIONS", "/api/settings/state")
            for path in ("/", "/api/settings/state", "/nope", "/api/nope", "/settings"):
                do("POST", path, {})
            do("PUT", "/api/entry/save", {})
            do("DELETE", "/api/ui-memory")
            for body in ({"set": {"nippou.x": "かきかけ <b>"}}, {"set": {"ちがう": "x"}}, {"set": 5}, [], {"set": {}, "remove": ["nippou.x"]}):
                do("POST", "/api/ui-memory", body)
            do("POST", "/api/ui-memory", raw=b"{")
            # タブ
            for path, body in (("claim", {"tab": "tab-1"}), ("ping", {"tab": "tab-1"}), ("claim", {"tab": "tab-2"}), ("ping", {"tab": "tab-2"}), ("take", {"tab": "tab-2"}), ("ping", {"tab": "tab-1"}), ("hide", {"tab": "tab-2"}), ("release", {"tab": "tab-2"}), ("claim", {}), ("take", {"tab": "tab-1"})):
                do("POST", f"/api/tab/{path}", body)
            # 音
            for path in ("/api/sound/state", "/api/sound/cues", "/api/sound/due", "/api/sound/due?client=a"):
                do("GET", path)
            # 管理者・設定・配布設定
            here, sent = str(self.place), lambda path, body=None: do("POST", "/api/settings/" + path, {} if body is None else body)                        # noqa: E731
            for body in ({"enable": True}, {"enable": True, "password": "ちがう"}, {"enable": True, "password": desk_data.KEY}):
                sent("admin", body)
            (self.place / "新しい出力先").mkdir()
            for body in ({"values": {"report_output_dir": here + "/新しい出力先"}}, {"values": {"report_output_dir": here + "/新しい出力先"}, "password": desk_data.KEY}, {"values": {"無い": "x"}, "password": desk_data.KEY}, {}, {"values": {"monthly_dir": here + "/無い/所"}, "password": desk_data.KEY}):
                sent("paths", body)
            sent("paths/recheck")
            sent("access-rights")
            sent("sync-shift")
            for path in ("/api/settings/state", "/api/settings/db-keys", "/api/settings/db-keys?all=1", "/api/settings/empty-pages", "/api/settings/page", "/api/settings/rollover", "/api/settings/rebuild-all", "/api/settings/push/plan", "/api/progress",
                         "/api/settings/line-rename", "/api/settings/accdb-copy", f"/api/fs/list?path={here}", "/api/fs/list?path=無い", "/settings", "/settings?tab=paths", "/settings?tab=master", "/settings?tab=nope"):
                do("GET", path)
            for path, body in (("time-split", {"enabled": True}), ("time-split-factors", {"text": "x"}), ("csv-maker", {"enabled": False}), ("csv-check", {"enabled": False}), ("gw-record-format", {"format": "x"}),
                               ("line-targets/template", None), ("line-targets/reload", None), ("stop-reasons/template", None), ("stop-reasons/reload", None), ("import/template", None), ("import/preview", {"path": here}), ("import/apply", {"path": here}),
                               ("distribution/export", {"items": ["report_output_dir", "monthly_dir"], "password": desk_data.KEY}), ("distribution/export", {"items": []}), ("distribution/reapply", {}), ("distribution/remove", {"password": desk_data.KEY}),
                               ("recall", {"report_date": "2026年12月3日", "line": "HVC", "shift": "1直", "page": 1}), ("page", {"page": 1}), ("page", {"page": 9}), ("page", {"page": "x"}), ("back", None), ("backfill", {"report_date": "2026年12月2日", "line": "HVC", "shift": "3直", "note": "わけ"}), ("back", None),
                               ("backfill", {}), ("restore-shift", {}), ("empty-pages/delete", {"keys": []}), ("line-rename", {}), ("accdb-copy", {"source": here + "/無い.accdb"}), ("rebuild-summary", {"start": "2026-12-01", "end": "2026-12-04"})):
                sent(path, body)
            # マスタ(見る・直す・足す・消す)。鍵を開けてから
            do("GET", "/api/master/browse")
            files = ("transmission", "gw_material", "無い")
            for file in files:
                do("GET", f"/api/master/browse?file={file}&table=作業停止時間内訳_1")
            for body in ({"password": "ちがう"}, {"password": desk_data.KEY}):
                do("POST", "/api/master/unlock", body)
            page = do("GET", "/api/master/browse?file=transmission&table=作業停止時間内訳_1")
            first, second = (row[page["row_key"]] for row in page["page"]["rows"][:2])
            for path, body in (("row/add", {"file": "transmission", "table": "作業停止時間内訳_1", "values": {"管理番号": 3, "内訳": "足した", "内訳番号": "9"}}), ("row/save", {"file": "transmission", "table": "作業停止時間内訳_1", "key": first, "values": {"内訳": "直した"}}),
                               ("row/delete", {"file": "transmission", "table": "作業停止時間内訳_1", "key": second}), ("row/delete", {"file": "transmission", "table": "無い", "key": second}), ("column/add", {"file": "transmission", "table": "作業停止時間内訳_2", "name": "足した列"}), ("row/save", {})):
                do("POST", "/api/master/" + path, body)
            # テストモード・集計CSV との見比べ
            for body in ({"active": True}, {"active": True, "password": desk_data.KEY}, {"active": False}):
                do("POST", "/api/test-mode", body)
            do("GET", "/api/test-mode")
            do("POST", "/api/records/csv-check", {"keys": [{"report_date": "2026年12月1日", "line": "HVC", "shift": "1直"}, {"report_date": "2026年10月3日", "line": "機側", "shift": "1直"}]})
            # 画面の不具合・記録
            fault = {"message": "こわれた <b>\n2行目", "source": "a.js", "line": 3, "col": 7, "page": "/", "stack": "Error\n  at x"}
            for body in (fault, {**fault, "message": "あ" * 1200, "stack": "", "line": "x" * 20}, {}, []):
                do("POST", "/api/log/client", body)
            found = do("GET", "/api/log/events")
            out.append([[self.plain(str(e.get(k))) for k in ("kind", "label", "message", "screen", "status")] for e in (found.get("events") or found.get("rows") or [])])
            do("POST", "/api/log/csv", {})
            # 終わり方の返事(止めない)・ふさがった出力先
            for body in ({"check": True}, {"check": True, "force": True}):
                do("POST", "/api/shutdown", body)
            do("POST", "/api/shutdown", {"check": True}, X_Tool_Token="x")
            # 壊れた設定
            config, = self.place.rglob("user_config.json")
            kept = config.read_bytes()
            config.write_text("{こわれた", encoding="utf-8")
            do("GET", "/settings")
            sent("csv-maker", {"enabled": True})
            config.write_bytes(kept)
            do("GET", "/settings")
            self.assertEqual(NATIVE in self.log(), not python, self.log()[-2000:])
            out.append({p.relative_to(self.place).as_posix(): self.plain(p.read_text(encoding="utf-8-sig", errors="replace")) for p in sorted(self.place.rglob("*")) if p.suffix in (".json", ".csv", ".txt") and p.is_file() and "log" not in p.as_posix().lower() and "AllTools" not in p.parts})
            return out
        finally:
            self._end(self.run_)

    def test_画面の道がPythonと1字も違わない(self) -> None:
        by_python, by_rust = self.screens("hp", True), self.screens("hr", False)
        self.assertEqual(len(by_python), len(by_rust))
        for number, (want, got) in enumerate(zip(by_python, by_rust)):
            with self.subTest(number=number, what=str(want[:4] if isinstance(want, list) else "残ったファイル")[:200]):
                if isinstance(want, list) and len(want) == 7 and isinstance(want[-1], str):
                    self.assertEqual(want[:-1], got[:-1])
                    self.assertEqual(want[-1].splitlines(), got[-1].splitlines())
                else:
                    self.assertEqual(want, got)
        codes = {(x[0], x[1].split("?")[0], x[4]) for x in by_python if isinstance(x, list) and len(x) == 7}
        for wanted in (("GET", "/settings", 200), ("POST", "/api/settings/recall", 200), ("POST", "/api/master/row/save", 200), ("POST", "/api/settings/distribution/export", 200)):
            self.assertIn(wanted, codes)

    def test_Pythonを起こさない(self) -> None:
        """Python が動かない PC でも、日報は動く。終えたら後始末をする。"""
        self.env["NIPPOU_PYTHON"] = str(self.dir / "無い-python")
        self.open("alone", False)
        code, text = self.call("--stop")
        self.assertEqual(code, 0, text)
        self._end(self.run_)
        self.assertIn("終了しました(デスクトップ版)", self.log())
        self.assertNotIn("Traceback", self.log())

    def test_起こし直すと受け持ち直す(self) -> None:
        self.open("again", False, "_nippou_push.py")
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        try:
            for tools in (["nippou"], []):                                   # Python の処理に戻す → また exe に
                portal.write_text(json.dumps({"python_tools": tools}), encoding="utf-8")
                health = lambda: json.loads(_exe.http(self.url + "/api/health")[2])                                    # noqa: E731
                before, asked = health()["uptime_sec"], time.monotonic()
                self.assertEqual(_exe.http(self.url + "/__alltools__/restart", method="POST", headers={"X-Tool-Token": self.token})[0], 200)
                self.waited(lambda: (now := health()).get("ready") and now["uptime_sec"] < before + (time.monotonic() - asked) - 0.5, "起き直さない")
                self.token = self.waited(self.token_of, "画面が出ない")
                self.assertEqual(self.log().count(NATIVE), 1 if tools else 2)
                self.assertTrue(self.raw("/api/settings/db-keys?all=1")["keys"], "前の日報が見えない")
        finally:
            self._end(self.run_)

    def test_ブラウザ版と同時に動かない(self) -> None:
        tool = _exe.ROOT / "tools" / "nippou"
        self.open("s", False)
        where = self.env
        look = "import sys, launch_guard as g; "
        try:
            said = subprocess.run([sys.executable, "-c", look + "print(g.desktop_running())"], cwd=tool, capture_output=True, text=True, env=where)
            self.assertEqual(said.stdout.strip(), "True", "ブラウザ版から見えない" + said.stderr)
        finally:
            self._end(self.run_)
        keep = subprocess.Popen([sys.executable, "-c", look + "print(g.hold_desktop_lock(), flush=True); sys.stdin.read()"], cwd=tool, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=where)
        try:
            self.assertEqual(keep.stdout.readline().strip(), "True")
            self.limit = 8
            with self.assertRaises(AssertionError) as found:
                self.launch()
            self.assertIn("動いています", str(found.exception))
        finally:
            self.limit = 60
            keep.communicate("")
            self._end(self.run_)


if __name__ == "__main__":
    unittest.main()
