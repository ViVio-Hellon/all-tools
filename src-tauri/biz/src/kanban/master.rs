//! マスタ管理: 共有DB の表を、画面から見る・足す・直す・消す(元: `kanban/presenters/master.py`)。
//!
//! Access から変えた看板の表には、主キーも UNIQUE も無い。同じ管理番号が2行になると1回の書き戻しで2行が変わるので、
//! 重なりはここで止める。行は、管理番号ではなく SQLite の rowid で指す

use std::cmp::Ordering;

use serde_json::{json, Map, Value as J};

use super::access::{self, *};
use super::lines::*;
use super::models::parse_datetime;
use super::shared::{ident, SharedDb, Snapshot, Soft, ROW_KEY};
use super::{keys, line_names, state, NAME};
use crate::access_rights::{tokens, TABLE_NAME as ACCESS_TABLE};
use crate::log;
use crate::pyjson;
use crate::pynum::{int_str, py_float, py_int, strip, Value};
use crate::pystr::casefold;
use crate::sqlite_toolkit::Row;

/// 1画面に出す行数
const PAGE_SIZE: usize = 100;
const STATE_TABLE: &str = "Form状態管理";
/// 看板で空にできない列。どちらかが空だと、盤に出ない
const KANBAN_REQUIRED: [&str; 2] = [COL_MATERIAL, COL_SIZE];

const ACCESS_NOTE: &str = "梱包資材マスタの「アクセス権限」です。1 行 = 1 つの許可で、ログインID と PC名 の当てはまる行の権限をすべて使えます(空欄は「問わない」。両方空の行は誰にも効きません)。\
このツールが読むのは mode:field(現場モード)と mode:material(倉庫モード)だけで、ほかの文字列は python-web-tools など、ほかのツールの権限です(消さないでください)。\
当てはまる行が無い端末は現場モードだけ使えます。行が 1 つでも当てはまると、その行のモードだけになります ── 倉庫の人・端末が現場モードも使うなら mode:field の行も足してください。";
const ACCESS_HINTS: [(&str, &str); 4] = [
    (COL_LOGIN, "Windows のログインID。空なら誰でも(PC名で絞る)"),
    (COL_PC, "PC名(コンピューター名)。空ならどのPCでも(ログインIDで絞る)"),
    (COL_PERMISSION, "mode:field = 現場モード / mode:material = 倉庫モード / ライン名(L-1・LVC・HVC・機側・NS1・AIM) = 担当ライン。ほかのツールの権限も入れられます"),
    (COL_ENABLED, "1 = 有効 / 0 = 無効(空欄も有効)"),
];
/// 直せない表と、そのわけ。隠さずに出す
const VIEW_ONLY: [(&str, &str); 3] = [
    (STATE_TABLE, "端末が開いているかどうかを、各端末が自動で書き込む表です。手で直しても、次に書き込まれた時点で元に戻ります。"),
    ("看板履歴", "以前の看板履歴の置き場所です。いまは看板履歴.sqlite3(「接続先」タブの「看板履歴の置き場所」)へ書き、起動するたびにここにある行のうち、まだ写していないものを写します。手で直しても集計には効きません。"),
    ("看板コメント", "倉庫と現場が看板の画面の 💬 で書いたやり取りと、届いたときの片付けの印です。看板の画面から書いてください(ここで直すと、各端末の手元の写しと食い違います)。"),
];

/// 見る・直すファイル。`access` なら梱包資材マスタ(アクセス権限の表だけ)
pub struct Place<'a> {
    pub db: &'a SharedDb,
    pub access: bool,
    /// 設定で場所を決めてあるか(無いときの言い方が変わる)
    pub configured: bool,
    pub me: &'a Identity,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Kanban,
    State,
    Access,
    Other,
}

/// 直した結果。`key` は、足した・消した行の管理番号
#[derive(Debug, Default)]
pub struct Edit {
    pub ok: bool,
    pub message: String,
    pub reason: &'static str,
    pub key: String,
}
impl Edit {
    pub fn json(&self) -> J {
        json!({"ok": self.ok, "message": self.message, "reason": self.reason, "key": self.key})
    }
    fn done(message: String, key: String) -> Self {
        Self { ok: true, message, key, ..Self::default() }
    }
}
/// 断った・思わぬ失敗
enum Stop {
    No(Edit),
    Crash(String),
}
impl From<String> for Stop {
    fn from(why: String) -> Self {
        Self::Crash(why)
    }
}
fn no<T>(reason: &'static str, message: impl Into<String>) -> Result<T, Stop> {
    Err(Stop::No(Edit { ok: false, message: message.into(), reason, key: String::new() }))
}
fn settle(done: Result<Edit, Stop>) -> Result<Edit, String> {
    match done {
        Ok(e) | Err(Stop::No(e)) => Ok(e),
        Err(Stop::Crash(why)) => Err(why),
    }
}

/// 画面に出す・比べるときの番号(5.0 は 5)
fn key_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::Float(f) if f.is_finite() && f.fract() == 0.0 => int_str(*f).unwrap_or_default(),
        other => strip(&other.py_str()).into(),
    }
}
/// `str(値 or "").strip()`
fn cell(v: &Value) -> String {
    strip(&v.text_or_empty()).into()
}
/// `"" if 値 is None else str(値).strip()`
fn plain(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { strip(&v.py_str()).into() }
}
/// 画面から来た値。文字のほかは、そのままの型で
fn given(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => n.as_i64().map_or_else(|| Value::Float(n.as_f64().unwrap_or(f64::NAN)), Value::Int),
        other => pyjson::py_str(other).into(),
    }
}
/// 画面へ渡す値
fn shown(v: &Value) -> Result<J, String> {
    Ok(match v {
        Value::Null => J::Null,
        Value::Bool(b) => (*b).into(),
        Value::Int(i) => (*i).into(),
        Value::Float(f) => (*f).into(),
        Value::Text(t) => t.as_str().into(),
        Value::Blob(_) => return Err("画面に出せない値(バイト列)が入っています".into()),
    })
}

/// 足した権限が、このツールでどう効くかの一言
pub fn access_note(permission: &Value) -> String {
    let code = plain(permission);
    if code.is_empty() {
        return String::new();
    }
    if let Some(label) = permission_label(&code) {
        return format!(" {code} = {label}。");
    }
    let parts: Vec<String> = tokens(&code).into_iter().filter_map(|token| match line_names::by_official(token) {
        Some(d) => Some(format!("{token} = 担当ライン「{}」{}", d.official, if line_names::supported(d) { "" } else { "(このツールに看板が無いので、担当ラインにはしません)" })),
        None => Some(line_names::hint(token)).filter(|clue| !clue.is_empty()).map(|clue| format!("※「{token}」はラインとしては読みません({clue})")),
    }).collect();
    if !parts.is_empty() {
        return format!(" {}。", parts.join("。"));
    }
    match near_known(&code) {
        Some(near) => format!(" ※「{code}」はこのツールでは効きません。{near} の打ち間違いなら直してください(ほかのツールの権限なら、このままで構いません)。"),
        None => format!(" ※「{code}」はこのツールでは使いません(ほかのツールの権限として残ります)。"),
    }
}

/// 更新の WHERE に使う列。管理番号。無ければ先頭の列
fn key_column(columns: &[(String, &str)]) -> String {
    columns.iter().find(|(n, _)| n == COL_KEY).or(columns.first()).map_or_else(String::new, |(n, _)| n.clone())
}
fn is_required(kind: Kind, key: &str, column: &str) -> bool {
    column == key || (kind == Kind::Kanban && KANBAN_REQUIRED.contains(&column)) || (kind == Kind::Access && column == COL_PERMISSION)
}
fn is_state(kind: Kind, column: &str) -> bool {
    kind == Kind::Kanban && state::STATE_COLUMNS.contains(&column)
}
fn state_message(column: &str) -> String {
    format!("「{column}」は看板の状態です。マスタ管理では直せません。発注・発送・注文中は、看板画面のボタンで操作してください。")
}

/// 空いている次の番号(いちばん大きい数 + 1)。数でない番号が混ざっていれば空
fn suggest_key(rows: &[Row], key: &str) -> String {
    if key.is_empty() {
        return String::new();
    }
    let mut best: Option<i128> = None;
    for text in rows.iter().map(|r| plain(r.get(key))).filter(|t| !t.is_empty()) {
        match py_float(&text) {
            None => return String::new(),
            Some(n) if n.is_finite() => best = Some(best.map_or(n as i128, |b| b.max(n as i128))),
            Some(_) => {}
        }
    }
    (best.unwrap_or(0) + 1).to_string()
}

/// 並べ替えの鍵。数は数、日時は日時として比べ、読めないものは文字として、数のあとに
fn sort_key(v: &Value, category: &str) -> (u8, f64, String) {
    let text = plain(v);
    if category == "DATE" {
        if let Some(at) = parse_datetime(&text) {
            return (0, at.and_local_timezone(chrono::Local).earliest().map_or(0, |t| t.timestamp()) as f64, String::new());
        }
    }
    match py_float(&text) {
        Some(n) if n.is_finite() => (0, n, String::new()),
        _ => (1, 0.0, text),
    }
}
/// 空欄は、向きにかかわらず最後。同じ値どうしは、ファイルの順のまま
fn sort_rows(rows: Vec<Row>, column: &str, category: &str, descending: bool) -> Vec<Row> {
    let (filled, empty): (Vec<Row>, Vec<Row>) = rows.into_iter().partition(|r| !plain(r.get(column)).is_empty());
    let mut keyed: Vec<_> = filled.into_iter().map(|r| (sort_key(r.get(column), category), r)).collect();
    keyed.sort_by(|(a, _), (b, _)| {
        let order = a.0.cmp(&b.0).then(a.1.partial_cmp(&b.1).unwrap_or(Ordering::Equal)).then_with(|| a.2.cmp(&b.2));
        if descending { order.reverse() } else { order }
    });
    keyed.into_iter().map(|(_, r)| r).chain(empty).collect()
}

/// 画面から来た値を、共有DB へ入れる形に。だめなら、そのわけ
fn coerce(v: &J, category: &str) -> Result<Value, &'static str> {
    let text = plain(&given(v));
    match category {
        "NUMBER" if text.is_empty() => Ok(Value::Null),
        "NUMBER" => match py_float(&text) {
            Some(n) if n.is_finite() && n.fract() == 0.0 => Ok(if n.abs() < 9.2e18 { Value::Int(n as i64) } else { Value::Float(n) }),
            Some(n) if n.is_finite() => Ok(Value::Float(n)),
            _ => Err("数字で入れてください"),
        },
        "DATE" if !text.is_empty() && parse_datetime(&text).is_none() => Err("日時です。2026/08/31 09:00:00 の形で入れてください"),
        _ => Ok(text.into()),
    }
}

/// 足す行の番号を、その表のほかの行と同じ書き方(数か文字か)に
fn key_like_others(value: Value, rows: &[Row], key: &str) -> Value {
    let Value::Text(raw) = &value else { return value };
    let others: Vec<&Value> = rows.iter().map(|r| r.get(key)).filter(|v| **v != Value::Null && **v != Value::from("")).collect();
    let numbers = others.iter().filter(|v| matches!(v, Value::Int(_))).count();
    if others.is_empty() || numbers * 2 <= others.len() {
        return value;
    }
    let text = strip(raw);
    match py_int(text) {
        Some(n) if n.to_string() == text => Value::Int(n),
        _ => value,
    }
}

/// 動いている看板か。動いていれば、そのわけ
fn busy_state(row: &Row) -> String {
    state::active_labels(|c| row.get(c).clone(), true).join("・")
}

fn mark_problem(column: &str, value: &str) -> Option<String> {
    // 印は1文字で見分けるので、見た目の似た別の字を入れさせない
    (column == COL_PERMANENT && !["", MARK_ON, MARK_NON_PERMANENT].contains(&value))
        .then(|| format!("「{column}」は {MARK_ON}(常設)か {MARK_NON_PERMANENT}(非常設)です(いま「{value}」)。× は「ばつ」で出る字です。"))
}

impl Place<'_> {
    fn label(&self) -> &'static str {
        if self.access { "梱包資材マスタ" } else { "共有DB" }
    }
    fn kind(&self, table: &str) -> Kind {
        match (self.access, table) {
            (true, ACCESS_TABLE) => Kind::Access,
            (false, t) if is_kanban_table(t) => Kind::Kanban,
            (false, STATE_TABLE) => Kind::State,
            _ => Kind::Other,
        }
    }
    /// 直せないわけ。直せる表なら空
    fn view_only(&self, table: &str) -> &'static str {
        if matches!(self.kind(table), Kind::Kanban | Kind::Access) {
            return "";
        }
        VIEW_ONLY.iter().find(|(t, _)| *t == table).map_or("この道具が直す表ではありません。中身の確認だけできます。", |(_, why)| why)
    }
    fn names(&self) -> Result<Result<Vec<String>, String>, String> {
        let names = self.db.table_names().soft()?;
        Ok(names.map(|n| n.into_iter().filter(|t| !self.access || t == ACCESS_TABLE).collect()))
    }

    /// 開けるか。開けなければ (種類, わけ)
    fn blocked(&self) -> Option<(&'static str, String)> {
        let path = &self.db.path;
        if strip(path).is_empty() {
            return Some(("no_path", "共有DBの場所が設定されていません。「接続先」で設定してから開いてください。".into()));
        }
        if self.db.exists() {
            return None;
        }
        Some(if self.access {
            ("missing", format!("梱包資材マスタが見つかりません: {path}\n共有フォルダに届いているか、「接続先」タブの「アクセス権限の置き場所」が正しいかを確認してください。"))
        } else if !self.configured {
            ("no_path", format!("共有DBの場所が設定されていません。既定の場所を見ましたが、そこにもありません: {path}\n「接続先」で設定してください。"))
        } else {
            ("missing", format!("共有DBが見つかりません: {path}\n共有フォルダに届いているか、接続先が正しいかを確認してください。"))
        })
    }

    // ---------------------------------------------------------------- 見る
    /// 表の一覧。中身は読まない
    pub fn frame(&self) -> Result<J, String> {
        Ok(self.frame_of()?.1.into())
    }
    fn frame_of(&self) -> Result<(Vec<String>, Map<String, J>), String> {
        let (why, names) = match self.blocked() {
            Some(why) => (Some(why), Vec::new()),
            None => match self.names()? {
                Ok(names) => (None, names),
                Err(text) => (Some(("unreadable", text)), Vec::new()),
            },
        };
        let tables: Vec<J> = names.iter().map(|n| {
            let kind = match self.kind(n) {
                Kind::Kanban => "kanban",
                Kind::State => "state",
                Kind::Access => "access",
                Kind::Other => "other",
            };
            json!({"name": n, "rows": 0, "kind": kind})
        }).collect();
        let available = why.is_none();
        let (blocked, why) = why.unwrap_or_default();
        let view = json!({"available": available, "blocked": blocked, "why": why, "path": self.db.path, "tables": tables, "table": "", "view_only_why": "", "row_key": "",
            "columns": [], "column_info": [], "key_column": "", "rows": [], "total": 0, "page": 0, "pages": 0, "next_key": "", "defaults": {}, "fixed": {},
            "db": if self.access { "access" } else { "" }, "db_label": self.label(), "note": "", "choices": {}, "hints": {}, "sort": "", "sort_dir": "asc",
            "page_size": PAGE_SIZE, "kanban_state": state::for_screen()});
        let J::Object(view) = view else { unreachable!() };
        Ok((names, view))
    }

    /// 表を1つ開く。`sort` の列で表ぜんぶを並べ替えてから、ページに分ける
    pub fn open(&self, table: &str, page: i64, sort: &str, direction: &str) -> Result<J, String> {
        let (names, mut view) = self.frame_of()?;
        if view["available"] == false {
            return Ok(view.into());
        }
        let snapshot = if names.iter().any(|n| n == table) { self.db.snapshot_keyed(table).soft()? } else { Err(format!("そのテーブルはありません: {table}")) };
        let Snapshot { columns, rows } = match snapshot {
            Ok(s) => s,
            Err(why) => {
                view.extend([("blocked".into(), "unreadable".into()), ("available".into(), false.into()), ("why".into(), why.into())]);
                return Ok(view.into());
            }
        };
        let (kind, key) = (self.kind(table), key_column(&columns));
        let has = |c: &str| columns.iter().any(|(n, _)| n == c);
        let pick = |pairs: &[(&str, &str)]| -> J { pairs.iter().filter(|(c, _)| has(c)).map(|(c, v)| ((*c).to_string(), J::from(*v))).collect::<Map<_, _>>().into() };
        let info: Vec<J> = columns.iter().map(|(n, c)| json!({"name": n, "category": c, "is_key": *n == key, "required": is_required(kind, &key, n), "state": is_state(kind, n)})).collect();
        let defaults = match kind {
            // この端末の名前を入れて見せる(権限を足すのは、たいていその端末の前で)
            Kind::Access => pick(&[(COL_LOGIN, &self.me.login), (COL_PC, &self.me.pc), (COL_ENABLED, "1")]),
            Kind::Kanban => pick(&[(COL_PERMANENT, MARK_ON)]),
            _ => json!({}),
        };
        let fixed = if kind == Kind::Kanban { pick(&state::STATE_COLUMNS.map(|c| (c, state::initial(c)))) } else { json!({}) };
        if kind == Kind::Access {
            let names: Vec<&str> = line_names::DEFINITIONS.iter().filter(|d| line_names::supported(d)).map(|d| d.official).collect();
            let mut others: Vec<String> = rows.iter().map(|r| cell(r.get(COL_PERMISSION))).filter(|s| !s.is_empty() && !KNOWN.contains(&s.as_str()) && !names.contains(&s.as_str())).collect();
            others.sort();
            others.dedup();
            let choices: Vec<&str> = KNOWN.into_iter().chain(names).chain(others.iter().map(String::as_str)).collect();
            view.extend([("note".into(), ACCESS_NOTE.into()), ("hints".into(), pick(&ACCESS_HINTS)), ("choices".into(), json!({COL_PERMISSION: choices}))]);
        }
        view.extend([("table".into(), table.into()), ("row_key".into(), ROW_KEY.into()), ("view_only_why".into(), self.view_only(table).into()),
            ("columns".into(), columns.iter().map(|(n, _)| J::from(n.as_str())).collect()), ("key_column".into(), key.as_str().into()), ("column_info".into(), info.into()),
            ("next_key".into(), suggest_key(&rows, &key).into()), ("defaults".into(), defaults), ("fixed".into(), fixed)]);
        let mut rows = rows;
        if let Some((_, category)) = columns.iter().find(|(n, _)| n == sort) {
            rows = sort_rows(rows, sort, category, direction == "desc");
            view.extend([("sort".into(), sort.into()), ("sort_dir".into(), if direction == "desc" { "desc" } else { "asc" }.into())]);
        }
        let pages = rows.len().div_ceil(PAGE_SIZE).max(1);
        let page = page.clamp(0, pages as i64 - 1) as usize;
        let part = rows.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE).map(|r| r.0.iter().map(|(n, v)| Ok((n.clone(), shown(v)?))).collect::<Result<Map<_, _>, String>>().map(J::from));
        view.extend([("total".into(), rows.len().into()), ("pages".into(), pages.into()), ("page".into(), page.into()), ("rows".into(), part.collect::<Result<Vec<J>, String>>()?.into())]);
        for t in view["tables"].as_array_mut().into_iter().flatten().filter(|t| t["name"] == table) {
            t["rows"] = rows.len().into();
        }
        Ok(view.into())
    }

    // ---------------------------------------------------------------- 直す
    /// 書く前の関門。届くか → その表があるか → 読めるか → 直してよい表か
    fn gate(&self, table: &str) -> Result<Snapshot, Stop> {
        if let Some((kind, why)) = self.blocked() {
            return no(kind, why);
        }
        // 読めなかったときも、画面の言い方は「その表はありません」のまま。本当の理由は記録に残す
        let names = self.names()?.unwrap_or_else(|why| {
            log::warn(NAME, &format!("マスタを直せません。共有DBを読めませんでした: {why}"));
            Vec::new()
        });
        if !names.iter().any(|n| n == table) {
            return no("no_table", format!("そのテーブルはありません: {table}"));
        }
        let snapshot = match self.db.snapshot_keyed(table).soft()? {
            Ok(s) => s,
            Err(why) => return no("unreadable", why),
        };
        match self.view_only(table) {
            "" => Ok(snapshot),
            why => no("view_only", why),
        }
    }

    /// 1行を指す。`seen` は画面が見ていた番号(rowid は、最適化などで振り直されることがある)
    fn find<'s>(&self, s: &'s Snapshot, row_key: &J, seen: Option<&J>) -> Result<(&'s Row, i64), Stop> {
        const LOST: &str = "どの行かが分かりません。画面を開き直してください。";
        let text = plain(&given(row_key));
        if text.is_empty() {
            return no("no_row_key", LOST);
        }
        let Some(row) = s.rows.iter().find(|r| plain(r.get(ROW_KEY)) == text) else {
            return no("not_found", "対象の行が見つかりませんでした。画面を開き直してください。");
        };
        let key = key_column(&s.columns);
        if seen.is_some_and(|k| !key.is_empty() && !keys::same(row.get(&key), &given(k))) {
            return no("not_found", "開いたあとに表の中身が入れ替わっています(別の端末が直した・最適化した等)。画面を開き直してから、もう一度操作してください。");
        }
        py_int(&text).map_or_else(|| no("no_row_key", LOST), |n| Ok((row, n)))
    }

    /// 1文を書く。当たった行数
    fn write(&self, what: &str, sql: String, params: Vec<Value>) -> Result<i64, Stop> {
        let done = match self.db.execute(&[(sql, params)]).soft()? {
            Ok(done) => done.into_iter().next().unwrap_or_default(),
            Err(why) => {
                log::error(NAME, &format!("マスタを書けませんでした: {why}"));
                return no("unreachable", format!("{}に書けませんでした。共有フォルダに届いているか確かめてください。({why})", self.label()));
            }
        };
        if !done.ok {
            log::error(NAME, &format!("マスタ{}に失敗: {}", what, done.error));
            return no("failed", format!("{what}できませんでした: {}", done.error));
        }
        Ok(done.affected)
    }

    /// 足した・直したあとの行が、効く形か。`columns` の列だけを見る(昔からの値のせいで、関係のない直しを断らない)
    fn check(&self, kind: Kind, s: &Snapshot, after: &Row, columns: &[&str], own: Option<i64>) -> Result<(), Stop> {
        let others = || s.rows.iter().filter(move |r| own.is_none_or(|k| *r.get(ROW_KEY) != Value::Int(k)));
        let (key, has) = (key_column(&s.columns), |c: &str| s.columns.iter().any(|(n, _)| n == c));
        if kind == Kind::Access {
            let [login, pc, permission] = [COL_LOGIN, COL_PC, COL_PERMISSION].map(|c| plain(after.get(c)));
            if has(COL_PERMISSION) && permission.is_empty() {
                return no("required", format!("「{COL_PERMISSION}」は空にできません(例: {PERM_FIELD} / {PERM_MATERIAL})。"));
            }
            if login.is_empty() && pc.is_empty() {
                return no("no_condition", format!("「{COL_LOGIN}」と「{COL_PC}」の両方を空にはできません(全員への許可になるので、このツールもほかのツールも効かせません)。\
                    どちらか一方でも入れてください(この端末なら {COL_LOGIN} = {} / {COL_PC} = {})。", self.me.login, self.me.pc));
            }
            let fold = |r: &Row| [COL_LOGIN, COL_PC, COL_PERMISSION].map(|c| casefold(&plain(r.get(c))));
            if let Some(twin) = others().find(|r| fold(r) == fold(after)) {
                let or_empty = |t: String| if t.is_empty() { "(空)".into() } else { t };
                return no("duplicate_rule", format!("同じ行がすでにあります({key} {}: {} / {} / {permission})。無効にしてあるなら、その行の「有効」を 1 にしてください。",
                    key_text(twin.get(&key)), or_empty(login), or_empty(pc)));
            }
            return Ok(());
        }
        for c in columns {
            if let Some(why) = mark_problem(c, &plain(after.get(c))) {
                return no("bad_mark", why);
            }
        }
        if let Some(c) = KANBAN_REQUIRED.iter().find(|c| columns.contains(c) && cell(after.get(c)).is_empty()) {
            return no("required", format!("「{c}」は空にできません(空の看板は盤に出ません)。"));
        }
        if KANBAN_REQUIRED.iter().any(|c| columns.contains(c)) && KANBAN_REQUIRED.iter().all(|c| has(c)) {
            let pair = |r: &Row| KANBAN_REQUIRED.map(|c| cell(r.get(c)));
            if let Some(twin) = others().find(|r| pair(r) == pair(after)) {
                return no("duplicate_kanban", format!("「{}」の看板はすでにあります({key} {})。同じ資材・同じサイズの看板は、盤に 1 枚しか出ません。", pair(after).join(" / "), twin.get(&key).py_str()));
            }
        }
        Ok(())
    }

    /// 1マスだけ直す。`before` は画面がそのマスに出していた値(開いたあとに変わっていたら、上書きせずに断る)
    pub fn update(&self, table: &str, row_key: &J, column: &str, value: &J, seen: Option<&J>, before: Option<&J>) -> Result<Edit, String> {
        settle(self.try_update(table, row_key, column, value, seen, before))
    }
    fn try_update(&self, table: &str, row_key: &J, column: &str, value: &J, seen: Option<&J>, before: Option<&J>) -> Result<Edit, Stop> {
        let s = self.gate(table)?;
        let (kind, key) = (self.kind(table), key_column(&s.columns));
        let Some((_, category)) = s.columns.iter().find(|(n, _)| n == column) else {
            return no("no_column", format!("その列はありません: {column}"));
        };
        if column == key {
            return no("key_readonly", format!("{key} は変更できません。"));
        }
        if is_state(kind, column) {
            return no("state_readonly", state_message(column));
        }
        let (row, rowid) = self.find(&s, row_key, seen)?;
        let clean = match coerce(value, category) {
            Ok(v) => v,
            Err(why) => return no("bad_value", format!("「{column}」は{why}")),
        };
        let now = row.get(column).clone();
        if before.is_some_and(|b| !keys::same(&now, &given(b))) {
            return no("not_found", format!("開いたあとに別の端末が「{column}」を「{}」に変えています。画面を開き直して、いまの値を確かめてから直してください。", key_text(&now)));
        }
        let mut after = row.clone();
        after.0.iter_mut().filter(|(n, _)| n == column).for_each(|(_, v)| *v = clean.clone());
        self.check(kind, &s, &after, &[column], Some(rowid))?;
        // 読んだときの値のままのときだけ書く
        let (mut guard, mut params) = ("".into(), vec![clean, Value::Int(rowid)]);
        if before.is_some() {
            guard = format!(" AND {} IS ?", ident(column));
            params.push(now);
        }
        if self.write("更新", format!("UPDATE {} SET {} = ? WHERE rowid = ?{guard}", ident(table), ident(column)), params)? == 0 {
            return no("not_found", "対象の行が見つかりませんでした。画面を開き直してください。");
        }
        log::info(NAME, &format!("マスタを更新: {table}.{column} ({ROW_KEY}={})", pyjson::py_str(row_key)));
        let note = if kind == Kind::Access { access_note(after.get(COL_PERMISSION)) } else { String::new() };
        Ok(Edit::done(format!("更新しました。{note}"), String::new()))
    }

    /// 1行足す。看板の状態は選ばせず、「まだ発注していない」で始める
    pub fn insert(&self, table: &str, values: &Map<String, J>) -> Result<Edit, String> {
        settle(self.try_insert(table, values))
    }
    fn try_insert(&self, table: &str, values: &Map<String, J>) -> Result<Edit, Stop> {
        let s = self.gate(table)?;
        let (kind, key) = (self.kind(table), key_column(&s.columns));
        if key.is_empty() {
            return no("no_key", "キー列が分かりません。");
        }
        let unknown: Vec<&str> = values.keys().map(String::as_str).filter(|c| !s.columns.iter().any(|(n, _)| n == c)).collect();
        if !unknown.is_empty() {
            return no("no_column", format!("その列はありません: {}", unknown.join("、")));
        }
        for c in state::STATE_COLUMNS.iter().filter(|c| is_state(kind, c) && s.columns.iter().any(|(n, _)| n == *c)) {
            let sent = values.get(*c).map_or_else(String::new, |v| plain(&given(v)));
            if !sent.is_empty() && sent != state::initial(c) {
                return no("state_readonly", state_message(c));
            }
        }
        let mut row = Row::default();
        for (c, category) in &s.columns {
            if is_state(kind, c) {
                row.0.push((c.clone(), state::initial(c).into()));
                continue;
            }
            let clean = match coerce(values.get(c).unwrap_or(&J::from("")), category) {
                Ok(v) => v,
                Err(why) => return no("bad_value", format!("「{c}」は{why}")),
            };
            if is_required(kind, &key, c) && plain(&clean).is_empty() {
                let why = if KANBAN_REQUIRED.contains(&c.as_str()) { "(空の看板は盤に出ません)" } else if *c == key { "(キーが無い行は、あとから誰も直せません)" } else { "" };
                return no("required", format!("「{c}」は空にできません{why}。"));
            }
            row.0.push((c.clone(), if *c == key { key_like_others(clean, &s.rows, &key) } else { clean }));
        }
        let columns: Vec<&str> = row.0.iter().map(|(n, _)| n.as_str()).collect();
        self.check(kind, &s, &row, &columns, None)?;
        let number = row.get(&key).clone();
        let taken = || no("duplicate_key", format!("{key} {} はすでにあります。別の番号にしてください。", number.py_str()));
        if s.rows.iter().any(|r| keys::same(r.get(&key), &number)) {
            return taken();
        }
        // 読んだあと・書く前に、ほかの端末が同じ番号を入れていたら、この1文の中で断る
        let sql = format!("INSERT INTO {} ({}) SELECT {} WHERE NOT EXISTS (SELECT 1 FROM {} WHERE {} = ?)", ident(table), columns.iter().map(|c| ident(c)).collect::<Vec<_>>().join(", "),
            vec!["?"; columns.len()].join(", "), ident(table), ident(&key));
        let params = row.0.iter().map(|(_, v)| v.clone()).chain([number.clone()]).collect();
        if self.write("追加", sql, params)? == 0 {
            return taken();
        }
        log::info(NAME, &format!("マスタに追加: {table} ({key}={})", number.py_str()));
        let note = if kind == Kind::Access { access_note(row.get(COL_PERMISSION)) } else { String::new() };
        Ok(Edit::done(format!("{table} に 1 行足しました({key} {})。{note}", number.py_str()), key_text(&number)))
    }

    /// 1行消す。動いている看板と、この端末からまだ送っていない操作のある看板(`unsent`)は消さない
    pub fn delete(&self, table: &str, row_key: &J, seen: Option<&J>, unsent: impl Fn(&str) -> Result<bool, String>) -> Result<Edit, String> {
        settle(self.try_delete(table, row_key, seen, unsent))
    }
    fn try_delete(&self, table: &str, row_key: &J, seen: Option<&J>, unsent: impl Fn(&str) -> Result<bool, String>) -> Result<Edit, Stop> {
        let s = self.gate(table)?;
        let (row, rowid) = self.find(&s, row_key, seen)?;
        let key = key_column(&s.columns);
        let number = key_text(row.get(&key));
        let (mut guard, mut params) = (String::new(), vec![Value::Int(rowid)]);
        if self.kind(table) == Kind::Kanban {
            let busy = busy_state(row);
            if !busy.is_empty() {
                return no("in_use", format!("{key} {number} は{busy}です。消すと、その注文の行き場が無くなります。先に看板の画面で片付けて(届いたら赤を消す・倉庫は発送や注文中を外す)から消してください。"));
            }
            if !number.is_empty() && unsent(&number)? {
                return no("in_use", format!("{key} {number} には、この端末からまだ共有DBへ届いていない操作(発注など)があります。\
                    届いてから(看板画面の「未反映」が 0 になってから)、看板の画面で片付けて消してください。"));
            }
            // 消す瞬間にも確かめる(読んでから消すまでに、ほかの端末の発注が届いていたら消さない)
            for (c, ..) in state::ACTIVE_MARKS.iter().filter(|(c, ..)| s.columns.iter().any(|(n, _)| n == c)) {
                guard += &format!(" AND COALESCE(TRIM(CAST({} AS TEXT)), '') <> ?", ident(c));
                params.push(MARK_ON.into());
            }
        }
        if self.write("削除", format!("DELETE FROM {} WHERE rowid = ?{guard}", ident(table)), params)? == 0 {
            return no("not_found", if guard.is_empty() { "対象の行が見つかりませんでした。画面を開き直してください。" }
                else { "対象の行が見つからないか、消す直前に発注・発送・注文中になりました。画面を開き直してください。" });
        }
        log::info(NAME, &format!("マスタから削除: {table} {number} (1 行)"));
        Ok(Edit::done(format!("{table} から 1 行消しました。"), number))
    }

    /// 一覧に足す「アクセス権限(梱包資材マスタ)」。表が無ければ作る
    pub fn access_entry(&self) -> Result<J, String> {
        let (ok, text) = if self.db.exists() { access::ensure_table(self.db)? }
            else { (false, format!("梱包資材マスタが見つかりません: {}(「接続先」タブの「アクセス権限の置き場所」で指定できます)", self.db.path)) };
        let (why, created) = if ok { (String::new(), text) } else { (text, String::new()) };
        Ok(json!({"db": "access", "name": ACCESS_TABLE, "label": format!("{ACCESS_TABLE}(梱包資材マスタ)"), "path": self.db.path, "available": ok, "why": why, "created": created}))
    }
}
