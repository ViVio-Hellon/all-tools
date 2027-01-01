"""直の実績を画面最大化で1画面に収める / 共有保存の履歴の期間 (v3.86.0)

    直 の実績：画面いっぱいにする 大きすぎて見えません
    画面最大化で収まるサイズに表示してください

    共有保存の履歴：期間も選べるようにしてください

【直の実績】推移の絵(720×220)を幅いっぱいに伸ばしていたので、幅 1900px
の画面では1枚が高さ 560px、3枚で画面の2倍を超えていました。左に締めくくり
と表、右に推移を置き、**画面ごとは動かさず**、絵は枠の大きさで描き直します。
ここでは**本物のブラウザ(Chromium)で開いて測ります**(Playwright が無い
環境では飛ばします)。

【共有保存の履歴】期間は上の表の開始日・終了日に付いていくだけでした。
カードの中に開始日・終了日と「今月 / 先月 / 直近7日 / 直近30日」を置きます。
"""
from __future__ import annotations

import re
import sys
import unittest
from datetime import date, timedelta
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from nippou.presenters import push_log  # noqa: E402
from tests._web import HEADERS, WebTestCase  # noqa: E402
from tests._browser import chromium_or_skip  # noqa: E402



class PresetTests(unittest.TestCase):
    """期間をすぐ選ぶボタンの日付(`push_log.period_presets`)。"""

    def spans(self, today: date) -> dict[str, tuple[str, str]]:
        return {p["label"]: (p["start"], p["end"]) for p in push_log.period_presets(today)}

    def test_並びと日付(self) -> None:
        got = push_log.period_presets(date(2026, 9, 25))
        self.assertEqual([p["label"] for p in got], ["今月", "先月", "直近7日", "直近30日"])
        self.assertEqual(self.spans(date(2026, 9, 25)), {
            "今月": ("2026-09-01", "2026-09-25"),
            "先月": ("2026-08-01", "2026-08-31"),
            "直近7日": ("2026-09-19", "2026-09-25"),
            "直近30日": ("2026-08-27", "2026-09-25"),
        })

    def test_1月の先月は去年の12月(self) -> None:
        self.assertEqual(self.spans(date(2027, 1, 3))["先月"], ("2026-12-01", "2026-12-31"))

    def test_うるう年の2月(self) -> None:
        self.assertEqual(self.spans(date(2028, 3, 1))["先月"], ("2028-02-01", "2028-02-29"))

    def test_直近は今日を含めて数える(self) -> None:
        start, end = self.spans(date(2026, 9, 25))["直近7日"]
        self.assertEqual((date.fromisoformat(end) - date.fromisoformat(start)).days + 1, 7)

    def test_30日ある月の30日は今月と直近30日が同じ幅_印は1つ(self) -> None:
        """9月30日は「今月」も「直近30日」も 9/1〜9/30。**2つとも押されて見えない**
        ように、画面は合うもののうち1つだけに印を付ける(日付によって落ちていた)。"""
        spans = self.spans(date(2026, 9, 30))
        self.assertEqual(spans["今月"], spans["直近30日"])
        # 描いたときの印は `PageTests.test_同じ幅のボタンが2つある日も印は1つで描く`、
        # 押したほうに印が移るのは本物のブラウザで(`test_agg_page_browser`)


# 画面の配線(履歴はカードの期間で引く・上の「表示」では引き直さない・濃紺の島の地)は、
# 字を探すのではなく**本物のブラウザで押して確かめます**(`test_agg_page_browser`)。
# 直の実績を枠の大きさで描く(`{ fit: true }`・描き直しの `ResizeObserver`・左右に分ける枠)は、
# 下の `ReviewFitTests` が開いて測っています(どれを外しても測った値で落ちる)。


class PageTests(WebTestCase):
    """集計管理の画面と、期間つきの履歴。"""

    def seed(self) -> None:
        rows = []
        for day in (date(2026, 8, 20), date(2026, 9, 3), date(2026, 9, 20)):
            label = f"{day.year}年{day.month}月{day.day}日"
            rows.append(dict(id=f"r{day.isoformat()}", report_date=label, line="L-1",
                             shift="1直", pages=1, worker="山田", result="送れた",
                             pressed_at=f"{day.isoformat()}T14:50:00", pressed_by="山田"))
        self.repo().add_push_history(rows)

    def test_カードに期間とすぐ選ぶボタンがある(self) -> None:
        body = self.get("/agg").get_data(as_text=True)
        start = re.search(r'id="push-log-start" type="date" value="([\d-]+)"', body)
        end = re.search(r'id="push-log-end" type="date" value="([\d-]+)"', body)
        self.assertIsNotNone(start)
        self.assertIsNotNone(end)
        # 既定は上の表と同じ月初〜当日で、「今月」に印
        self.assertTrue(start.group(1).endswith("-01"))
        pressed = re.findall(r'data-preset="(\w+)"\s+aria-pressed="true"', body)
        self.assertEqual(pressed, ["this_month"])
        self.assertNotIn("期間は上の開始日〜終了日", body)

    def test_選んだ期間だけ出る(self) -> None:
        self.seed()
        got = self.post("/api/agg/push-log", {"start": "2026-09-01", "end": "2026-09-30",
                                             "scope": "line"}).get_json()
        self.assertEqual(len(got["table"]["rows"]), 2)
        self.assertEqual((got["start"], got["end"]), ("2026-09-01", "2026-09-30"))
        got = self.post("/api/agg/push-log", {"start": "2026-08-01", "end": "2026-08-31",
                                             "scope": "line"}).get_json()
        self.assertEqual(len(got["table"]["rows"]), 1)

    def test_同じ幅のボタンが2つある日も印は1つで描く(self) -> None:
        """9月30日は「今月」と「直近30日」が同じ幅。**描いたときから2つとも押されて見えない。**"""
        from datetime import datetime as real_datetime

        from tests.test_scenario_shift_flow import _Now, install_clock

        self.addCleanup(setattr, _Now, "value", _Now.value)
        _Now.value = real_datetime(2026, 9, 30, 10, 0)
        install_clock(self)
        body = self.get("/agg").get_data(as_text=True)
        pressed = re.findall(r'data-preset="(\w+)"\s+aria-pressed="true"', body)
        self.assertEqual(pressed, ["this_month"])

    def test_逆さの期間は断る(self) -> None:
        res = self.post("/api/agg/push-log", {"start": "2026-09-30", "end": "2026-09-01"})
        self.assertEqual(res.status_code, 422)
        self.assertIn("開始日は終了日以前", res.get_json()["error"]["message"])


_MEASURE = """() => {
  const body = document.querySelector('.review__body');
  const charts = [...document.querySelectorAll('#review-charts svg')].map(s => {
    const r = s.getBoundingClientRect();
    const label = s.querySelector('text.label');
    const zoom = r.width / s.viewBox.baseVal.width;
    return {bottom: r.bottom, right: r.right, height: r.height, vbw: s.viewBox.baseVal.width,
            label: label ? parseFloat(getComputedStyle(label).fontSize) * zoom : 0};
  });
  return {scroll: body.scrollHeight, client: body.clientHeight,
          page: document.documentElement.scrollHeight, w: innerWidth, h: innerHeight, charts};
}"""


class ReviewFitTests(WebTestCase):
    """**本物のブラウザで直の実績を開いて測る。**

    要求は Flask のテストクライアントへ回します(ポートを開かない)。
    中身は1か月ぶん3直ずつ、直すところも停止もある日です。
    """

    #: 画面最大化したときの見える大きさ(タブやタスクバーを除く)と全画面
    MAXIMIZED = ((1920, 969), (1366, 657), (1280, 913), (1920, 1080))

    @classmethod
    def setUpClass(cls) -> None:
        cls.pw, cls.browser = chromium_or_skip()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.browser.close()
        cls.pw.stop()

    def setUp(self) -> None:
        super().setUp()
        from nippou.db.models import DetailRecord, HeaderRecord
        from nippou.services import summary
        from nippou.work_context import get_context

        repo = self.repo()
        line = get_context().line
        today = self.business_day()
        day = today.replace(day=1)
        while day <= today:
            label = f"{day.year}年{day.month}月{day.day}日"
            for shift, hour in (("1直", "07"), ("2直", "15"), ("3直", "22")):
                key = dict(report_date=label, line=line, shift=shift, page=1)
                rows = [DetailRecord(**key, row_no=n, lot=f"N71{n:02d}T0", kz=hour,
                                     kh=f"{n * 5:02d}", sz=hour, sh=f"{n * 5 + 4:02d}",
                                     con=str(100 + n), wei=str(1200 + n * 90),
                                     s="ｱｲｳｴｵｶｷｸ"[(n + day.day) % 8], th=str(5 + n))
                        for n in range(1, 9)]
                repo.save(HeaderRecord(**key, worker="山田"), rows)
                summary.refresh_shift(repo, label, line, shift)
            day += timedelta(days=1)

    def open(self, width: int, height: int):
        page = self.browser.new_page(viewport={"width": width, "height": height})
        self.addCleanup(page.close)
        errors: list[str] = []
        page.on("pageerror", lambda e: errors.append(str(e)))
        page.route("http://app.test/**", self._forward)
        page.goto("http://app.test/graph/review", wait_until="load")
        page.wait_for_selector("#review-charts svg")
        page.wait_for_timeout(300)
        self.assertEqual(errors, [])
        return page

    def _forward(self, route) -> None:
        req = route.request
        path = req.url.split("http://app.test", 1)[1]
        res = self.client.open(path, method=req.method, headers=HEADERS,
                               data=req.post_data_buffer,
                               content_type=req.headers.get("content-type"))
        try:
            route.fulfill(status=res.status_code, body=res.get_data(),
                          headers={"content-type": res.headers.get("Content-Type", "text/plain")})
        finally:
            res.close()                     # 静的ファイルは開いたまま返ってくる

    def test_推移は1直2直3直で見せる(self) -> None:
        """案B(v4.53.0): 達成の帯・枚数(積み上げ+目標・合計を緑/赤)・重量・稼働率を直ごとに3枚・数値の表。"""
        page = self.open(1920, 969)
        got = page.evaluate("""() => Object.fromEntries([...document.querySelectorAll('#review-charts [data-parts]')]
          .map(f => [f.dataset.parts, {bars: f.querySelectorAll('rect.bar--seg').length,
                                       lines: [...f.querySelectorAll('polyline.line:not(.line--halo):not(.line--target)')]
                                              .map(l => getComputedStyle(l).stroke),
                                       target: f.querySelectorAll('polyline.line--target').length,
                                       values: f.querySelectorAll('text.value:not(.value--in)').length,
                                       ticks: [...f.querySelectorAll('text.label')].map(t => t.textContent),
                                       legend: f.querySelector('.dlg')?.textContent || ''}]))""")
        self.assertEqual(set(got), {"weight", "count", "rate_1直", "rate_2直", "rate_3直"})
        days = self.business_day().day
        for key in ("weight", "count"):
            self.assertGreaterEqual(got[key]["bars"], 2 * days, key)   # 高さ0の段は描かない
            self.assertGreaterEqual(got[key]["values"], 1, f"{key} の合計が棒の上に出ていない")
            for shift in ("1直", "2直", "3直"):
                self.assertIn(shift, got[key]["legend"])
        self.assertEqual(got["count"]["target"], 1)
        # 毎日の合計(日が多くて棒の間が狭い月末は、重ならないよう最後の日だけ)
        self.assertIn(got["count"]["values"], (days, 1), "枚数の絵の合計")
        colors = set()
        for shift in ("1直", "2直", "3直"):
            rate = got[f"rate_{shift}"]
            self.assertEqual(len(rate["lines"]), 1)
            colors |= set(rate["lines"])
            self.assertGreaterEqual(rate["values"], 1, "点の値が出ていない")
            self.assertIn("100", rate["ticks"])
            self.assertNotIn("0", rate["ticks"][:1], "稼働率の目盛りはデータに合わせる(0からでない)")
        self.assertEqual(len(colors), 3, "直ごとに違う色")
        band = page.inner_text(".review-b__band")
        for word in ("今月の累計", "目標", "達成率", "目標に届いた日"):
            self.assertIn(word, band)
        # 表は開いて置く(案Bの見本どおり)・直×日の値
        self.assertTrue(page.evaluate("document.querySelector('.review-b__table').open"))
        # 見本の色: 明るい地・1直は青(ネオンの紫ではない)
        self.assertEqual(page.evaluate("getComputedStyle(document.querySelector('.review-b')).backgroundColor"),
                         "rgb(238, 241, 244)")
        self.assertEqual(page.evaluate("getComputedStyle(document.querySelector('.review-b rect.bar.mark-shift-1')).fill"),
                         "rgb(59, 109, 179)")
        # 段の中に直の値(棒の幅が足りるときだけ。月末で日が多いと棒が細く、入れない)
        wide = page.evaluate("Math.max(...[...document.querySelectorAll('.review-b [data-parts=count] rect.bar')]"
                             ".map(r => +r.getAttribute('width')))")
        inner = page.evaluate("document.querySelectorAll('.review-b text.value--in').length")
        if wide >= 18:
            self.assertGreater(inner, 0, "段の中に直の値")
        else:
            self.assertEqual(inner, 0, "細い棒に値を詰め込まない")
        rows = page.evaluate("[...document.querySelectorAll('.review-b__table tbody tr')].length")
        self.assertEqual(rows, 6)
        # 発光なし
        self.assertEqual(page.evaluate("getComputedStyle(document.querySelector('.review-b rect.bar')).filter"), "none")
        import os
        shot = os.environ.get("ALLTOOLS_SHOT")
        if shot:
            page.screenshot(path=shot)

    def test_目標線は枠いっぱいに引き_届いた日は緑(self) -> None:
        """「目標線も入れてください」(v4.53.1)。目標のCSVがあれば、枠いっぱいの線と「目標 N」。"""
        from unittest.mock import patch

        with patch("nippou.services.targets.of", return_value=2000.0):
            page = self.open(1920, 969)
        got = page.evaluate("""() => { const f = document.querySelector('[data-parts=count]');
          const l = f.querySelector('line.goal-line'); const svg = f.querySelector('svg');
          return {line: !!l, x1: l && +l.getAttribute('x1'), x2: l && +l.getAttribute('x2'),
                  w: svg.viewBox.baseVal.width, label: f.querySelector('text.goal-label')?.textContent || '',
                  hit: f.querySelectorAll('text.value--hit').length,
                  band: document.querySelector('.review-b__band').innerText}; }""")
        self.assertTrue(got["line"], "目標線が無い")
        self.assertGreater(got["x2"] - got["x1"], got["w"] * 0.8, "枠いっぱいに引いていない")
        self.assertEqual(got["label"], "目標 2000")
        self.assertGreater(got["hit"], 0, "目標に届いた日が緑になっていない")
        self.assertIn("達成率", got["band"])
        self.assertNotIn("—", got["band"].split("達成率")[1][:12])
        import os
        if os.environ.get("ALLTOOLS_SHOT_GOAL"):
            page.screenshot(path=os.environ["ALLTOOLS_SHOT_GOAL"])

    def test_画面最大化で1画面に収まる(self) -> None:
        for width, height in self.MAXIMIZED:
            with self.subTest(size=f"{width}x{height}"):
                page = self.open(width, height)
                got = page.evaluate(_MEASURE)
                self.assertLessEqual(got["scroll"], got["client"] + 1,
                                     "中身が画面の高さを超えています(画面ごと動かさない)")
                # 案B(v4.53.0): 枚数・重量 + 稼働率を直ごとに3枚
                self.assertEqual(len(got["charts"]), 5)
                for chart in got["charts"]:
                    self.assertLessEqual(chart["bottom"], height + 0.5)
                    self.assertLessEqual(chart["right"], width + 0.5)
                    # 3枚とも同じ画面に。1枚で画面の半分を超えない
                    self.assertLess(chart["height"], height / 2)
                    # 字は読める大きさ(伸ばしも潰しもしない)
                    self.assertGreaterEqual(chart["label"], 9.5)

    def test_窓の大きさが変わったら描き直す(self) -> None:
        page = self.open(1366, 657)
        before = page.evaluate(_MEASURE)
        page.set_viewport_size({"width": 1920, "height": 1080})
        page.wait_for_timeout(400)
        after = page.evaluate(_MEASURE)
        self.assertNotEqual(before["charts"][0]["vbw"], after["charts"][0]["vbw"])
        self.assertLessEqual(after["scroll"], after["client"] + 1)

    def test_狭い画面では縦に流す(self) -> None:
        page = self.open(900, 800)
        got = page.evaluate(_MEASURE)
        self.assertGreater(got["scroll"], got["client"], "狭い画面は箱の中で縦に流します")
        for chart in got["charts"]:
            self.assertAlmostEqual(chart["height"], 220, delta=1)
            self.assertLessEqual(chart["right"], 900 + 0.5)


if __name__ == "__main__":
    unittest.main()
