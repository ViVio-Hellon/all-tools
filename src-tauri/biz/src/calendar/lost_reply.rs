//! 共有に書けたのに「失敗」の返事が来たとき、同じ登録を2行にしない(Python の `tests/test_lost_reply.py` と同じ場面)

use std::path::{Path, PathBuf};

use chrono::NaiveDate;
use rusqlite::Connection;

use super::outbox::{self, write_back};
use super::records::REST;
use super::store::{connect, delete_records, save_record, New, DATA};
use super::{deletes, rules, total_pending};
use crate::calendar_source_db::{self as source, lost, SourceConnection};
use crate::pyos;

const CUT: &str = "disk I/O error";
const SHAPE: &str = "CREATE TABLE \"休み管理\" (\"ID\" INTEGER PRIMARY KEY, \"日付\" TEXT NOT NULL DEFAULT '', \"区分\" TEXT NOT NULL DEFAULT '', \
    \"登録内容\" TEXT NOT NULL DEFAULT '', \"識別コード\" TEXT NOT NULL DEFAULT '', \"直\" TEXT NOT NULL DEFAULT '', \"残業者\" TEXT NOT NULL DEFAULT '', \
    \"早出者\" TEXT NOT NULL DEFAULT '', \"班\" TEXT NOT NULL DEFAULT '', \"ライン\" TEXT NOT NULL DEFAULT ''); \
    CREATE TABLE \"削除履歴\" (\"ID\" INTEGER PRIMARY KEY, \"削除日時\" TEXT NOT NULL DEFAULT '', \"削除実行者\" TEXT NOT NULL DEFAULT '', \
    \"対象日付\" TEXT NOT NULL DEFAULT '', \"区分\" TEXT NOT NULL DEFAULT '', \"登録内容\" TEXT NOT NULL DEFAULT '', \
    \"識別コード\" TEXT NOT NULL DEFAULT '', \"班\" TEXT NOT NULL DEFAULT '', \"ライン\" TEXT NOT NULL DEFAULT '');";

struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("biz_lost_{}", pyos::unique()));
        std::fs::create_dir(&dir).unwrap();
        let place = Self(dir);
        Connection::open(place.share()).unwrap().execute_batch(SHAPE).unwrap();
        place
    }
    fn share(&self) -> PathBuf {
        self.0.join("share.sqlite3")
    }
    fn local(&self, name: &str) -> Connection {
        connect(&self.0.join(name)).unwrap()
    }
    /// 共有の行(区分・内容・人)
    fn shared(&self, table: &str) -> Vec<String> {
        let conn = Connection::open(self.share()).unwrap();
        let mut found = conn.prepare(&format!("SELECT \"区分\" || \"登録内容\" || \"識別コード\" FROM \"{table}\" ORDER BY 1")).unwrap();
        let out = found.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
        out
    }
    fn count(&self, table: &str, what: &str) -> usize {
        self.shared(table).iter().filter(|t| *t == what).count()
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 8, 3).unwrap()
}
fn comment(conn: &Connection, text: &str) -> i64 {
    save_record(conn, day(), &New { kubun: "その他", naiyou: text, code: "-", group: "B", line: "L-1", ..New::default() }).unwrap()
}
fn rest(conn: &Connection, code: &str) -> i64 {
    save_record(conn, day(), &New { kubun: REST, naiyou: "休み", code, group: "B", line: "L-1", ..New::default() }).unwrap()
}

/// 同期の「送る」と同じ順。送れない理由と、「先に登録あり」の数
fn send(conn: &Connection, share: &Path) -> (Vec<String>, usize) {
    let source: SourceConnection = match source::connect(share, false) {
        Ok(s) => s,
        Err(e) => return (vec![e.to_string()], 0),
    };
    let mut errors = Vec::new();
    deletes::forward(conn, &source, DATA, &mut errors).unwrap();
    let sent = rules::send(conn, &source).unwrap();
    errors.extend(sent.errors);
    write_back(conn, &source, &outbox::HISTORY, &mut errors).unwrap();
    (errors, sent.duplicates)
}

#[test]
fn 送り直しても1行() {
    let (place, messages) = (Place::new(), [CUT, "database is locked", "unable to open database file", "network name is no longer available"]);
    let conn = place.local("a.db");
    for (n, message) in messages.into_iter().enumerate() {
        let (text, code) = (format!("連絡{n}"), format!("100{n}"));
        comment(&conn, &text);
        rest(&conn, &code);
        lost::set(2, message);
        assert_eq!(send(&conn, &place.share()).0.len(), 2, "{message}");
        assert_eq!(lost::left(), 0);
        assert_eq!(total_pending(&conn).unwrap(), 2, "結果が分からないうちは送信待ち");
        // 届いていたのは自分の行。「先に登録あり」と数えない
        assert_eq!(send(&conn, &place.share()), (Vec::new(), 0), "{message}");
        assert_eq!(place.count(DATA, &format!("その他{text}-")), 1, "{message}");
        assert_eq!(place.count(DATA, &format!("{REST}休み{code}")), 1, "{message}");
        assert_eq!(total_pending(&conn).unwrap(), 0);
    }
}

#[test]
fn 何度も送り直しても1行() {
    let place = Place::new();
    let conn = place.local("a.db");
    comment(&conn, "届いた連絡");
    rest(&conn, "1001");
    lost::set(2, CUT);
    assert_eq!(send(&conn, &place.share()).0.len(), 2);
    // そのあと、書けない状態が続く
    let away = place.0.join("away");
    for _ in 0..3 {
        std::fs::rename(place.share(), &away).unwrap();
        assert!(!send(&conn, &place.share()).0.is_empty());
        std::fs::rename(&away, place.share()).unwrap();
        let other = Connection::open(place.share()).unwrap();
        other.execute_batch("CREATE TRIGGER 断る BEFORE INSERT ON \"休み管理\" BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END").unwrap();
        assert_eq!(send(&conn, &place.share()).0.len(), 2);
        other.execute_batch("DROP TRIGGER 断る").unwrap();
    }
    assert_eq!(send(&conn, &place.share()), (Vec::new(), 0));
    assert_eq!(send(&conn, &place.share()), (Vec::new(), 0));
    assert_eq!(place.shared(DATA).len(), 2);
    assert_eq!(total_pending(&conn).unwrap(), 0);
}

#[test]
fn 削除の履歴も1行で_結果が分からないうちに消したら共有からも消える() {
    let place = Place::new();
    let conn = place.local("a.db");
    let id = comment(&conn, "届いた連絡");
    lost::set(1, CUT);
    assert_eq!(send(&conn, &place.share()).0.len(), 1);
    delete_records(&conn, &[id], "PC-1").unwrap();
    lost::set(1, CUT);
    assert_eq!(send(&conn, &place.share()).0.len(), 1);
    assert_eq!(send(&conn, &place.share()).0.len(), 0);
    assert!(place.shared(DATA).is_empty());
    assert_eq!(place.shared("削除履歴").len(), 1);
}

#[test]
fn 送信idでない制約で断られたら送り済みにしない() {
    let place = Place::new();
    let conn = place.local("a.db");
    Connection::open(place.share()).unwrap()
        .execute_batch("CREATE TRIGGER 断る BEFORE INSERT ON \"休み管理\" BEGIN SELECT RAISE(ABORT, 'NOT NULL constraint failed: 休み管理.班'); END").unwrap();
    comment(&conn, "断られる連絡");
    assert_eq!(send(&conn, &place.share()).0.len(), 1);
    assert_eq!(total_pending(&conn).unwrap(), 1);
}

#[test]
fn 直していない版が入れた行は先に登録ありのまま() {
    let place = Place::new();
    let conn = place.local("a.db");
    Connection::open(place.share()).unwrap()
        .execute("INSERT INTO \"休み管理\" (\"日付\",\"区分\",\"登録内容\",\"識別コード\") VALUES ('2026/08/03', ?1, '休み', '1001')", [REST]).unwrap();
    rest(&conn, "1001");
    assert_eq!(send(&conn, &place.share()), (Vec::new(), 1));
    assert_eq!(place.shared(DATA).len(), 1);
}

#[test]
fn 二台が同時に送り何度も切れても1行ずつ() {
    let place = Place::new();
    std::thread::scope(|s| {
        for n in 1..=2 {
            let place = &place;
            s.spawn(move || {
                let conn = place.local(&format!("pc{n}.db"));
                lost::set(10, CUT);
                for i in 0..12 {
                    rest(&conn, &format!("{}", 1000 + i));
                    comment(&conn, &format!("{n}台目の{i}"));
                    send(&conn, &place.share());
                }
                for _ in 0..40 {
                    if total_pending(&conn).unwrap() == 0 {
                        break;
                    }
                    send(&conn, &place.share());
                }
                assert_eq!((total_pending(&conn).unwrap(), lost::left()), (0, 0));
            });
        }
    });
    let got = place.shared(DATA);
    let mut once = got.clone();
    once.dedup();
    assert_eq!(got, once, "同じ登録が2行ある");
    assert_eq!(got.len(), 12 + 24);
}
