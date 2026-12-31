//! 端末ごとの閲覧の決まり(元: `calendar_app/view_rights.py`)。
//!
//! カレンダーマスタ.sqlite3 の 表 閲覧権限 を読む。読めなければ、プログラムの決まりで動く。
//! 無ければ作って、プログラムの決まりを入れる

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use rusqlite::{Connection, OpenFlags};

use super::access::ALL_LINES;
use super::records::rows;
use crate::log;
use crate::pynum::{strip, Value};
use crate::pystr::{casefold, nfkc};
use crate::sqlite_toolkit::{error_text, Row};

const NAME: &str = "view_rights";
pub const FILE: &str = "カレンダーマスタ.sqlite3";
pub const TABLE: &str = "閲覧権限";
pub const ALL: &str = "全部";
pub const MINE: &str = "自分";
const EXCEPT: &str = "以外";
pub const OTHER: &str = "その他";
/// 「有効」の欄で、無効と読む書き方
const DISABLED: [&str; 8] = ["0", "false", "no", "n", "×", "x", "無効", "off"];

fn text(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { strip(&nfkc(&v.py_str())).into() }
}

fn tokens(spec: &str) -> Vec<String> {
    strip(&nfkc(spec)).split(['、', '・', '/', ';', ' ', ',']).map(strip).filter(|t| !t.is_empty()).map(String::from).collect()
}

/// 見るラインの書き方の、直すところ(無ければ空)
pub fn spec_problem(spec: &str) -> String {
    let known = |t: &String| {
        let name = t.strip_suffix(EXCEPT).filter(|n| !n.is_empty()).unwrap_or(t);
        [ALL, MINE].contains(&name) || ALL_LINES.contains(&name)
    };
    let bad: Vec<String> = tokens(spec).into_iter().filter(|t| !known(t)).collect();
    if bad.is_empty() {
        return String::new();
    }
    format!("{} は読めません。「全部」「自分」・ライン名({})・「コイル以外」のような「◯以外」を , で並べてください。", bad.join("・"), ALL_LINES.join("・"))
}

/// 見るラインの書き方 `spec` で、ライン `line` の登録を見せるか
pub fn allows(spec: &str, line: &str, my_line: &str) -> bool {
    let (mut include, mut exclude, mut everything) = (Vec::new(), Vec::new(), false);
    for token in tokens(spec) {
        let (name, negate) = match token.strip_suffix(EXCEPT) {
            Some(name) if !name.is_empty() => (name, true),
            _ => (token.as_str(), false),
        };
        if name == ALL {
            everything |= !negate;
            continue;
        }
        let name = if name == MINE { my_line } else { name }.to_string();
        if negate { &mut exclude } else { &mut include }.push(name);
    }
    // 「コイル以外」だけ = 全部からコイルを除く
    everything |= include.is_empty() && !exclude.is_empty();
    let has = |names: &[String]| names.iter().any(|n| n == line);
    (everything || has(&include)) && !has(&exclude)
}

/// この端末の閲覧の決まり
#[derive(Debug, Clone, PartialEq)]
pub struct Rights {
    pub rest: String,
    pub comment: String,
    /// 連絡の宛先を選べる
    pub choose: bool,
    /// どの行から決まったか(設定画面に出す)
    pub origin: String,
}

impl Rights {
    fn of(row: &Row, origin: String) -> Self {
        Self {
            rest: text(row.get("休みを見るライン")),
            comment: text(row.get("連絡を見るライン")),
            choose: !matches!(text(row.get("宛先を選べる")).as_str(), "" | "0" | "false" | "no" | "無効" | "×"),
            origin,
        }
    }
}

/// この端末の決まり。端末の行 → ラインの行 → その他の行 → プログラムの決まり
pub fn decide(rows: &[Row], my_line: &str, login: &str, pc: &str) -> Rights {
    let fold = |v: &Value| casefold(&text(v));
    let given = |t: &str| casefold(strip(&nfkc(t)));
    let rows: Vec<&Row> = rows.iter().filter(|r| match r.get("有効") {
        Value::Null => true,
        v => !DISABLED.contains(&casefold(strip(&v.py_str())).as_str()),
    }).collect();
    let is_terminal = |r: &Row| !fold(r.get("ログインID")).is_empty() || !fold(r.get("PC名")).is_empty();
    for row in rows.iter().filter(|r| is_terminal(r)) {
        let (l, p) = (fold(row.get("ログインID")), fold(row.get("PC名")));
        if (l.is_empty() || l == given(login)) && (p.is_empty() || p == given(pc)) {
            let shown = Some(text(row.get("PC名"))).filter(|t| !t.is_empty()).unwrap_or_else(|| text(row.get("ログインID")));
            return Rights::of(row, format!("この端末の行({shown})"));
        }
    }
    for want in [my_line, OTHER] {
        if let Some(row) = rows.iter().find(|r| !want.is_empty() && !is_terminal(r) && text(r.get("ライン")) == want) {
            return Rights::of(row, format!("ライン「{want}」の行"));
        }
    }
    fallback(my_line)
}

/// 表が無い・読めないときの決まり
pub fn fallback(my_line: &str) -> Rights {
    let (rest, comment, choose) = match my_line {
        "作業長" => (ALL, ALL, true),
        "コイル" => ("コイル", MINE, false),
        _ => ("コイル以外", MINE, false),
    };
    Rights { rest: rest.into(), comment: comment.into(), choose, origin: "プログラムの決まり".into() }
}

/// ファイルを見に行く間。直したら数秒で効く
const CHECK_EVERY: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Seen {
    checked: Option<Instant>,
    stamp: Option<(PathBuf, SystemTime, u64)>,
    rows: Option<Vec<Row>>,
}

/// 表の写し。ファイルが変わったときだけ読み直す
#[derive(Default)]
pub struct Table(Mutex<Seen>);

impl Table {
    /// 直したあと。次に読むとき、すぐ読み直す
    pub fn forget(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Seen::default();
    }

    /// 表の行。読めなければ None(プログラムの決まりで動く)。`place` は表のファイルの道を探す
    pub fn rows(&self, place: impl FnOnce() -> Option<PathBuf>) -> Option<Vec<Row>> {
        let mut seen = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if seen.checked.is_some_and(|t| t.elapsed() < CHECK_EVERY) {
            return seen.rows.clone();
        }
        seen.checked = Some(Instant::now());
        let target = place()?;
        if !target.exists() {
            if let Err(e) = ensure(&target) {
                log::warn(NAME, &format!("カレンダーマスタを確かめられませんでした: {}", error_text(&e)));
                return seen.rows.clone();
            }
        }
        let stamp = match std::fs::metadata(&target).and_then(|m| Ok((target.clone(), m.modified()?, m.len()))) {
            Ok(stamp) => stamp,
            Err(e) => {
                log::warn(NAME, &format!("カレンダーマスタを確かめられませんでした: {e}"));
                return seen.rows.clone();
            }
        };
        if seen.stamp.as_ref() != Some(&stamp) {
            match read(&target) {
                Ok(rows) => (seen.stamp, seen.rows) = (Some(stamp), Some(rows)),
                Err(e) => log::warn(NAME, &format!("カレンダーマスタの閲覧権限を読めませんでした: {}", error_text(&e))),
            }
        }
        seen.rows.clone()
    }
}

const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS \"閲覧権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT DEFAULT '', \"PC名\" TEXT DEFAULT '', \
\"ライン\" TEXT DEFAULT '', \"休みを見るライン\" TEXT DEFAULT '', \"連絡を見るライン\" TEXT DEFAULT '', \
\"宛先を選べる\" INTEGER DEFAULT 0, \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')";
const DEFAULT_ROWS: [(&str, &str, &str, i64, &str); 3] = [
    ("作業長", "全部", "全部", 1, "作業長は全ライン"),
    ("コイル", "コイル", "自分", 0, "コイルはコイルだけ"),
    ("その他", "コイル以外", "自分", 0, "ほかのラインは、休みはコイル以外・連絡は自分のライン宛"),
];

/// 表が無ければ作り、プログラムの決まりを入れる。フォルダが無ければ何もしない
pub fn ensure(target: &Path) -> rusqlite::Result<bool> {
    if !target.parent().is_some_and(Path::is_dir) {
        return Ok(false);
    }
    let mut conn = Connection::open(target)?;
    conn.busy_timeout(Duration::from_secs(10))?;
    let there: i64 = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name=?", [TABLE], |r| r.get(0))?;
    if there > 0 {
        return Ok(false);
    }
    let whole = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    whole.execute_batch(SCHEMA)?;
    // 錠を待つあいだに、ほかの PC が入れ終えていれば足さない
    if whole.query_row(&format!("SELECT count(*) FROM \"{TABLE}\""), [], |r| r.get::<_, i64>(0))? == 0 {
        for row in DEFAULT_ROWS {
            whole.execute(&format!("INSERT INTO \"{TABLE}\" (\"ライン\",\"休みを見るライン\",\"連絡を見るライン\",\"宛先を選べる\",\"備考\") VALUES (?,?,?,?,?)"),
                          rusqlite::params![row.0, row.1, row.2, row.3, row.4])?;
        }
    }
    whole.commit()?;
    log::info(NAME, &format!("{} に {TABLE} を作り、いままでの決まりを入れました", target.display()));
    Ok(true)
}

fn read(target: &Path) -> rusqlite::Result<Vec<Row>> {
    let conn = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    rows(&conn, &format!("SELECT * FROM \"{TABLE}\" ORDER BY \"管理番号\""), &[])
}
