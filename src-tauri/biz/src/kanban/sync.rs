//! 共有DB と手元DB のやり取り(元: `kanban/db/sync.py`・`kanban/db/history.py`)。
//!
//! 取り込みと書き戻しは同時に走らせない(`desk.rs` の錠)。書き戻しは、押したときに見えていた値の行にだけ書く

use std::collections::HashSet;
use std::path::Path;

use chrono::Duration as Days;
use serde_json::{json, Map, Value as J};

use super::keys;
use super::lines::*;
use super::models::KanbanItem;
use super::shared::{ident, Outcome, SharedDb, Statement};
use super::store::{load_base, Incoming, Sent, Store, COLUMNS, STATES};
use crate::log;
use crate::pyjson::py_repr;
use crate::pynum::{py_float, py_int, strip, Value};
use crate::pystr::{casefold, head};
use crate::sqlite_toolkit::{is_lock_error, Row};

const NAME: &str = "kanban";
const LOCK: &str = "accdb_export";
const CHUNK: usize = 100;
const STAMP: &str = "%Y/%m/%d %H:%M:%S";
pub const TABLE_STATE: &str = "Form状態管理";
pub const HISTORY: &str = "看板履歴";
const HISTORY_INDEX: &str = "idx_看板履歴_ID";
const COMMENTS: &str = "看板コメント";
pub const STATE_COLUMNS_META: &str = "state_table_columns";
pub const PROBLEM_META: &str = "last_import_problem";
pub const TABLE_MISSING: &str = "テーブルが存在しません";
const COMMENT_IMPORT_DAYS: i64 = 180;
/// 列の名前と、手元DB の名前
const HISTORY_COLUMNS: [(&str, &str); 9] = [("ID", "uid"), ("日時", "at"), ("ライン", "line"), ("管理番号", "mgmt_no"), ("出来事", "kind"), ("資材", "material"),
    ("サイズ", "size"), ("出した日時", "ordered_at"), ("端末", "host")];
const COMMENT_COLUMNS: [(&str, &str); 8] = [("ID", "uid"), ("日時", "at"), ("ライン", "line"), ("管理番号", "mgmt_no"), ("種類", "kind"), ("書いた側", "side"),
    ("端末", "host"), ("本文", "body")];
const REQUIRED: [&str; 8] = [COL_KEY, COL_MATERIAL, COL_SIZE, COL_WANT, COL_UNWANT, COL_ORDERED_AT, COL_SHIPPED, COL_CONFIRMED_AT];
/// 結果が同じかを見る印
const MARKS: [&str; 4] = ["want", "unwant", "shipped", "hold"];
/// 待てば直る見込みのある失敗(諦めの回数に数えない)
const TRANSIENT: [&str; 6] = ["unable to open database file", "disk i/o error", "共有dbが見つかりません", "共有dbを開けませんでした", "共有dbを手元へ写せ", "共有dbを確かめられ"];
const UNCONFIRMED: &str = "共有DBを読めなかったので、送れなかった理由(行が無い・ほかの端末が先に変えた など)を確かめられませんでした。次の回にもう一度送ります";

type Res<T> = Result<T, String>;

fn as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Blob(b) => String::from_utf8_lossy(b).into_owned(),
        other => other.py_str(),
    }
}
/// 前後の空白を落とした文字(同じ看板かを見る)
fn bare(value: &Value) -> String {
    strip(&as_text(value)).into()
}

// -------------------------------------------------------------------- 取り込み
#[derive(Clone, Default)]
pub struct LineResult {
    pub line: String,
    pub table: String,
    pub counts: (usize, usize, usize),
    /// 取り込めなかった理由。空なら取り込めた
    pub problem: String,
}
#[derive(Clone, Default)]
pub struct Imported {
    pub lines: Vec<LineResult>,
    pub status_rows: usize,
    pub started: String,
    pub finished: String,
}
impl Imported {
    pub fn failed(&self) -> impl Iterator<Item = &LineResult> {
        self.lines.iter().filter(|r| !r.problem.is_empty())
    }
    pub fn summary(&self) -> String {
        let good = self.lines.iter().filter(|r| r.problem.is_empty());
        let total: usize = good.clone().map(|r| r.counts.0 + r.counts.1 + r.counts.2).sum();
        let failed: Vec<&str> = self.failed().map(|r| r.table.as_str()).collect();
        let tail = if failed.is_empty() { String::new() } else { format!(" (取得できなかったテーブル: {})", failed.join(", ")) };
        format!("取り込み完了: {} ライン / {total} 件{tail}", good.count())
    }
    pub fn json(&self) -> J {
        let lines: Vec<J> = self.lines.iter().map(|r| json!({"line": r.line, "table_name": r.table, "ok": r.problem.is_empty(), "inserted": r.counts.0, "updated": r.counts.1,
                                                             "protected": r.counts.2, "message": r.problem})).collect();
        json!({"lines": lines, "status_rows": self.status_rows, "started_at": self.started, "finished_at": self.finished, "access_mode": "sqlite", "summary": self.summary()})
    }
}

pub fn all_codes() -> Vec<String> {
    LINE_MASTER.iter().map(|l| l.code.into()).collect()
}

/// 共有DB から入れ直す。`codes` が空なら全部のライン。`records_seen` は、倉庫の端末だけ真
pub fn import_all(store: &Store, shared: &SharedDb, codes: &[String], records_seen: bool) -> Res<Imported> {
    let codes = if codes.is_empty() { all_codes() } else { codes.to_vec() };
    store.adopt_source(&shared.path)?;
    let before = store.sync_generation()?;
    let mut out = Imported { started: store.now().format(STAMP).to_string(), ..Imported::default() };
    log::info(NAME, &format!("import_all: 開始 (経路=sqlite, 対象={})", codes.join(",")));
    let available: Option<HashSet<String>> = match shared.table_names() {
        Ok(names) => Some(names.into_iter().collect()),
        Err(e) => {
            log::warn(NAME, &format!("import_all: テーブル一覧の取得に失敗 ({e})"));
            None
        }
    };
    for code in &codes {
        let table = table_name_for(code);
        let mut result = LineResult { line: code.clone(), table: table.clone(), ..LineResult::default() };
        if available.as_ref().is_some_and(|a| !a.contains(&table)) {
            log::info(NAME, &format!("import_all: {table} は存在しないため読み飛ばし"));
            result.problem = TABLE_MISSING.into();
        } else {
            match import_line(store, shared, code, &table, before, records_seen)? {
                Ok(counts) => {
                    log::info(NAME, &format!("import_all: {table} 取り込み成功 (追加={} 更新={} 保護={})", counts.0, counts.1, counts.2));
                    result.counts = counts;
                }
                Err(why) => result.problem = why,
            }
        }
        out.lines.push(result);
    }
    out.status_rows = import_statuses(store, shared)?;
    if available.is_some() {
        let old = store.get_meta("missing_line_tables")?;
        let mut missing: Vec<&str> = old.split(',').filter(|c| !c.is_empty() && !codes.iter().any(|x| x == c)).collect();
        missing.extend(out.lines.iter().filter(|r| r.problem == TABLE_MISSING).map(|r| r.line.as_str()));
        missing.sort_unstable();
        missing.dedup();
        store.set_meta("missing_line_tables", &missing.join(","))?;
    }
    let good: Vec<String> = out.lines.iter().filter(|r| r.problem.is_empty()).map(|r| r.line.clone()).collect();
    import_comments(store, shared, &good)?;
    out.finished = store.now().format(STAMP).to_string();
    let problems: Vec<String> = out.failed().filter(|r| r.problem != TABLE_MISSING).map(|r| format!("{}: {}", r.table, r.problem)).collect();
    store.set_meta(PROBLEM_META, head(&problems.join(" / "), 500))?;
    if problems.is_empty() {
        store.set_meta("last_import_at", &out.finished)?;
    }
    store.set_meta("last_import_source", &shared.path)?;
    log::info(NAME, &format!("import_all: {}", out.summary()));
    Ok(out)
}

/// 外の `Err` は手元DB の失敗(全体を止める)、内の `Err` はこのラインだけの理由
fn import_line(store: &Store, shared: &SharedDb, code: &str, table: &str, before: i64, seen: bool) -> Res<Res<(usize, usize, usize)>> {
    let snap = match shared.snapshot(table) {
        Ok(snap) => snap,
        Err(e) => {
            log::warn(NAME, &format!("import_all: {table} の読み取りに失敗 ({e})"));
            return Ok(Err(e.to_string()));
        }
    };
    let there = |c: &str| snap.columns.iter().any(|(n, _)| n == c);
    let missing: Vec<&str> = REQUIRED.into_iter().filter(|c| !there(c)).collect();
    if !missing.is_empty() {
        let message = format!("必要な列がありません: {}", missing.join(", "));
        log::warn(NAME, &format!("import_all: {table} {message}"));
        return Ok(Err(message));
    }
    let map: Vec<(&str, &str)> = COLUMNS.into_iter().filter(|(_, actual)| there(actual)).collect();
    let rows: Vec<KanbanItem> = snap.rows.iter().map(|raw| {
        let mut item = KanbanItem::default();
        for (logical, actual) in &map {
            *item.field(logical) = as_text(raw.get(actual));
        }
        item.mgmt_no = strip(&item.mgmt_no).into();
        item
    }).filter(|i| !i.mgmt_no.is_empty()).collect();
    let category = |c: &str| snap.columns.iter().find(|(n, _)| n == c).map_or("TEXT", |(_, k)| k);
    let object = |pairs: &mut dyn Iterator<Item = (&str, &str)>| J::Object(pairs.map(|(k, v)| (k.to_string(), v.into())).collect::<Map<_, _>>());
    let given = Incoming { line: code, table, key_column: COL_KEY, key_category: category(COL_KEY), column_map: object(&mut map.iter().copied()),
                           categories: object(&mut snap.columns.iter().map(|(n, k)| (n.as_str(), *k))), rows, path: &shared.path };
    Ok(Ok(store.import_line(&given, before, seen)?))
}

/// だれが開いているか
fn import_statuses(store: &Store, shared: &SharedDb) -> Res<usize> {
    let snap = match shared.snapshot(TABLE_STATE) {
        Ok(snap) => snap,
        Err(e) => {
            log::warn(NAME, &format!("import_all: {TABLE_STATE} の読み取りに失敗 ({e})"));
            return Ok(0);
        }
    };
    let names: Vec<&str> = snap.columns.iter().map(|(n, _)| n.as_str()).collect();
    store.set_meta(STATE_COLUMNS_META, &names.join(","))?;
    let rows: Vec<_> = snap.rows.iter().enumerate().filter(|(_, r)| !bare(r.get("ライン名")).is_empty()).map(|(order, r)| {
        let status = Some(bare(r.get("状態"))).filter(|s| !s.is_empty()).unwrap_or_else(|| "閉".into());
        (bare(r.get("ライン名")), py_int(&as_text(r.get(COL_KEY))).unwrap_or(order as i64), status, bare(r.get("更新日時")), bare(r.get("ホスト名")))
    }).collect();
    store.upsert_line_status(&rows)?;
    Ok(rows.len())
}

fn import_comments(store: &Store, shared: &SharedDb, lines: &[String]) -> Res<()> {
    if lines.is_empty() {
        return Ok(());
    }
    // 共有DB を読む**前に**送り終えていたものだけを、消す候補にする
    let candidates = store.delivered_comment_ids(lines)?;
    let read = || -> super::shared::Read<(Vec<Row>, HashSet<String>)> {
        if shared.column_names(COMMENTS)?.is_empty() {
            return Ok((Vec::new(), HashSet::new()));
        }
        let picks: Vec<String> = COMMENT_COLUMNS.iter().map(|(n, k)| format!("[{n}] AS {k}")).collect();
        let marks = vec!["?"; lines.len()].join(", ");
        let mut given: Vec<Value> = lines.iter().map(|l| l.as_str().into()).collect();
        let ids = shared.select(&format!("SELECT [ID] AS uid FROM [{COMMENTS}] WHERE [ライン] IN ({marks})"), &given)?;
        given.push((store.now() - Days::days(COMMENT_IMPORT_DAYS)).format(STAMP).to_string().into());
        let rows = shared.select(&format!("SELECT {} FROM [{COMMENTS}] WHERE [ライン] IN ({marks}) AND [日時] >= ? ORDER BY rowid", picks.join(", ")), &given)?;
        Ok((rows, ids.iter().filter(|r| *r.get("uid") != Value::Null).map(|r| r.get("uid").py_str()).collect()))
    };
    let (rows, on_shared) = match read() {
        Ok(found) => found,
        Err(e) => {
            log::warn(NAME, &format!("コメントを取り込めませんでした(手元のコメントはそのまま): {e}"));
            return Ok(());
        }
    };
    let text = |r: &Row, k: &str| if *r.get(k) == Value::Null { String::new() } else { r.get(k).py_str() };
    let clean: Vec<Vec<String>> = rows.iter().filter(|r| r.get("uid").truthy()).map(|r| COMMENT_COLUMNS.iter().map(|(_, k)| text(r, k)).collect()).collect();
    let removed = store.prune_comments(&candidates, &on_shared)?;
    if removed > 0 {
        log::info(NAME, &format!("共有DBに無くなったコメント・印 {removed} 件を手元からも消しました"));
    }
    Ok(store.merge_comments(&clean)?)
}

// -------------------------------------------------------------------- 書き戻し
#[derive(Clone, Default, Debug)]
pub struct Exported {
    pub attempted: usize,
    pub succeeded: usize,
    pub failed: usize,
    pub skipped: String,
    pub errors: Vec<String>,
    /// ほかの端末が先に変えていたので、送らずに下ろした数
    pub conflicts: usize,
}
impl Exported {
    fn fail(&mut self, store: &Store, line: &str, nos: &[&str], shown: String, why: &str, count: bool) -> Res<()> {
        self.errors.push(shown);
        self.failed += nos.len();
        Ok(store.mark_failed(line, nos, why, count)?)
    }
}

pub fn export_pending(store: &Store, shared: &SharedDb) -> Res<Exported> {
    let mut out = Exported::default();
    if !shared.exists() {
        out.skipped = "Access への書き戻しができない環境です(ADO 不可)".into();
        return Ok(out);
    }
    store.adopt_source(&shared.path)?;
    let pending = store.pending_items()?;
    if pending.is_empty() {
        return Ok(out);
    }
    if !store.acquire_lock(LOCK)? {
        out.skipped = "他の端末が書き戻し中のため待機します".into();
        return Ok(out);
    }
    let done = export_items(store, shared, &pending, &mut out)
        .and_then(|()| Ok(store.set_meta("last_export_at", &store.now().format(STAMP).to_string())?));
    let freed = store.release_lock(LOCK);
    done?;
    freed?;
    Ok(out)
}

/// 送る1行
struct Letter {
    no: String,
    rev: i64,
    /// 元の値で絞った文と、絞らない文
    guarded: Statement,
    plain: Statement,
    /// 押したときの資材(列と値)
    identity: Vec<(String, String)>,
    /// 押したときに見えていた値(列・論理名・値)
    bases: Vec<(String, &'static str, String)>,
    values: Vec<(&'static str, String)>,
}

struct Table<'a> {
    db: &'a SharedDb,
    line: &'a str,
    name: &'a str,
    key: &'a str,
}

/// 状態の列だけを書き換える1文。`guards` の列がその値の行にだけ書く。管理番号は、いつも最後の値
fn build_update(table: &str, sets: &[(String, String)], key: &str, no: Value, guards: &[(String, String)]) -> Statement {
    let assigns: Vec<String> = sets.iter().map(|(c, _)| format!("{} = ?", ident(c))).collect();
    let conds: String = guards.iter().map(|(c, _)| format!("TRIM(COALESCE(CAST({} AS TEXT), '')) = ? AND ", ident(c))).collect();
    let mut params: Vec<Value> = sets.iter().map(|(_, v)| v.as_str().into()).collect();
    params.extend(guards.iter().map(|(_, v)| strip(v).into()));
    params.push(no);
    (format!("UPDATE {} SET {} WHERE {conds}{} = ?", ident(table), assigns.join(", "), ident(key)), params)
}

fn key_value(no: &str, category: &str) -> Value {
    if category != "NUMBER" {
        return no.into();
    }
    py_int(no).map(Value::Int).or_else(|| py_float(no).map(Value::Float)).unwrap_or_else(|| no.into())
}

fn is_transient(message: &str) -> bool {
    let lowered = message.to_lowercase();
    is_lock_error(&lowered) || TRANSIENT.iter().any(|s| lowered.contains(s))
}

impl Table<'_> {
    /// 共有DB に書いてある管理番号の一覧
    fn stored(&self) -> super::shared::Read<Vec<Value>> {
        let rows = self.db.select(&format!("SELECT {} AS k FROM {}", ident(self.key), ident(self.name)), &[])?;
        Ok(rows.iter().map(|r| r.get("k").clone()).collect())
    }
    /// 書き方だけが違う行が1つに決まれば、その値で送り直す
    fn again(&self, no: &str, (sql, params): &Statement, first: Outcome) -> Outcome {
        let near: Vec<Value> = self.stored().unwrap_or_default().into_iter().filter(|k| keys::same(k, &no.into())).collect();
        let [stored] = &near[..] else {
            return first;
        };
        let mut params = params.clone();
        params.pop();
        params.push(stored.clone());
        match self.db.execute(&[(sql.clone(), params)]) {
            Err(e) => {
                log::warn(NAME, &format!("export_pending: {}/{no}: 書いてある管理番号で送り直せませんでした ({e})", self.line));
                first
            }
            Ok(mut done) => {
                let done = done.remove(0);
                if done.hit() {
                    let (shown, kind) = match stored {
                        Value::Int(i) => (i.to_string(), "int"),
                        Value::Float(_) => (stored.py_str(), "float"),
                        other => (py_repr(&other.py_str().into()), "str"),
                    };
                    log::info(NAME, &format!("export_pending: {}/{no}: 共有DBの {} では管理番号が {shown}({kind})と書かれていたので、その値で書きました", self.line, self.name));
                }
                done
            }
        }
    }
    /// その看板の、いまの値。1行に決まらなければ `None`
    fn now(&self, no: &str, columns: &[&str]) -> Option<Row> {
        if columns.is_empty() {
            return None;
        }
        let mut wanted: Vec<String> = Vec::new();
        for c in columns {
            if !wanted.contains(&ident(c)) {
                wanted.push(ident(c));
            }
        }
        let found = self.db.select(&format!("SELECT {} AS __k, {} FROM {}", ident(self.key), wanted.join(", "), ident(self.name)), &[]).ok()?;
        let mut near = found.into_iter().filter(|r| keys::same(r.get("__k"), &no.into()));
        near.next().filter(|_| near.next().is_none())
    }
    /// 送れなかったのは、なぜか。読めなければ空(「無い」と決めない)
    fn why_missing(&self, no: &str) -> String {
        let (table, key) = (self.name, self.key);
        match self.stored() {
            Err(e) => {
                log::warn(NAME, &format!("export_pending: {table}/{no}: 送れなかった理由を確かめるため共有DBを読もうとして読めませんでした ({e})"));
                String::new()
            }
            Ok(found) => match found.iter().find(|k| keys::same(k, &no.into())) {
                Some(near) => format!("対象行なし: 共有DBの {table} では{key}が「{}」と書かれていて(文字の種類・空白・型の違い)、この端末の「{no}」と一致しません", near.py_str()),
                None => format!("対象行なし: 共有DBの {table} に{key} {no} の行がありません(マスタで消された・Access から差し替えた・接続先が変わった など)"),
            },
        }
    }
}

fn export_items(store: &Store, shared: &SharedDb, pending: &[Row], out: &mut Exported) -> Res<()> {
    let of = |r: &Row, k: &str| r.get(k).text_or_empty();
    let mut by_line: Vec<(String, Vec<&Row>)> = Vec::new();
    for row in pending {
        let line = of(row, "line");
        match by_line.iter_mut().find(|(l, _)| *l == line) {
            Some((_, rows)) => rows.push(row),
            None => by_line.push((line, vec![row])),
        }
    }
    for (line, rows) in &by_line {
        let Some(source) = store.line_source(line)? else {
            let message = format!("{line}: 取り込み元テーブルの情報がありません");
            log::error(NAME, &format!("export_pending: {message}"));
            let nos: Vec<String> = rows.iter().map(|r| of(r, "mgmt_no")).collect();
            out.fail(store, line, &nos.iter().map(String::as_str).collect::<Vec<_>>(), message.clone(), &message, true)?;
            continue;
        };
        let table = Table { db: shared, line, name: &source.table, key: &source.key_column };
        let actual = |logical: &str| source.column_map[logical].as_str().filter(|a| !a.is_empty());
        for chunk in rows.chunks(CHUNK) {
            let mut letters: Vec<Letter> = Vec::new();
            for row in chunk {
                let (no, columns) = (of(row, "mgmt_no"), of(row, "dirty_columns"));
                let dirty: Vec<&'static str> = columns.split(',').filter_map(|c| STATES.into_iter().find(|s| *s == c)).collect();
                let targets = if dirty.is_empty() { STATES.to_vec() } else { dirty.clone() };
                let sets: Vec<(String, String)> = targets.iter().filter_map(|c| Some((actual(c)?.to_string(), of(row, c)))).collect();
                if sets.is_empty() {
                    let names: Vec<&str> = targets.iter().map(|c| COLUMNS.iter().find(|(l, _)| l == c).map_or(*c, |(_, a)| a)).collect();
                    let message = format!("共有DBの {} に {} 列がありません。この変更は送れません", source.table, names.join(", "));
                    log::error(NAME, &format!("export_pending: {line}/{no}: {message}"));
                    out.fail(store, line, &[&no], format!("{line}/{no}: {message}"), &message, true)?;
                    continue;
                }
                let base = load_base(&of(row, "dirty_base"));
                let identity: Vec<(String, String)> = actual("material").map(|a| (a.to_string(), of(row, "material"))).into_iter().collect();
                let bases: Vec<_> = dirty.iter().filter_map(|c| Some((actual(c)?.to_string(), *c, base.get(*c)?.as_str().unwrap_or("").to_string()))).collect();
                let guards: Vec<_> = identity.iter().cloned().chain(bases.iter().map(|(a, _, v)| (a.clone(), v.clone()))).collect();
                let key = key_value(&no, &source.key_category);
                letters.push(Letter {
                    guarded: build_update(&source.table, &sets, &source.key_column, key.clone(), &guards), plain: build_update(&source.table, &sets, &source.key_column, key, &[]),
                    rev: if let Value::Int(i) = row.get("rev") { *i } else { 0 }, identity, bases, values: dirty.iter().map(|c| (*c, of(row, c))).collect(), no,
                });
            }
            if letters.is_empty() {
                continue;
            }
            out.attempted += letters.len();
            let statements: Vec<Statement> = letters.iter().map(|l| l.guarded.clone()).collect();
            let outcomes = match shared.execute(&statements) {
                Ok(outcomes) => outcomes,
                Err(e) => {
                    let message = format!("{line}: 書き戻しに失敗 ({e})");
                    log::error(NAME, &format!("export_pending: {message}(次の回にもう一度送ります)"));
                    let nos: Vec<&str> = letters.iter().map(|l| l.no.as_str()).collect();
                    out.fail(store, line, &nos, message, &e.to_string(), false)?;
                    continue;
                }
            };
            let mut sent = Vec::new();
            for (letter, outcome) in letters.into_iter().zip(outcomes) {
                deliver(store, &table, letter, outcome, &mut sent, out)?;
            }
            let cleared = store.mark_synced(&sent)?;
            out.succeeded += cleared;
            if cleared != sent.len() {
                log::info(NAME, &format!("export_pending: {} 件は書き戻し中に再操作されたため次回送信します", sent.len() - cleared));
            }
        }
    }
    Ok(())
}

/// 1行の結果を決める(送れた・別の書き方の番号で送り直す・ほかの端末が先に変えていた・送れない)
fn deliver(store: &Store, table: &Table, letter: Letter, mut outcome: Outcome, sent: &mut Vec<Sent>, out: &mut Exported) -> Res<()> {
    let (line, no) = (table.line, letter.no.as_str());
    let mut why = String::new();
    if outcome.missed() {
        outcome = table.again(no, &letter.guarded, outcome);
    }
    if outcome.missed() && (!letter.identity.is_empty() || !letter.bases.is_empty()) {
        let columns: Vec<&str> = letter.identity.iter().map(|(c, _)| c.as_str()).chain(letter.bases.iter().map(|(a, _, _)| a.as_str())).collect();
        if let Some(now) = table.now(no, &columns) {
            let mine: Vec<&str> = letter.identity.iter().map(|(_, v)| strip(v)).collect();
            let theirs: Vec<String> = letter.identity.iter().map(|(c, _)| bare(now.get(c))).collect();
            let changed: Vec<_> = letter.bases.iter().filter(|(a, _, v)| bare(now.get(a)) != strip(v)).collect();
            if theirs != mine {
                let shown = |list: Vec<&str>| list.into_iter().filter(|v| !v.is_empty()).collect::<Vec<_>>().join(" ");
                why = format!("対象行なし: 共有DBの {} の{} {no} は、いまは「{}」です(この端末で押したときは「{}」)。マスタ管理・Access の入れ替えで看板が入れ替わった・資材が直されたので、別の看板に書かないよう送りません",
                              table.name, table.key, shown(theirs.iter().map(String::as_str).collect()), shown(mine));
            } else if !changed.is_empty() {
                let shared: Vec<(&'static str, String)> = letter.bases.iter().map(|(a, l, _)| (*l, as_text(now.get(a)))).collect();
                let same = MARKS.iter().filter_map(|m| letter.values.iter().find(|(n, _)| n == m))
                    .all(|(n, v)| strip(shared.iter().find(|(l, _)| l == n).map_or(v, |(_, s)| s)) == strip(v));
                if store.drop_conflicted(line, no, letter.rev, &shared, !same)? {
                    out.conflicts += 1;
                    let names: Vec<&str> = changed.iter().map(|(_, l, _)| *l).collect();
                    let shown = |pairs: &mut dyn Iterator<Item = (&str, &str)>| py_repr(&J::Object(pairs.map(|(k, v)| (k.to_string(), v.into())).collect::<Map<_, _>>()));
                    log::warn(NAME, &format!("export_pending: {line}/{no}: ほかの端末が先に {} を変えていたので送りませんでした(押したとき {} → 共有DB {}){}", names.join("・"),
                                             shown(&mut changed.iter().map(|(_, l, v)| (*l, v.as_str()))),
                                             shown(&mut shared.iter().filter(|(l, _)| names.contains(l)).map(|(l, v)| (*l, v.as_str()))),
                                             if same { "。結果は同じなので知らせません" } else { "" }));
                }
                return Ok(());
            } else {
                // 値は同じ(空白の種類などの違いだけ)なので、元の値で絞らずに送る
                outcome = table.again(no, &letter.plain, outcome);
            }
        }
    }
    if outcome.hit() {
        sent.push(Sent { line: line.into(), no: letter.no, rev: letter.rev, values: letter.values });
        return Ok(());
    }
    let count = if outcome.ok {
        if why.is_empty() {
            why = table.why_missing(no);
        }
        let confirmed = !why.is_empty();
        if !confirmed {
            why = UNCONFIRMED.into();
        }
        log::warn(NAME, &format!("export_pending: {line}/{no}: {why}"));
        confirmed
    } else {
        why = outcome.error;
        log::error(NAME, &format!("export_pending: {line}/{no}: {why}"));
        !is_transient(&why)
    };
    out.fail(store, line, &[no], format!("{line}/{no}: {why}"), &why, count)
}

// -------------------------------------------------------------------- 記録の表(看板履歴・看板コメント)
/// 看板履歴.sqlite3 を用意する(無ければ作る・足りない列を足す)。`Err` は用意できなかった理由
pub fn ensure_history(history: &SharedDb) -> Res<()> {
    create_history(history).map_err(|e| format!("看板履歴のファイルを作れませんでした: {e}"))?;
    ensure_table(history, HISTORY, &HISTORY_COLUMNS, HISTORY_INDEX, false, "看板履歴.sqlite3")
}
pub fn ensure_comments(shared: &SharedDb) -> Res<()> {
    ensure_table(shared, COMMENTS, &COMMENT_COLUMNS, "idx_看板コメント_ID", true, "共有DB")
}

fn ensure_table(db: &SharedDb, name: &str, columns: &[(&str, &str)], index: &str, needs_kanban: bool, place: &str) -> Res<()> {
    if !db.exists() {
        return Err(format!("{place}に書き込めないので用意しません"));
    }
    let look = |e: super::shared::Fail| format!("{name} を確かめられませんでした: {e}");
    let existing = db.column_names(name).map_err(look)?;
    let table = ident(name);
    let (mut statements, mut said): (Vec<Statement>, String) = (Vec::new(), String::new());
    if existing.is_empty() {
        if needs_kanban && !db.table_names().map_err(look)?.iter().any(|n| n.starts_with("看板_")) {
            return Err(format!("共有DBに看板の表が無いので {name} は作りません(別のファイルを指していませんか): {}", db.path));
        }
        statements.push((create_sql(name, columns), Vec::new()));
        said = format!("{place}に {name} を作りました");
    } else {
        let have: Vec<String> = existing.iter().map(|c| casefold(c)).collect();
        let added: Vec<&str> = columns.iter().map(|(c, _)| *c).filter(|c| !have.contains(&casefold(c))).collect();
        statements.extend(added.iter().map(|c| (format!("ALTER TABLE {table} ADD COLUMN [{c}] TEXT NOT NULL DEFAULT ''"), Vec::new())));
        if !added.is_empty() {
            said = format!("{name} に足りない列を足しました: {}", added.join("、"));
        }
    }
    statements.push((format!("CREATE INDEX IF NOT EXISTS [{index}] ON {table} ([ID])"), Vec::new()));
    let outcomes = db.execute(&statements).map_err(|e| e.to_string())?;
    if let Some(bad) = outcomes.iter().find(|o| !o.ok) {
        return Err(format!("{name} を用意できませんでした: {}", bad.error));
    }
    if !said.is_empty() {
        log::info(NAME, &said);
    }
    Ok(())
}
fn create_sql(name: &str, columns: &[(&str, &str)]) -> String {
    let defs: Vec<String> = columns.iter().map(|(c, _)| format!("[{c}] TEXT NOT NULL DEFAULT ''")).collect();
    format!("CREATE TABLE IF NOT EXISTS {} ({})", ident(name), defs.join(", "))
}

/// ファイルが無い(と確かめられた)か 0 バイトのときだけ、表まで作る
fn create_history(history: &SharedDb) -> Res<()> {
    use crate::pyos::error_text;
    let target = Path::new(&history.path);
    let size = match std::fs::metadata(target) {
        Ok(m) => Some(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("看板履歴のファイルを確かめられませんでした: {}({})", history.path, error_text(&e, target))),
    };
    if size.is_some_and(|n| n > 0) {
        return Ok(());
    }
    let parent = target.parent().unwrap_or(Path::new(""));
    if size.is_none() && !parent.is_dir() {
        return Err(format!("看板履歴のフォルダが見つかりません: {}", parent.display()));
    }
    let had = history.create(size.is_none(), HISTORY, &[&create_sql(HISTORY, &HISTORY_COLUMNS), &format!("CREATE INDEX IF NOT EXISTS [{HISTORY_INDEX}] ON [{HISTORY}] ([ID])")])
        .map_err(|e| format!("看板履歴のファイルを用意できませんでした: {}({e})", history.path))?;
    match (had, size) {
        (true, _) => {}
        (_, None) => log::info(NAME, &format!("看板履歴のファイルを作りました: {}", history.path)),
        _ => log::info(NAME, &format!("看板履歴のファイルが 0 バイトだったので、表を用意しました: {}", history.path)),
    }
    Ok(())
}

/// 前の置き場所(看板マスタ・前の看板履歴)の行のうち、まだ無い行だけを写す
pub fn copy_history(from: &SharedDb, history: &SharedDb) -> Res<usize> {
    let have = from.column_names(HISTORY).unwrap_or_default();
    if !have.iter().any(|c| c == "ID") {
        return Ok(0);
    }
    let source = from.local_copy().map_err(|e| e.to_string())?;
    let columns: Vec<&str> = HISTORY_COLUMNS.iter().map(|(c, _)| *c).filter(|c| have.iter().any(|h| h == c)).collect();
    let names: Vec<String> = columns.iter().map(|c| format!("[{c}]")).collect();
    let picks: Vec<String> = columns.iter().map(|c| format!("COALESCE(s.[{c}], '')")).collect();
    let sql = format!("INSERT INTO [{HISTORY}] ({}) SELECT {} FROM src.[{HISTORY}] s WHERE COALESCE(s.[ID], '') <> '' AND NOT EXISTS (SELECT 1 FROM [{HISTORY}] h WHERE h.[ID] = s.[ID])",
                      names.join(", "), picks.join(", "));
    let copied = history.with_attached(&source, &sql).map_err(|e| format!("看板履歴を写せませんでした({} → {}): {e}", from.path, history.path))?;
    if copied > 0 {
        history.forget();
        log::info(NAME, &format!("看板履歴を {copied} 件写しました: {} → {}", from.path, history.path));
    }
    Ok(copied)
}

/// まだ無い ID の行だけを足す文。同じ物を2回送っても、2行にならない
fn insert_new(table: &str, columns: &[(&str, &str)], row: &Row) -> Statement {
    let names: Vec<String> = columns.iter().map(|(c, _)| format!("[{c}]")).collect();
    let mut params: Vec<Value> = columns.iter().map(|(_, k)| row.get(k).clone()).collect();
    params.push(row.get("uid").clone());
    (format!("INSERT INTO [{table}] ({}) SELECT {} WHERE NOT EXISTS (SELECT 1 FROM [{table}] WHERE [ID] = ?)", names.join(", "), vec!["?"; columns.len()].join(", ")), params)
}
fn send_rows(store: &Store, db: &SharedDb, table: &str, columns: &[(&str, &str)], local: &str, rows: &[Row]) -> Res<()> {
    let statements: Vec<Statement> = rows.iter().map(|r| insert_new(table, columns, r)).collect();
    let outcomes = db.execute(&statements).map_err(|e| e.to_string())?;
    let sent: Vec<i64> = rows.iter().zip(&outcomes).filter(|(_, o)| o.ok).filter_map(|(r, _)| if let Value::Int(i) = r.get("id") { Some(*i) } else { None }).collect();
    Ok(store.mark_sent(local, &sent)?)
}

pub fn export_comments(store: &Store, shared: &SharedDb) -> Res<()> {
    store.adopt_source(&shared.path)?;
    let rows = store.unsent_comments()?;
    if rows.is_empty() || !shared.exists() {
        return Ok(());
    }
    send_rows(store, shared, COMMENTS, &COMMENT_COLUMNS, "kanban_comment", &rows)
}
pub fn export_events(store: &Store, history: &SharedDb) -> Res<()> {
    let rows = store.unsent_events()?;
    if rows.is_empty() || !history.exists() {
        return Ok(());
    }
    if history.column_names(HISTORY).map_err(|e| e.to_string())?.is_empty() {
        ensure_history(history)?;
    }
    send_rows(store, history, HISTORY, &HISTORY_COLUMNS, "kanban_event", &rows)
}
