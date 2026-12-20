"""3日以上放置の直 → 入口の案内 → 直して送ったら消える、を通しで(v4.54.4)

    3日以上たった日報は入口の案内表示される。修正後に案内は消えるかをチェックしてください
"""
from __future__ import annotations

import json
import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from nippou.services import handover  # noqa: E402
from tests._web import HAS_FLASK, SKIP_REASON  # noqa: E402
from tests import test_scenario_shift_flow as flow  # noqa: E402

ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))


@unittest.skipUnless(HAS_FLASK, SKIP_REASON)
class OverdueFlowTests(flow.ScenarioCase):
    def items(self) -> list:
        path = handover.overdue_path()
        return json.loads(path.read_text(encoding="utf-8"))["items"] if path.is_file() else []

    def notice(self):
        """入口が出す案内(このファイルから作るもの)。"""
        from portal import guide_store

        return guide_store.overdue_notice(self.items())

    def tick(self):
        handover._overdue_at = 0.0                    # 2分待たずに見張りを回す
        return self.post("/api/entry/close", {})

    def bad_rows(self) -> dict:
        """休憩(0)が無いのに休憩の時刻が書いてある(画像と同じ直すところ)。"""
        rows = flow.clean_shift_rows("1直", "A")
        first = next(k for k, v in rows.items() if v.get("LOT"))
        rows[first]["break_range"] = "11:00〜12:00"
        return rows

    def test_3日たつと案内が出て_直して送ると消える(self) -> None:
        # 10/5 の1直に直すところを残したまま、共有へ出さずに終わる
        self.start_shift("2026-10-05 07:05", "山田")
        self.at("2026-10-05 14:50")
        res = self.save(self.bad_rows(), draft=True)
        self.assertEqual(res.status_code, 200, res.get_json())

        # 2日後: まだ案内は出ない
        self.opened = None
        self.restart_app()
        self.start_shift("2026-10-07 07:05", "佐藤")
        self.assertEqual(self.items(), [])
        self.assertIsNone(self.notice())

        # 4日後: 開くと入口の案内になる(担当: 山田)
        self.opened = None
        self.restart_app()
        self.start_shift("2026-10-09 07:05", "佐藤")
        got = self.items()
        self.assertEqual([g["key_text"] for g in got], ["2026年10月5日 L-1 1直"], got)
        self.assertIn("担当: 山田", self.notice().text)

        # 直す(休憩の時刻を消す)── 管理者が呼び出して直したのと同じく、その直のページを綺麗にする
        from nippou.db.models import DetailRecord  # noqa: F401
        repo = self.repo()
        header, details = repo.load("2026年10月5日", "L-1", "1直", 1)
        for d in details:
            if getattr(d, "break_range", ""):
                d.break_range = ""
        repo.save(header, details)
        # 見張りが回れば(画面を開き直さなくても)、直すところが無くなった直は案内から外れる
        self.tick()
        self.assertEqual(self.items(), [], "直したのに案内が残っている")
        self.assertIsNone(self.notice())

        # 送っても出ない
        self.push_past()
        self.tick()
        self.assertIsNone(self.notice())


if __name__ == "__main__":
    unittest.main()
