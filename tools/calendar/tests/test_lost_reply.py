"""共有に書けたのに、通信が切れて「失敗」の返事が来たとき、同じ登録を2行にしない

【起きたこと】
書き終わる瞬間に通信が切れると、共有には入っているのに、手元には失敗として返る。
前は「送れなかった」と見て送信IDを捨て、次は新しい送信IDで送っていたので、共有の
一意索引をすり抜けて同じ登録が2行になった。

送ろうとした行は、失敗の種類によらず同じ送信IDで送り直す。共有にもう入っていれば、
共有の索引が断り、送り済みになる。

返事が失われるところは、``insert`` / ``insert_unless`` を**本当に書かせたあとで**
例外にして作る。
"""

from __future__ import annotations

import sqlite3
import threading
import unittest
from contextlib import contextmanager
from unittest import mock

from calendar_app import config, db
from calendar_app.dbkit import source_db
from calendar_app.repository import Repository
from calendar_app.sync import total_pending_count
from calendar_app.sync.autosync import SqliteTransport, TransportError

from . import _web
from .test_share_unreadable import D, DS, OP, _Base, share_fails

CUT = "disk I/O error"


@contextmanager
def reply_lost(times: int, message: str = CUT):
    """共有へ書けたあとの返事を、はじめの ``times`` 回だけ失わせる。"""
    left = [times]
    lock = threading.Lock()

    def lose(real):
        def call(self, table, *args, **kwargs):
            done = real(self, table, *args, **kwargs)
            with lock:
                # 端末一覧への書き込みは数えない
                hit = done and left[0] > 0 and table in (config.TABLE_DATA, config.TABLE_DEL_HISTORY)
                if hit:
                    left[0] -= 1
            if hit:
                raise source_db.SourceError(message)
            return done
        return call

    kind = source_db.SourceConnection
    with mock.patch.object(kind, "insert", lose(kind.insert)), \
            mock.patch.object(kind, "insert_unless", lose(kind.insert_unless)):
        yield left


class LostReplyTests(_Base):

    def setUp(self) -> None:
        super().setUp()
        self.comment("最初の連絡")
        self.send()

    def comment(self, text: str, repo: Repository | None = None) -> int:
        return (repo or self.repo).save_record(D, config.KUBUN_OTHER, text, "-", group="B", line="L-1")

    def rest(self, code: str, repo: Repository | None = None) -> int:
        return (repo or self.repo).save_record(D, config.KUBUN_REST, "休み", code, group="B", line="L-1")

    def rests(self, code: str) -> list[dict]:
        return [r for r in _web.read_source(self.data_db, config.TABLE_DATA)
                if r["区分"] == config.KUBUN_REST and r["識別コード"] == code]

    def test_連絡は送り直しても1行(self) -> None:
        self.comment("届いた連絡")
        with reply_lost(1) as left:
            self.assertIn(CUT, self.try_send())
        self.assertEqual(left, [0])
        self.assertEqual(total_pending_count(self.conn), 1, "結果が分からないうちは送信待ち")
        self.send()
        self.assertEqual(len(self.shared("届いた連絡")), 1)
        self.assertEqual(total_pending_count(self.conn), 0)

    def test_休みは送り直しても1行で_先に登録ありと言わない(self) -> None:
        """届いていたのは自分の行。「他ラインが登録済み」と数えると、取りやめの知らせが出る。"""
        self.rest("1001")
        with reply_lost(1):
            self.assertTrue(self.try_send())
        sent = SqliteTransport().send(self.conn, str(self.data_db))
        self.assertEqual(len(self.rests("1001")), 1)
        self.assertEqual(total_pending_count(self.conn), 0)
        self.assertEqual(sent.skipped, 0)

    def test_何度も送り直しても1行(self) -> None:
        """届いたあと、つながらない・使用中・また切れる、が続く。"""
        self.comment("届いた連絡")
        self.rest("1001")
        with reply_lost(2):
            self.assertTrue(self.try_send())
        for message in (CUT, "database is locked", "unable to open database file", "attempt to write a readonly database"):
            with share_fails(execute=lambda sql: sql.startswith("INSERT"), message=message):
                self.assertTrue(self.try_send())
        self.send()
        self.send()
        self.assertEqual(len(self.shared("届いた連絡")), 1)
        self.assertEqual(len(self.rests("1001")), 1)
        self.assertEqual(total_pending_count(self.conn), 0)

    def test_失敗の言い方によらず送信IDを残す(self) -> None:
        for n, message in enumerate((CUT, "database is locked", "unable to open database file",
                                     "network name is no longer available")):
            with self.subTest(message):
                self.comment(f"連絡{n}")
                with reply_lost(1, message):
                    self.assertTrue(self.try_send())
                self.send()
                self.assertEqual(len(self.shared(f"連絡{n}")), 1)

    def test_削除の履歴も送り直して1行(self) -> None:
        rid = self.comment("消す連絡")
        self.send()
        self.repo.delete_records_by_ids([rid])
        with reply_lost(1):
            self.assertTrue(self.try_send())
        self.send()
        rows = [r for r in _web.read_source(self.data_db, config.TABLE_DEL_HISTORY) if r["登録内容"] == "消す連絡"]
        self.assertEqual(len(rows), 1)

    def test_結果が分からないうちに消したら共有からも消える(self) -> None:
        rid = self.comment("届いた連絡")
        with reply_lost(1):
            self.assertTrue(self.try_send())
        self.repo.delete_records_by_ids([rid])
        self.send()
        self.assertEqual(self.shared("届いた連絡"), [])

    def test_送信IDでない制約で断られたら送り済みにしない(self) -> None:
        """共有の側の別の決まりで入らなかった行を「届いていた」と読むと、登録が消える。"""
        with sqlite3.connect(self.data_db) as conn:
            conn.execute(f'CREATE TRIGGER 断る BEFORE INSERT ON "{config.TABLE_DATA}" '
                         "WHEN NEW.登録内容 = '断られる連絡' BEGIN "
                         "SELECT RAISE(ABORT, 'NOT NULL constraint failed: 休み管理.班'); END")
        conn.close()
        self.comment("断られる連絡")
        self.assertTrue(self.try_send())
        self.assertEqual(total_pending_count(self.conn), 1)

    def test_直していない版が入れた行とも重ならない(self) -> None:
        """送信IDの無い行(前の版・手で入れた行)は、今までどおり「先に登録あり」。"""
        with source_db.connect(self.data_db, read_only=False) as source:
            source.insert(config.TABLE_DATA, {"日付": DS, "区分": config.KUBUN_REST, "登録内容": "休み", "識別コード": "1001"})
        self.rest("1001")
        sent = SqliteTransport().send(self.conn, str(self.data_db))
        self.assertEqual(sent.skipped, 1)
        self.assertEqual(len(self.rests("1001")), 1)

    def test_2台が同時に送り_何度も切れても1行ずつ(self) -> None:
        """同じ人・同じ日の休みを取り合い、連絡はそれぞれ書く。"""
        failures: list[str] = []

        def terminal(n: int) -> None:
            conn = db.connect(self.folder / f"pc{n}.sqlite3")
            try:
                repo = Repository(conn)
                for i in range(12):
                    self.rest(f"{1000 + i}", repo)
                    self.comment(f"{n}台目の{i}", repo)
                    try:
                        SqliteTransport().send(conn, str(self.data_db))
                    except TransportError:
                        pass
                for _ in range(40):
                    if not total_pending_count(conn):
                        break
                    try:
                        SqliteTransport().send(conn, str(self.data_db))
                    except TransportError:
                        pass
                if total_pending_count(conn):
                    failures.append(f"{n}台目に送信待ちが残った")
            except Exception as exc:  # noqa: BLE001 - 別の糸の失敗を本体で見る
                failures.append(f"{n}台目: {exc!r}")
            finally:
                conn.close()

        with reply_lost(20) as left:
            threads = [threading.Thread(target=terminal, args=(n,)) for n in (1, 2)]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
        self.assertEqual(failures, [])
        self.assertEqual(left, [0])
        rows = _web.read_source(self.data_db, config.TABLE_DATA)
        names = sorted(f"{r['区分']}{r['登録内容']}{r['識別コード']}" for r in rows)
        self.assertEqual(names, sorted(set(names)), "同じ登録が2行ある")
        self.assertEqual(len(names), 1 + 12 + 24)
        self.assertEqual(len({r[OP] for r in rows}), len(rows))


if __name__ == "__main__":
    unittest.main()
