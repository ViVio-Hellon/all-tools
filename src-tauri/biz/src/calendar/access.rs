//! アクセス権限の表と、この端末のライン(元: `calendar_app/access_control.py` のうち、同期で使う分)

use rusqlite::Connection;

use super::local::Local;
use super::store::{exec, find, Sql};
use crate::calendar_source_db::{Source, SourceConnection};
use crate::log;
use crate::pynum::{strip, Value};
use crate::pystr::casefold;
use crate::sqlite_toolkit::Row;

const NAME: &str = "access_control";
pub const TABLE: &str = "アクセス権限";
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS \"アクセス権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT DEFAULT '', \
\"PC名\" TEXT DEFAULT '', \"権限\" TEXT NOT NULL, \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')";
/// ラインの名前。並びは、決まりが2つ以上のラインに合うときに選ぶ順
const LINES: [&str; 9] = ["作業長", "コイル", "HVC", "機側", "LVC", "L-1", "AIM", "NS1", "大板小板"];
const DISABLED: [&str; 8] = ["0", "false", "no", "n", "×", "x", "無効", "off"];

fn text(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { strip(&v.py_str()).into() }
}
fn enabled(v: &Value) -> bool {
    !DISABLED.contains(&casefold(&text(v)).as_str())
}

/// 共有のマスタに表が無ければ作る
pub fn ensure_table(source: &SourceConnection) -> Source<()> {
    if !source.has_table(TABLE)? {
        source.execute(SCHEMA, &[])?;
        log::info(NAME, &format!("取り込み元に {TABLE} 表を作りました"));
    }
    Ok(())
}

/// 手元の写しを入れ替える
pub fn import(conn: &Connection, rows: &[Row]) -> Sql<usize> {
    exec(conn, &format!("DELETE FROM \"{TABLE}\""), &[])?;
    let mut n = 0;
    for row in rows {
        let right = text(row.get("権限"));
        if right.is_empty() {
            continue;
        }
        exec(conn, &format!("INSERT INTO \"{TABLE}\" (\"管理番号\",\"ログインID\",\"PC名\",\"権限\",\"有効\",\"備考\") VALUES (?,?,?,?,?,?)"),
             &[row.get("管理番号").clone(), text(row.get("ログインID")).into(), text(row.get("PC名")).into(), right.into(),
               Value::Int(enabled(row.get("有効")).into()), text(row.get("備考")).into()])?;
        n += 1;
    }
    Ok(n)
}

/// この端末に許されたライン(決まりが無ければ空)
fn granted(conn: &Connection, login: &str, pc: &str) -> Vec<&'static str> {
    let rows = find(conn, &format!("SELECT \"ログインID\", \"PC名\", \"権限\", \"有効\" FROM \"{TABLE}\" ORDER BY \"管理番号\""), &[]).unwrap_or_default();
    let same = |cell: &str, mine: &str| cell.is_empty() || casefold(cell) == casefold(mine);
    let rights: Vec<String> = rows.iter().filter(|r| {
        let (l, p) = (text(r.get("ログインID")), text(r.get("PC名")));
        enabled(r.get("有効")) && !(l.is_empty() && p.is_empty()) && same(&l, login) && same(&p, pc)
    }).map(|r| text(r.get("権限"))).collect();
    LINES.into_iter().filter(|n| rights.iter().any(|r| r == n)).collect()
}

/// 表で決まっているラインに合わせる。設定ファイルに書くのは Python(`local.save_line`)
pub fn enforce(conn: &Connection, local: &Local) -> Result<(), String> {
    let (login, pc) = (&local.boot.login, &local.boot.pc);
    let (lines, now) = (granted(conn, login, pc), local.my_line());
    let Some(line) = lines.first().filter(|_| !lines.contains(&now.as_str())) else {
        return Ok(());
    };
    local.host.save_line(line)?;
    let or = |t: &str, none: &str| if t.is_empty() { none.to_string() } else { t.to_string() };
    log::info(NAME, &format!("アクセス権限に合わせてラインを変えました: {} → {line} ({} @ {})", or(&now, "(未設定)"), or(login, "(不明)"), or(pc, "(不明)")));
    Ok(())
}
