//! マスタ管理(元: `calendar_app/master_admin.py` `app/routes/master.py`)。
//! 班員名簿・端末一覧・アクセス権限・閲覧権限・削除履歴を、取り込み元の表から直に見る・直す

use std::cmp::Ordering;
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::access::{self, ALL_LINES};
use super::admin;
use super::entry::{refuse, Body};
use super::importer::import_table;
use super::local::Local;
use super::store::{now_string, sanitize, HISTORY, MEMBERS};
use super::terminals::{self, make_key, RESERVE, RESERVE_AT, RESERVE_BY};
use super::view_rights::{self, spec_problem};
use crate::calendar_source_db::{connect, probe, quote_identifier, Source, SourceConnection};
use crate::inspection::conf::truthy;
use crate::log;
use crate::pyjson::py_str;
use crate::pynum::{py_float, strip, Value};
use crate::pyos::file_name;
use crate::pypath::path_text;
use crate::pystr::casefold;
use crate::sqlite_toolkit::sanitize_for_db;

const NAME: &str = "master_admin";
const LIMIT: usize = 200;
const NUMBER: &str = "管理番号";
const LOGIN: &str = "ログインID";
const PC: &str = "PC名";

const NO_SOURCE: &str = "no_source";
const NOT_EDITABLE: &str = "not_editable";
const BAD_VALUE: &str = "bad_value";
const NO_ROW: &str = "no_row";
const ALREADY: &str = "already";
const WRITE_FAILED: &str = "write_failed";
const STALE: &str = "stale_row";

#[derive(PartialEq)]
enum Place {
    Data,
    Master,
    Calendar,
}

struct Managed {
    table: &'static str,
    label: &'static str,
    columns: &'static [&'static str],
    required: &'static [&'static str],
    place: Place,
    editable: bool,
    removable: bool,
    key: &'static str,
    /// 番号を自動で付ける
    auto_key: bool,
    /// 直せる列・足すときに入れる列(空なら全部)
    editable_columns: &'static [&'static str],
    create_columns: &'static [&'static str],
    /// 管理者パスワードの要る仕事の名前。`guard_all` でなければ、予約を変えるときだけ
    guard: &'static str,
    guard_all: bool,
    requires_table: bool,
    hints: &'static [(&'static str, &'static str)],
    note: &'static str,
}

const ACCESS_COLUMNS: [&str; 6] = [NUMBER, LOGIN, PC, "権限", "有効", "備考"];
const VIEW_COLUMNS: [&str; 9] = [NUMBER, LOGIN, PC, "ライン", "休みを見るライン", "連絡を見るライン", "宛先を選べる", "有効", "備考"];

const TABLES: [Managed; 5] = [
    Managed {
        table: MEMBERS, label: "班員名簿", columns: &[NUMBER, "苗字", "班", "名前", "読み", "担当ライン"], required: &[NUMBER, "名前"], place: Place::Master,
        editable: true, removable: false, key: NUMBER, auto_key: false, editable_columns: &[], create_columns: &[], guard: "", guard_all: false,
        requires_table: true, hints: &[], note: "",
    },
    Managed {
        table: terminals::TABLE, label: "端末一覧", columns: &terminals::COLUMNS, required: &[PC], place: Place::Data,
        editable: true, removable: true, key: terminals::KEY, auto_key: false, editable_columns: &[RESERVE], create_columns: &[PC, LOGIN, RESERVE],
        guard: "terminal_line", guard_all: false, requires_table: false, hints: &[(RESERVE, "次の起動から使うライン(空なら変えない)")],
        note: "どのPCがどのラインになっているかの一覧です。「ライン」は各端末が置いていった実績なので直せません (直すとその端末の設定は変わらないまま、\
次の同期で戻ります)。前もって決めておきたいときは「次のライン」に入れてください ── その端末が次に起動したときに、自分で受け取ります。\
まだ一度も起動していないPCは「行を追加」で登録できます。入れ替えて使わなくなった端末の行は、消せます。",
    },
    Managed {
        table: access::TABLE, label: "アクセス権限", columns: &ACCESS_COLUMNS, required: &["権限"], place: Place::Master,
        editable: true, removable: false, key: NUMBER, auto_key: true, editable_columns: ACCESS_COLUMNS.split_at(1).1, create_columns: ACCESS_COLUMNS.split_at(1).1,
        guard: "access", guard_all: true, requires_table: false,
        hints: &[(LOGIN, "Windows のログイン名(空ならどの人でも)"), (PC, "PC名(空ならどのPCでも)"), ("権限", "ライン名(例: コイル)。他ツールの値も入ります"), ("有効", "1=有効 / 0=無効(空なら1)")],
        note: "この端末で使えるラインを、ログインID と PC名 で決める表です(梱包資材マスタの表で、梱包資材総合ツールと共用)。\
このツールが読むのは「権限」がライン名の行だけで、mode:field(現場モード)・mode:material(資材モード)などの他ツールの行はそのまま残します。\
空欄は「問わない」ですが、ログインID と PC名 の両方が空の行は全員への許可になるので効きません。行を足す・直す・消すには管理者パスワードが要ります。",
    },
    Managed {
        table: view_rights::TABLE, label: "閲覧権限", columns: &VIEW_COLUMNS, required: &[], place: Place::Calendar,
        editable: true, removable: false, key: NUMBER, auto_key: true, editable_columns: VIEW_COLUMNS.split_at(1).1, create_columns: VIEW_COLUMNS.split_at(1).1,
        guard: "view", guard_all: true, requires_table: false,
        hints: &[(LOGIN, "この端末だけの行にするとき(空ならラインの行)"), (PC, "この端末だけの行にするとき(空ならラインの行)"),
                 ("ライン", "ラインの行のとき: この端末のライン。「その他」は ほかの全部"), ("休みを見るライン", "全部 / 自分 / コイル,HVC / コイル以外"),
                 ("連絡を見るライン", "全部 / 自分 / コイル,HVC / コイル以外"), ("宛先を選べる", "1 = 連絡の宛先ラインを選べる(作業長と同じ)"), ("有効", "1=有効 / 0=無効(空なら1)")],
        note: "どの端末に、どのラインの休み・連絡を見せるかを決める表です(カレンダーマスタ.sqlite3。マスタDBと同じフォルダ。無ければいままでの決まりの3行で作ります)。\
効く順: この端末の行(ログインID・PC名)→ この端末のラインの行 → 「その他」の行。見るラインは「全部」「自分」・ライン名・「コイル以外」を , で並べます。\
直すと数秒で効きます。行を足す・直す・消すには管理者パスワードが要ります。",
    },
    Managed {
        table: HISTORY, label: "削除履歴", columns: &["削除日時", "対象日付", "区分", "登録内容", "識別コード", "班", "ライン", "削除実行者"], required: &[], place: Place::Data,
        editable: false, removable: false, key: "削除日時", auto_key: false, editable_columns: &[], create_columns: &[], guard: "", guard_all: false,
        requires_table: true, hints: &[],
        note: "カレンダーから削除したものの記録です。残すためのものなので、ここからは直せません。新しい順に並びます。上の欄で日付・名前・ラインなどから探せます。",
    },
];

fn managed(table: &str) -> Option<&'static Managed> {
    TABLES.iter().find(|m| m.table == table)
}

/// 選びやすいように出す候補
fn choices(table: &str, column: &str) -> Vec<&'static str> {
    let lines = |head: &[&'static str], tail: &[&'static str]| [head, &ALL_LINES, tail].concat();
    match (table, column) {
        (access::TABLE, "権限") => lines(&[], &["mode:field", "mode:material"]),
        (access::TABLE | view_rights::TABLE, "有効") | (view_rights::TABLE, "宛先を選べる") => vec!["1", "0"],
        (view_rights::TABLE, "ライン") => lines(&[], &[view_rights::OTHER]),
        (view_rights::TABLE, "休みを見るライン") => lines(&[view_rights::ALL, view_rights::MINE, "コイル以外"], &[]),
        (view_rights::TABLE, "連絡を見るライン") => lines(&[view_rights::ALL, view_rights::MINE], &[]),
        _ => Vec::new(),
    }
}

impl Managed {
    fn editable_column(&self, name: &str) -> bool {
        self.editable_columns.is_empty() || self.editable_columns.contains(&name)
    }
    fn at_create(&self, name: &str) -> bool {
        (self.create_columns.is_empty() || self.create_columns.contains(&name)) && !(self.auto_key && name == self.key)
    }
    /// 取り込み元に在る、扱える列
    fn present(&self, there: &[String]) -> Vec<&'static str> {
        self.columns.iter().copied().filter(|n| there.iter().any(|t| strip(t) == *n)).collect()
    }
    fn column_json(&self, name: &str) -> J {
        json!({"name": name, "required": self.required.contains(&name), "is_key": name == self.key, "editable": self.editable_column(name),
               "at_create": self.at_create(name), "placeholder": self.hints.iter().find(|h| h.0 == name).map_or("", |h| h.1), "suggestions": choices(self.table, name)})
    }
}

// ------------------------------------------------------------------ 使えるか
#[derive(Default)]
pub struct Ready {
    pub ok: bool,
    path: Option<PathBuf>,
    reason: &'static str,
    pub why: String,
    can_read: bool,
}

pub fn readiness(local: &Local, table: &str) -> Ready {
    let Some(m) = managed(table) else {
        return Ready { reason: NOT_EDITABLE, why: format!("{table} はこのツールが扱う表ではありません。"), ..Ready::default() };
    };
    let (label, found) = match m.place {
        Place::Data => ("保存用DB(連絡帳.sqlite3)", local.data_db()),
        Place::Master => ("マスタDB(梱包資材マスタ.sqlite3)", local.master_db()),
        Place::Calendar => ("カレンダーマスタ(カレンダーマスタ.sqlite3)", Ok(local.view_file())),
    };
    let found = match found {
        Err(e) => return Ready { reason: NO_SOURCE, why: format!("{label}: {e}"), ..Ready::default() },
        Ok(None) => return Ready { reason: NO_SOURCE, why: format!("{label}が見つかりません。\n設定画面の「参照パス」でフォルダを指定してください。\n探した場所: {}", searched(local)), ..Ready::default() },
        Ok(Some(path)) => path,
    };
    let shown = path_text(&found.display().to_string());
    let seen = probe(Some(&found));
    let name = file_name(&found);
    let ready = Ready { path: Some(found), ..Ready::default() };
    if !seen.ok {
        return Ready { reason: NO_SOURCE, why: format!("{label} を開けません: {}\n{shown}", seen.error), ..ready };
    }
    if !m.editable {
        return Ready { can_read: true, reason: NOT_EDITABLE, why: m.note.into(), ..ready };
    }
    if m.requires_table && !seen.tables.iter().any(|t| t == table) {
        return Ready { reason: NO_SOURCE, why: format!("{name} に「{table}」表がありません。\n班員名簿が入っている取り込み元のフォルダを「参照パス」に指定してください。"), ..ready };
    }
    Ready { ok: true, can_read: true, ..ready }
}

fn searched(local: &Local) -> String {
    let values = local.conf();
    let mut places: Vec<String> = Vec::new();
    for folder in [local.boot.places.master_folder(&values), local.boot.places.data_folder(&values)].into_iter().flatten() {
        let text = path_text(&folder.display().to_string());
        if text != "." && !places.contains(&text) {
            places.push(text);
        }
    }
    if places.is_empty() { "(参照パスが1つも設定されていません)".into() } else { places.join(" / ") }
}

// ------------------------------------------------------------------ 見る
#[derive(Default)]
pub struct Wish {
    pub query: String,
    pub sort: String,
    pub desc: bool,
}

type Item = Map<String, J>;

fn cell<'a>(row: &'a Item, name: &str) -> &'a str {
    row.get(name).and_then(J::as_str).unwrap_or("")
}

fn columns_of(path: &Path, table: &str) -> Source<Vec<String>> {
    connect(path, true).and_then(|s| s.columns(table)).inspect_err(|e| log::warn(NAME, &format!("{table} の列を読めませんでした: {e}")))
}

fn read_rows(path: &Path, m: &Managed, names: &[&'static str]) -> Source<Vec<Item>> {
    let sql = format!("SELECT * FROM {}", quote_identifier(m.table)?);
    let rows = connect(path, true).and_then(|s| s.query(&sql, &[])).inspect_err(|e| log::warn(NAME, &format!("{} を読めませんでした: {e}", m.table)))?;
    let mut out: Vec<Item> = rows.iter().map(|r| names.iter().copied().chain([m.key]).map(|n| (n.to_string(), sanitize(r.get(n)).into())).collect())
        .filter(|item: &Item| !(cell(item, m.key).is_empty() && (m.editable || m.removable))).collect();
    // 記録(直せない表)は、新しい順
    out.sort_by(|a, b| {
        let order = cell(a, m.key).cmp(cell(b, m.key));
        if m.editable { order } else { order.reverse() }
    });
    Ok(out)
}

/// 数字は数の順、ほかは字の順。空の行はいつも後ろ
fn sort_rows(rows: Vec<Item>, column: &str, desc: bool) -> Vec<Item> {
    let (mut filled, blank): (Vec<Item>, Vec<Item>) = rows.into_iter().partition(|r| !strip(cell(r, column)).is_empty());
    let key = |r: &Item| {
        let text = strip(cell(r, column)).to_string();
        py_float(&text.replace(',', "")).map_or_else(|| (1, 0.0, casefold(&text)), |v| (0, v, String::new()))
    };
    filled.sort_by(|a, b| {
        let (a, b) = (key(a), key(b));
        let order = a.0.cmp(&b.0).then(a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal)).then(a.2.cmp(&b.2));
        if desc { order.reverse() } else { order }
    });
    filled.extend(blank);
    filled
}

/// 画面の1枚
pub fn page(local: &Local, table: &str, wish: &Wish) -> J {
    let m = managed(table);
    let (label, note) = m.map_or((table, ""), |m| (m.label, m.note));
    let ready = readiness(local, table);
    let mut out = json!({
        "table": table, "label": label, "editable": ready.ok, "removable": m.is_some_and(|m| m.editable || m.removable), "reason": ready.reason,
        "why": if ready.why.is_empty() { note } else { &ready.why }, "source": "", "row_key": m.map_or(NUMBER, |m| m.key), "columns": [], "rows": [], "total": 0,
        "truncated": false, "limit": LIMIT, "query": wish.query, "sort": "", "desc": false,
        "tables": TABLES.iter().map(|m| json!({"table": m.table, "label": m.label, "editable": m.editable})).collect::<J>(),
    });
    let (Some(path), Some(m)) = (&ready.path, m) else {
        return out;
    };
    out["source"] = path_text(&path.display().to_string()).into();
    let there = match columns_of(path, table) {
        Ok(there) => there,
        Err(e) => return cannot_read(out, label, &e),
    };
    let names = if there.is_empty() && !m.requires_table { m.columns.to_vec() } else { m.present(&there) };
    out["columns"] = names.iter().map(|n| m.column_json(n)).collect();
    if there.is_empty() && !m.requires_table {
        out["why"] = format!("{label}はまだ1件もありません。各端末が同期したときに記録されます。\n{note}").into();
        return out;
    }
    if names.is_empty() {
        out["editable"] = false.into();
        if ready.reason.is_empty() {
            out["reason"] = NO_SOURCE.into();
        }
        if out["why"] == "" {
            let found = if there.is_empty() { "なし".into() } else { there.join(", ") };
            out["why"] = format!("{label}に、こちらが扱える列が1つもありません。(取り込み元の列: {found})").into();
        }
        return out;
    }
    let mut rows = match read_rows(path, m, &names) {
        Ok(rows) => rows,
        Err(e) => return cannot_read(out, label, &e),
    };
    if !wish.query.is_empty() {
        let needle = casefold(&wish.query);
        rows.retain(|r| r.values().any(|v| v.as_str().is_some_and(|t| casefold(t).contains(&needle))));
    }
    if names.contains(&wish.sort.as_str()) {
        rows = sort_rows(rows, &wish.sort, wish.desc);
        out["sort"] = wish.sort.as_str().into();
        out["desc"] = wish.desc.into();
    }
    out["total"] = rows.len().into();
    out["truncated"] = (rows.len() > LIMIT).into();
    rows.truncate(LIMIT);
    out["rows"] = rows.into_iter().map(J::Object).collect();
    out
}

fn unreadable(label: &str, why: &impl std::fmt::Display) -> String {
    format!("{label}を取り込み元から読めませんでした: {why}\n共有フォルダにつながっているか・ほかの端末が開いたままでないかを確かめて、画面を更新してください。")
}
fn cannot_read(mut out: J, label: &str, why: &impl std::fmt::Display) -> J {
    out["editable"] = false.into();
    out["reason"] = NO_SOURCE.into();
    out["why"] = unreadable(label, why).into();
    out
}

// ------------------------------------------------------------------ 直す
type Cells = Vec<(&'static str, Value)>;
type Done = Result<String, admin::No>;

fn no<T>(reason: &'static str, message: impl Into<String>) -> Result<T, admin::No> {
    Err((reason, message.into()))
}
fn write_failed(e: impl std::fmt::Display) -> admin::No {
    log::warn(NAME, &format!("取り込み元へ書けませんでした: {e}"));
    (WRITE_FAILED, format!("取り込み元へ書けませんでした: {e}"))
}

fn given(cells: &Cells, name: &str) -> Option<String> {
    cells.iter().find(|c| c.0 == name).map(|c| strip(&c.1.py_str()).to_string())
}
fn put(cells: &mut Cells, name: &'static str, value: Value) {
    match cells.iter_mut().find(|c| c.0 == name) {
        Some(c) => c.1 = value,
        None => cells.push((name, value)),
    }
}

/// 画面から来た値のうち、扱う列だけを、DB へ入れる形にする
fn clean(m: &Managed, values: &Body, there: &[String], creating: bool) -> Result<Cells, admin::No> {
    let names = m.present(there);
    let mut out: Cells = Vec::new();
    for (name, raw) in values {
        let Some(name) = names.iter().copied().find(|n| n == name) else { continue };
        if if creating { m.at_create(name) } else { name != m.key && m.editable_column(name) } {
            out.push((name, Value::Text(if raw.is_null() { String::new() } else { sanitize_for_db(&py_str(raw)) })));
        }
    }
    for name in names.iter().filter(|n| m.required.contains(n) && m.at_create(n)) {
        match given(&out, name) {
            None if creating => return no(BAD_VALUE, format!("{name} を入力してください。")),
            Some(t) if t.is_empty() => return no(BAD_VALUE, format!("{name} {}", if creating { "を入力してください。" } else { "は空にできません。" })),
            _ => {}
        }
    }
    let problem = match m.table {
        access::TABLE => check_access(&mut out, creating),
        view_rights::TABLE => check_view(&mut out, creating),
        _ => String::new(),
    };
    if problem.is_empty() { Ok(out) } else { no(BAD_VALUE, problem) }
}

fn check_view(cells: &mut Cells, creating: bool) -> String {
    for (name, blank) in [("有効", 1), ("宛先を選べる", 0)] {
        let Some(t) = given(cells, name) else { continue };
        let value = match t.as_str() {
            "" => blank,
            "0" => 0,
            "1" => 1,
            _ => return format!("{name}は 1 か 0 で入れてください。"),
        };
        put(cells, name, Value::Int(value));
    }
    for name in ["休みを見るライン", "連絡を見るライン"] {
        let problem = given(cells, name).map_or_else(String::new, |t| spec_problem(&t));
        if !problem.is_empty() {
            return format!("{name}: {problem}");
        }
    }
    let Some(line) = given(cells, "ライン") else {
        return String::new();
    };
    if !(line.is_empty() || ALL_LINES.contains(&line.as_str()) || line == view_rights::OTHER) {
        return format!("ラインは {}・{} のどれかで入れてください。", ALL_LINES.join("・"), view_rights::OTHER);
    }
    if creating && line.is_empty() && [LOGIN, PC].iter().all(|n| given(cells, n).unwrap_or_default().is_empty()) {
        return "ログインID・PC名(この端末の行)か、ライン(ラインの行)のどちらかを入れてください。".into();
    }
    String::new()
}

fn check_access(cells: &mut Cells, creating: bool) -> String {
    match given(cells, "有効").as_deref() {
        Some("" | "1") => put(cells, "有効", Value::Int(1)),
        Some("0") => put(cells, "有効", Value::Int(0)),
        Some(_) => return "有効は 1(有効)か 0(無効)で入れてください。".into(),
        None if creating => put(cells, "有効", Value::Int(1)),
        None => {}
    }
    if let Some(right) = given(cells, "権限") {
        put(cells, "権限", right.into());
    }
    let who = [given(cells, LOGIN), given(cells, PC)];
    if (creating || who.iter().all(Option::is_some)) && who.iter().flatten().all(String::is_empty) {
        return "ログインID か PC名 の少なくとも一方を入れてください(両方空の行は全員への許可になるので効きません)。".into();
    }
    String::new()
}

/// 予約を変えたら、いつ・だれが も残す
fn stamped(local: &Local, m: &Managed, mut cells: Cells) -> Cells {
    if m.table == terminals::TABLE {
        if let Some(line) = given(&cells, RESERVE) {
            let (at, by) = if line.is_empty() { Default::default() } else { (now_string(), make_key(&local.boot.pc, &local.boot.login)) };
            cells.push((RESERVE_AT, at.into()));
            cells.push((RESERVE_BY, by.into()));
        }
    }
    cells
}

fn guard(local: &Local, m: &Managed, password: &str, reserving: bool) -> Result<(), admin::No> {
    if m.guard.is_empty() || !(m.guard_all || reserving) {
        return Ok(());
    }
    admin::guard(local, &[m.guard], password).map_or(Ok(()), Err)
}

/// 書く前に控えを取ってから開き、表が古い形なら直す
fn open(local: &Local, path: &Path, m: Option<&Managed>) -> Source<SourceConnection> {
    local.keep_backup(path);
    let source = connect(path, false)?;
    match m.map(|m| m.table) {
        Some(terminals::TABLE) => terminals::ensure_table(&source, local)?,
        Some(access::TABLE) => access::ensure_table(&source)?,
        _ => {}
    }
    Ok(source)
}

fn count(source: &SourceConnection, m: &Managed, key: &str) -> Source<i64> {
    let rows = source.query(&format!("SELECT COUNT(*) AS n FROM {} WHERE {} = ?", quote_identifier(m.table)?, quote_identifier(m.key)?), &[key.into()])?;
    Ok(rows.first().map_or(0, |r| if let Value::Int(n) = r.get("n") { *n } else { 0 }))
}

fn ready_to_write(local: &Local, table: &str) -> Result<(&'static Managed, PathBuf, Vec<String>), admin::No> {
    let ready = readiness(local, table);
    let (true, Some(m), Some(path)) = (ready.ok, managed(table), ready.path) else {
        return no(ready.reason, ready.why);
    };
    let there = columns_of(&path, table).or_else(|e| no(NO_SOURCE, unreadable(m.label, &e)))?;
    Ok((m, path, there))
}

pub fn save_row(local: &Local, conn: &Connection, table: &str, key: &str, values: &Body, expected: Option<&Body>, password: &str) -> Done {
    let key = strip(key);
    if key.is_empty() {
        let ready = readiness(local, table);
        return if ready.ok { no(BAD_VALUE, "直す行が指定されていません。") } else { no(ready.reason, ready.why) };
    }
    let (m, path, there) = ready_to_write(local, table)?;
    let cells = clean(m, values, &there, false)?;
    if cells.is_empty() {
        return no(BAD_VALUE, "変更する値がありません。");
    }
    guard(local, m, password, given(&cells, RESERVE).is_some())?;
    // 画面を開いたときの値のままの行だけを直す
    let seen: Vec<(&str, Value)> = expected.into_iter().flatten().filter(|(n, _)| there.contains(n) && *n != NUMBER)
        .map(|(n, v)| (n.as_str(), Value::Text(if v.is_null() { String::new() } else { sanitize_for_db(&py_str(v)) }))).collect();
    let write = || -> Source<Option<admin::No>> {
        let source = open(local, &path, Some(m))?;
        if count(&source, m, key)? == 0 {
            return Ok(Some((NO_ROW, format!("{} {key} の行は取り込み元にもうありません。画面を更新してからやり直してください。", m.key))));
        }
        let target: Vec<(&str, Value)> = std::iter::once((m.key, key.into())).chain(seen.iter().filter(|s| s.0 != m.key).cloned()).collect();
        let changed = source.update(table, &stamped(local, m, cells.clone()), &target)?;
        Ok((!seen.is_empty() && changed == 0).then(|| (STALE, format!(
            "{NUMBER} {key} は、この画面を開いたあとに別の端末で直されています。\n上書きすると相手の修正が消えるので、いったん止めました。画面を更新して、いまの内容を見てからやり直してください。"))))
    };
    write().map_err(write_failed)?.map_or(Ok(()), Err)?;
    Ok(follow(local, conn, &path, m, format!("{key} を直しました")))
}

pub fn add_row(local: &Local, conn: &Connection, table: &str, values: &Body, password: &str) -> Done {
    let (m, path, mut there) = ready_to_write(local, table)?;
    if there.is_empty() && !m.requires_table {
        there = m.columns.iter().map(|n| n.to_string()).collect();
    }
    let mut cells = clean(m, values, &there, true)?;
    let key = match m.table {
        _ if m.auto_key => String::new(),
        terminals::TABLE => make_key(&given(&cells, PC).unwrap_or_default(), &given(&cells, LOGIN).unwrap_or_default()),
        _ => given(&cells, m.key).unwrap_or_default(),
    };
    if m.table == terminals::TABLE && !key.is_empty() {
        put(&mut cells, m.key, key.as_str().into());
    }
    if key.is_empty() && !m.auto_key {
        return no(BAD_VALUE, format!("{} を入力してください。", m.key));
    }
    guard(local, m, password, given(&cells, RESERVE).is_some())?;
    let write = || -> Source<bool> {
        let source = open(local, &path, Some(m))?;
        if !m.auto_key && count(&source, m, &key)? > 0 {
            return Ok(false);
        }
        source.insert(table, &stamped(local, m, cells.clone())).map(|_| true)
    };
    if !write().map_err(write_failed)? {
        return no(ALREADY, format!("{} {key} はすでに登録されています。", m.key));
    }
    let what = if key.is_empty() { format!("{}に1行", m.label) } else { key };
    Ok(follow(local, conn, &path, m, format!("{what}を追加しました")))
}

pub fn delete_row(local: &Local, conn: &Connection, table: &str, key: &str, password: &str) -> Done {
    let ready = readiness(local, table);
    let (Some(m), Some(path), true) = (managed(table), &ready.path, ready.ok || (ready.can_read && managed(table).is_some_and(|m| m.removable))) else {
        return no(ready.reason, ready.why);
    };
    let key = strip(key);
    if key.is_empty() {
        return no(BAD_VALUE, "消す行が指定されていません。");
    }
    guard(local, m, password, false)?;
    let write = || -> Source<bool> {
        let source = open(local, path, None)?;
        Ok(count(&source, m, key)? > 0 && source.delete(table, &[(m.key, key.into())]).map(|_| true)?)
    };
    if !write().map_err(write_failed)? {
        return no(NO_ROW, format!("{} {key} の行は取り込み元にもうありません。", m.key));
    }
    Ok(follow(local, conn, path, m, format!("{key} を削除しました")))
}

/// 直したあと: 手元に写しのある表は取り込み直し、アクセス権限ならこの端末のラインを合わせる
fn follow(local: &Local, conn: &Connection, path: &Path, m: &Managed, message: String) -> String {
    if m.table == view_rights::TABLE {
        local.table.forget();
    }
    if ![MEMBERS, access::TABLE].contains(&m.table) {
        log::info(NAME, &message);
        return message;
    }
    let count = match import_table(conn, path, m.table) {
        Ok(n) => n,
        Err(e) => {
            log::warn(NAME, &format!("取り込み直しに失敗しました: {e}"));
            return format!("{message}。ただし手元への取り込み直しに失敗しました ({e})。設定画面から取り込み直してください。");
        }
    };
    log::info(NAME, &format!("{message} / 取り込み直し {count} 件"));
    let mut text = format!("{message}(取り込み直し {count} 件)");
    if m.table == access::TABLE {
        match access::enforce(conn, local) {
            Err(e) => log::warn(NAME, &format!("アクセス権限に合わせられませんでした: {e}")),
            Ok(None) => {}
            Ok(Some((before, line))) => {
                text += &format!("。この端末のラインを {} から {line} に変えました", if before.is_empty() { "(未設定)" } else { &before });
            }
        }
    }
    text
}

/// `POST /api/master/*`
pub fn post(local: &Local, conn: &Connection, what: &str, body: &Body) -> Result<(u16, J), String> {
    let word = |k: &str| body.get(k).map_or_else(String::new, py_str);
    let table = if body.contains_key("table") { word("table") } else { MEMBERS.into() };
    let (key, password) = (word("key"), word("password"));
    let values = body.get("values").and_then(J::as_object);
    let done = match (what, values) {
        ("delete", _) => delete_row(local, conn, &table, &key, &password),
        (_, None) => return Ok(refuse(400, "bad_request", if what == "add" { "追加する内容が指定されていません。" } else { "直す内容が指定されていません。" })),
        ("add", Some(values)) => add_row(local, conn, &table, values, &password),
        (_, Some(values)) => save_row(local, conn, &table, &key, values, body.get("expected").and_then(J::as_object), &password),
    };
    let view = body.get("view").and_then(J::as_object).cloned().unwrap_or_default();
    let word = |k: &str| view.get(k).map_or_else(String::new, py_str);
    let mut out = page(local, &table, &Wish { query: word("q"), sort: word("sort"), desc: truthy(view.get("desc")) });
    match done {
        Ok(message) => {
            log::info("app.routes.master", &format!("マスタを直しました: {table} / {message}"));
            out["message"] = message.into();
            Ok((200, out))
        }
        Err(("", why)) => Err(why),
        Err((reason, message)) => {
            out["error"] = json!({"code": reason, "message": message});
            out["message"] = message.into();
            let status = match reason {
                BAD_VALUE => 400,
                NO_ROW | ALREADY | STALE => 409,
                admin::NEED | admin::WRONG => 403,
                _ => 422,
            };
            Ok((status, out))
        }
    }
}
