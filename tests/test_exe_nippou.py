"""日報(台帳の 日2〜日4・日7)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    月ごとの書き出し → 応答の本文・CSV・「済んだ月」の覚えが同じ。書けなかった月は、済んだことにしない
    見るだけの画面(集計・グラフ・締め・内訳番号99・標準作業時間・ロットを探す・共有保存の履歴)→ 画面の HTML・応答の本文・CSV が同じ。ほかのラインの控えも読む
    日報の紙・下見・出力先に残す紙・保存した直と控えの一覧 → HTML と応答の本文が同じ。手元 → 控え → 共有 の順に探す
    VC計算と GW計算 → 応答の本文・印刷画面・VC計算マスタの中身・計算の記録が同じ
    日報入力の画面(計算・検査・保存・新しいページ・時間の割り振り・見張り)→ HTML・応答の本文・手元DB が同じ
    Python の処理に戻す設定 → exe に頼まない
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
from urllib.parse import urlencode

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe, _nippou_desk as desk_data                  # noqa: E402

TAKEN = "月ごとの書き出しと、見るだけの画面・VC計算・GW計算・日報の印刷・共有への保存・日ごとの集計CSV・手元DB と控えへの保存・日報入力の画面 は exe(Rust)が受け持ちます"


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class NippouTests(_exe.ExeCase):
    maxDiff = 4000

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
        end = time.monotonic() + 60
        while time.monotonic() < end:
            found = look()
            if found:
                return found
            time.sleep(0.2)
        self.fail(f"{why}\n{self.log()[-3000:]}")

    def token_of(self):
        text = _exe.http(self.url + "/")[2].decode("utf-8")
        found = re.search(r'token["\']?\s*(?:[:=]|content=)\s*["\']([^"\']{20,})["\']', text)
        return found and found.group(1)

    def log(self) -> str:
        return "".join(p.read_text(encoding="utf-8", errors="replace") for p in sorted(self.place.rglob("*.log")))

    def steady(self, text: str) -> str:
        for shown in (json.dumps(str(self.place), ensure_ascii=False)[1:-1], str(self.place)):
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
            self.assertEqual(TAKEN in self.log(), not python, self.log()[-2000:])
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
            self.assertEqual(bool(re.search(r"push ok \(集計\) \d+件", self.log())), not python, "exe が送ったときだけ残る記録")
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False))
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
            out += [post("save", sheet([1])), self.hand(), post("save", {**sheet([1, 2]), "draft": True}), post("save", sheet([])), post("newpage", sheet([1]))]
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
            self.assertEqual((TAKEN in self.log(), "Python で確かめます" in self.log()), (not python, False), self.log()[-3000:])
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


if __name__ == "__main__":
    unittest.main()
