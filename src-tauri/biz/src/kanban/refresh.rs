//! 表の中身だけを、Access の最新に入れ替える(元: `kanban/table_refresh.py`)。
//!
//! Access と共有DB の両方にある表について、選んだ表の中身だけを入れ替える。表の形と、ほかの表には触らない。
//! 看板の表は、状態の列(各端末が共有DB へ書いていて、Access には届いていない)を、いまの値のまま残す

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use chrono::{DateTime, Local};
use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::lines::*;
use super::shared::{connect_existing, ident, kanban_tables_in, not_kanban_reason, SharedDb, Soft};
use super::{keys, state, NAME};
use crate::accdb::{Accdb, Broken};
use crate::access_rights::TABLE_NAME as ACCESS_TABLE;
use crate::log;
use crate::pynum::{int_str, py_float, py_int, repr, strip, Value};
use crate::pyos::{self, file_name};
use crate::pystr::{casefold, nfkc};
use crate::source_db::TABLES;
use crate::sqlite_toolkit::{error_text, is_lock_error, run, select_text, Row};

const KEEPS_KANBAN: &str = "状態(赤・緑・注文中とその日時)はいまのまま残します";
/// 控えを残す数
const BACKUP_KEEP: usize = 10;

/// 入れ替えない表(このツールが書く表・ほかの画面で直す表)と、そのわけ
fn owned(table: &str) -> Option<&'static str> {
    Some(match table {
        "看板履歴" => "このツールが書き込む表です(看板集計の記録)",
        "看板コメント" => "このツールが書き込む表です(倉庫 ⇔ 現場のコメント)",
        "Form状態管理" => "このツールが書き込む表です(開いている端末の印)",
        ACCESS_TABLE => "マスタ管理で直す表です(書き間違えると誰も入れなくなるため)",
        "タブ表示権限" => "日報複合ツールの大設定で直す表です(どのタブを出すか)",
        _ => return None,
    })
}

/// Access が自分のために持っている表
fn is_internal(name: &str) -> bool {
    let attached = |t: &str| t.len() > 32 && t.is_char_boundary(32) && t[..32].bytes().all(|b| b.is_ascii_hexdigit()) && t[32..].starts_with('_');
    name.starts_with("MSys") || name.starts_with('~') || name.strip_prefix("f_").is_some_and(attached)
}

/// 3桁ごとに区切る
fn comma(n: usize) -> String {
    let t = n.to_string();
    t.char_indices().fold(String::new(), |mut out, (i, c)| {
        if i > 0 && (t.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
        out
    })
}
fn some_of(names: &[String], n: usize) -> String {
    names[..names.len().min(n)].join("、") + if names.len() > n { " …" } else { "" }
}
pub(super) fn file_time(at: SystemTime) -> String {
    DateTime::<Local>::from(at).format("%Y/%m/%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------- 読む
#[derive(Debug)]
struct Source {
    name: String,
    columns: Vec<String>,
    rows: Vec<Row>,
    /// Access の表の定義に書かれた行数
    defined: Option<usize>,
}
type Sources = Arc<Vec<Source>>;
/// (大きさ, 更新日時)と、読んだ中身
type Known = (PathBuf, (u64, SystemTime), Sources);
/// 中を見る → 入れ替える で2回読まない。大きいので1つだけ覚える
static LAST: Mutex<Option<Known>> = Mutex::new(None);

#[derive(Debug, PartialEq)]
pub enum Kind {
    Access,
    Sqlite,
}

/// 受け取れる大きさの上限は、画面の道(`doors.rs`)が見る
const ACCEPTS: [&str; 5] = [".accdb", ".mdb", ".sqlite3", ".sqlite", ".db"];

/// 画面に落とされたファイルを、手元の作業フォルダへ置く。同じ名前なら置き換える。
/// 画面の言う大きさと違えば置かない(欠けたファイルを読ませない)
pub fn save_upload(name: &str, content: &[u8], folder: &Path, expected: Option<i64>) -> Result<PathBuf, String> {
    let name = file_name(Path::new(&name.replace('\\', "/")));
    if !ACCEPTS.contains(&crate::pypath::splitext(&name).1.to_lowercase().as_str()) {
        return Err("Access(.accdb / .mdb)か sqlite3(.sqlite3 / .db)のファイルを落としてください。".into());
    }
    let target = folder.join(&name);
    let drop_it = || {
        let _ = std::fs::remove_file(&target);
    };
    pyos::make_dirs(folder)?;
    std::fs::write(&target, content).map_err(|e| {
        drop_it();
        format!("ファイルを受け取れませんでした({})", pyos::error_text(&e, &target))
    })?;
    let size = content.len() as i64;
    if let Some(expected) = expected.filter(|n| *n != size) {
        drop_it();
        log::warn(NAME, &format!("入れ替えに使うファイルが欠けて届きました: {name} ({size} / {expected} バイト)"));
        return Err(format!("{name} が欠けて届きました({} / {} バイト)。もう一度落とすか、「参照...」でファイルの場所を選んでください。", comma(size as usize), comma(expected as usize)));
    }
    *LAST.lock().unwrap_or_else(|e| e.into_inner()) = None;
    log::info(NAME, &format!("入れ替えに使うファイルを受け取りました: {} ({size} バイト)", target.display()));
    Ok(target)
}

/// ファイルの頭を見て、中身の種類を言う。読めないものなら、そのわけ
pub fn sniff(path: &Path) -> Result<Kind, String> {
    let name = file_name(path);
    let mut head = Vec::new();
    let size = (|| {
        let f = std::fs::File::open(path)?;
        let size = f.metadata()?.len() as usize;
        f.take(32).read_to_end(&mut head).map(|_| size)
    })().map_err(|e| format!("{name} を開けませんでした({})。", pyos::error_text(&e, path)))?;
    if head.starts_with(b"\0\x01\0\0") && (head[4..].starts_with(b"Standard Jet DB") || head[4..].starts_with(b"Standard ACE DB")) {
        return Ok(Kind::Access);
    }
    if head.starts_with(b"SQLite format 3\0") {
        return Ok(Kind::Sqlite);
    }
    let place = format!("{name}({} バイト)", comma(size));
    Err(if size == 0 {
        format!("{place} は空です。書きかけか、コピー・同期に失敗したファイルです。元の Access のファイルを選び直してください。")
    } else if head.iter().all(|b| *b == 0) {
        format!("{place} は頭が 0 ばかりで、Access のファイルとして読めません。壊れているか、コピー・同期の途中です。元の Access のファイルを選び直してください。")
    } else if head.starts_with(b"PK\x03\x04") {
        format!("{place} の中身は Access ではなく zip の形(Excel の .xlsx など)です。")
    } else if head.starts_with(b"\xd0\xcf\x11\xe0") {
        format!("{place} の中身は Access ではなく、Office の別の形(Excel の .xls など)です。")
    } else {
        let bytes: Vec<String> = head.iter().take(16).map(|b| format!("{b:02x}")).collect();
        format!("{place} の中身は Access のファイルではないようです(頭の16バイト: {})。名前だけ .accdb / .mdb に変えたファイルかもしれません。", bytes.join(" "))
    })
}

fn read_source(path: &Path) -> Result<Sources, String> {
    let stamp = std::fs::metadata(path).and_then(|m| Ok((m.len(), m.modified()?))).map_err(|e| format!("ファイルを開けません: {}({})", path.display(), pyos::error_text(&e, path)))?;
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, _, tables)) = last.as_ref().filter(|(p, s, _)| p == path && *s == stamp) {
        return Ok(tables.clone());
    }
    let tables = match sniff(path)? {
        Kind::Access => read_access(path).map_err(|e| format!("Access を読めませんでした: {}", if let Broken::Os(e) = &e { pyos::error_text(e, path) } else { e.to_string() }))?,
        Kind::Sqlite => read_sqlite(path)?,
    };
    let tables = Arc::new(tables);
    *last = Some((path.into(), stamp, tables.clone()));
    Ok(tables)
}

fn read_access(path: &Path) -> Result<Vec<Source>, Broken> {
    let db = Accdb::open(path)?;
    db.table_names(false)?.into_iter().filter(|n| !is_internal(n)).map(|name| {
        let (columns, cells) = db.read_table(&name)?;
        let columns: Vec<String> = columns.into_iter().map(|c| c.name).collect();
        let rows = cells.iter().map(|row| {
            let values = columns.iter().zip(row).map(|(n, c)| Ok((n.clone(), c.to_sqlite().ok_or_else(|| Broken::Shape(format!("{name} の {n} に、入れられない大きさの数があります")))?)));
            values.collect::<Result<Vec<_>, Broken>>().map(Row)
        }).collect::<Result<Vec<_>, _>>()?;
        let defined = Some(db.defined_rows(&name)? as usize);
        Ok(Source { name, columns, rows, defined })
    }).collect()
}

fn read_sqlite(path: &Path) -> Result<Vec<Source>, String> {
    let conn = connect_existing(path).and_then(|c| c.pragma_update(None, "query_only", 1).map(|()| c)).map_err(|e| format!("sqlite3 を開けません: {}", error_text(&e)))?;
    let broken = |e: String| format!("sqlite3 を読めませんでした: {e}");
    let names = select_text(&conn, TABLES, &[]).map_err(broken)?;
    names.iter().map(|r| r.get("name").py_str()).filter(|n| !is_internal(n)).map(|name| {
        let sql = format!("SELECT * FROM {}", ident(&name));
        let columns = conn.prepare(&sql).map(|s| s.column_names().into_iter().map(String::from).collect()).map_err(|e| broken(error_text(&e)))?;
        Ok(Source { rows: select_text(&conn, &sql, &[]).map_err(broken)?, name, columns, defined: None })
    }).collect()
}

// ---------------------------------------------------------------- 中を見る
/// 文字化けの疑いがある行の数
fn suspects(src: &Source) -> usize {
    src.rows.iter().filter(|r| r.0.iter().any(|(_, v)| matches!(v, Value::Text(t) if t.contains('\u{fffd}')))).count()
}

/// 入れ替えられないわけ。できるなら空
fn refusal(src: &Source, dest: &[String]) -> String {
    let suspect = suspects(src);
    if let Some(why) = owned(&src.name) {
        return format!("{why}。Access の中身では入れ替えません");
    }
    if suspect > 0 {
        return format!("文字化けの疑いがある行が {suspect}行 あります。Access の中身と見比べてください");
    }
    if let Some(n) = src.defined.filter(|n| *n != src.rows.len()) {
        // 読み落とした看板を「Access で消した」と取り違えて消さない
        return format!("Access の表の定義では {}行 ですが、読めたのは {}行 です。Access で「データベースの最適化/修復」をしてから選び直してください", comma(n), comma(src.rows.len()));
    }
    if !src.columns.iter().any(|c| dest.contains(c)) {
        return "共有DBの表と、同じ名前の列が 1 つもありません".into();
    }
    if !is_kanban_table(&src.name) {
        return String::new();
    }
    if ![&src.columns[..], dest].iter().all(|cols| cols.iter().any(|c| c == COL_KEY)) {
        return format!("{COL_KEY} の列がありません(看板を突き合わせられません)");
    }
    let mut numbers: Vec<String> = src.rows.iter().map(number).collect();
    if numbers.iter().any(String::is_empty) {
        return format!("{COL_KEY} が空の行があります");
    }
    numbers.sort();
    let mut twice: Vec<String> = numbers.windows(2).filter(|w| w[0] == w[1]).map(|w| w[0].clone()).collect();
    twice.dedup();
    if twice.is_empty() { String::new() } else { format!("{COL_KEY} が重なっています: {}", twice[..twice.len().min(10)].join(", ")) }
}

fn number(row: &Row) -> String {
    keys::normalize(row.get(COL_KEY))
}
fn is_active(row: &Row) -> bool {
    state::is_active(|c| row.get(c).clone())
}
fn is_state(column: &str) -> bool {
    state::STATE_COLUMNS.contains(&column)
}

/// 断るわけと、その種類
type Refuse = (String, &'static str);

/// 読むファイル。だめなら、そのわけ
fn check_paths(source: &str, shared: &SharedDb) -> Result<PathBuf, Refuse> {
    let text = strip(source);
    if text.is_empty() {
        return Err(("Access のファイルを選んでください。".into(), "no_file"));
    }
    let src = pyos::plain(text);
    if !src.is_file() {
        return Err((format!("ファイルが見つかりません: {}", src.display()), "no_file"));
    }
    if !shared.exists() {
        return Err(("共有DBに届きません。「接続先」を確かめてください。".into(), "no_dest"));
    }
    let dest = pyos::plain(&shared.path);
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    if real(&src) == real(&dest) {
        return Err(("選んだのは、いま使っている共有DBそのものです。Access(.accdb)か、Access を変換した別のファイルを選んでください。".into(), "same_file"));
    }
    match kanban_tables_in(&dest) {
        Err(why) => Err((format!("共有DBの中を確かめられません: {why}"), "no_dest")),
        Ok((kanban, others)) if kanban.is_empty() => Err((format!("書き込み先の共有DBが看板マスタではありません。{}\n「接続先」を確かめてください。", not_kanban_reason(&dest.display().to_string(), &others)), "no_dest")),
        Ok(_) => Ok(src),
    }
}

/// 看板の表をラインの並びで先に、ほかは名前の順
fn order(name: &str) -> (u8, usize, String) {
    name.strip_prefix(TABLE_PREFIX).map_or((1, 0, name.into()), |code| (0, line_order(code), name.into()))
}
fn in_order<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = names.cloned().collect();
    out.sort_by_key(|n| order(n));
    out
}

#[derive(Default)]
struct Facts {
    path: String,
    size: u64,
    modified: String,
    tables: usize,
    kanban: Vec<String>,
}
impl Facts {
    fn of(path: &Path, names: &[&String]) -> Self {
        let meta = std::fs::metadata(path).ok();
        Self {
            path: path.display().to_string(), tables: names.len(), kanban: in_order(names.iter().copied().filter(|n| is_kanban_table(n))),
            size: meta.as_ref().map_or(0, |m| m.len()), modified: meta.and_then(|m| m.modified().ok()).map_or_else(String::new, file_time),
        }
    }
    fn json(&self) -> J {
        json!({"path": self.path, "name": file_name(Path::new(&self.path)), "size": self.size, "modified": self.modified, "tables": self.tables, "kanban_tables": self.kanban})
    }
}

#[derive(Default)]
struct Plan {
    source: String,
    dest: String,
    ok: bool,
    message: String,
    tables: Vec<J>,
    only_source: Vec<String>,
    only_dest: Vec<String>,
    near: Vec<(String, String)>,
    hint: String,
    from: Facts,
    to: Facts,
}

/// 選んだファイルの中を見る。書かない
pub fn plan(source: &str, shared: &SharedDb) -> Result<J, String> {
    let mut p = Plan { source: strip(source).into(), ..Plan::default() };
    if let Err(why) = look(&mut p, shared)? {
        p.message = why;
    }
    Ok(json!({"source": p.source, "dest": p.dest, "ok": p.ok, "message": p.message, "access": !p.source.is_empty() && sniff(Path::new(&p.source)) == Ok(Kind::Access),
        "only_in_source": p.only_source, "only_in_dest": p.only_dest, "hint": p.hint, "near": p.near, "source_facts": p.from.json(), "dest_facts": p.to.json(), "tables": p.tables}))
}

fn look(p: &mut Plan, shared: &SharedDb) -> Result<Result<(), String>, String> {
    let path = match check_paths(&p.source, shared) {
        Ok(path) => path,
        Err((why, _)) => return Ok(Err(why)),
    };
    p.dest = shared.path.clone();
    let tables = match read_source(&path) {
        Ok(t) => t,
        Err(why) => return Ok(Err(why)),
    };
    let dest = match shared.table_names().soft()? {
        Ok(names) => names,
        Err(why) => return Ok(Err(why)),
    };
    let dest: Vec<&String> = dest.iter().filter(|n| !is_internal(n)).collect();
    p.from = Facts::of(&path, &tables.iter().map(|t| &t.name).collect::<Vec<_>>());
    p.to = Facts::of(&pyos::plain(&shared.path), &dest);
    p.only_dest = in_order(dest.iter().copied().filter(|n| !tables.iter().any(|t| t.name == **n)));
    let mut can = 0;
    for name in in_order(tables.iter().map(|t| &t.name)) {
        let src = tables.iter().find(|t| t.name == name).expect("いま並べた名前");
        if !dest.contains(&&name) {
            p.only_source.push(name);
            continue;
        }
        match candidate(shared, src) {
            Ok((row, ok)) => {
                can += usize::from(ok);
                p.tables.push(row);
            }
            Err(e) => {
                // 読めなかった表を「0 行」「列が無い」と見せない
                let why = Err(e).soft()?.map_err(|why| format!("共有DBを読めませんでした。少ししてからもう一度選んでください: {why}"));
                (p.tables, p.only_source) = (Vec::new(), Vec::new());
                return Ok(why);
            }
        }
    }
    p.ok = true;
    let flat = |n: &str| casefold(&nfkc(n).split(crate::pynum::is_space).collect::<String>());
    p.near = p.only_source.iter().filter_map(|a| p.only_dest.iter().find(|b| flat(a) == flat(b)).map(|b| (a.clone(), b.clone()))).collect();
    p.message = if p.tables.is_empty() {
        format!("選んだファイル(表 {} 個)と共有DB(表 {} 個)に、同じ名前の表が 1 つもありません。何も入れ替えられません。", tables.len(), p.to.tables)
    } else {
        let extra = if p.only_source.is_empty() { String::new() } else { format!("(Access にだけある表 {} 個は扱いません)", p.only_source.len()) };
        format!("共有DBにもある表が {} 個あり、そのうち {can} 個の中身を Access の最新に入れ替えられます。{extra}", p.tables.len())
    };
    p.hint = hint(&path, p);
    Ok(Ok(()))
}

/// 両方にある表1つ。入れ替えられるか
fn candidate(shared: &SharedDb, src: &Source) -> super::shared::Read<(J, bool)> {
    let dest = shared.column_names(&src.name)?;
    let count = shared.select(&format!("SELECT COUNT(*) AS n FROM {}", ident(&src.name)), &[])?;
    let current = count.first().map_or(J::Null, |r| if let Value::Int(n) = r.get("n") { (*n).into() } else { J::Null });
    let (why, kanban) = (refusal(src, &dest), is_kanban_table(&src.name));
    let left: Vec<&String> = src.columns.iter().filter(|c| !dest.contains(c)).collect();
    let preview = if kanban && why.is_empty() { preview(shared, src, &dest) } else { String::new() };
    let ok = why.is_empty();
    Ok((json!({"name": src.name, "rows": src.rows.len(), "current_rows": current, "columns": src.columns, "not_copied": left, "suspect": suspects(src), "refresh_why": why, "can_refresh": ok,
        "keeps": if kanban { KEEPS_KANBAN } else { "" }, "preview": preview}), ok))
}

/// 何が起きているかの一言(両方にある表が無い・看板の表の名前が合わない)
fn hint(path: &Path, p: &Plan) -> String {
    if p.tables.iter().any(|t| t["name"].as_str().is_some_and(is_kanban_table)) {
        return String::new();
    }
    let mut lines = Vec::new();
    if p.from.kanban.is_empty() {
        lines.push(format!("選んだファイルには看板の表(看板_LVC など)が 1 つもありません: {}", file_name(path)));
        if path.file_stem().is_some_and(|s| s.to_string_lossy().contains("梱包資材")) || p.only_source.iter().any(|n| n == ACCESS_TABLE) {
            lines.push(format!("選んだのは梱包資材マスタのようです。このツールが入れ替えるのは看板マスタ(共有DB {})の表だけです。", file_name(Path::new(&p.dest))));
        }
        lines.push("看板マスタの Access(看板マスタ.accdb)を選んでください。".into());
    } else if !p.to.kanban.is_empty() {
        lines.push(format!("看板の表はありますが、共有DBの看板の表と名前が合いません。選んだファイル: {} / 共有DB: {}", some_of(&p.from.kanban, 8), some_of(&p.to.kanban, 8)));
    }
    if !p.near.is_empty() {
        let pairs: Vec<String> = p.near.iter().take(8).map(|(a, b)| format!("「{a}」⇔「{b}」")).collect();
        lines.push(format!("名前の書き方(全角/半角・大文字/小文字・空白)だけが違う表があります。別の表として扱い、入れ替えません: {}", pairs.join("、")));
    }
    lines.join("\n")
}

/// 比べるときの字(5.0 は 5)
fn plain(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Float(f) if f.is_finite() && f.fract() == 0.0 => int_str(*f).unwrap_or_default(),
        other => strip(&other.py_str()).into(),
    }
}

/// 共有DB の看板を、管理番号ごとに1行へ。重なっていたら、動いている行(同じなら後の行)を取る
fn by_number(rows: &[Row]) -> Vec<(String, &Row)> {
    let mut out: Vec<(String, &Row)> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    for row in rows {
        let k = number(row);
        match at.get(&k) {
            None => {
                at.insert(k.clone(), out.len());
                out.push((k, row));
            }
            Some(&i) if is_active(out[i].1) && !is_active(row) => {}
            Some(&i) => out[i].1 = row,
        }
    }
    out
}

/// 入れ替えると、何枚の看板がどうなるか
fn preview(shared: &SharedDb, src: &Source, dest: &[String]) -> String {
    let Ok(current) = shared.read_table(&src.name) else {
        return String::new();
    };
    let now = by_number(&current);
    let find: HashMap<&str, &Row> = now.iter().map(|(k, r)| (k.as_str(), *r)).collect();
    let compare: Vec<&String> = src.columns.iter().filter(|c| dest.contains(c) && !is_state(c)).collect();
    let (mut changed, mut added, mut there) = (0, 0, std::collections::HashSet::new());
    for s in &src.rows {
        let k = number(s);
        match find.get(k.as_str()) {
            None => added += 1,
            Some(r) => changed += usize::from(compare.iter().any(|c| plain(s.get(c)) != plain(r.get(c)))),
        }
        there.insert(k);
    }
    let gone: Vec<&Row> = now.iter().filter(|(k, _)| !there.contains(k)).map(|(_, r)| *r).collect();
    let kept = gone.iter().filter(|r| is_active(r)).count();
    let doubled = current.len() - now.len();
    if changed + added + gone.len() + doubled == 0 {
        return "Access と同じです(入れ替えても変わりません)".into();
    }
    let mut text = format!("看板: 変わる {changed}・足す {added}・消す {}", gone.len() - kept);
    if kept > 0 {
        text += &format!("・残す(Access に無いが発注中など) {kept}");
    }
    text += " 枚";
    if doubled > 0 {
        text += &format!("(共有DBで同じ管理番号が重なっている {doubled} 行を 1 行にまとめます)");
    }
    text
}

// ---------------------------------------------------------------- 入れ替える
/// 入れ替えた結果
#[derive(Debug, Default)]
pub struct Refreshed {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    /// (表, 前の行数, 後の行数)
    pub tables: Vec<(String, usize, usize)>,
    pub notes: Vec<String>,
    pub backup: String,
    pub written: String,
    pub written_at: String,
    pub verified: String,
}
impl Refreshed {
    pub fn json(&self) -> J {
        let tables: Vec<J> = self.tables.iter().map(|(n, b, a)| json!({"name": n, "before": b, "after": a})).collect();
        json!({"ok": self.ok, "message": self.message, "reason": self.reason, "refreshed": tables, "notes": self.notes, "backup": self.backup,
               "written": self.written, "written_at": self.written_at, "verified": self.verified})
    }
}

/// 書いたあとの表にあるはずの行。`columns` の列だけを比べる
struct Expect {
    columns: Vec<String>,
    rows: Vec<Row>,
}

/// 選んだ表の中身を、選んだファイルの中身に入れ替える
pub fn refresh(source: &str, shared: &SharedDb, tables: &[String], backup_dir: &Path) -> Result<Refreshed, String> {
    let refused = |message: String, reason: &'static str| Ok(Refreshed { message, reason, ..Refreshed::default() });
    let path = match check_paths(source, shared) {
        Ok(p) => p,
        Err((why, reason)) => return refused(why, reason),
    };
    let mut wanted: Vec<&String> = Vec::new();
    for t in tables.iter().filter(|t| !t.is_empty()) {
        if !wanted.contains(&t) {
            wanted.push(t);
        }
    }
    if wanted.is_empty() {
        return refused("入れ替える表を選んでください。".into(), "nothing");
    }
    let src = match read_source(&path) {
        Ok(t) => t,
        Err(why) => return refused(why, "read_failed"),
    };
    let dest = match shared.table_names().soft()? {
        Ok(names) => names,
        Err(why) => return refused(why, "read_failed"),
    };
    let (mut chosen, mut refusals) = (Vec::new(), Vec::new());
    for name in wanted {
        let Some(table) = src.iter().find(|t| t.name == *name) else {
            refusals.push(format!("{name}(選んだファイルに無い)"));
            continue;
        };
        if !dest.contains(name) {
            refusals.push(format!("{name}(共有DBに無い)"));
            continue;
        }
        let why = match shared.column_names(name).soft()? {
            Ok(columns) => refusal(table, &columns),
            Err(why) => return refused(format!("共有DBを読めませんでした。何も変えていません: {why}"), "read_failed"),
        };
        if why.is_empty() { chosen.push(table) } else { refusals.push(format!("{name}({why})")) }
    }
    if !refusals.is_empty() {
        return refused(format!("入れ替えられない表があります: {}。何も変えていません。", refusals.join("、")), "nothing");
    }
    let file = pyos::plain(&shared.path);
    let backup = match take_backup(&file, backup_dir) {
        Ok(p) => p.display().to_string(),
        Err(why) => return refused(format!("書く前の控えを取れませんでした({why})。何も変えていません。"), "write_failed"),
    };
    log::info(NAME, &format!("表の中身を入れ替えます: {} → {}(控え: {backup})", path.display(), shared.path));
    let (mut done, mut notes, mut failed, mut expected) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for table in chosen {
        let name = &table.name;
        match shared.transaction(|conn| refresh_one(conn, table)) {
            Ok((before, after, note, expect)) => {
                log::info(NAME, &format!("表の中身を入れ替えました: {name} {before}→{after}行 {note}"));
                if !note.is_empty() {
                    notes.push(format!("{name}: {note}"));
                }
                done.push((name.clone(), before, after));
                expected.push(expect);
            }
            Err(why) => {
                log::warn(NAME, &format!("表の中身を入れ替えられませんでした: {name}: {why}"));
                let shown = if is_lock_error(&why) {
                    format!("ほかの PC が共有DBに書いている最中で、{} 秒待っても書けませんでした。少し待ってからもう一度入れ替えてください", shared.busy.as_secs_f64())
                } else {
                    why
                };
                failed.push(format!("{name}({shown})"));
            }
        }
    }
    if done.is_empty() {
        return Ok(Refreshed { backup, ..refused(format!("入れ替えられませんでした: {}。共有DBは変えていません。", failed.join("、")), "write_failed")? });
    }
    let shown: Vec<String> = done.iter().map(|(t, b, a)| format!("{t}({}行 → {}行)", comma(*b), comma(*a))).collect();
    let mut message = format!("中身を Access の最新に入れ替えました: {}。", shown.join("、"));
    if !failed.is_empty() {
        message += &format!(" ただし次は入れ替えられませんでした(元のまま): {}", failed.join("、"));
    }
    let (written_at, verified, unmatched) = verify(&file, &done, &expected);
    if !unmatched.is_empty() {
        // ファイルのロックが効いていない共有フォルダで、ほかの PC が同時に書くと混ざることがある
        message += &format!(" ✕ 書いたあと開き直すと入れ替えた中身と合いません: {}。ほかの PC が同時に書いた可能性があります。もう一度入れ替えてください(書く前の控え: {backup})。", unmatched.join("、"));
    }
    let ok = failed.is_empty() && unmatched.is_empty();
    Ok(Refreshed { ok, message, reason: if ok { "" } else { "write_failed" }, tables: done, notes, backup, written: shared.path.clone(), written_at, verified })
}

/// 1つの表を入れ替える(1回で確定)。確定する前に読み直して、書くつもりの中身と照らし合わせる
fn refresh_one(conn: &Connection, src: &Source) -> Result<(usize, usize, String, Expect), String> {
    let (name, kanban) = (ident(&src.name), is_kanban_table(&src.name));
    let all = format!("SELECT * FROM {name}");
    let dest: Vec<String> = select_text(conn, &format!("PRAGMA table_info({name})"), &[])?.iter().map(|r| r.get("name").py_str()).collect();
    let common: Vec<&String> = src.columns.iter().filter(|c| dest.contains(c)).collect();
    let current = select_text(conn, &all, &[])?;
    let (rows, note) = if kanban { merge(src, &current, &common, &dest) } else {
        (src.rows.iter().map(|r| Row(common.iter().map(|c| ((*c).clone(), r.get(c).clone())).collect())).collect(), String::new())
    };
    let put = |sql: &str, params: &[Value]| run(conn, sql, params).map_err(|e| error_text(&e));
    put(&format!("DELETE FROM {name}"), &[])?;
    for row in &rows {
        let columns: Vec<String> = row.0.iter().map(|(n, _)| ident(n)).collect();
        let values: Vec<Value> = row.0.iter().map(|(_, v)| v.clone()).collect();
        put(&format!("INSERT INTO {name} ({}) VALUES ({})", columns.join(", "), vec!["?"; values.len()].join(", ")), &values)?;
    }
    let written = select_text(conn, &all, &[])?;
    // 看板の状態の列は比べない(確定したあとは、ほかの PC が看板画面で書いてよい列)
    let expect = Expect { columns: common.into_iter().filter(|c| !(kanban && is_state(c))).cloned().collect(), rows };
    if let Some(why) = compare(&expect, &written) {
        return Err(format!("書いた中身が入れ替えるつもりの中身と合わないので、書く前に戻しました({why})"));
    }
    Ok((current.len(), written.len(), note, expect))
}

/// 看板の表: 資材・サイズなどは Access、状態はいまのまま
fn merge(src: &Source, current: &[Row], common: &[&String], dest: &[String]) -> (Vec<Row>, String) {
    let now = by_number(current);
    let find: HashMap<&str, &Row> = now.iter().map(|(k, r)| (k.as_str(), *r)).collect();
    let set = |row: &mut Row, column: &str, value: Value| match row.0.iter_mut().find(|(n, _)| n == column) {
        Some((_, v)) => *v = value,
        None => row.0.push((column.into(), value)),
    };
    let states = || state::STATE_COLUMNS.into_iter().filter(|c| dest.iter().any(|d| d == c));
    let (mut rows, mut added, mut there) = (Vec::new(), 0, std::collections::HashSet::new());
    for s in &src.rows {
        let k = number(s);
        let mut row = Row(common.iter().map(|c| ((*c).clone(), s.get(c).clone())).collect());
        if let Some(old) = find.get(k.as_str()) {
            // 管理番号も、いまの書き方のまま(TEXT の列へ 1.0 を書くと、端末の写しでは別の看板になる)
            for c in states().chain(dest.iter().filter(|d| !common.contains(d) && !is_state(d)).map(String::as_str)).chain([COL_KEY]) {
                set(&mut row, c, old.get(c).clone());
            }
        } else {
            added += 1;
            if let Value::Float(f) = *row.get(COL_KEY) {
                if f.is_finite() && f.fract() == 0.0 {
                    set(&mut row, COL_KEY, Value::Int(f as i64));
                }
            }
            for c in states().filter(|c| !common.iter().any(|x| x == c)) {
                set(&mut row, c, state::initial(c).into());
            }
        }
        there.insert(k);
        rows.push(row);
    }
    let (kept, dropped): (Vec<_>, Vec<_>) = now.iter().filter(|(k, _)| !there.contains(k)).partition(|(_, r)| is_active(r));
    rows.extend(kept.iter().map(|(_, r)| Row(dest.iter().map(|c| (c.clone(), r.get(c).clone())).collect())));
    let mut parts = vec!["状態はいまのまま".to_string()];
    let doubled = current.len() - now.len();
    if doubled > 0 {
        parts.push(format!("共有DBで同じ管理番号が重なっていた {doubled} 行を 1 行にまとめました"));
    }
    if added > 0 {
        parts.push(format!("Access で足された看板 {added} 枚を足しました"));
    }
    if !dropped.is_empty() {
        parts.push(format!("Access に無い看板 {} 枚を消しました", dropped.len()));
    }
    if !kept.is_empty() {
        let numbers: Vec<&str> = kept.iter().take(10).map(|(k, _)| k.as_str()).collect();
        parts.push(format!("Access に無いが発注中・発送済み・注文中の看板 {} 枚({})は残しました", kept.len(), numbers.join(", ")));
    }
    (rows, parts.join("・"))
}

/// 照らし合わせの値。数と、数に読める文字はそろえる(列の型で SQLite が書き方を変えるのは、誤りではない)
fn check_value(v: &Value) -> String {
    let float = |f: f64| if f.is_finite() && f.fract() == 0.0 { int_str(f).unwrap_or_default() } else { repr(f) };
    match v {
        Value::Null => String::new(),
        Value::Bool(b) => i64::from(*b).to_string(),
        Value::Int(i) => i.to_string(),
        Value::Float(f) => float(*f),
        Value::Blob(b) => b.iter().map(|x| format!("{x:02x}")).collect(),
        Value::Text(t) => match (py_int(strip(t)), py_float(t)) {
            (Some(n), _) => n.to_string(),
            (None, Some(f)) if f.is_finite() => float(f),
            _ => t.clone(),
        },
    }
}

/// 書くつもりの行と、書いた表の行を、数で突き合わせる。違えば、そのわけ
fn compare(expect: &Expect, actual: &[Row]) -> Option<String> {
    let shape = |rows: &[Row]| -> Vec<Vec<String>> { rows.iter().map(|r| expect.columns.iter().map(|c| check_value(r.get(c))).collect()).collect() };
    let (want, got) = (shape(&expect.rows), shape(actual));
    /// `a` にあって `b` に無い行の数と、その1つ目
    fn rest<'a>(a: &'a [Vec<String>], b: &[Vec<String>]) -> (usize, Option<&'a Vec<String>>) {
        let mut count: HashMap<&Vec<String>, i64> = HashMap::new();
        a.iter().for_each(|r| *count.entry(r).or_default() += 1);
        b.iter().for_each(|r| *count.entry(r).or_default() -= 1);
        (count.values().filter(|n| **n > 0).sum::<i64>() as usize, a.iter().find(|r| count[r] > 0))
    }
    let (lacking, extra) = (rest(&want, &got), rest(&got, &want));
    let mut parts = vec![format!("書くつもり {}行 / 書いた表 {}行", comma(want.len()), comma(got.len()))];
    for (label, (n, example)) in [("書いた表に無い行", lacking), ("書くつもりの無い行", extra)] {
        if let Some(row) = example {
            let cells: Vec<String> = expect.columns.iter().zip(row).take(6).map(|(c, v)| format!("{c}={}", if v.is_empty() { "(空)" } else { v })).collect();
            parts.push(format!("{label} {}行(例: {})", comma(n), cells.join(" ")));
        }
    }
    (parts.len() > 1).then(|| parts.join("、"))
}

/// 書いたあと、共有DB のファイルを直接開き直して確かめる。(更新日時, 結果の一言, 合わなかった表)
fn verify(path: &Path, done: &[(String, usize, usize)], expected: &[Expect]) -> (String, String, Vec<String>) {
    let at = std::fs::metadata(path).and_then(|m| m.modified()).map_or_else(|_| String::new(), file_time);
    let look = || -> Result<Vec<Vec<Row>>, String> {
        let conn = connect_existing(path).and_then(|c| c.pragma_update(None, "query_only", 1).map(|()| c)).map_err(|e| error_text(&e))?;
        done.iter().map(|(t, ..)| select_text(&conn, &format!("SELECT * FROM {}", ident(t)), &[])).collect()
    };
    let found = match look() {
        Ok(f) => f,
        Err(why) => return (at, format!("ファイルを開き直して確かめられませんでした({why})"), Vec::new()),
    };
    let mut bad: Vec<String> = done.iter().zip(&found).filter(|((_, _, a), f)| *a != f.len()).map(|((t, ..), f)| format!("{t}(ファイルでは {} 行)", f.len())).collect();
    if bad.is_empty() {
        bad = done.iter().zip(&found).zip(expected).filter_map(|(((t, ..), f), e)| compare(e, f).map(|why| format!("{t}({why})"))).collect();
    }
    if !bad.is_empty() {
        return (at, format!("⚠ ファイルの中身が入れ替えた結果と合いません: {}", bad.join("、")), bad);
    }
    let counts: Vec<String> = done.iter().zip(&found).map(|((t, ..), f)| format!("{t} {} 行", comma(f.len()))).collect();
    (at, format!("ファイルを開き直して確かめました: {}(中身も入れ替えたとおり)", counts.join("、")), Vec::new())
}

/// 書く前に、共有DB を手元へ写す。古いものから消して、数を保つ
fn take_backup(dest: &Path, folder: &Path) -> Result<PathBuf, String> {
    let (stem, ext) = (dest.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned()), dest.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy())));
    let head = format!("{stem}_中身を入れ替える前_");
    let target = folder.join(format!("{head}{}{ext}", Local::now().format("%Y%m%d_%H%M%S")));
    pyos::make_dirs(folder)?;
    std::fs::File::open(dest).and_then(|mut from| std::io::copy(&mut from, &mut std::fs::File::create(&target)?)).map_err(|e| pyos::error_text(&e, dest))?;
    let mut old: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| file_name(p).strip_prefix(&head).is_some_and(|rest| rest.ends_with(&ext))).collect();
    old.sort();
    for stale in &old[..old.len().saturating_sub(BACKUP_KEEP)] {
        let _ = std::fs::remove_file(stale); // 消せなければ、次の機会に
    }
    Ok(target)
}

/// 入れ替える前に、画面が確かめたファイルと同じかを見る。違えば、そのわけ。`seen` は「読む」の答え
pub fn stale(seen: &J, path: &str) -> Option<&'static str> {
    if !seen.is_object() {
        return None;
    }
    if strip(seen["source"].as_str().unwrap_or("")) != strip(path) {
        return Some("確かめたファイルと、入れ物のファイルの場所が違います。もう一度「読む」を押して、中身を確かめてから入れ替えてください。");
    }
    let meta = std::fs::metadata(path).ok()?; // 無いことは、入れ替えのほうが理由を添えて断る
    let modified = seen["modified"].as_str().filter(|m| !m.is_empty());
    let changed = seen["size"].as_u64().is_some_and(|n| n != meta.len()) || modified.is_some_and(|m| meta.modified().map(file_time).ok().as_deref() != Some(m));
    changed.then_some("確かめたあとに、そのファイルの中身が変わっています。もう一度「読む」を押して、中身を確かめてから入れ替えてください。")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 確かめたあとに変わったファイルは入れ替えない() {
        let path = std::env::temp_dir().join(format!("alltools_stale_{}", std::process::id()));
        std::fs::write(&path, "1234").unwrap();
        let (text, meta) = (path.display().to_string(), std::fs::metadata(&path).unwrap());
        let seen = json!({"source": format!(" {text} "), "size": 4, "modified": file_time(meta.modified().unwrap())});
        let with = |k: &str, v: J| {
            let mut s = seen.clone();
            s[k] = v;
            stale(&s, &text).is_some()
        };
        assert_eq!(stale(&seen, &text), None);
        assert_eq!(stale(&J::Null, &text), None, "古い画面は送ってこない");
        assert!(with("size", 5.into()) && with("modified", "2001/01/01 00:00:00".into()) && with("source", "ほか".into()));
        assert!(!with("size", J::Null) && !with("modified", "".into()));
        std::fs::remove_file(&path).unwrap();
        assert_eq!(stale(&seen, &text), None, "無いことは、入れ替えのほうが断る");
    }
}
