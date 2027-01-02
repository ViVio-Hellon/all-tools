//! 案内表示の置き場所(共有の表・押した記録・この端末のライン)。元: `portal/guide_store.py`

use std::collections::{BTreeSet, HashMap};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{Local, NaiveDateTime};
use rusqlite::{params, Connection};
use serde_json::{json, Map, Value as J};

use super::catalog::Catalog;
use super::guide_rules::{self as rule, Key, Notice, Since, Slot, Spans, TABLE};
use super::settings::Settings;
use super::shared::{self, Cells, Fault, Places, Source, SourceError};
use super::stop;
use crate::access_bridge::{csv_rows, dict_rows};
use crate::kanban::stats::csv_text;
use crate::log;
use crate::pyjson::{py_str, text_or_empty, truthy};
use crate::pyjson_read::{decode, loads, without_bom};
use crate::pynum::{is_space, py_int, strip};
use crate::pyos;
use crate::pytime::iso_datetime;
use crate::remote_stop::{Clock, Desk};
use crate::sqlite_toolkit::error_text;

const NAME: &str = "portal.guide_store";
pub const KEY_LINE: &str = "guide_line";
const TRANSMISSION: [&str; 2] = ["伝送用ファイル.sqlite3", "伝送用ファイル.db"];
const SHIFT_TABLE: &str = "時間用";
const STAFF_TABLE: &str = "班員名簿";
const RECORD_DIR: &str = "案内の確認";
const CSV_FIELDS: [&str; 8] = ["報告日", "直", "ライン", "案内", "押した人", "押した時刻", "PC", "押した直"];
const CACHE_SEC: f64 = 30.0;
const BACK_DAYS: i64 = 8;

/// 少しのあいだ覚えておく、共有から読んだもの
#[derive(Clone)]
enum Kept {
    Notices(Vec<Notice>, String),
    Names(Vec<String>, String),
    Line(String),
    Times(Spans, String),
    Roster(J),
}

/// この端末のライン
#[derive(Debug, Clone)]
pub struct Choice {
    pub line: String,
    origin: &'static str,
    why: String,
}

/// いま出す案内
pub struct Due {
    pub notice: Option<Notice>,
    pub report_date: String,
    /// 押した記録の「ライン」(ラインが決まらない PC は PC 名)
    pub line: String,
    pub shift: String,
    carried: bool,
    pub now_shift: String,
    problem: String,
}

impl Due {
    fn none(line: String, now_shift: &str, problem: String) -> Self {
        Self { notice: None, report_date: String::new(), line, shift: String::new(), carried: false, now_shift: now_shift.into(), problem }
    }

    pub fn to_json(&self) -> J {
        let carried = if self.carried { format!("{} {} に確認されていません。代わりに確認してください", self.report_date, self.shift) } else { String::new() };
        json!({"notice": self.notice.as_ref().map(Notice::to_json), "report_date": self.report_date, "line": self.line, "shift": self.shift,
               "carried": self.carried, "now_shift": self.now_shift, "problem": self.problem, "carried_text": carried})
    }
}

/// 押した記録の1件
#[derive(Default)]
struct Ack {
    line: String,
    worker: String,
    acked_at: String,
    acked_shift: String,
}

pub struct Guide {
    places: Arc<Places>,
    settings: Arc<Settings>,
    catalog: Arc<Catalog>,
    remote: Arc<Desk>,
    clock: Clock,
    data: PathBuf,
    kept: Mutex<HashMap<String, (f64, Kept)>>,
}

fn edit(name: &str) -> bool {
    rule::COLUMNS.iter().any(|(n, _)| *n == name)
}

/// 中身が同じ行か、を比べる形
fn norm(row: &Cells) -> Vec<String> {
    rule::COLUMNS.iter().map(|(n, _)| plain(row.get(*n))).collect()
}

fn plain(v: Option<&J>) -> String {
    v.filter(|v| !v.is_null()).map_or_else(String::new, |v| strip(&py_str(v)).into())
}

/// 画面から来た値を、表に書く形に
fn clean(values: &Cells) -> Cells {
    rule::COLUMNS.iter().filter_map(|(name, kind)| values.get(*name).map(|v| (name, kind, plain(Some(v))))).map(|(name, kind, text)| {
        let digits = text.strip_prefix('-').unwrap_or(&text);
        let whole = !digits.is_empty() && !digits.contains(|c: char| is_space(c) || "+-_".contains(c));
        (name.to_string(), if *kind != "INTEGER" { json!(text) } else { json!(py_int(&text).filter(|_| whole)) })
    }).collect()
}

fn same(row: &Cells, was: &Cells) -> bool {
    was.iter().filter(|(k, _)| edit(k)).all(|(k, v)| plain(row.get(k)) == plain(Some(v)))
}

fn add_row(conn: &Connection, row: &Cells) -> Result<(), Fault> {
    let row: Cells = rule::COLUMNS.iter().filter_map(|(n, _)| row.get(*n).map(|v| (n.to_string(), v.clone()))).collect();
    shared::put(conn, TABLE, &row).map(drop)
}

/// 表ぜんぶ。無い・読めないなら `None`
fn table(path: &Path, name: &str) -> Option<Vec<Cells>> {
    let conn = shared::connect(path, true).ok()?;
    shared::tables(&conn).ok()?.iter().find(|t| *t == name)?;
    Some(shared::whole(&conn, &format!("SELECT * FROM {}", shared::quote(name))).ok()?.1.iter().map(shared::to_cells).collect())
}

/// Python の `datetime.isoformat(timespec="seconds")`
fn iso(at: NaiveDateTime) -> String {
    at.format("%Y-%m-%dT%H:%M:%S").to_string()
}

impl Guide {
    pub fn new(places: Arc<Places>, catalog: Arc<Catalog>, remote: Arc<Desk>, clock: Clock, data: PathBuf) -> Self {
        Self { settings: places.settings.clone(), places, catalog, remote, clock, data, kept: Mutex::default() }
    }

    pub fn reset(&self) {
        self.kept.lock().unwrap().clear();
    }

    fn cached(&self, key: &str, make: impl FnOnce() -> Kept) -> Kept {
        let now = (self.clock.awake)();
        if let Some((_, v)) = self.kept.lock().unwrap().get(key).filter(|(at, _)| now - at < CACHE_SEC) {
            return v.clone();
        }
        let v = make();
        self.kept.lock().unwrap().insert(key.into(), (now, v.clone()));
        v
    }

    pub fn now(&self) -> NaiveDateTime {
        local_time((self.clock.wall)())
    }

    // --- 共有の表 ---

    /// 表が無ければ作り、列が足りなければ足す
    pub fn ensure_table(&self, path: &Path) {
        let have = shared::connect(path, true).and_then(|conn| {
            let look = || -> Result<Option<Vec<String>>, String> {
                if shared::tables(&conn)?.iter().any(|t| t == TABLE) { shared::table_columns(&conn, TABLE).map(Some) } else { Ok(None) }
            };
            look().or_else(|why| shared::no("read_failed", why))
        });
        let missing = |have: &[String]| rule::COLUMNS.into_iter().filter(|(n, _)| !have.iter().any(|h| h == n)).collect::<Vec<_>>();
        match have {
            Err(e) => return log::warn(NAME, &format!("案内表示の表があるか確かめられませんでした: {}", e.text)),
            Ok(Some(have)) if missing(&have).is_empty() => return,
            Ok(_) => {}
        }
        let made = shared::write(path, |conn| {
            if !shared::tables(conn)?.iter().any(|t| t == TABLE) {
                let cols: Vec<String> = rule::COLUMNS.iter().map(|(n, t)| format!("{} {t}", shared::quote(n))).collect();
                conn.execute_batch(&format!("CREATE TABLE {} ({})", shared::quote(TABLE), cols.join(", ")))?;
                let rows = Some(self.old_rows()).filter(|r| !r.is_empty()).unwrap_or_else(|| vec![rule::first_row()]);
                rows.iter().try_for_each(|r| add_row(conn, r))?;
                log::info(NAME, &format!("共有の DB に「{TABLE}」の表を作り、{}行入れました: {}", rows.len(), path.display()));
                return Ok(());
            }
            let missing = missing(&shared::table_columns(conn, TABLE)?);
            for (name, kind) in &missing {
                conn.execute_batch(&format!("ALTER TABLE {} ADD COLUMN {} {kind}", shared::quote(TABLE), shared::quote(name)))?;
            }
            if !missing.is_empty() {
                log::info(NAME, &format!("「{TABLE}」に列を足しました: {}", missing.iter().map(|m| m.0).collect::<Vec<_>>().join(", ")));
            }
            Ok(())
        });
        match made {
            Ok(()) => self.reset(),
            Err(e) => log::warn(NAME, &format!("案内表示の表を作れませんでした: {}", e.text)),
        }
    }

    /// 前の版の表(共有の DB と同じフォルダの伝送用ファイル)
    pub fn old_table(&self) -> Option<PathBuf> {
        let here = self.places.path().ok()?;
        TRANSMISSION.iter().map(|n| here.with_file_name(n)).filter(|p| *p != here && p.is_file())
            .find(|p| shared::connect(p, true).ok().and_then(|c| shared::tables(&c).ok()).is_some_and(|all| all.iter().any(|t| t == TABLE)))
    }

    fn old_rows(&self) -> Vec<Cells> {
        let Some(conn) = self.old_table().and_then(|p| shared::connect(&p, true).ok()) else { return vec![] };
        let all = shared::whole(&conn, &format!("SELECT * FROM {} ORDER BY rowid", shared::quote(TABLE)));
        all.map_or_else(|_| vec![], |(_, rows)| rows.iter().map(|r| shared::to_cells(r).into_iter().filter(|(k, _)| edit(k)).collect()).collect())
    }

    /// 前の版の表から写す。`untouched` なら、作ったときの1行のままのときだけ
    pub fn import_old(&self, path: &Path, untouched: bool) -> Source<usize> {
        let fresh = |rows: &[Cells]| rows.len() == 1 && norm(&rows[0]) == norm(&rule::first_row());
        if untouched && !self.read_rows(path).is_ok_and(|rows| fresh(&rows)) {
            return Ok(0);
        }
        let old = self.old_rows();
        if old.is_empty() {
            return Ok(0);
        }
        let copied = shared::write(path, |conn| {
            let mut have: Vec<Cells> = shared::whole(conn, &format!("SELECT * FROM {}", shared::quote(TABLE)))?.1.iter().map(shared::to_cells).collect();
            if untouched {
                if !fresh(&have) {
                    return Ok(0); // 読んだあとにだれかが直した
                }
                conn.execute(&format!("DELETE FROM {}", shared::quote(TABLE)), [])?;
                have.clear();
            }
            let mut seen: BTreeSet<Vec<String>> = have.iter().map(norm).collect();
            let mut copied = 0;
            for row in &old {
                if seen.insert(norm(row)) {
                    add_row(conn, row)?;
                    copied += 1;
                }
            }
            Ok(copied)
        })?;
        self.reset();
        if copied > 0 {
            log::info(NAME, &format!("前の版の表(伝送用ファイル)から「{TABLE}」へ {copied}行写しました"));
        }
        Ok(copied)
    }

    pub fn read_rows(&self, path: &Path) -> Source<Vec<Cells>> {
        let conn = shared::connect(path, true)?;
        let read = || -> Result<Vec<Cells>, String> {
            if !shared::tables(&conn)?.iter().any(|t| t == TABLE) {
                return Ok(vec![]);
            }
            let sql = format!("SELECT rowid AS {}, * FROM {} ORDER BY rowid", shared::quote(shared::ROW_KEY), shared::quote(TABLE));
            Ok(shared::whole(&conn, &sql)?.1.iter().map(shared::to_cells).collect())
        };
        read().or_else(|why| shared::no("read_failed", format!("案内表示を読めません: {why}")))
    }

    pub fn notices(&self) -> (Vec<Notice>, String) {
        let read = || -> Source<Vec<Notice>> {
            let path = self.places.path()?;
            self.ensure_table(&path);
            if let Err(e) = self.import_old(&path, true) {
                log::warn(NAME, &format!("前の版の表を写せませんでした: {}", e.text));
            }
            Ok(rule::parse(&self.read_rows(&path)?, &self.known_pcs()))
        };
        match self.cached("notices", || read().map_or_else(|e| Kept::Notices(vec![], e.text), |n| Kept::Notices(n, String::new()))) {
            Kept::Notices(found, problem) => (found, problem),
            _ => Default::default(),
        }
    }

    /// 画面で入れた値の間違い(無ければ空)
    pub fn check_values(&self, values: &Cells) -> String {
        if strip(&values.get("表示文").map_or_else(String::new, text_or_empty)).is_empty() {
            return "「表示文」を入れてください(大きく出す文)。".into();
        }
        let pcs = self.known_pcs();
        let problem = rule::problem_of(values, &pcs);
        if !problem.is_empty() {
            return problem;
        }
        let mut row = values.clone();
        row.insert("有効".into(), json!(1));
        rule::parse(&[row], &pcs).first().map_or_else(String::new, |n| rule::time_outside(n, &self.shift_times("").0))
    }

    fn done<T>(&self, out: Source<T>) -> Source<()> {
        out.map(|_| self.reset())
    }

    pub fn insert(&self, path: &Path, values: &Cells) -> Source<()> {
        self.ensure_table(path);
        self.done(shared::write(path, |conn| shared::put(conn, TABLE, &clean(values))))
    }

    pub fn update(&self, path: &Path, key: i64, values: &Cells, was: &Cells) -> Source<()> {
        self.done(shared::touch(path, TABLE, key, Some(clean(values)), |row| same(row, was)))
    }

    pub fn delete(&self, path: &Path, key: i64, was: &Cells) -> Source<()> {
        self.done(shared::touch(path, TABLE, key, None, |row| same(row, was)))
    }

    // --- アクセス権限の表・この端末のライン ---

    /// アクセス権限の表(共有の DB に無ければ、同じフォルダの伝送用ファイル)
    fn access(&self) -> Result<(Vec<String>, Vec<Cells>), String> {
        let first = self.places.path().map_err(|e| format!("共有の DB を読めません: {}", e.text))?;
        let others = TRANSMISSION.iter().map(|n| first.with_file_name(n)).filter(|p| *p != first && p.is_file());
        let mut unread = vec![];
        for path in std::iter::once(first.clone()).chain(others) {
            match shared::connect(&path, true).map_err(|e| e.text).and_then(|conn| stop::access_table(&conn)) {
                Ok(Some(found)) => return Ok(found),
                Ok(None) => {}
                Err(why) => unread.push(format!("{}: {why}", pyos::file_name(&path))),
            }
        }
        Err(if unread.is_empty() {
            format!("共有の DB(と同じフォルダの伝送用ファイル)に「{}」の表がありません", stop::ACCESS_TABLE)
        } else {
            format!("アクセス権限の表を読めません({})", unread.join(" / "))
        })
    }

    fn access_pcs(&self) -> Vec<String> {
        let Ok((columns, rows)) = self.access() else { return vec![] };
        let at = stop::Columns::of(&columns);
        let Some(pc) = at.pc else { return vec![] };
        let mut out: Vec<String> = vec![];
        for row in rows.iter().filter(|r| at.valid(r)) {
            let name = rule::text(row.get(pc));
            if !name.is_empty() && !out.contains(&name) {
                out.push(name);
            }
        }
        out
    }

    pub fn known_pcs(&self) -> Vec<String> {
        match self.cached("access_pcs", || Kept::Names(self.access_pcs(), String::new())) {
            Kept::Names(names, _) => names,
            _ => vec![],
        }
    }

    /// この端末の行の「権限」に書いてあるライン
    fn access_lines(&self) -> (Vec<String>, String) {
        let (pc, login) = self.remote.identity();
        let (columns, rows) = match self.access() {
            Ok(found) => found,
            Err(why) => return (vec![], why),
        };
        let at = stop::Columns::of(&columns);
        let Some(rights) = at.rights.filter(|_| at.login.is_some() || at.pc.is_some()) else {
            return (vec![], "アクセス権限の表に ログインID・PC名・権限 の列がありません".into());
        };
        let mut found: Vec<String> = vec![];
        for row in rows.iter().filter(|r| at.mine(r, &pc, &login)) {
            let text = row.get(rights).map_or_else(String::new, text_or_empty);
            for word in text.split(|c: char| is_space(c) || ",、，;；|｜/／・".contains(c)) {
                let line = line_of(word);
                if !line.is_empty() && !found.contains(&line) {
                    found.push(line);
                }
            }
        }
        (found, String::new())
    }

    fn nippou_file(&self, name: &str) -> Option<Map<String, J>> {
        let path = self.catalog.by_id("nippou")?.local_root(&self.places.env).join("runtime").join(name);
        loads(without_bom(decode(&std::fs::read(path).ok()?).ok()?)).ok()?.as_object().cloned()
    }

    /// 日報の設定のライン
    fn nippou_line(&self) -> String {
        let Some(data) = self.nippou_file("user_config.json") else { return String::new() };
        let text = |key: &str| rule::norm(&data.get(key).map_or_else(String::new, text_or_empty));
        let (mut line, number) = (text("terminal_line"), text("terminal_maru_sub"));
        if line == "中板" && !number.is_empty() && number.chars().all(char::is_numeric) {
            line += &number;
        }
        if rule::is_line_name(&line) { line } else { String::new() }
    }

    pub fn terminal_line(&self) -> Choice {
        let chosen = rule::norm(&self.settings.load().get(KEY_LINE).map_or_else(String::new, text_or_empty));
        let is = |line: String, origin| Choice { line, origin, why: String::new() };
        if !chosen.is_empty() {
            return is(chosen, "大設定");
        }
        let (lines, problem) = match self.cached("access_lines", || { let (l, p) = self.access_lines(); Kept::Names(l, p) }) {
            Kept::Names(lines, problem) => (lines, problem),
            _ => Default::default(),
        };
        // 日報のラインを先に。2つ以上なら決めない
        let (nippou, other): (Vec<String>, Vec<String>) = lines.into_iter().partition(|l| rule::of_nippou(l));
        let group = if nippou.is_empty() { other } else { nippou };
        if let [line] = &group[..] {
            return is(line.clone(), "アクセス権限");
        }
        if let Kept::Line(line) = self.cached("nippou_line", || Kept::Line(self.nippou_line())) {
            if !line.is_empty() {
                return is(line, "日報の設定");
            }
        }
        let why = if !group.is_empty() {
            format!("アクセス権限のこの端末の行にラインが2つ以上あります({})。大設定でこの端末のラインを決めてください", group.join("・"))
        } else {
            let head = if problem.is_empty() { problem } else { problem + "。" };
            format!("{head}この端末のラインが決まっていません(アクセス権限のこの端末の行にライン名が無い)。\
                     大設定でこの端末のラインを決めると、そのラインの案内が出ます")
        };
        Choice { line: String::new(), origin: "", why }
    }

    pub fn choice_json(&self, choice: &Choice) -> J {
        json!({"line": choice.line, "origin": choice.origin, "why": choice.why, "setting": self.settings.load().get(KEY_LINE).map_or_else(String::new, text_or_empty)})
    }

    /// 直の時間と、どこから読んだか
    pub fn shift_times(&self, line: &str) -> (Spans, String) {
        let read = || {
            let Ok(here) = self.places.path() else { return (rule::usual_times(), "既定(共有の DB の置き場所が読めない)".to_string()) };
            TRANSMISSION.iter().map(|n| here.with_file_name(n)).filter(|p| p.is_file())
                .find_map(|p| table(&p, SHIFT_TABLE).map(|rows| (rule::shift_times(&rows, line), p.display().to_string())))
                .unwrap_or_else(|| (rule::usual_times(), "既定(伝送用ファイルの時間用が見つからない)".into()))
        };
        match self.cached(&format!("times:{line}"), || { let (t, w) = read(); Kept::Times(t, w) }) {
            Kept::Times(times, place) => (times, place),
            _ => (rule::usual_times(), String::new()),
        }
    }

    /// 班ごとの名前
    pub fn roster(&self) -> J {
        let read = || {
            let mut teams: Vec<(String, Vec<String>)> = vec![];
            for row in self.places.path().ok().and_then(|p| table(&p, STAFF_TABLE)).unwrap_or_default() {
                let text = |key: &str| strip(&row.get(key).map_or_else(String::new, text_or_empty)).to_string();
                let (name, team) = (text("名前"), text("班"));
                if name.is_empty() {
                    continue;
                }
                match teams.iter_mut().find(|t| t.0 == team) {
                    Some(t) => t.1.push(name),
                    None => teams.push((team, vec![name])),
                }
            }
            teams.iter().map(|(team, names)| json!({"team": team, "names": names})).collect()
        };
        match self.cached("roster", || Kept::Roster(read())) {
            Kept::Roster(v) => v,
            _ => json!([]),
        }
    }

    // --- 押した記録 ---

    fn local(&self) -> Result<Connection, String> {
        pyos::make_dirs(&self.data)?;
        let open = || -> rusqlite::Result<Connection> {
            let conn = Connection::open(self.data.join("guide_notice.sqlite3"))?;
            conn.execute_batch("CREATE TABLE IF NOT EXISTS ack ( notice_id TEXT NOT NULL, report_date TEXT NOT NULL, line TEXT NOT NULL,\
                                \x20shift TEXT NOT NULL, worker TEXT, acked_at TEXT, pc TEXT, acked_shift TEXT,\
                                \x20shared INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (notice_id, report_date, line, shift));\
                                CREATE TABLE IF NOT EXISTS seen (notice_id TEXT PRIMARY KEY, first_seen TEXT NOT NULL)")?;
            Ok(conn)
        };
        open().map_err(|e| error_text(&e))
    }

    pub fn record_folder(&self) -> Option<PathBuf> {
        self.places.path().ok().map(|p| p.with_file_name(RECORD_DIR))
    }

    fn csv_path(&self, line: &str, month: &str) -> Option<PathBuf> {
        let safe: String = line.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
        Some(self.record_folder()?.join(if safe.is_empty() { "_" } else { &safe }).join(format!("案内の確認_{month}.csv")))
    }

    /// その案内を初めて見た時(それより前の直の分は、押していないと言わない)
    fn first_seen(&self, found: &[Notice], now: NaiveDateTime) -> Result<Since, String> {
        let mut conn = self.local()?;
        let mut run = || -> rusqlite::Result<Since> {
            let tx = conn.transaction()?;
            for n in found {
                tx.execute("INSERT OR IGNORE INTO seen (notice_id, first_seen) VALUES (?, ?)", [&n.id, &iso(now)])?;
            }
            tx.commit()?;
            let mut all = conn.prepare("SELECT notice_id, first_seen FROM seen")?;
            let rows = all.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().filter_map(|(id, at)| Some((id, iso_datetime(&at)?))).collect())
        };
        run().map_err(|e| error_text(&e))
    }

    /// 共有の記録。共有のフォルダに届かなければ `None`
    fn shared_acks(&self, line: &str, months: &BTreeSet<String>) -> Option<Vec<(Key, Ack)>> {
        self.record_folder()?.parent().filter(|p| p.is_dir())?;
        let mut out = vec![];
        for path in months.iter().filter_map(|m| self.csv_path(line, m)) {
            let Some(text) = std::fs::read(path).ok().and_then(|b| decode(&b).ok().map(str::to_string)) else { continue };
            for row in dict_rows(without_bom(&text)) {
                let get = |name: &str| row.iter().find(|(k, _)| k == name).map_or_else(String::new, |(_, v)| v.clone());
                out.push(((get("案内"), get("報告日"), get("直")),
                          Ack { line: get("ライン"), worker: get("押した人"), acked_at: get("押した時刻").replace(' ', "T"), acked_shift: get("押した直") }));
            }
        }
        Some(out)
    }

    fn acks(&self, line: &str, months: &BTreeSet<String>) -> Result<HashMap<Key, Ack>, String> {
        let shared = self.shared_acks(line, months);
        let sql = format!("SELECT notice_id, report_date, shift, line, worker, acked_at, acked_shift FROM ack WHERE line=?{}", if shared.is_some() { " AND NOT shared" } else { "" });
        let conn = self.local()?;
        let read = || -> rusqlite::Result<Vec<(Key, Ack)>> {
            let mut all = conn.prepare(&sql)?;
            let text = |r: &rusqlite::Row, i| r.get::<_, Option<String>>(i).map(Option::unwrap_or_default);
            let rows = all.query_map([line], |r| Ok(((text(r, 0)?, text(r, 1)?, text(r, 2)?), Ack { line: text(r, 3)?, worker: text(r, 4)?, acked_at: text(r, 5)?, acked_shift: text(r, 6)? })))?;
            rows.collect()
        };
        let mine = read().map_err(|e| error_text(&e))?;
        let mut found = HashMap::new();
        for (key, ack) in shared.unwrap_or_default().into_iter().chain(mine) {
            if ack.line.is_empty() || ack.line == line {
                found.entry(key).or_insert(ack);
            }
        }
        Ok(found)
    }

    /// 共有の CSV にまだ書いていない分を書く。届かなければ `false`(次の見張りでまた)
    fn share_pending(&self) -> Result<bool, String> {
        let conn = self.local()?;
        let read = || -> rusqlite::Result<Vec<[String; 8]>> {
            let mut all = conn.prepare("SELECT notice_id, report_date, line, shift, worker, acked_at, pc, acked_shift FROM ack WHERE shared=0 ORDER BY acked_at")?;
            let rows = all.query_map([], |r| {
                let mut out: [String; 8] = Default::default();
                for (i, v) in out.iter_mut().enumerate() {
                    *v = r.get::<_, Option<String>>(i)?.unwrap_or_default();
                }
                Ok(out)
            })?;
            rows.collect()
        };
        for [id, date, line, shift, worker, at, pc, pressed] in read().map_err(|e| error_text(&e))? {
            let month = Some(crate::pystr::head(&at, 7)).filter(|m| !m.is_empty()).unwrap_or("不明");
            let Some(path) = self.csv_path(&line, month) else { return Ok(false) };
            let value = |name: &str| match name {
                "報告日" => date.clone(),
                "直" => shift.clone(),
                "ライン" => line.clone(),
                "案内" => id.clone(),
                "押した人" => worker.clone(),
                "押した時刻" => at.replace('T', " "),
                "PC" => pc.clone(),
                "押した直" => if pressed.is_empty() { shift.clone() } else { pressed.clone() },
                _ => String::new(),
            };
            let add = || -> Result<(), String> {
                pyos::make_dirs(path.parent().unwrap_or(&path))?;
                let why = |e: std::io::Error| pyos::open_text(&e, &path);
                let usual: Vec<String> = CSV_FIELDS.iter().map(|f| f.to_string()).collect();
                let (mut text, mut fields) = (String::new(), usual.clone());
                if path.exists() {
                    let now = std::fs::read(&path).map_err(why)?;
                    fields = csv_rows(without_bom(decode(&now)?)).into_iter().next().filter(|f| !f.is_empty()).unwrap_or(usual);
                } else {
                    text = format!("\u{feff}{}", csv_text(&[usual]));
                }
                text += &csv_text(&[fields.iter().map(|f| value(f)).collect::<Vec<_>>()]);
                let mut file = std::fs::File::options().append(true).create(true).open(&path).map_err(why)?;
                file.write_all(text.as_bytes()).map_err(why)
            };
            if let Err(why) = add() {
                log::warn(NAME, &format!("案内の記録を共有の CSV に書けませんでした(次の見張りでまた): {why}"));
                return Ok(false);
            }
            conn.execute("UPDATE ack SET shared=1 WHERE notice_id=? AND report_date=? AND line=? AND shift=?", [&id, &date, &line, &shift]).map_err(|e| error_text(&e))?;
        }
        Ok(true)
    }

    /// 押した。(共有にも書けたか, 画面に出す文)
    pub fn record(&self, due: &Due, worker: &str) -> Result<(bool, String), String> {
        let (pc, _) = self.remote.identity();
        let id = due.notice.as_ref().map_or("", |n| &n.id);
        let pressed = if due.now_shift.is_empty() { &due.shift } else { &due.now_shift };
        self.local()?.execute("INSERT OR REPLACE INTO ack (notice_id, report_date, line, shift, worker, acked_at, pc, acked_shift, shared) VALUES (?,?,?,?,?,?,?,?,0)",
                              params![id, due.report_date, due.line, due.shift, worker, iso(self.now()), pc, pressed]).map_err(|e| error_text(&e))?;
        log::info(NAME, &format!("案内を押しました {id} {} {} {}(押した直 {pressed}): {worker}", due.report_date, due.line, due.shift));
        Ok(if self.share_pending()? { (true, format!("記録しました({worker})")) } else { (false, format!("記録しました({worker})。共有の記録には次の見張りで書きます")) })
    }

    // --- 出すもの ---

    /// 直すところが残ったままの日報(日報が置いていく知らせ)
    fn overdue(&self) -> Option<Notice> {
        let data = self.nippou_file("overdue_errors.json")?;
        let items: Vec<&Map<String, J>> = data.get("items")?.as_array()?.iter().filter_map(J::as_object).filter(|i| i.get("key_text").is_some_and(truthy)).collect();
        if items.is_empty() {
            return None;
        }
        let key = |i: &Map<String, J>| i.get("key_text").map_or_else(String::new, py_str);
        let lines: Vec<String> = items.iter().map(|i| {
            let who = i.get("workers").and_then(J::as_array).into_iter().flatten().map(py_str).collect::<Vec<_>>().join("・");
            format!("{}(担当: {})── {}日たっています", key(i), if who.is_empty() { "(作業者の記入なし)" } else { &who }, i.get("days").map_or_else(String::new, py_str))
        }).collect();
        let text = format!("直すところが残ったままの日報があります。\n{}\n担当の方は日報を直して共有へ送ってください(直せないときは管理者に伝えてください)。", lines.join("\n"));
        Some(Notice { carry: false, color: rule::WARNING.into(), ..Notice::plain(&format!("日報の放置:{}", items.iter().map(|i| key(i)).collect::<Vec<_>>().join("|")), &text) })
    }

    pub fn due(&self) -> Result<Due, String> {
        let now = self.now();
        let line = self.terminal_line().line;
        let (pc, _) = self.remote.identity();
        let key = if line.is_empty() { pc.clone() } else { line.clone() };
        if key.is_empty() {
            return Ok(Due::none(key, "", String::new()));
        }
        if let Err(why) = self.share_pending() {
            log::error(NAME, &format!("案内の記録を共有へ書き直せませんでした: {why}"));
        }
        let (found, problem) = self.notices();
        let (times, _) = self.shift_times(&line);
        let slots = rule::slots(&times, now, BACK_DAYS, 1);
        let acks = self.acks(&key, &rule::months(&slots, now))?;
        let done = |k: &Key| acks.contains_key(k);
        let hits = rule::due_all(&found, &line, now, &slots, &done, &self.first_seen(&found, now)?, &pc);
        let current = rule::now_shift(&times, now, &line);
        let made = |notice: Notice, slot: &Slot, carried, problem| Due { notice: Some(notice), report_date: slot.report_date.clone(), line: key.clone(), shift: slot.shift.into(),
                                                                        carried, now_shift: current.into(), problem };
        if let Some(hit) = hits.into_iter().next() {
            return Ok(made(hit.notice, &hit.slot, hit.carried, problem));
        }
        if let Some(notice) = self.overdue().filter(|_| !current.is_empty()) {
            let slot = rule::slots(&times, now, 1, 0).into_iter().find(|s| s.shift == current && s.holds(now));
            if let Some(slot) = slot.filter(|s| !done(&s.key(&notice.id))) {
                return Ok(made(notice, &slot, false, String::new()));
            }
        }
        Ok(Due::none(key, current, problem))
    }

    /// 出るはずだった案内と、押したか
    pub fn checks(&self, line: &str, days: i64) -> Result<Vec<J>, String> {
        let now = self.now();
        let (pc, _) = self.remote.identity();
        let key = if line.is_empty() { &pc } else { line };
        if key.is_empty() {
            return Ok(vec![]);
        }
        let (found, _) = self.notices();
        let slots = rule::slots(&self.shift_times(line).0, now, days, 0);
        let done = self.acks(key, &rule::months(&slots, now))?;
        Ok(rule::windows(&found, line, now, &slots, &self.first_seen(&found, now)?, &pc).into_iter().map(|(n, slot)| {
            let got = done.get(&slot.key(&n.id));
            let none = Ack::default();
            let one = got.unwrap_or(&none);
            let pressed = if one.acked_shift.is_empty() && got.is_some() { slot.shift } else { &one.acked_shift };
            json!({"notice": n.id, "text": n.text, "report_date": slot.report_date, "shift": slot.shift, "line": key, "acked": got.is_some(), "worker": one.worker,
                   "acked_at": crate::pystr::head(&one.acked_at.replace('T', " "), 16), "acked_shift": pressed, "now": slot.holds(now)})
        }).collect())
    }

    // --- 大設定の「案内表示」 ---

    pub fn view(&self) -> J {
        let read = || -> Source<Vec<Cells>> {
            let path = self.places.path()?;
            self.ensure_table(&path);
            self.import_old(&path, true)?;
            self.read_rows(&path)
        };
        let (rows, error) = read().map_or_else(|e: SourceError| (vec![], e.text), |rows| (rows, String::new()));
        let found = rule::parse(&rows, &self.known_pcs());
        let mut problems: Vec<String> = found.iter().filter(|n| !n.problems.is_empty()).map(|n| format!("{}: {}", n.id, n.problems.join(" / "))).collect();
        let line = self.terminal_line();
        let (times, times_from) = self.shift_times(&line.line);
        let mut seen: Vec<(&str, usize)> = vec![];
        for n in &found {
            let text = rule::time_outside(n, &times);
            if !text.is_empty() {
                let mut lines = n.lines.clone();
                lines.sort();
                problems.push(format!("{}({}): {text}", n.id, if lines.is_empty() { "全ライン".into() } else { lines.join("・") }));
            }
            match seen.iter_mut().find(|s| s.0 == n.id) {
                Some(s) => s.1 += 1,
                None => seen.push((&n.id, 1)),
            }
        }
        problems.extend(seen.iter().filter(|s| s.1 > 1).map(|(id, count)| {
            format!("{id}: 同じ ID の行が {count}行あります。押した記録は ID で分けるので、同じ PC に当たる行どうしは片方を押すともう片方も押したことになります(行ごとに違う ID にしてください)")
        }));
        let shown = |r: &Cells| r.iter().map(|(k, v)| (k.clone(), if v.is_null() { json!("") } else { v.clone() })).collect::<Map<_, _>>();
        let columns = rule::COLUMNS.iter().map(|(n, k)| { let (hint, choices) = rule::hint(n); json!({"name": n, "kind": k, "hint": hint, "choices": choices}) });
        let place = |p: Option<PathBuf>| p.map_or_else(String::new, |p| p.display().to_string());
        json!({"rows": rows.iter().map(shown).collect::<Vec<_>>(), "columns": columns.collect::<J>(), "row_key": shared::ROW_KEY, "problems": problems, "error": error,
               "line": self.choice_json(&line), "lines": rule::LINE_NAMES,
               "times": times.iter().map(|(k, a, b)| (k.to_string(), json!(format!("{}〜{}", a.format("%H:%M"), b.format("%H:%M"))))).collect::<Map<_, _>>(),
               "times_from": times_from, "records": place(self.record_folder()), "old_table": place(self.old_table())})
    }
}

/// ライン名ならその字(違えば空)
pub fn line_of(word: &str) -> String {
    let text = rule::norm(word);
    if rule::is_line_name(&text) { text } else { String::new() }
}

/// この PC の時計の字に
pub fn local_time(at: f64) -> NaiveDateTime {
    chrono::DateTime::from_timestamp_micros((at * 1e6).round() as i64).unwrap_or_default().with_timezone(&Local).naive_local()
}
