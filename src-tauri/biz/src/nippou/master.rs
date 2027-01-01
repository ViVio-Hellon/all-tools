//! マスタ管理: 元のファイルの表を見る・1行ずつ直す・列を足す(元: `master_admin.py` `presenters/master.py`)
//!
//! - 見るのは写し、直すのは元のファイル。書いたら写しを忘れさせ、次に見るときに写し直す
//! - 行は rowid で決める。開いたあとにほかで直されていたら、書かない

use serde_json::{json, Map, Value as J};
use std::path::Path;

use super::conf::Conf;
use super::files::{self, notes, FileView, TEXTS};
use super::operator::Staff;
use super::shift::{parse_hhmm, parse_lines, shift_gaps, split_lines};
use super::shift_times::minutes_of;
use super::vc::{db, TONES};
use super::text;
use crate::access_rights::{self, inspect, rights_column, tokens, Finding};
use crate::line_names;
use crate::log;
use crate::pyjson::{py_repr, py_str, text_or_empty};
use crate::pynum::{py_float, py_int, strip, Value};
use crate::pystr::{fold, nfkc};
use crate::source_db::{quote_identifier as quote, Copier, Source, SourceConnection};
use crate::sqlite_toolkit::Row;

const NAME: &str = "nippou.master_admin";
pub const ROW_KEY: &str = "__行";
const ROW_LIMIT: i64 = 200;
const VC: &str = "vc";
const REGISTRY: &str = "ツールで足した列";
const REGISTRY_COLUMNS: [&str; 6] = ["表", "列", "型", "最初の値", "足した端末", "足した日時"];
const SHIFT_TABLE: &str = "時間用";
const SHIFT_KEYS: [&str; 4] = ["1", "2", "3", "昼"];
const STAFF_TABLE: &str = "班員名簿";
const OPERATOR: &str = "オペレーター";
const LINES: &str = "対象ライン";
const MINUTES: [&str; 6] = ["早出", "早出(分)", "早出（分）", "残業", "残業(分)", "残業（分）"];
const NAME_LIMIT: usize = 40;

/// 断った番号と、そのわけ
#[derive(Debug)]
pub struct No(pub &'static str, pub String);
type Done<T> = Result<T, No>;
/// 直す値。列の順
type Cells = Vec<(String, Value)>;

const BAD_VALUE: &str = "bad_value";
const NOT_EDITABLE: &str = "not_editable";
const NO_TABLE: &str = "no_table";

pub fn status(reason: &str) -> u16 {
    match reason {
        BAD_VALUE => 400,
        "locked" => 403,
        "no_file" | NO_TABLE => 404,
        "no_row" | "changed" => 409,
        _ => 422,
    }
}

fn kind_label(kind: &str) -> &'static str {
    match kind {
        "int" => "整数",
        "real" => "小数",
        _ => "文字",
    }
}
/// `[[ファイル, 表, わけ], …]` から引く
fn listed(what: &str, file: &str, table: &str) -> Option<&'static str> {
    TEXTS[what].as_array()?.iter().find(|r| r[0] == file && r[1] == table)?[2].as_str()
}
fn about(file: &str) -> Option<&'static J> {
    TEXTS["files"].as_array()?.iter().find(|f| f["key"] == file)
}
fn view_only_why(file: &str) -> &'static str {
    about(file).map_or_else(|| text(&TEXTS, "default_why"), |f| text(f, "why"))
}
fn editable(file: &str) -> bool {
    about(file).is_some_and(|f| f["editable"] == true)
}
fn hidden(file: &str, table: &str) -> bool {
    (file, table) == (VC, "_メタ") || table == REGISTRY
}
/// 直せないわけ。直せるなら空
fn refusal(file: &str, table: &str, unlocked: bool) -> &'static str {
    match view_only_why(file) {
        "" => match listed("view_only", file, table) {
            Some(why) => why,
            None if unlocked => "",
            None => "直すには管理者パスワードが要ります。この面のいちばん上にある「鍵を開ける」から入れてください。",
        },
        why => why,
    }
}
pub fn is_access_table(table: &str) -> bool {
    fold(table) == fold(access_rights::TABLE_NAME)
}
pub fn is_shift_table(file: &str, table: &str) -> bool {
    (file, table) == ("transmission", SHIFT_TABLE)
}

/// 直せる列
struct Column {
    name: String,
    kind: &'static str,
    required: bool,
    added: bool,
}

/// マスタ管理が使う物
pub struct Master<'a> {
    pub conf: &'a Conf,
    pub copier: &'a Copier,
    pub now: chrono::NaiveDateTime,
    /// (PC, ログインID)
    pub who: (&'a str, &'a str),
    pub unlocked: bool,
}

/// 見るときの絞り方
#[derive(Default)]
pub struct Look {
    pub file: String,
    pub table: String,
    pub query: String,
    pub sort: String,
    pub sort_dir: String,
}

impl Master<'_> {
    // ---------------------------------------------------------------- 見る
    pub fn browse(&self, ask: &Look, message: &str) -> J {
        let all = files::views(self.conf, self.copier, self.now);
        let shown = |v: &FileView| -> Vec<String> { v.tables.iter().filter(|t| !hidden(v.key(), t)).cloned().collect() };
        let list: Vec<J> = all.iter().map(|v| json!({"key": v.key(), "label": v.about["label"], "path": v.shown(), "kind": v.kind, "readable": v.readable, "editable": v.about["editable"], "why": v.about["why"], "tables": shown(v), "error": v.error})).collect();
        let mut catalog: Vec<(bool, bool, J)> = all.iter().map(|v| (v.about["editable"] != true, !v.readable, json!({
            "file": v.key(), "label": v.about["label"], "mark": v.about["mark"], "path": v.shown(), "kind": v.kind, "readable": v.readable, "editable": v.about["editable"], "why": v.about["why"], "error": v.error, "tables": notes(&shown(v))}))).collect();
        catalog.sort_by_key(|g| (g.0, g.1));
        let catalog: Vec<J> = catalog.into_iter().map(|g| g.2).collect();
        let target = all.iter().find(|v| !ask.file.is_empty() && v.key() == ask.file).or_else(|| all.iter().find(|v| v.about["editable"] == true)).or(all.first());
        let mut out = json!({"unlocked": self.unlocked, "files": list, "catalog": catalog, "file": target.map_or("", FileView::key), "table": "", "query": ask.query, "tables": [], "columns": [], "page": null, "row_key": ROW_KEY, "message": message});
        let Some(target) = target else { return out };
        let tables = shown(target);
        let page = self.page(target, &tables, ask);
        out["tables"] = notes(&tables);
        out["table"] = page["table"].clone();
        if page["editable"] == true && page["table"] != "" {
            out["columns"] = self.columns(&target.path, text(&page, "table")).iter().map(|c| json!({
                "name": c.name, "kind": c.kind, "kind_label": kind_label(c.kind), "required": c.required, "added": c.added, "note": if c.added { text(&TEXTS, "added_note") } else { "" }, "hint": "", "choices": []})).collect();
        }
        out["page"] = page;
        out
    }

    fn page(&self, target: &FileView, tables: &[String], ask: &Look) -> J {
        let file = target.key();
        let why = refusal(file, "", self.unlocked);
        let mut v = json!({"file": file, "table": ask.table, "columns": [], "rows": [], "total": 0, "shown": 0, "editable": why.is_empty(), "why": why, "can_add": false, "can_delete": false, "can_add_column": false, "add_column_why": "", "add_column_note": "",
            "added_columns": [], "note": "", "error": "", "checks": [], "checks_head": "", "row_key": ROW_KEY, "source": "", "sort": "", "sort_dir": "asc"});
        if let Err(why) = self.fill_page(&mut v, target, tables, ask) {
            v["error"] = why.into();
        }
        v
    }

    fn fill_page(&self, v: &mut J, target: &FileView, tables: &[String], ask: &Look) -> Result<(), String> {
        let (file, path) = (target.key(), target.path.as_path());
        if target.kind != "sqlite3" {
            return Err("このファイルは Access なので、中身を出せません。sqlite3 に切り替えると見られます。".into());
        }
        v["source"] = target.shown().into();
        if !target.readable {
            return Err(if target.error.is_empty() { "読めません。".into() } else { target.error.clone() });
        }
        if !ask.table.is_empty() && !tables.contains(&ask.table) {
            return Err(format!("{} という表はありません。", ask.table));
        }
        let table = if ask.table.is_empty() { tables.first().map_or("", String::as_str) } else { &ask.table };
        v["table"] = table.into();
        if table.is_empty() {
            return Err("このファイルには表がありません。".into());
        }
        let (why, fixed) = (refusal(file, table, self.unlocked), listed("fixed_rows", file, table));
        let open = why.is_empty();
        v["editable"] = open.into();
        v["why"] = if open { fixed.unwrap_or("") } else { why }.into();
        for key in ["can_add", "can_delete"] {
            v[key] = (open && fixed.is_none()).into();
        }
        let names = self.copier.columns(path, table).unwrap_or_default();
        if names.is_empty() {
            return Err(format!("{table} の列を読めません。"));
        }
        v["columns"] = json!(names);
        let (filter, params) = filtered(&names, &ask.query);
        let sorted = names.contains(&ask.sort) && !ask.sort.is_empty();
        v["sort"] = if sorted { ask.sort.as_str() } else { "" }.into();
        v["sort_dir"] = if ask.sort_dir == "desc" { "desc" } else { "asc" }.into();
        let order = if sorted { ordered(&ask.sort, ask.sort_dir == "desc") } else { "ORDER BY rowid ASC".into() };
        let quoted = quote(table);
        let total = self.copier.read_query(path, &format!("SELECT COUNT(*) AS n FROM {quoted}{filter}"), &params)?.first().map_or(0, |r| int_of(r.get("n")));
        v["total"] = total.into();
        let rows = self.copier.read_query(path, &format!("SELECT rowid AS \"{ROW_KEY}\", * FROM {quoted}{filter} {order} LIMIT ?"), &[params, vec![ROW_LIMIT.into()]].concat())?;
        v["rows"] = rows.iter().map(|r| J::Object(r.0.iter().map(|(k, v)| (k.clone(), as_shown(v).into())).collect())).collect();
        v["shown"] = rows.len().into();
        v["added_columns"] = self.added(path, table).into_iter().filter(|n| names.contains(n)).collect();
        if open {
            let why = add_column_why(file, table);
            v["add_column_why"] = why.as_str().into();
            v["can_add_column"] = why.is_empty().into();
            v["add_column_note"] = if why.is_empty() { text(&TEXTS, "add_column_note") } else { "" }.into();
        }
        let checks = if is_access_table(table) {
            Some((self.access_checks(path, table), "読めない行が", "行あります(このままでは、そのPCのラインに効きません)"))
        } else if (file, table) == ("material", STAFF_TABLE) {
            Some((self.staff_checks(path, table), "オペレーターが読めない人が", "人います(標準作業時間・梱包力では「区分なし」として数えます)"))
        } else {
            None
        };
        if let Some((found, head, tail)) = checks.filter(|c| !c.0.is_empty()) {
            v["checks_head"] = format!("{head}{}{tail}", found.len()).into();
            v["checks"] = json!(found);
        }
        let more = total - rows.len() as i64;
        if more > 0 {
            v["note"] = format!("{total}件のうち {}{}件を出しています(ほか {more}件)。絞り込むと目当ての行が出ます。", if sorted { "並び替えた上から " } else { "" }, rows.len()).into();
        }
        Ok(())
    }

    fn access_checks(&self, path: &Path, table: &str) -> Vec<String> {
        match self.copier.read_table(path, table) {
            Ok(rows) => inspect(&rows).iter().map(Finding::describe).collect(),
            Err(e) => vec![format!("点検できませんでした: {e}")],
        }
    }
    fn staff_checks(&self, path: &Path, table: &str) -> Vec<String> {
        let read = || -> Source<Vec<String>> {
            if !self.copier.columns(path, table)?.iter().any(|c| c == OPERATOR) {
                return Ok(vec![]);
            }
            let name = |r: &Row| Some(strip(&r.get("名前").text_or_empty()).to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| "(名前なし)".into());
            let rows: J = self.copier.read_table(path, table)?.iter().map(|r| json!([name(r), "", as_shown(r.get(OPERATOR))])).collect();
            Ok(Staff::of(&rows).findings().to_vec())
        };
        read().unwrap_or_else(|e| vec![format!("点検できませんでした: {e}")])
    }

    fn columns(&self, path: &Path, table: &str) -> Vec<Column> {
        let rows = match self.copier.read_query(path, &format!("PRAGMA table_info({})", quote(table)), &[]) {
            Ok(rows) => rows,
            Err(e) => {
                log::warn(NAME, &format!("{table} の列を引けません: {e}"));
                return vec![];
            }
        };
        let added = self.added(path, table);
        rows.iter().filter_map(|r| {
            let (name, upper) = (r.get("name").py_str(), r.get("type").py_str().to_uppercase());
            let kind = if upper.contains("INT") { "int" } else if ["REAL", "FLOA", "DOUB"].iter().any(|w| upper.contains(w)) { "real" } else { "text" };
            let own = r.get("pk").truthy() && kind == "int"; // 番号は SQLite が付ける
            (!own).then(|| Column { kind, required: r.get("notnull").truthy() && *r.get("dflt_value") == Value::Null, added: added.contains(&name), name })
        }).collect()
    }
    /// マスタ管理で足した列
    fn added(&self, path: &Path, table: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in self.copier.read_query(path, &format!("SELECT \"列\", \"型\" FROM {} WHERE \"表\" = ? ORDER BY rowid", quote(REGISTRY)), &[table.into()]).unwrap_or_default() {
            let name = r.get("列").text_or_empty();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    // ---------------------------------------------------------------- 直す
    fn ready(&self, file: &str, table: &str, rows: bool) -> Done<FileView> {
        let none = || No(NO_TABLE, format!("{table} という表はありません。"));
        if hidden(file, table) {
            return Err(none());
        }
        let why = refusal(file, table, self.unlocked);
        if !why.is_empty() {
            return Err(No(if editable(file) && listed("view_only", file, table).is_none() { "locked" } else { NOT_EDITABLE }, why.into()));
        }
        if let Some(why) = listed("fixed_rows", file, table).filter(|_| rows) {
            return Err(No(NOT_EDITABLE, why.into()));
        }
        let Some(target) = files::view_of(self.conf, self.copier, file, self.now) else { return Err(No("no_file", "そのファイルはありません。".into())) };
        if target.kind != "sqlite3" {
            return Err(No(NOT_EDITABLE, "このファイルは Access なので、ここからは直せません。".into()));
        }
        if !target.readable {
            return Err(No("no_file", if target.error.is_empty() { format!("{} に届きません。", target.shown()) } else { target.error }));
        }
        if !target.tables.iter().any(|t| t == table) { Err(none()) } else { Ok(target) }
    }

    /// 打った字を、列の型の値にする。`filling` なら、無い列も空で入れる
    fn clean(&self, path: &Path, table: &str, values: &Map<String, J>, filling: bool) -> Done<Cells> {
        let bad = |text: String| No(BAD_VALUE, text);
        let mut out = Cells::new();
        for Column { name, kind, required, .. } in self.columns(path, table) {
            let given = values.get(&name);
            if given.is_none() && !filling {
                continue;
            }
            let given = given.map_or_else(String::new, py_str);
            let raw = strip(&given);
            let value = match kind {
                _ if raw.is_empty() && required => return Err(bad(format!("「{name}」は空にできません。"))),
                _ if raw.is_empty() => Value::Null,
                "int" => {
                    let n = py_float(raw).ok_or_else(|| bad(format!("「{name}」は整数で入れてください。")))?;
                    if !n.is_finite() || n.fract() != 0.0 {
                        return Err(bad(format!("「{name}」は整数で入れてください(小数は入れられません)。")));
                    }
                    Value::Int(n as i64)
                }
                "real" => Value::Float(py_float(raw).ok_or_else(|| bad(format!("「{name}」は小数で入れてください。")))?),
                _ => raw.into(),
            };
            out.push((name, value));
        }
        Ok(out)
    }

    fn desk<'b>(&'b self, path: &'b Path) -> db::Desk<'b> {
        db::Desk { path, now: self.now, who: self.who }
    }
    /// 元のファイルを開いて書く。終わったら写しを忘れさせる
    fn write<T>(&self, file: &str, table: &str, path: &Path, what: &str, work: impl FnOnce(&SourceConnection) -> Source<Done<T>>) -> Done<T> {
        if file == VC {
            db::backup_daily(&self.desk(path));
        }
        let done = SourceConnection::open(path, file == VC).and_then(|src| work(&src));
        self.copier.forget(Some(path));
        done.unwrap_or_else(|e| {
            log::warn(NAME, &format!("{table} へ書けませんでした: {e}"));
            Err(if file == VC { No(BAD_VALUE, db::integrity_message(what, &e, table)) } else { No("write_failed", format!("書けませんでした: {e}")) })
        })
    }
    /// VC計算マスタは、誰が何を直したかを残す
    fn note(&self, (file, path, table): (&str, &Path, &str), what: &str, row: Option<i64>, before: Option<&Row>, after: &Cells) {
        if file != VC {
            return;
        }
        let json = |cells: &[(String, Value)]| J::Object(cells.iter().map(|(k, v)| (k.clone(), db::json_of(v))).collect());
        let (before, after) = (before.map_or(J::Null, |r| json(&r.0)), if what == "削除" { J::Null } else { json(after) });
        let desk = self.desk(path);
        let done = db::writing(&desk, |conn| {
            db::record(conn, &desk, table, what, row, &before, &after)?;
            Ok(db::bump(conn)?)
        });
        if let Err(e) = done {
            log::error(NAME, &format!("VC計算マスタの変更履歴を残せませんでした\n{e}"));
        }
        self.copier.forget(Some(path));
    }

    pub fn save_row(&self, file: &str, table: &str, key: &J, values: &Map<String, J>, original: Option<&Map<String, J>>) -> Done<String> {
        let path = self.ready(file, table, false)?.path;
        let mut cells = self.clean(&path, table, values, false)?;
        if cells.is_empty() {
            return Err(No(BAD_VALUE, "変える値がありません。".into()));
        }
        let row = row_key(key);
        let gone = || No("no_row", "その行はもうありません。一覧を出し直してください。".into());
        let original = original.filter(|o| !o.is_empty());
        let before = self.write(file, table, &path, "更新", |src| {
            if let Some(why) = problem(src, file, table, &mut cells, Some(row))? {
                return Ok(Err(No(BAD_VALUE, why)));
            }
            let now = if file == VC || original.is_some() { row_now(src, table, row)? } else { None };
            if let Some(seen) = original {
                let Some(now) = &now else { return Ok(Err(gone())) };
                let moved: Vec<&str> = seen.iter().filter(|(name, was)| now.0.iter().any(|(n, v)| n == *name && as_shown(v) != if was.is_null() { String::new() } else { py_str(was) })).map(|(n, _)| n.as_str()).collect();
                if !moved.is_empty() {
                    log::info(NAME, &format!("マスタの行は開いたあとに直されていました: {file} / {table} rowid={} {}", py_str(key), py_repr(&json!(moved))));
                    return Ok(Err(No("changed", format!("この行の {} は、開いたあとにほかで直されています。上書きしないよう、書きませんでした。一覧を出し直して、いまの値を見てから直してください。", moved.join("・")))));
                }
            }
            let changed = src.update(table, &pairs(&cells), &[("rowid", row.into())])?;
            Ok(if changed == 0 { Err(gone()) } else { Ok(now) })
        })?;
        log::info(NAME, &format!("マスタを直しました: {file} / {table} rowid={} {}", py_str(key), names_of(&cells)));
        self.note((file, &path, table), "更新", Some(row), before.as_ref(), &cells);
        Ok(format!("{table} の1行を直しました。"))
    }

    pub fn add_row(&self, file: &str, table: &str, values: &Map<String, J>) -> Done<String> {
        let path = self.ready(file, table, true)?.path;
        let mut cells = self.clean(&path, table, values, true)?;
        if cells.iter().all(|c| c.1 == Value::Null) {
            return Err(No(BAD_VALUE, "入れる値がありません。".into()));
        }
        let row = self.write(file, table, &path, "追加", |src| {
            if let Some(why) = problem(src, file, table, &mut cells, None)? {
                return Ok(Err(No(BAD_VALUE, why)));
            }
            src.insert(table, &pairs(&cells))?;
            Ok(Ok(src.query("SELECT last_insert_rowid() AS r", &[])?.first().map(|r| int_of(r.get("r")))))
        })?;
        log::info(NAME, &format!("マスタに足しました: {file} / {table} {}", names_of(&cells)));
        self.note((file, &path, table), "追加", row, None, &cells);
        Ok(format!("{table} に1行足しました。"))
    }

    pub fn delete_row(&self, file: &str, table: &str, key: &J) -> Done<String> {
        let path = self.ready(file, table, true)?.path;
        let row = row_key(key);
        let before = self.write(file, table, &path, "削除", |src| {
            let before = if file == VC { row_now(src, table, row)? } else { None };
            Ok(if src.delete(table, &[("rowid", row.into())])? == 0 { Err(No("no_row", "その行はもうありません。一覧を出し直してください。".into())) } else { Ok(before) })
        })?;
        log::info(NAME, &format!("マスタから消しました: {file} / {table} rowid={}", py_str(key)));
        self.note((file, &path, table), "削除", Some(row), before.as_ref(), &Cells::new());
        Ok(format!("{table} の1行を消しました。"))
    }

    pub fn add_column(&self, file: &str, table: &str, name: &J, kind: &J, initial: &J) -> Done<String> {
        let bad = |text: String| No(BAD_VALUE, text);
        let why = add_column_why(file, table);
        if !why.is_empty() {
            return Err(No(NOT_EDITABLE, why));
        }
        let path = self.ready(file, table, false)?.path;
        let (name, kind) = (text_or_empty(name), text_or_empty(kind));
        let (name, kind) = (strip(&name), if kind.is_empty() { "text" } else { &kind });
        let declared = match kind {
            "text" => "TEXT",
            "int" => "INTEGER",
            "real" => "REAL",
            _ => return Err(bad("列の型は 文字 / 整数 / 小数 から選んでください。".into())),
        };
        let fits = |have: &[String]| match column_name_why(name, have) {
            why if why.is_empty() => Ok(()),
            why => Err(bad(why)),
        };
        fits(&self.copier.columns(&path, table).unwrap_or_default())?;
        let value = initial_value(kind, &text_or_empty(initial)).map_err(bad)?;
        let shown = as_shown(&value);
        let (quoted, registry) = (quote(table), quote(REGISTRY));
        let filled = self.write(file, table, &path, "列を足す", |src| src.transaction(|tx| {
            let have: Vec<String> = tx.query(&format!("PRAGMA table_info({quoted})"), &[])?.iter().map(|r| r.get("name").py_str()).collect();
            if let Err(no) = fits(&have) {
                return Ok(Err(no));
            }
            tx.execute(&format!("ALTER TABLE {quoted} ADD COLUMN {} {declared}", quote(name)), &[])?;
            let filled = if value == Value::Null { 0 } else { tx.execute(&format!("UPDATE {quoted} SET {} = ?", quote(name)), std::slice::from_ref(&value))? };
            let cols = REGISTRY_COLUMNS.map(quote).join(", ");
            tx.execute(&format!("CREATE TABLE IF NOT EXISTS {registry} ({cols}, PRIMARY KEY (\"表\", \"列\"))"), &[])?;
            tx.execute(&format!("INSERT OR REPLACE INTO {registry} ({cols}) VALUES (?, ?, ?, ?, ?, ?)"),
                       &[table.into(), name.into(), kind.into(), shown.as_str().into(), self.who.0.into(), self.now.format("%Y-%m-%d %H:%M:%S").to_string().into()])?;
            Ok(Ok(filled))
        }))?;
        log::info(NAME, &format!("マスタに列を足しました: {file} / {table}.{name} ({kind}) 最初の値={} {filled}行", py_repr(&db::json_of(&value))));
        let more = if value == Value::Null { String::new() } else { format!("。いまある {filled}行 に「{shown}」を入れました") };
        Ok(format!("{table} に列「{name}」({})を足しました{more}。", kind_label(kind)))
    }
}

fn pairs(cells: &Cells) -> Vec<(&str, Value)> {
    cells.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}
/// ログに出す列の名前
fn names_of(cells: &Cells) -> String {
    let mut names: Vec<&str> = cells.iter().map(|c| c.0.as_str()).collect();
    names.sort();
    py_repr(&json!(names))
}
fn as_shown(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { v.py_str() }
}
fn int_of(v: &Value) -> i64 {
    if let Value::Int(n) = v { *n } else { 0 }
}
fn row_key(v: &J) -> i64 {
    py_int(strip(&py_str(v))).unwrap_or(-1)
}
fn row_now(src: &SourceConnection, table: &str, row: i64) -> Source<Option<Row>> {
    Ok(src.query(&format!("SELECT * FROM {} WHERE rowid = ?", quote(table)), &[row.into()])?.into_iter().next())
}

/// 数の列は数の順、空は最後
fn ordered(sort: &str, desc: bool) -> String {
    let (col, way) = (quote(sort), if desc { "DESC" } else { "ASC" });
    let text = format!("trim({col})");
    let number = format!("(typeof({col}) IN ('integer', 'real') OR ({text} GLOB '*[0-9]*' AND {text} NOT GLOB '*[^0-9.+-]*'))");
    format!("ORDER BY CASE WHEN {col} IS NULL OR {text} = '' THEN 2 WHEN {number} THEN 0 ELSE 1 END, CASE WHEN {number} THEN CAST({text} AS REAL) END {way}, {col} {way}, rowid ASC")
}
fn filtered(names: &[String], query: &str) -> (String, Vec<Value>) {
    let word = strip(query);
    if word.is_empty() {
        return Default::default();
    }
    let conds: Vec<String> = names.iter().map(|n| format!("CAST({} AS TEXT) LIKE ?", quote(n))).collect();
    (format!(" WHERE ({})", conds.join(" OR ")), vec![format!("%{word}%").into(); names.len()])
}

// -------------------------------------------------------------------- 列を足す
fn add_column_why(file: &str, table: &str) -> String {
    let why = match view_only_why(file) {
        "" => listed("view_only", file, table).unwrap_or(""),
        why => why,
    };
    if why.is_empty() { TEXTS["no_column"][file].as_str().unwrap_or("").into() } else { format!("マスタ管理で直す表にだけ列を足せます。{why}") }
}
fn column_name_why(name: &str, have: &[String]) -> String {
    let size = name.chars().count();
    if size == 0 {
        return "列の名前を入れてください。".into();
    }
    if size > NAME_LIMIT {
        return format!("列の名前は{NAME_LIMIT}文字までにしてください({size}文字あります)。");
    }
    let bad: std::collections::BTreeSet<char> = name.chars().filter(|c| "[]\"`'.".contains(*c) || c.is_ascii_control()).collect();
    if !bad.is_empty() {
        let shown: Vec<String> = bad.iter().map(|c| if c.is_control() { "(改行など)".into() } else { c.to_string() }).collect();
        return format!("列の名前に {} は使えません。", shown.join(" "));
    }
    let lower = name.to_lowercase();
    if ["rowid", "oid", "_rowid_"].contains(&lower.as_str()) || name.starts_with("__") {
        return format!("「{name}」はこのツールが中で使う名前なので使えません。");
    }
    have.iter().find(|c| c.to_lowercase() == lower).map_or_else(String::new, |c| format!("「{c}」という列がもうあります。"))
}
fn initial_value(kind: &str, raw: &str) -> Result<Value, String> {
    let text = strip(raw);
    if text.is_empty() {
        return Ok(Value::Null);
    }
    if kind == "text" {
        return Ok(text.into());
    }
    let number = py_float(&nfkc(text).replace(',', "")).filter(|n| n.is_finite()).ok_or_else(|| format!("最初の値は{}で入れてください。", kind_label(kind)))?;
    match kind {
        "int" if number.fract() != 0.0 => Err("最初の値は整数で入れてください(小数は入れられません)。".into()),
        "int" => Ok(Value::Int(number as i64)),
        _ => Ok(number.into()),
    }
}

// -------------------------------------------------------------------- 表ごとの決まり
/// 直せないわけ。直せるなら `None`(値の書き方はそろえる)
fn problem(src: &SourceConnection, file: &str, table: &str, cells: &mut Cells, row: Option<i64>) -> Source<Option<String>> {
    if file == VC {
        return vc_problem(src, table, cells, row);
    }
    if table == "集計から除く" {
        return Ok(exclude_problem(cells, row.is_none()));
    }
    if is_access_table(table) {
        return Ok(access_problem(cells));
    }
    if is_shift_table(file, table) { shift_problem(src, table, cells, row) } else { Ok(None) }
}
fn cell<'a>(cells: &'a Cells, name: &str) -> Option<&'a Value> {
    cells.iter().find(|c| c.0 == name).map(|c| &c.1)
}
fn word(cells: &Cells, name: &str) -> String {
    cell(cells, name).map_or_else(String::new, |v| strip(&v.text_or_empty()).into())
}
fn put(cells: &mut Cells, name: &str, value: Value) {
    if let Some(c) = cells.iter_mut().find(|c| c.0 == name) {
        c.1 = value;
    }
}

fn access_problem(cells: &mut Cells) -> Option<String> {
    let column = rights_column(cells.iter().map(|c| c.0.as_str()))?.to_string();
    let rights = word(cells, &column);
    put(cells, &column, rights.as_str().into());
    let mistake = tokens(&rights).into_iter().map(line_names::check).find(|m| !m.is_empty())?;
    Some(format!("権限: {mistake}。ラインのつもりなら正規の書き方で入れてください(設定・管理者 →「この端末のライン」→「ライン名の書き方」)。"))
}

fn exclude_problem(cells: &Cells, creating: bool) -> Option<String> {
    if (creating || cell(cells, "理由").is_some()) && word(cells, "理由").is_empty() {
        return Some("「理由」を入れてください(個人の感情ではない理由)。理由の無い行は集計から除きません。".into());
    }
    (creating && word(cells, "作業者").is_empty() && word(cells, "班").is_empty()).then(|| "「作業者」か「班」のどちらかを入れてください。".into())
}

fn vc_problem(src: &SourceConnection, table: &str, cells: &mut Cells, row: Option<i64>) -> Source<Option<String>> {
    if table == "アプリ設定" {
        let found = row.map_or_else(|| Ok(vec![]), |r| src.query("SELECT \"キー\" AS k FROM \"アプリ設定\" WHERE rowid = ?", &[r.into()]))?;
        let key = found.first().map_or_else(String::new, |r| r.get("k").py_str());
        if cell(cells, "キー").is_some_and(|v| v.text_or_empty() != key) {
            return Ok(Some("アプリ設定のキーは変えられません(読む側が名前で引いています)。値を直してください。".into()));
        }
        if let Some(v) = cell(cells, "値") {
            let value = strip(&nfkc(&v.text_or_empty())).to_string();
            if key == "肉厚の逆算" && !["0", "1"].contains(&value.as_str()) {
                return Ok(Some("「肉厚の逆算」は 1(使う)か 0(使わない)で入れてください。".into()));
            }
            if key == "早見表の丸め" && !["切り捨て", "四捨五入"].contains(&value.as_str()) {
                return Ok(Some("「早見表の丸め」は 切り捨て か 四捨五入 で入れてください。".into()));
            }
            put(cells, "値", value.into());
        }
    }
    if let Some(v) = cell(cells, "枠色").filter(|v| table == "早見表ブロック" && **v != Value::Null) {
        let tone = strip(&v.py_str()).to_string();
        if !TONES.iter().any(|t| t.0 == tone) {
            return Ok(Some(format!("「枠色」は {} のどれかで入れてください。", TONES.map(|t| t.0).join(" / "))));
        }
        put(cells, "枠色", tone.into());
    }
    Ok(None)
}

/// 直の欄の字 → 鍵(`1直` も `1`)
fn shift_word(text: &str) -> String {
    let key = strip(&nfkc(text)).to_string();
    key.strip_suffix('直').filter(|k| !k.is_empty()).map_or(key.clone(), String::from)
}

fn shift_problem(src: &SourceConnection, table: &str, cells: &mut Cells, row: Option<i64>) -> Source<Option<String>> {
    for name in ["開始", "終了"] {
        if let Some(v) = cell(cells, name) {
            let Some(at) = parse_hhmm(&v.text_or_empty()) else { return Ok(Some(format!("「{name}」は 07:00 のように 時:分 で入れてください(0:00〜23:59)。"))) };
            put(cells, name, at.format("%H:%M").to_string().into());
        }
    }
    if cell(cells, LINES).is_some() {
        let text = word(cells, LINES);
        for part in split_lines(&nfkc(&text)) {
            if line_names::read(part).code.is_empty() {
                let why = Some(line_names::check(part)).filter(|w| !w.is_empty()).unwrap_or_else(|| "ラインの名前として読めません".into());
                return Ok(Some(format!("「{LINES}」の {part}: {why}。NS1 のように正規の名前で、複数は「、」で区切って入れてください(空なら全ライン共通)。")));
            }
        }
        put(cells, LINES, parse_lines(&text).join("、").into());
    }
    for name in MINUTES {
        if let Some(v) = cell(cells, name) {
            let Some(minutes) = minutes_of(&as_shown(v)) else { return Ok(Some(format!("「{name}」は 120 のように分で入れてください(0〜1440。空なら 0)。"))) };
            if !word(cells, name).is_empty() {
                put(cells, name, minutes.into());
            }
        }
    }
    let Some(key) = cell(cells, "直").map(|v| shift_word(&v.text_or_empty())) else { return Ok(None) };
    let extra = !SHIFT_KEYS.contains(&key.as_str());
    if extra && !py_int(&key).is_some_and(|n| (4..=9).contains(&n) && key.chars().all(|c| c.is_ascii_digit())) {
        return Ok(Some(format!("「直」は {} か、決まったラインだけの直 4〜9 のどれかで入れてください。", SHIFT_KEYS.join("・"))));
    }
    put(cells, "直", key.as_str().into());
    let lines = parse_lines(&word(cells, LINES));
    if extra && lines.is_empty() {
        return Ok(Some(format!("{key}直は決まったラインだけの直です。「{LINES}」にラインを入れてください(空にすると全ラインで作業者を選ぶたびに聞かれます)。列が無ければ、先に「列を足す」で「{LINES}」を足してください。")));
    }
    let quoted = quote(table);
    let has_lines = src.query(&format!("PRAGMA table_info({quoted})"), &[]).is_ok_and(|rows| rows.iter().any(|r| r.get("name").py_str() == LINES));
    let more = |name: &str| if has_lines { format!(", {} AS {name}", quote(LINES)) } else { String::new() };
    for r in src.query(&format!("SELECT rowid AS r, \"直\" AS k{} FROM {quoted}", more("l")), &[])? {
        let theirs = parse_lines(&if has_lines { as_shown(r.get("l")) } else { String::new() });
        if Some(int_of(r.get("r"))) == row || shift_word(&r.get("k").text_or_empty()) != key || theirs.is_empty() != lines.is_empty() {
            continue;
        }
        if lines.is_empty() {
            return Ok(Some(format!("直「{key}」の行はもうあります。同じ直が2行あると、後の行だけが効きます ── その行のほうを直してください。")));
        }
        let mut both: Vec<&str> = theirs.iter().filter(|l| lines.contains(l)).map(String::as_str).collect();
        both.sort();
        if !both.is_empty() {
            return Ok(Some(format!("直「{key}」の {} の行はもうあります。同じ直・同じラインが2行あると、後の行だけが効きます ── その行のほうを直してください。", both.join("、"))));
        }
    }
    // 直したあとの、全ラインの直に隙間ができないか
    let Ok(rows) = src.query(&format!("SELECT rowid AS r, \"直\" AS \"直\", \"開始\" AS \"開始\", \"終了\" AS \"終了\"{} FROM {quoted}", more(&quote(LINES))), &[]) else { return Ok(None) };
    let (mut after, mut seen) = (Vec::<(String, String, String)>::new(), false);
    let mut take = |get: &dyn Fn(&str) -> String| {
        if parse_lines(&get(LINES)).is_empty() {
            let key = strip(&nfkc(&get("直"))).to_string();
            after.retain(|a| a.0 != key);
            after.push((key, get("開始"), get("終了")));
        }
    };
    for r in &rows {
        let own = row.is_some() && Some(int_of(r.get("r"))) == row;
        seen |= own;
        take(&|name| cell(cells, name).filter(|_| own && (name != LINES || has_lines)).unwrap_or(r.get(name)).text_or_empty());
    }
    if !seen {
        take(&|name| cell(cells, name).map_or_else(String::new, Value::text_or_empty));
    }
    let gaps = shift_gaps(&after);
    Ok((!gaps.is_empty()).then(|| format!("直と直の間に隙間ができます({})。時間マスタは隙間が無いように登録してください(重なりは構いません)。時刻をずらすときは、先に広げて(重ねて)から狭めてください。", gaps.join("、"))))
}
