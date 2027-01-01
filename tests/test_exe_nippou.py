"""日報(台帳の 日2・日3)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    月ごとの書き出し → 応答の本文・CSV・「済んだ月」の覚えが同じ。書けなかった月は、済んだことにしない
    見るだけの画面(集計・グラフ・締め・内訳番号99・標準作業時間・ロットを探す・共有保存の履歴)→ 画面の HTML・応答の本文・CSV が同じ。ほかのラインの控えも読む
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
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from tests import _exe                                             # noqa: E402

TAKEN = "月ごとの書き出しと、見るだけの画面の計算は exe(Rust)が受け持ちます"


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
        text = re.sub(r'"generated_at": ?"\d\d:\d\d"', '"generated_at": "<時刻>"', self.steady(data.decode("utf-8")))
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

    def page(self, path: str) -> str:
        """画面の HTML(起動ごとに変わる鍵・番号・時刻は消す)。"""
        status, _, data = _exe.http(self.url + path)
        text = self.steady(data.decode("utf-8")).replace(self.token, "<鍵>").replace(self.url, "<URL>")
        self.assertEqual(status, 200, text[:500])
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
            out.append({p.relative_to(self.place).as_posix(): p.read_bytes() for p in sorted((self.place / "一つ目").rglob("*.csv"))})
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


if __name__ == "__main__":
    unittest.main()
