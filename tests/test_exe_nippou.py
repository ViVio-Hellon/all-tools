"""日報(台帳の 日2)を、本物の exe で Rust と Python の両方に受け持たせて比べる

    月ごとの書き出し → 応答の本文・CSV・「済んだ月」の覚えが同じ。書けなかった月は、済んだことにしない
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

TAKEN = "月ごとの書き出しは exe(Rust)が受け持ちます"


@unittest.skipUnless(_exe.find(), "外枠がありません(cd src-tauri && cargo build -p alltools-core)")
class NippouTests(_exe.ExeCase):
    maxDiff = 4000

    def open(self, name: str, python: bool) -> None:
        self.place = self.dir / name
        folders = {n: self.place / n for n in ("app", "access", "ref", "monthly", "sound", "配布設定")}
        for folder in (*folders.values(), self.place / "AllTools" / "data"):
            folder.mkdir(parents=True)
        portal = self.place / "AllTools" / "data" / "user_settings.json"
        portal.write_text(json.dumps({"python_tools": ["nippou"] if python else []}), encoding="utf-8")
        self.env.update(ALLTOOLS_LOCAL_DIR=str(self.place / "AllTools"), ALLTOOLS_SETTINGS_PATH=str(portal), ALLTOOLS_DISTRIBUTION_DIR=str(folders["配布設定"]),
                        LOCALAPPDATA=str(self.place), XDG_DATA_HOME=str(self.place), NIPPOU_APP_DIR=str(folders["app"]), NIPPOU_ACCESS_DIR=str(folders["access"]),
                        NIPPOU_GW_REF_DIR=str(folders["ref"]), NIPPOU_MONTHLY_DIR=str(folders["monthly"]), NIPPOU_SOUND_DIR=str(folders["sound"]),
                        NIPPOU_DIST_DIR=str(folders["配布設定"]), PYTHONIOENCODING="utf-8")
        done = subprocess.run([sys.executable, str(_exe.ROOT / "tests" / "_nippou_months.py"), str(self.place / "二つ目")],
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
        return [path, body, status, json.loads(self.steady(data.decode("utf-8")))]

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
            self.assertNotIn("Python で確かめます", self.log())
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


if __name__ == "__main__":
    unittest.main()
