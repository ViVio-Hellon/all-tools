"""案内表示 ── 日報複合ツール全体の機能(入口・大設定 ── 1.5.104)

    日報をアクセス権限で表示していないラインにたいして何も表示できなくなっている
    日報の機能ではなく all-tools 全体の機能として扱って
    大設定で 案内表示マスタの編集をできるようにし、案内は日報をアクセス権限で非表示していても表示できるように

表は共有の DB(既定 梱包資材マスタ)の「案内表示」。ラインは大設定 → アクセス権限の表。直の時刻は同じ
フォルダの伝送用ファイルの「時間用」(無ければ既定)。押した記録は 共有の DB のフォルダ\\案内の確認\\<ライン>\\。
2026-11-09 は月曜。既定の直: 1直 7:00〜15:00 / 2直 15:00〜22:50 / 3直 22:50〜7:00。
"""
from __future__ import annotations

import os
import shutil
import sqlite3
import unittest
from datetime import date, datetime
from pathlib import Path
from typing import Optional
from unittest import mock

import tests  # noqa: F401  (一時フォルダへ向ける)

from portal import guide_notice as rule
from portal import guide_store, user_settings
from tests.test_web import Base

SHARE = Path(os.environ["ALLTOOLS_SHARED_DB_DIR"])
MON, TUE, WED, THU, FRI, SAT, SUN = 9, 10, 11, 12, 13, 14, 15


def at(day: int, hour: int, minute: int = 0) -> datetime:
    return datetime(2026, 11, day, hour, minute) if day <= 30 else datetime(2026, 12, day - 30, hour, minute)


def label(day: int) -> str:
    return rule.report_date(at(day, 0).date())


def row(**kw):
    return {**rule.FIRST_ROW, **kw}


class RuleTests(unittest.TestCase):
    def hits(self, rows, now, *, line="機側", acked=(), since=None):
        slots = rule.shift_slots(rule.DEFAULT_TIMES, now)
        return [(h.notice.id, h.slot.report_date, h.slot.shift, h.carried)
                for h in rule.due_all(rule.parse(rows), line=line, now=now, slots=slots,
                                      acked=acked, since=since)]

    def test_機側の2直の始まりに出る_ほかのライン_ほかの直では出ない(self) -> None:
        self.assertEqual(self.hits([row()], at(MON, 15, 1)), [("計量器の点検", label(MON), "2直", False)])
        self.assertEqual(self.hits([row()], at(MON, 15, 1), line="L-1"), [])
        self.assertEqual(self.hits([row(過ぎても出す=0)], at(MON, 9)), [])

    def test_3直は始めた日(self) -> None:
        self.assertEqual(self.hits([row(直="3直")], at(TUE, 3)), [("計量器の点検", label(MON), "3直", False)])

    def test_時間用の行を読む(self) -> None:
        times = rule.shift_times([{"直": "2", "開始": "15:10", "終了": "23:00"}, {"直": "x", "開始": "1"}])
        self.assertEqual(times["2直"][0].strftime("%H:%M"), "15:10")
        self.assertEqual(times["1直"], rule.DEFAULT_TIMES["1直"])

    def test_選べる値以外は断る(self) -> None:
        self.assertIn("注意 ・ 警告 ・ 案内", rule.problem_of({"色": "紫"}))
        self.assertEqual(rule.problem_of({"色": "警告", "曜日": "月水金"}), "")


class StoreCase(Base):
    """共有の DB に案内表示の表がある入口。この端末(TEST-PC)のラインは機側(大設定)。"""

    line = "機側"

    def setUp(self) -> None:
        super().setUp()
        guide_store.reset()
        self.addCleanup(guide_store.reset)
        # 日報の設定(この PC の日報のライン)は試験の一時フォルダへ(本物の手元を読まない)
        self.nippou_local = SHARE.parent / "nippou_local"
        shutil.rmtree(self.nippou_local, ignore_errors=True)
        env = mock.patch.dict(os.environ, {"NIPPOU_LOCAL_DIR": str(self.nippou_local)})
        env.start()
        self.addCleanup(env.stop)
        user_settings.update({guide_store.KEY_LINE: self.line or None})
        self.addCleanup(user_settings.update, {guide_store.KEY_LINE: None})
        local = guide_store.app_config.local_dir("data") / "guide_notice.sqlite3"
        if local.exists():
            local.unlink()
        records = SHARE / guide_store.RECORD_DIR
        shutil.rmtree(records, ignore_errors=True)
        for name in guide_store.TRANSMISSION_NAMES:
            (SHARE / name).unlink(missing_ok=True)
        self.when = at(MON, 6)
        # 押した時刻(`record`)も試験の時計で ── 本物の時計だと、月が変わった日に押した記録が別の月の
        # CSV へ入り、試験の月を読む「押した」に見つからず「押しても出続ける」になった(12月に落ちた)
        for name in ("due_now", "checks", "record"):
            real = getattr(guide_store, name)
            patcher = mock.patch.object(
                guide_store, name,
                side_effect=lambda *a, _real=real, **kw: _real(*a, **{**kw, "now": kw.get("now") or self.when}))
            patcher.start()
            self.addCleanup(patcher.stop)

    def rows(self, *rows: dict, seen: datetime = datetime(2026, 11, 8, 6, 0)) -> None:
        """表の中身をこの行にする。案内は `seen`(既定: 前の日曜の朝)に作った。"""
        path = guide_store.shared_path()
        guide_store.ensure_table(path)
        conn = sqlite3.connect(path)
        conn.execute(f'DELETE FROM "{rule.TABLE}"')
        for r in rows:
            values = {**rule.FIRST_ROW, **r}
            conn.execute(f'INSERT INTO "{rule.TABLE}" ({", ".join(chr(34) + k + chr(34) for k in values)})'
                         f' VALUES ({", ".join("?" * len(values))})', list(values.values()))
        conn.commit()
        conn.close()
        guide_store.reset()
        guide_store.first_seen(rule.parse(rows and [{**rule.FIRST_ROW, **r} for r in rows]), seen)

    def shown(self, when: datetime):
        self.when = when
        body = self.get("/api/notice/due").get_json()
        if not body["notice"]:
            return None
        return (body["notice"]["id"], body["report_date"], body["shift"], body["carried"])

    def press(self, when: datetime, worker: str = "山田"):
        got = self.shown(when)
        self.assertIsNotNone(got, f"{when} に出るものが無い")
        res = self.post("/api/notice/ack", {"id": got[0], "worker": worker,
                                            "report_date": got[1], "shift": got[2]})
        self.assertEqual(res.status_code, 200, res.get_json())
        return got

    def queue(self, when: datetime) -> list:
        out = []
        for _ in range(10):
            if self.shown(when) is None:
                return out
            out.append(self.press(when))
        self.fail("押しても出続ける")

    def csv_text(self, line: str = "機側") -> str:
        files = sorted((SHARE / guide_store.RECORD_DIR / line).glob("*.csv"))
        return "".join(p.read_text(encoding="utf-8-sig") for p in files)


class StoreTests(StoreCase):
    def test_表が無ければ作り_頼まれた案内を入れる_2直に出る(self) -> None:
        body = self.get("/api/notice/settings").get_json()
        self.assertEqual([r["ID"] for r in body["rows"]], ["計量器の点検"])
        self.assertEqual(body["line"]["line"], "機側")
        self.assertEqual(body["line"]["origin"], "大設定")
        guide_store.first_seen(rule.parse([rule.FIRST_ROW]), at(MON, 6))
        self.when = at(MON, 15, 1)
        got = self.get("/api/notice/due").get_json()
        self.assertEqual(got["notice"]["text"], "計量器の点検を行ってください")
        self.assertEqual(got["notice"]["button"], "点検済み")
        self.assertEqual(got["roster"], [], "名簿が無ければ空(打てる)")

    def test_名前が無ければ押せない_押せば共有に記録_消せばまた出る(self) -> None:
        self.rows({"ID": "点検"})
        got = self.shown(at(MON, 15, 1))
        res = self.post("/api/notice/ack", {"id": "点検", "report_date": got[1], "shift": "2直"})
        self.assertEqual(res.status_code, 422)
        self.press(at(MON, 15, 1))
        self.assertIsNone(self.shown(at(MON, 15, 2)))
        text = self.csv_text()
        self.assertIn("報告日,直,ライン,案内,押した人,押した時刻,PC,押した直", text)
        self.assertIn(f"{label(MON)},2直,機側,点検,山田", text)
        for p in (SHARE / guide_store.RECORD_DIR / "機側").glob("*.csv"):
            p.unlink()
        self.assertIsNotNone(self.shown(at(MON, 15, 3)), "CSV を消すとまた出る")

    def test_共有に届かなければこの端末の記録で決める(self) -> None:
        self.rows({"ID": "点検"})
        self.press(at(MON, 15, 1))
        with mock.patch.object(guide_store, "_shared_acks", return_value=None):
            self.assertIsNone(self.shown(at(MON, 15, 2)))

    def test_ラインはアクセス権限の表からも決まる(self) -> None:
        user_settings.update({guide_store.KEY_LINE: None})
        conn = sqlite3.connect(guide_store.shared_path())
        conn.execute('CREATE TABLE "アクセス権限" ("ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)')
        conn.execute('INSERT INTO "アクセス権限" VALUES (\'\', \'TEST-PC\', \'機側,mode:field\', 1)')
        conn.execute('INSERT INTO "アクセス権限" VALUES (\'\', \'OTHER-PC\', \'L-1\', 1)')
        conn.commit()
        conn.close()
        guide_store.reset()
        choice = guide_store.terminal_line()
        self.assertEqual((choice.line, choice.origin), ("機側", "アクセス権限"))

    def test_日報を使わないラインもアクセス権限で決まる(self) -> None:
        """「日報非表示のラインは案内が出ません」(1.5.109)。コイル・大板小板もラインとして読む。"""
        for line in ("コイル", "大板小板"):
            with self.subTest(line=line):
                user_settings.update({guide_store.KEY_LINE: None})
                conn = sqlite3.connect(guide_store.shared_path())
                conn.execute('DROP TABLE IF EXISTS "アクセス権限"')
                conn.execute('CREATE TABLE "アクセス権限" ("ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)')
                conn.execute('INSERT INTO "アクセス権限" VALUES (\'\', \'TEST-PC\', ?, 1)', (f"{line},mode:field",))
                conn.commit()
                conn.close()
                guide_store.reset()
                self.assertEqual(guide_store.terminal_line().line, line)
                self.rows({"ID": "点検", "ライン": line})
                self.assertIsNotNone(self.shown(at(MON, 15, 1)))

    def access(self, *rows: tuple[str, str], where: Optional[Path] = None) -> None:
        """アクセス権限の表をこの行にする((PC名, 権限) の並び)。大設定のラインは消す。"""
        user_settings.update({guide_store.KEY_LINE: None})
        path = where or guide_store.shared_path()
        conn = sqlite3.connect(path)
        conn.execute('DROP TABLE IF EXISTS "アクセス権限"')
        conn.execute('CREATE TABLE "アクセス権限" ("ログインID" TEXT, "PC名" TEXT, "権限" TEXT, "有効" INTEGER)')
        conn.executemany('INSERT INTO "アクセス権限" VALUES (\'\', ?, ?, 1)', rows)
        conn.commit()
        conn.close()
        guide_store.reset()

    def test_日報のラインが先_コイルが並んでいても決まる(self) -> None:
        """1.5.109 で コイル もラインにしたので、L-1 の PC の行に コイル もあると決まらなくなっていた。"""
        self.access(("TEST-PC", "L-1,コイル,mode:field"))
        self.assertEqual(guide_store.terminal_line().line, "L-1")
        self.access(("TEST-PC", "L-1"), ("TEST-PC", "機側"))
        self.assertEqual(guide_store.terminal_line().line, "")
        self.assertIn("2つ以上", guide_store.terminal_line().why)
        self.access(("TEST-PC", "コイル,大板小板"))
        self.assertEqual(guide_store.terminal_line().line, "")

    def test_アクセス権限が伝送用ファイルにあっても読む(self) -> None:
        """日報は伝送用ファイル → 梱包資材マスタ の順にアクセス権限を探す。入口も同じフォルダの伝送用ファイルを見る。"""
        conn = sqlite3.connect(guide_store.shared_path())
        conn.execute('DROP TABLE IF EXISTS "アクセス権限"')
        conn.commit()
        conn.close()
        self.access(("TEST-PC", "NS1"), where=SHARE / "伝送用ファイル.sqlite3")
        self.assertEqual(guide_store.terminal_line().line, "NS1")

    def test_アクセス権限で決まらなければ日報の設定のライン(self) -> None:
        """日報の設定画面でラインを決めた PC(アクセス権限にラインが無い)でも出す。"""
        self.access(("TEST-PC", "mode:field"))
        config = self.nippou_local / "runtime" / "user_config.json"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text('{"terminal_line": "中板", "terminal_maru_sub": "3"}', encoding="utf-8")
        guide_store.reset()
        choice = guide_store.terminal_line()
        self.assertEqual((choice.line, choice.origin), ("中板3", "日報の設定"))
        self.rows({"ID": "点検", "ライン": "中板", "直": ""})
        self.when = at(MON, 7, 1)
        self.assertIsNotNone(self.shown(at(MON, 7, 1)), "中板 の案内は 中板3 の PC にも出る")

    def test_ラインにPC名を書けばそのPCだけ_ラインが決まらなくても出る(self) -> None:
        """「ライン名をアクセス権限でのPC名にしたい。そのライン名は登録できませんとなるラインもあるので」(1.5.112)"""
        self.access(("TEST-PC", "mode:field"), ("OTHER-PC", "L-1"))
        self.assertEqual(guide_store.terminal_line().line, "")          # この PC のラインは決まらない
        self.assertEqual(guide_store.check_values({"表示文": "x", "ライン": "test-pc"}), "")
        self.assertIn("PC 名", guide_store.check_values({"表示文": "x", "ライン": "NO-SUCH-PC"}))
        self.rows({"ID": "点検", "ライン": "TEST-PC", "直": ""})
        got = self.shown(at(MON, 7, 1))
        self.assertIsNotNone(got)
        self.assertEqual(guide_store.due_now(now=at(MON, 7, 1)).line, "TEST-PC")   # 記録はPC名のフォルダ
        self.rows({"ID": "点検", "ライン": "OTHER-PC", "直": ""})
        self.assertIsNone(self.shown(at(MON, 7, 1)), "ほかの PC の案内は出さない")

    def test_ラインが決まらなければ出さず_わけを出す(self) -> None:
        user_settings.update({guide_store.KEY_LINE: None})
        guide_store.reset()
        self.rows({"ID": "点検", "ライン": ""})
        self.assertIsNone(self.shown(at(MON, 15, 1)))
        self.assertIn("大設定でこの端末のラインを決める", guide_store.terminal_line().why)

    def test_直の時刻は同じフォルダの伝送用ファイルの時間用(self) -> None:
        conn = sqlite3.connect(SHARE / "伝送用ファイル.sqlite3")
        conn.execute('CREATE TABLE "時間用" ("直" TEXT, "開始" TEXT, "終了" TEXT)')
        conn.execute('INSERT INTO "時間用" VALUES (\'2\', \'16:00\', \'23:00\')')
        conn.commit()
        conn.close()
        guide_store.reset()
        self.rows({"ID": "点検", "過ぎても出す": 0})
        self.assertIsNone(self.shown(at(MON, 15, 30)), "2直はこの表では 16:00 から")
        self.assertIsNotNone(self.shown(at(MON, 16, 1)))
        body = self.get("/api/notice/settings").get_json()
        self.assertEqual(body["times"]["2直"], "16:00〜23:00")
        self.assertIn("伝送用ファイル", body["times_from"])

    def test_班員名簿から名前を選ぶ(self) -> None:
        conn = sqlite3.connect(guide_store.shared_path())
        conn.execute('CREATE TABLE "班員名簿" ("名前" TEXT, "班" TEXT)')
        conn.executemany('INSERT INTO "班員名簿" VALUES (?, ?)', [("山田", "A"), ("佐藤", "A"), ("鈴木", "B")])
        conn.commit()
        conn.close()
        guide_store.reset()
        self.rows({"ID": "点検"})
        self.when = at(MON, 15, 1)
        body = self.get("/api/notice/due").get_json()
        self.assertEqual(body["roster"], [{"team": "A", "names": ["山田", "佐藤"]},
                                          {"team": "B", "names": ["鈴木"]}])

    def test_大設定で足す_直す_消す_選べる値以外は断る_鍵が要る(self) -> None:
        self.get("/api/notice/settings")
        self.assertEqual(self.post("/api/notice/add", {"values": {"ID": "x", "表示文": "x"}}).status_code, 403)
        self.unlock()
        res = self.post("/api/notice/add", {"values": {"ID": "x", "表示文": "x", "色": "紫"}})
        self.assertEqual(res.status_code, 400)
        self.assertIn("注意 ・ 警告 ・ 案内", res.get_json()["error"]["message"])
        res = self.post("/api/notice/add", {"values": {"ID": "夜の点検", "表示文": "夜", "色": "警告", "直": "3直"}})
        self.assertEqual(res.status_code, 200, res.get_json())
        body = res.get_json()
        new = next(r for r in body["rows"] if r["ID"] == "夜の点検")
        cols = {c["name"]: c for c in body["columns"]}
        self.assertEqual(cols["色"]["choices"], ["注意", "警告", "案内"])
        self.assertIn("警告 = 赤", cols["色"]["hint"])
        key = new[body["row_key"]]
        was = {c["name"]: new.get(c["name"], "") for c in body["columns"]}
        res = self.post("/api/notice/save", {"key": key, "values": {**was, "表示文": "夜の点検"}, "was": was})
        self.assertEqual(res.status_code, 200, res.get_json())
        stale = self.post("/api/notice/save", {"key": key, "values": {**was, "表示文": "z"}, "was": was})
        self.assertEqual(stale.status_code, 409, "読んだあとにほかで直された")
        now = next(r for r in stale.get_json()["rows"] if r["ID"] == "夜の点検")
        was2 = {c["name"]: now.get(c["name"], "") for c in body["columns"]}
        res = self.post("/api/notice/delete", {"key": key, "was": was2})
        self.assertEqual(res.status_code, 200, res.get_json())
        self.assertNotIn("夜の点検", [r["ID"] for r in res.get_json()["rows"]])

    def test_大設定でこの端末のラインを決める(self) -> None:
        self.unlock()
        res = self.post("/api/notice/line", {"line": "NS1"})
        self.assertEqual(res.status_code, 200)
        self.assertEqual(res.get_json()["line"]["line"], "NS1")
        self.assertEqual(self.post("/api/notice/line", {"line": "ふしぎ"}).status_code, 400)

    def test_前の版の表には列を足す(self) -> None:
        conn = sqlite3.connect(guide_store.shared_path())
        conn.execute(f'CREATE TABLE "{rule.TABLE}" ("ID" TEXT, "ライン" TEXT, "直" TEXT, "表示文" TEXT)')
        conn.commit()
        conn.close()
        guide_store.ensure_table(guide_store.shared_path())
        conn = sqlite3.connect(guide_store.shared_path())
        names = [r[1] for r in conn.execute(f'PRAGMA table_info("{rule.TABLE}")')]
        conn.close()
        self.assertIn("曜日", names)
        self.assertIn("過ぎても出す", names)

    def test_押されていない一覧(self) -> None:
        self.rows({"ID": "点検"})
        self.press(at(TUE, 15, 1))
        self.when = at(TUE, 16)
        view = self.get("/api/notice/checks").get_json()
        got = {(r["report_date"], r["shift"]): (r["acked"], r["worker"]) for r in view["rows"]}
        self.assertEqual(got[(label(TUE), "2直")], (True, "山田"))
        self.assertEqual(got[(label(MON), "2直")], (False, ""))
        self.assertGreaterEqual(view["missed"], 1)


class WeekdayTests(StoreCase):
    """「直の判定は効いているが曜日の判定がされていないと思われる」(1.5.105)── 曜日は効いている。"""

    def test_日曜の案内_初めて起動したのが火曜なら火曜には出ず_次の日曜に出る(self) -> None:
        self.rows({"ID": "点検", "曜日": "日"}, seen=at(TUE, 6))
        self.assertIsNone(self.shown(at(TUE, 15, 1)))
        self.assertEqual(self.shown(at(SUN, 15, 1)), ("点検", label(SUN), "2直", False))

    def test_前からある行を日曜に直したら_火曜には出ない(self) -> None:
        self.rows({"ID": "点検", "曜日": "日"}, seen=at(MON, 6))
        self.assertIsNone(self.shown(at(TUE, 15, 1)))

    def test_最初に入る毎日の行を残すと_日曜の行とは別に毎日出る(self) -> None:
        self.rows({"ID": "計量器の点検"}, {"ID": "日曜の点検", "曜日": "日"}, seen=at(TUE, 6))
        self.assertEqual(self.shown(at(TUE, 15, 1))[0], "計量器の点検")

    def test_前の版の表が伝送用ファイルにあれば大設定で言う(self) -> None:
        conn = sqlite3.connect(SHARE / "伝送用ファイル.sqlite3")
        conn.execute(f'CREATE TABLE "{rule.TABLE}" ("ID" TEXT, "曜日" TEXT)')
        conn.commit()
        conn.close()
        body = self.get("/api/notice/settings").get_json()
        self.assertIn("伝送用ファイル.sqlite3", body["old_table"])


class OldTableTests(StoreCase):
    """「前より設定が減ってますが」(1.5.105)── 1.5.104 で表を共有の DB へ移したとき、前の版の表
    (伝送用ファイル)の行を写していなかった。"""

    OLD = [("計量器の点検", 1, "機側", "2直", "日"), ("計量器の点検", 1, "AIM", "1直", "平日")]

    def old(self, rows=OLD) -> None:
        conn = sqlite3.connect(SHARE / "伝送用ファイル.sqlite3")
        conn.execute(f'CREATE TABLE "{rule.TABLE}" ("ID" TEXT, "有効" INTEGER, "ライン" TEXT, "直" TEXT,'
                     ' "曜日" TEXT, "タイミング" TEXT, "表示文" TEXT, "確認の文" TEXT, "ボタン" TEXT,'
                     ' "大きさ" TEXT, "色" TEXT, "名前を選ぶ" INTEGER, "並び" INTEGER, "過ぎても出す" INTEGER)')
        for r in rows:
            conn.execute(f'INSERT INTO "{rule.TABLE}" VALUES (?,?,?,?,?, \'直の始まり\', \'計量器の点検を行ってください\','
                         ' \'点検済みですか？\', \'点検済み\', \'大\', \'注意\', 1, 1, 1)', r)
        conn.commit()
        conn.close()

    def shared(self) -> list:
        conn = sqlite3.connect(guide_store.shared_path())
        try:
            return conn.execute(f'SELECT "ライン", "直", "曜日" FROM "{rule.TABLE}" ORDER BY rowid').fetchall()
        finally:
            conn.close()

    def test_大設定の表が最初の1行のままなら_前の版の行に置き換える(self) -> None:
        guide_store.ensure_table(guide_store.shared_path())      # 1.5.104 が作った(最初の1行だけ)
        self.assertEqual(self.shared(), [("機側", "2直", "")])
        self.old()
        guide_store.reset()
        body = self.get("/api/notice/settings").get_json()
        self.assertEqual(self.shared(), [("機側", "2直", "日"), ("AIM", "1直", "平日")])
        self.assertEqual([(r["ライン"], r["曜日"]) for r in body["rows"]], [("機側", "日"), ("AIM", "平日")])

    def test_表を作るとき前の版の表があればそれを写す(self) -> None:
        self.old()
        guide_store.ensure_table(guide_store.shared_path())
        self.assertEqual(self.shared(), [("機側", "2直", "日"), ("AIM", "1直", "平日")])

    def test_大設定で直したあとは自ずと置き換えない_ボタンで無い行だけ足す(self) -> None:
        self.rows({"ID": "夜", "直": "3直"})
        self.old()
        guide_store.reset()
        self.get("/api/notice/settings")
        self.assertEqual(self.shared(), [("機側", "3直", "")], "直した表は自ずと触らない")
        self.assertEqual(self.post("/api/notice/import-old").status_code, 403, "鍵が要る")
        self.unlock()
        res = self.post("/api/notice/import-old")
        self.assertEqual(res.status_code, 200, res.get_json())
        self.assertIn("2行写しました", res.get_json()["message"])
        self.assertEqual(self.shared(), [("機側", "3直", ""), ("機側", "2直", "日"), ("AIM", "1直", "平日")])
        again = self.post("/api/notice/import-old").get_json()
        self.assertIn("写す行はありませんでした", again["message"])
        self.assertEqual(len(self.shared()), 3, "2回押しても増えない")

    def test_写したあと曜日が効く(self) -> None:
        guide_store.ensure_table(guide_store.shared_path())
        self.old()
        guide_store.reset()
        guide_store.first_seen(rule.parse([rule.FIRST_ROW]), at(MON, 6))
        self.assertIsNone(self.shown(at(TUE, 15, 1)), "機側の案内は日曜だけ")
        self.assertEqual(self.shown(at(SUN, 15, 1)), ("計量器の点検", label(SUN), "2直", False))


class Scenarios(StoreCase):
    """直をまたぐいろいろな場面(日報の 1.5.103 と同じ21場面を入口で)。案内は前の日曜の朝に作った。"""

    def test_01_2直で見ずに3直_3直で2直のぶん(self) -> None:
        self.rows({"ID": "点検"})
        self.press(at(MON, 9))
        self.assertIsNone(self.shown(at(MON, 14)))
        self.assertEqual(self.shown(at(MON, 23, 30)), ("点検", label(MON), "2直", True))
        self.assertEqual(self.shown(at(TUE, 3)), ("点検", label(MON), "2直", True))

    def test_02_3直も見ずに翌日の1直_まだ月曜の2直のぶん(self) -> None:
        self.rows({"ID": "点検"})
        self.assertEqual(self.shown(at(TUE, 9)), ("点検", label(MON), "2直", True))

    def test_03_火曜の2直が始まると火曜のぶんだけ(self) -> None:
        self.rows({"ID": "点検"})
        self.assertEqual(self.queue(at(TUE, 15, 1)), [("点検", label(TUE), "2直", False)])

    def test_04_何日も開かなければいちばん近い回だけ(self) -> None:
        self.rows({"ID": "点検"})
        self.assertEqual(self.queue(at(FRI, 9)), [("点検", label(THU), "2直", True)])

    def test_05_3直で押せば翌日の1直では出ない(self) -> None:
        self.rows({"ID": "点検"})
        self.press(at(MON, 23, 30))
        self.assertIsNone(self.shown(at(TUE, 9)))

    def test_06_2直で押せば3直でも出ない(self) -> None:
        self.rows({"ID": "点検"})
        self.press(at(MON, 15, 5))
        self.assertIsNone(self.shown(at(MON, 23, 30)))

    def two(self) -> None:
        self.rows({"ID": "月曜の点検", "曜日": "月", "並び": 1}, {"ID": "火曜の点検", "曜日": "火", "並び": 2})

    def test_07_月曜の2直は月曜のぶんだけ(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(MON, 15, 5)), [("月曜の点検", label(MON), "2直", False)])

    def test_08_月曜を見ずに火曜の1直_月曜のぶん(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(TUE, 9)), [("月曜の点検", label(MON), "2直", True)])

    def test_09_月曜を見ずに火曜の2直_月曜のぶん_続けて火曜のぶん(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(TUE, 15, 5)), [("月曜の点検", label(MON), "2直", True),
                                                      ("火曜の点検", label(TUE), "2直", False)])

    def test_10_月火とも見ずに水曜の1直_古い順(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(WED, 9)), [("月曜の点検", label(MON), "2直", True),
                                                  ("火曜の点検", label(TUE), "2直", True)])

    def test_11_木曜に開いても月曜のぶん(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(THU, 9))[0], ("月曜の点検", label(MON), "2直", True))

    def test_12_次の月曜の2直では前の月曜は回さない_火曜はまだ回る(self) -> None:
        self.two()
        self.assertEqual(self.queue(at(MON + 7, 15, 5)), [("火曜の点検", label(TUE), "2直", True),
                                                          ("月曜の点検", label(MON + 7), "2直", False)])

    def test_13_月曜のぶんを火曜の1直で押せば火曜の2直は火曜だけ(self) -> None:
        self.two()
        self.press(at(TUE, 9))
        self.assertEqual(self.queue(at(TUE, 15, 5)), [("火曜の点検", label(TUE), "2直", False)])

    def test_14_同じ直に2つ_並びの順(self) -> None:
        self.rows({"ID": "B", "並び": 2}, {"ID": "A", "並び": 1})
        self.assertEqual([g[0] for g in self.queue(at(MON, 15, 5))], ["A", "B"])

    def test_15_過ぎても出す0はまたいだら出ない(self) -> None:
        self.rows({"ID": "その直だけ", "過ぎても出す": 0})
        self.assertIsNone(self.shown(at(MON, 23, 30)))

    def test_16_直が空の案内はまたいでも回さない(self) -> None:
        self.rows({"ID": "毎直", "直": ""})
        self.assertEqual(self.queue(at(TUE, 9)), [("毎直", label(TUE), "1直", False)])

    def test_17_ほかのラインの案内は出ない(self) -> None:
        self.rows({"ID": "NS1だけ", "ライン": "NS1"})
        self.assertIsNone(self.shown(at(MON, 15, 5)))

    def test_18_土日だけ_月曜の1直で日曜のぶん(self) -> None:
        self.rows({"ID": "週末", "曜日": "土日"})
        self.assertEqual(self.queue(at(MON + 7, 9)), [("週末", label(SUN), "2直", True)])

    def test_19_時刻の案内(self) -> None:
        self.rows({"ID": "18時", "タイミング": "時刻", "時刻": "18:00"})
        self.assertIsNone(self.shown(at(MON, 17, 59)))
        self.assertEqual(self.shown(at(MON, 18)), ("18時", label(MON), "2直", False))
        self.assertEqual(self.shown(at(MON, 23, 30)), ("18時", label(MON), "2直", True))

    def test_20_案内を作る前の回は数えない(self) -> None:
        self.rows({"ID": "週末", "曜日": "土"})
        self.assertIsNone(self.shown(at(MON, 9)))

    def test_21_日曜の2直を見ずに月曜の1直_日曜のぶん(self) -> None:
        self.rows({"ID": "点検"})
        self.assertEqual(self.queue(at(MON, 9)), [("点検", "2026年11月8日", "2直", True)])



class LineAndShiftRuleTests(unittest.TestCase):
    """案内の「ライン」「直」の読み方の穴(1.5.110)。"""

    def test_直を決めていない案内は日勤の回を一覧に入れない(self) -> None:
        """出すのは 1〜3直なのに、押されていない一覧には日勤の回まで並んで赤くなっていた。"""
        notices = rule.parse([{"ID": "点検", "表示文": "x", "ライン": "", "直": ""}])
        now = datetime(2026, 11, 10, 20, 0)
        slots = rule.shift_slots(dict(rule.DEFAULT_TIMES), now, back_days=1)
        listed = {s.shift for _, s in rule.windows(notices, line="機側", now=now, slots=slots)}
        self.assertEqual(listed, {"1直", "2直", "3直"})

    def test_日勤だけのラインは日勤で出す(self) -> None:
        notices = rule.parse([{"ID": "点検", "表示文": "x", "ライン": "", "直": ""}])
        now = datetime(2026, 11, 10, 7, 5)
        slots = rule.shift_slots(dict(rule.DEFAULT_TIMES), now, back_days=1)
        hits = rule.due_all(notices, line="トット", now=now, slots=slots)
        self.assertEqual([h.slot.shift for h in hits], ["日勤"])
        listed = {s.shift for _, s in rule.windows(notices, line="中板3", now=now, slots=slots)}
        self.assertEqual(listed, {"日勤"})

    def test_書き間違えたラインと直は出せない案内として知らせる(self) -> None:
        found = rule.parse([{"ID": "a", "表示文": "x", "ライン": "NS-1", "直": "2直"},
                            {"ID": "b", "表示文": "x", "ライン": "NS1", "直": "4直"}])
        self.assertTrue(found[0].problems and "NS-1" in found[0].problems[0])
        self.assertTrue(found[1].problems and "4直" in found[1].problems[0])
        self.assertIn("PC 名としても読めません", rule.problem_of({"ライン": "LS"}))
        self.assertIn("4直", rule.problem_of({"直": "4直"}))
        self.assertEqual(rule.problem_of({"ライン": "中板,中板3,コイル", "直": "2,日勤"}), "")


class TimingTests(unittest.TestCase):
    """「セットは15:30だけなのに毎直起動してる」(1.5.116)── タイミングが空で時刻が入っていれば時刻。"""

    def shown(self, row: dict, when: datetime) -> list[str]:
        notices = rule.parse([{"ID": "TEST", "表示文": "x", "ライン": "L-1", "直": "", **row}])
        slots = rule.shift_slots(dict(rule.DEFAULT_TIMES), when)
        return [h.slot.shift for h in rule.due_all(notices, line="L-1", now=when, slots=slots)]

    def test_タイミングが空でも時刻に1日1回(self) -> None:
        row = {"タイミング": "", "時刻": "15:30"}
        for hour, minute, want in ((7, 5, []), (9, 30, []), (15, 20, []), (15, 30, ["2直"]),
                                   (23, 26, [])):
            with self.subTest(at=f"{hour}:{minute}"):
                self.assertEqual(self.shown(row, datetime(2026, 11, 11, hour, minute)), want)

    def test_直の始まりと時刻の食い違いは出せない案内として断る(self) -> None:
        found = rule.parse([{"ID": "a", "表示文": "x", "タイミング": "直の始まり", "時刻": "15:30"}])
        self.assertTrue(found[0].problems)
        self.assertIn("直の始まり", rule.problem_of({"タイミング": "直の始まり", "時刻": "15:30"}))
        self.assertEqual(rule.problem_of({"タイミング": "", "時刻": "15:30"}), "")


class TimeOutsideTests(unittest.TestCase):
    def test_直の外の時刻を知らせる(self) -> None:
        bad = rule.parse([{"ID": "a", "表示文": "x", "直": "2", "時刻": "11:00"}])[0]
        self.assertIn("2直 の中にありません", rule.time_outside(bad, dict(rule.DEFAULT_TIMES)))
        ok = rule.parse([{"ID": "a", "表示文": "x", "直": "2", "時刻": "15:30"}])[0]
        self.assertEqual(rule.time_outside(ok, dict(rule.DEFAULT_TIMES)), "")
        night = rule.parse([{"ID": "a", "表示文": "x", "直": "3", "時刻": "02:00"}])[0]
        self.assertEqual(rule.time_outside(night, dict(rule.DEFAULT_TIMES)), "")


class LineShiftTimesTests(unittest.TestCase):
    """時間用の**対象ライン**(日報 1.5.108〜)。ラインの行はそのラインだけ、4直・5直は見ない。"""

    ROWS = [{"直": "1", "開始": "07:00", "終了": "15:00", "対象ライン": ""},
            {"直": "2", "開始": "15:00", "終了": "22:50", "対象ライン": None},
            {"直": "2", "開始": "15:30", "終了": "22:50", "対象ライン": "NS1"},
            {"直": "4", "開始": "11:00", "終了": "19:25", "対象ライン": "NS1"}]

    def test_ラインの行はそのラインだけ(self) -> None:
        from datetime import time
        self.assertEqual(rule.shift_times(self.ROWS, "NS1")["2直"], (time(15, 30), time(22, 50)))
        self.assertEqual(rule.shift_times(self.ROWS, "機側")["2直"], (time(15, 0), time(22, 50)))
        self.assertEqual(rule.shift_times(self.ROWS)["2直"], (time(15, 0), time(22, 50)))

    def test_4直5直は案内の直にしない(self) -> None:
        self.assertNotIn("4直", rule.shift_times(self.ROWS, "NS1"))

    def test_列が無い表はいままでどおり(self) -> None:
        from datetime import time
        rows = [{"直": "2", "開始": "16:00", "終了": "23:00"}]
        self.assertEqual(rule.shift_times(rows, "NS1")["2直"], (time(16, 0), time(23, 0)))


if __name__ == "__main__":
    unittest.main()


class OverdueTests(StoreCase):
    """直すところを残したまま3日以上たった日報を、案内表示で担当者に頼む(v1.5.136)。"""

    ITEMS = [{"report_date": "2026年11月5日", "line": "機側", "shift": "1直",
              "key_text": "2026年11月5日 機側 1直", "workers": ["山田", "佐藤"], "days": 4}]

    def setUp(self) -> None:
        super().setUp()
        self.items = list(self.ITEMS)
        p = mock.patch.object(guide_store, "_overdue_items", side_effect=lambda: self.items)
        p.start()
        self.addCleanup(p.stop)
        self.rows()                                   # 表の案内は無し

    def test_担当者に直しを頼む_中身は書かない_直ごとに1回(self) -> None:
        got = self.shown(at(MON, 9))
        self.assertIsNotNone(got)
        body = self.get("/api/notice/due").get_json()["notice"]
        self.assertIn("2026年11月5日 機側 1直", body["text"])
        self.assertIn("担当: 山田・佐藤", body["text"])
        self.assertIn("担当の方は日報を直して", body["text"])
        self.press(at(MON, 9))
        self.assertIsNone(self.shown(at(MON, 10)), "押したのに同じ直でまた出た")
        self.assertIsNotNone(self.shown(at(MON, 16)), "次の直でまた頼む")

    def test_直されて共有へ出れば出ない(self) -> None:
        self.items = []
        self.assertIsNone(self.shown(at(MON, 9)))

    def test_表の案内が先(self) -> None:
        self.rows(row())                              # 2直の始まりの「計量器の点検」
        got = self.shown(at(MON, 15, 1))
        self.assertFalse(got[0].startswith(guide_store.OVERDUE_PREFIX), got)
