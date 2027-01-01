//! 日報が読むマスタ(元: `access_bridge/stop_master.py` `factor_master.py` `staff_master.py`・`services/agg_exclude.py` `targets.py`・`logic/line_target.py`)
//!
//! 読めないときは「空」とみなさない。前に読めた中身か、読めなかったわけを返す

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use nippou_core::day::{names_of, Exclude};
pub use nippou_core::stops::Reason;
use nippou_core::stops::{from_master, parse_csv, pick, Category, CsvProblem, Labels, Origin, Reasons};
use serde_json::{json, Value as J};

use super::conf::Conf;
use crate::access_bridge::{failed_to_read, import_table, is_sqlite, Runner, TextRow};
use crate::connection::file_state;
use crate::event_log::split_lines;
use crate::inspection::words::cp932;
use crate::line_names::{self, DEFINITIONS, LINE_NAMES};
use crate::log;
use crate::numeric::is_numeric_str;
use crate::pynum::{py_float, strip, Value};
use crate::pyos;
use crate::pystr::nfkc;
use crate::source_db::{Copier, SourceConnection};

const STOPS: &str = "nippou.access_bridge.stop_master";
const FACTORS: &str = "nippou.access_bridge.factor_master";
const EXCLUDE: &str = "nippou.services.agg_exclude";
const FACTOR_TABLE: &str = "用途名負荷係数算出";
pub const EXCLUDE_TABLE: &str = "集計から除く";
pub const STAFF_TABLE: &str = "班員名簿";
pub const TARGET_TABLE: &str = "ライン毎目標";
/// 「集計から除く」を読み直す間隔(秒)
const CHECK_EVERY: f64 = 30.0;

fn get<'a>(row: &'a TextRow, name: &str) -> &'a str {
    row.iter().find(|(k, _)| k == name).map_or("", |(_, v)| strip(v))
}
fn read(copier: &Copier, path: &Path, table: &str) -> Result<Vec<TextRow>, crate::access_bridge::AccessError> {
    import_table(copier, &Runner::default(), path, table, "", false)
}

/// 実際に使う停止内訳と、その出どころ。並びは設備停止・不稼働・ハンドリング
#[derive(Default)]
pub struct Stops {
    pub reasons: Reasons,
    pub origins: [&'static str; 3],
    pub problems: Vec<CsvProblem>,
    /// CSV にある行の数
    pub csv_rows: [usize; 3],
    pub csv_path: String,
    pub csv_exists: bool,
    pub csv_error: String,
    pub master: Reasons,
    pub master_errors: Vec<(&'static str, String)>,
}

impl Stops {
    pub const NAMES: [&'static str; 3] = ["設備停止", "不稼働", "ハンドリング"];

    fn each(&self) -> impl Iterator<Item = &Reason> {
        self.reasons.iter().flatten().filter(|r| !r.code.is_empty())
    }
    /// 記号 → 名前と、読めなかったわけ
    pub fn labels(&self) -> (Labels, String) {
        let csv = (!self.csv_error.is_empty()).then(|| format!("停止内訳CSV({}): {}", self.csv_path, self.csv_error));
        let why: Vec<String> = csv.into_iter().chain(self.master_errors.iter().map(|(n, e)| format!("{n}: {e}"))).collect();
        (self.each().map(|r| (r.code.clone(), r.label.clone())).collect(), why.join(" / "))
    }
    /// 画面の選ぶ欄
    pub fn choices(&self) -> J {
        let text = |r: &Reason| match (r.code.as_str(), r.label.as_str()) { ("", label) => label.to_string(), (code, "") => format!("{code}(名前なし)"), (code, label) => format!("{code} {label}") };
        let groups = Self::NAMES.iter().zip(&self.reasons).map(|(name, rows)| (name, rows.iter().filter(|r| !r.code.is_empty()).map(|r| json!({"code": r.code, "label": r.label, "text": text(r)})).collect::<Vec<_>>()));
        groups.filter(|(_, rows)| !rows.is_empty()).map(|(name, rows)| json!({"category": name, "reasons": rows})).collect()
    }
    pub fn codes(&self) -> BTreeSet<String> {
        self.each().map(|r| r.code.clone()).collect()
    }
    /// 名前に「その他」が入る記号(わけを書いてもらう)
    pub fn others(&self) -> BTreeSet<String> {
        self.each().filter(|r| r.label.contains("その他")).map(|r| r.code.clone()).collect()
    }
}

/// 停止内訳 CSV を読む。無ければ `None`
fn stop_csv(path: &Path) -> Result<Option<Vec<u8>>, String> {
    if !file_state(path).map_err(|e| e.to_string())? {
        return Ok(None);
    }
    let raw = std::fs::read(path).map_err(|e| pyos::open_text(&e, path))?;
    if raw.is_empty() { Err("ファイルの中身が空(0バイト)です".into()) } else { Ok(Some(raw)) }
}

/// 班員名簿の1人
#[derive(Debug, Clone, Default)]
pub struct Member {
    pub name: String,
    pub team: String,
    pub reading: String,
    pub operator: String,
}

/// 読めない行
#[derive(Debug, Clone)]
pub struct Problem {
    pub line_no: usize,
    pub text: String,
    pub reason: String,
}

/// ライン毎の目標(1日の枚数)
#[derive(Debug, Clone, Default)]
pub struct Targets {
    pub values: Vec<(String, f64)>,
    pub problems: Vec<Problem>,
    pub source: String,
    pub origins: Vec<(String, &'static str)>,
}

impl Targets {
    fn told(source: String, reason: String) -> Self {
        Self { problems: vec![Problem { line_no: 0, text: source.clone(), reason }], source, ..Self::default() }
    }
    fn put(&mut self, name: String, value: f64, from: &'static str) {
        match self.values.iter().position(|(n, _)| *n == name) {
            Some(i) => (self.values[i].1, self.origins[i].1) = (value, from),
            None => {
                self.values.push((name.clone(), value));
                self.origins.push((name, from));
            }
        }
    }
    /// この上に、CSV の値を重ねる
    pub fn under(mut self, csv: Self) -> Self {
        if !csv.source.is_empty() {
            self.source = csv.source;
        }
        for (name, value) in csv.values {
            self.put(name, value, "CSV");
        }
        self.problems.extend(csv.problems);
        self
    }
    pub fn origin_of(&self, line: &str) -> &'static str {
        let line = goal_line(line);
        self.origins.iter().find(|(n, _)| *n == line).map_or("", |o| o.1)
    }
    /// 目標の CSV の形。`note` は頭の覚え書き
    pub fn csv(&self, note: &str) -> String {
        let first = LINE_NAMES.iter().filter_map(|n| self.values.iter().find(|v| v.0 == *n));
        let rest = self.values.iter().filter(|v| !LINE_NAMES.contains(&v.0.as_str()));
        note.lines().map(|l| format!("# {l}")).chain(first.chain(rest).map(|(n, v)| format!("{n},{}", goal_text(*v)))).collect::<Vec<_>>().join("\n") + "\n"
    }
    pub fn of(&self, line: &str) -> Option<f64> {
        let line = goal_line(line);
        self.values.iter().find(|(n, _)| *n == line).map(|(_, v)| *v).filter(|v| *v != 0.0)
    }
    /// `ライン,目標` の行を読む
    pub fn parse(text: &str, source: String, from: &'static str) -> Self {
        let (mut out, mut seen) = (Self { source, ..Self::default() }, HashMap::new());
        for (no, raw) in (1..).zip(split_lines(&text.replace("\r\n", "\n"))) {
            let line = strip(raw).trim_start_matches('\u{feff}');
            if line.is_empty() || ["#", "//", "'"].iter().any(|m| line.starts_with(m)) {
                continue;
            }
            let wide = nfkc(line);
            let parts: Vec<&str> = match [',', '\t', ';'].into_iter().find(|sep| wide.contains(*sep)) {
                Some(sep) => wide.split(sep).map(strip).filter(|p| !p.is_empty()).collect(),
                None => wide.split(crate::pynum::is_space).filter(|p| !p.is_empty()).collect(),
            };
            let mut say = |reason: String| out.problems.push(Problem { line_no: no, text: line.into(), reason });
            let [first, second, ..] = parts[..] else {
                say("「ライン,目標」の形になっていません".into());
                continue;
            };
            let name = goal_line(first);
            if name.is_empty() {
                say("ライン名が空です".into());
                continue;
            }
            let Some(value) = goal_number(second) else {
                say(format!("目標「{second}」が数字として読めません"));
                continue;
            };
            if value < 0.0 {
                say("目標がマイナスです".into());
                continue;
            }
            if let Some(before) = seen.insert(name.clone(), no) {
                say(format!("{first} は {before}行目にもあります(この行の値を使います)"));
            }
            out.put(name, value, from);
        }
        out
    }
}

/// メモ帳・Excel で保存した字(UTF-8 → Shift_JIS)
pub fn loose_text(raw: &[u8]) -> String {
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    std::str::from_utf8(body).map(String::from).ok().or_else(|| cp932(raw)).unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
}

fn loose(text: &str) -> String {
    strip(&nfkc(text)).to_uppercase().replace(['-', '_', ' ', '\u{3000}', '．', '.'], "")
}
/// 目標の表のライン名 → 正規の呼び名
fn goal_line(text: &str) -> String {
    let same = line_names::same(text);
    let now = line_names::upgrade(&same);
    if DEFINITIONS.iter().any(|d| d.official == now) {
        return now;
    }
    let loosened = loose(&same);
    DEFINITIONS.iter().find(|d| loosened == loose(d.official) || loosened == d.old).map_or(loosened, |d| d.official.into())
}
/// 目標の枚数の字(整数なら小数点なし)
pub fn goal_text(value: f64) -> String {
    if value.fract() == 0.0 { format!("{value:.0}") } else { crate::pynum::repr(value) }
}
fn goal_number(text: &str) -> Option<f64> {
    py_float(&strip(&nfkc(text)).replace([',', '\u{3000}'], ""))
}

/// 「集計から除く」の行 → 除く人・班
fn rules(rows: &[crate::sqlite_toolkit::Row]) -> Exclude {
    let mut out = Exclude::default();
    for row in rows {
        let text = |name: &str| row.get(name).text_or_empty();
        let on = match row.get("有効") { Value::Null => String::new(), v => v.py_str() };
        if ["0", "無効", "false", "False", "×"].contains(&strip(&on)) {
            continue;
        }
        if strip(&text("理由")).is_empty() {
            log::warn(EXCLUDE, &format!("「{EXCLUDE_TABLE}」の理由が空の行は使いません"));
            continue;
        }
        out.workers.extend(names_of(&text("作業者")).map(String::from));
        let team = text("班");
        let team = strip(&team);
        let team = team.strip_suffix('班').unwrap_or(team);
        if !team.is_empty() {
            out.teams.insert(team.into());
        }
    }
    out
}

type Last = [Option<(Vec<Reason>, &'static str)>; 3];

/// 最後に読めた中身
#[derive(Default)]
pub struct Masters {
    stops: Mutex<HashMap<String, Last>>,
    rules: Mutex<Option<(Exclude, f64)>>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Masters {
    /// 停止内訳。分類ごとに、CSV に行があれば CSV、無ければ伝送用ファイルの表。`with_master` なら表も必ず読む
    pub fn stops(&self, conf: &Conf, copier: &Copier, with_master: bool) -> Stops {
        let path = conf.stop_reason_csv();
        let mut out = Stops { csv_path: path.display().to_string(), ..Stops::default() };
        let raw = stop_csv(&path).unwrap_or_else(|why| {
            log::warn(STOPS, &format!("停止内訳CSVを読めませんでした path={} error={why}", path.display()));
            out.csv_error = format!("読めません: {why}");
            None
        });
        let csv = raw.as_deref().map(parse_csv).unwrap_or_default();
        (out.csv_exists, out.problems, out.csv_rows) = (raw.is_some(), csv.problems, csv.reasons.each_ref().map(Vec::len));
        let failed = !out.csv_error.is_empty();
        let mut rows = Reasons::default();
        for (i, name) in Stops::NAMES.iter().enumerate() {
            if !with_master && (failed || !csv.reasons[i].is_empty()) {
                continue;
            }
            match read(copier, &conf.transmission(), &format!("作業停止時間内訳_{}", i + 1)) {
                Ok(found) => rows[i] = found.iter().map(|r| Reason { code: get(r, "内訳番号").into(), label: get(r, "内訳").into() }).collect(),
                Err(e) => {
                    log::warn(STOPS, &format!("停止理由マスタの取得に失敗しました category={name} error={e}"));
                    out.master_errors.push((name, e.to_string()));
                }
            }
        }
        out.master = from_master(rows);
        let mut all = held(&self.stops);
        if failed {
            // 読めないあいだは、最後に読めた一覧のまま
            if let Some(last) = all.get(&out.csv_path) {
                for (i, one) in last.iter().enumerate() {
                    if let Some((rows, from)) = one {
                        (out.reasons[i], out.origins[i]) = (rows.clone(), from);
                    }
                }
                log::warn(STOPS, &format!("停止内訳CSVを読めないので、最後に読めた一覧のまま使います path={}", out.csv_path));
            }
            return out;
        }
        let picked = pick(csv.reasons, out.master.clone());
        out.reasons = picked.reasons;
        out.origins = picked.origins.map(|o| match o { Origin::Csv => "CSV", Origin::Master => "マスタ", Origin::Nowhere => "" });
        let last = all.entry(out.csv_path.clone()).or_default();
        for (i, _) in Category::ALL.iter().enumerate() {
            if out.origins[i] == "CSV" || !out.master_errors.iter().any(|(n, _)| *n == Stops::NAMES[i]) {
                last[i] = Some((out.reasons[i].clone(), out.origins[i]));
            }
        }
        out
    }

    /// 用途コード → 換算係数と、読めなかったわけ。表が無いだけなら、わけは空
    pub fn factors(&self, conf: &Conf, copier: &Copier) -> (BTreeMap<String, f64>, String) {
        let (path, mut out) = (conf.transmission(), BTreeMap::new());
        let there = || -> Result<bool, String> {
            Ok(file_state(&path).map_err(|e| e.to_string())? && (!is_sqlite(&path) || copier.list_tables(&path)?.iter().any(|t| t == FACTOR_TABLE)))
        };
        match there() {
            Ok(true) => {}
            Ok(false) => return (out, String::new()),
            Err(why) => {
                log::warn(FACTORS, &format!("用途名負荷係数算出を読めませんでした: {why}"));
                return (out, why);
            }
        }
        let done = read(copier, &path, FACTOR_TABLE);
        let failed = failed_to_read(&path, &done);
        match done {
            Ok(rows) => for r in &rows {
                let (code, raw) = (get(r, "用途コード"), get(r, "PENAを1とした場合の換算係数"));
                if !code.is_empty() && !out.contains_key(code) && is_numeric_str(raw) {
                    out.insert(code.into(), py_float(raw).unwrap_or_default());
                }
            },
            Err(e) => {
                log::warn(FACTORS, &format!("用途名負荷係数算出を読めませんでした error={e}"));
                return (out, if failed { e.to_string() } else { String::new() });
            }
        }
        (out, String::new())
    }

    /// 班員名簿と、読めなかったわけ
    pub fn staff(&self, conf: &Conf, copier: &Copier) -> (Vec<Member>, String) {
        match read(copier, &conf.material(), STAFF_TABLE) {
            Ok(rows) => (rows.iter().filter(|r| !get(r, "名前").is_empty()).map(|r| Member { name: get(r, "名前").into(), team: get(r, "班").into(), reading: get(r, "読み").into(), operator: get(r, "オペレーター").into() }).collect(), String::new()),
            Err(e) => {
                log::warn("nippou.access_bridge.staff_master", &format!("班員名簿の取得に失敗しました error={e}"));
                (vec![], e.to_string())
            }
        }
    }

    /// 集計から除く人・班。読めなければ、前に読めた中身(無ければ、除かない)。`at` は動き始めてからの秒
    pub fn exclude(&self, conf: &Conf, copier: &Copier, at: f64, force: bool) -> Exclude {
        let mut kept = held(&self.rules);
        if let Some((rules, _)) = kept.as_ref().filter(|(_, was)| !force && at - was < CHECK_EVERY) {
            return rules.clone();
        }
        match self.read_exclude(conf, copier) {
            Ok(found) => {
                *kept = Some((found.clone(), at));
                found
            }
            Err(why) => {
                log::warn(EXCLUDE, &format!("「{EXCLUDE_TABLE}」を読めませんでした({}): {why}", if kept.is_some() { "前に読めた中身で除きます" } else { "除かずに集計します" }));
                kept.as_ref().map(|k| k.0.clone()).unwrap_or_default()
            }
        }
    }

    fn read_exclude(&self, conf: &Conf, copier: &Copier) -> Result<Exclude, String> {
        let path = conf.material();
        let there = || copier.list_tables(&path).map(|all| all.iter().any(|t| t == EXCLUDE_TABLE));
        if !there()? || !copier.columns(&path, EXCLUDE_TABLE)?.iter().any(|c| c == "理由") {
            if let Err(why) = make_exclude(copier, &path) {
                log::error(EXCLUDE, &format!("「{EXCLUDE_TABLE}」の表を作れませんでした\n{why}"));
            }
        }
        let mut out = if there()? { rules(&copier.read_table(&path, EXCLUDE_TABLE)?) } else { Exclude::default() };
        if !out.teams.is_empty() {
            let (members, problem) = self.staff(conf, copier);
            if !problem.is_empty() {
                return Err(problem);
            }
            out.roster = members.into_iter().filter(|m| !m.team.is_empty()).map(|m| (m.name, m.team)).collect();
        }
        Ok(out)
    }

    /// 目標の CSV と、マスタの「ライン毎目標」。CSV が勝つ
    pub fn targets(&self, conf: &Conf, copier: &Copier) -> Targets {
        let csv = csv_targets(&conf.line_target());
        self.master_targets(conf, copier).under(csv)
    }

    pub fn master_targets(&self, conf: &Conf, copier: &Copier) -> Targets {
        let source = format!("{} の「{TARGET_TABLE}」", conf.material().display());
        let rows = match read(copier, &conf.material(), TARGET_TABLE) {
            Ok(rows) => rows,
            Err(e) => return Targets::told(source, format!("読めません: {e}")),
        };
        let (mut lines, mut skipped) = (Vec::new(), Vec::new());
        for (no, row) in (1..).zip(&rows) {
            let (raw, goal) = (row.iter().find(|(k, _)| k == "ライン").map_or("", |(_, v)| v.as_str()), get(row, "目標"));
            let (code, mistake) = (line_names::read(raw).code, line_names::check(raw));
            let name = if code.is_empty() { strip(raw) } else { code };
            if code.is_empty() && !mistake.is_empty() {
                skipped.push(Problem { line_no: no, text: raw.into(), reason: mistake });
            } else if !(name.is_empty() && goal.is_empty()) {
                lines.push(format!("{name},{goal}"));
            }
        }
        let mut out = Targets::parse(&lines.join("\n"), source, "マスタ");
        out.problems.extend(skipped);
        out
    }
}

/// 目標の CSV だけ
pub fn csv_targets(path: &Path) -> Targets {
    let source = path.display().to_string();
    if !path.exists() {
        return Targets::told(source, "まだありません(マスタの値がそのまま効きます)".into());
    }
    match std::fs::read(path) {
        Ok(raw) => Targets::parse(&loose_text(&raw), source, "CSV"),
        Err(e) => {
            let why = pyos::error_text(&e, path);
            log::warn("nippou.services.targets", &format!("目標CSVを読めませんでした path={source} error={why}"));
            Targets::told(source, format!("読めません: {why}"))
        }
    }
}

/// 「集計から除く」の表(と「理由」の列)を、梱包資材マスタに用意する
fn make_exclude(copier: &Copier, path: &Path) -> Result<(), String> {
    let there = copier.list_tables(path)?.iter().any(|t| t == EXCLUDE_TABLE);
    let (sql, told) = if !there {
        (format!("CREATE TABLE IF NOT EXISTS \"{EXCLUDE_TABLE}\" (\"管理番号\" INTEGER PRIMARY KEY, \"作業者\" TEXT DEFAULT '', \"班\" TEXT DEFAULT '', \"理由\" TEXT DEFAULT '', \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')"),
            format!("梱包資材マスタに「{EXCLUDE_TABLE}」の表を作りました"))
    } else if !copier.columns(path, EXCLUDE_TABLE)?.iter().any(|c| c == "理由") {
        (format!("ALTER TABLE \"{EXCLUDE_TABLE}\" ADD COLUMN \"理由\" TEXT DEFAULT ''"), format!("「{EXCLUDE_TABLE}」に「理由」の列を足しました"))
    } else {
        return Ok(());
    };
    let done = SourceConnection::open(path, false)?.execute(&sql, &[]).map(|_| ());
    copier.forget(Some(path));
    done?;
    log::info(EXCLUDE, &told);
    Ok(())
}
