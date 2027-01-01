//! 記録番号から「なぜなぜ分析の材料」をまとめる(元: `calendar_app/log_report.py`)。ログにあった事実だけを並べる。
//!
//! Python が書いた前の版のログも読む(例外の連鎖と、起きた場所)

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use chrono::{Local, NaiveDate, TimeDelta};
use regex::Regex;
use serde_json::{json, Value as J};

use super::diary::{file_day, file_name, MARKS};
use crate::pynum::strip;
use crate::pystr::head;

fn re(text: &str) -> Regex {
    Regex::new(text).expect("正しい形")
}
static LINE: LazyLock<Regex> = LazyLock::new(|| re(
    r"^(?P<at>\d{4}/\d{2}/\d{2} \d{2}:\d{2}:\d{2})(?:\.(?P<ms>\d{3}))? \| (?P<level>[A-Z]+) \| (?P<name>[^|]*?) \| (?P<thread>[^|]*?) \| (?P<trace>[^|]*?) \| (?P<message>.*)$"));
/// 前の形(4.1 より前に書かれた行)
static OLD: LazyLock<Regex> = LazyLock::new(|| re(r"^(?P<at>\d{4}/\d{2}/\d{2} \d{2}:\d{2}:\d{2}) \| (?P<name>[^|]*?) \| (?P<level>[A-Z]+) \| (?P<message>.*)$"));
static REF: LazyLock<Regex> = LazyLock::new(|| re(r"記録番号=(E\d{8}-\d{6}-[A-Z0-9]{3})"));
static WHOLE_REF: LazyLock<Regex> = LazyLock::new(|| re(r"^E\d{8}-\d{6}-[A-Z0-9]{3}$"));
static FRAME: LazyLock<Regex> = LazyLock::new(|| re(r#"^\s*File "(?P<file>[^"]+)", line (?P<line>\d+), in (?P<func>.+)$"#));

/// 例外の連鎖の区切り(Python が書く決まり文句)
const LINKS: [&str; 2] = ["The above exception was the direct cause of the following exception:",
    "During handling of the above exception, another exception occurred:"];
const CLIENT: &str = "画面でエラー: ";
const BEFORE_LINES: usize = 30;
const BOOT_DAYS: i64 = 7;

#[derive(Debug, Clone, Default)]
struct Entry {
    at: String,
    level: String,
    name: String,
    thread: String,
    trace: String,
    reference: String,
    message: String,
    extra: Vec<String>,
}

impl Entry {
    fn text(&self) -> String {
        let mut out = vec![format!("{} | {} | {} | {} | {} | {}", self.at, self.level, self.name, self.thread, self.trace, self.message)];
        out.extend(self.extra.iter().cloned());
        out.join("\n")
    }

    fn told(&self) -> bool {
        ["INFO", "WARNING", "ERROR", "CRITICAL"].contains(&self.level.as_str())
    }

    /// どこで起きたか
    fn place(&self) -> &'static str {
        if self.name.ends_with(".client") {
            "画面(ブラウザ)"
        } else if self.name.ends_with(".uncaught") {
            "裏の処理(止まった)"
        } else if self.trace.starts_with("s=") || (!self.trace.starts_with("r=") && self.thread.starts_with("sync")) {
            "同期"
        } else if self.trace.starts_with("r=") {
            "画面からの操作"
        } else {
            "アプリ"
        }
    }
}

fn parse<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<Entry> {
    let mut out: Vec<Entry> = vec![];
    for line in lines {
        if let Some(m) = LINE.captures(line) {
            let trace = strip(&m["trace"]);
            out.push(Entry {
                at: format!("{}{}", &m["at"], m.name("ms").map_or_else(String::new, |t| format!(".{}", t.as_str()))),
                level: m["level"].into(), name: strip(&m["name"]).into(), thread: strip(&m["thread"]).into(),
                reference: REF.captures(trace).map_or_else(String::new, |r| r[1].into()),
                trace: if trace.is_empty() { "-".into() } else { trace.split(' ').next().unwrap_or("").into() },
                message: m["message"].into(), extra: vec![],
            });
        } else if let Some(m) = OLD.captures(line) {
            out.push(Entry { at: m["at"].into(), level: m["level"].into(), name: strip(&m["name"]).into(), trace: "-".into(), message: m["message"].into(), ..Entry::default() });
        } else if let Some(last) = out.last_mut() {
            last.extra.push(line.into()); // 先頭の続きの行は捨てる
        }
    }
    out
}

fn read(path: &Path) -> Option<String> {
    let text = String::from_utf8_lossy(&std::fs::read(path).ok()?).replace("\r\n", "\n").replace('\r', "\n");
    Some(text.strip_suffix('\n').map(String::from).unwrap_or(text))
}

/// 日付つきのログ。新しい順
fn files(folders: &[PathBuf], days: Option<i64>) -> Vec<(NaiveDate, PathBuf)> {
    let since = days.map(|d| Local::now().date_naive() - TimeDelta::days(d));
    let (mut seen, mut out) = (HashSet::new(), vec![]);
    for folder in folders {
        for path in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|f| f.path()) {
            let Some(day) = file_day(&path).filter(|d| since.is_none_or(|s| *d >= s)) else { continue };
            if seen.insert(std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
                out.push((day, path));
            }
        }
    }
    out.sort_by_key(|b| std::cmp::Reverse((b.0, b.1.display().to_string())));
    out
}

/// 置き場所から端末名を読む(指定のフォルダの下は PC名 の形)
fn pc_of(path: &Path) -> String {
    path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).filter(|n| n != "logs").unwrap_or_default()
}

/// 記録番号の付いた行を、新しい順に
pub fn recent(folders: &[PathBuf], days: i64, limit: usize) -> Vec<J> {
    let mut rows = vec![];
    for (_, path) in files(folders, Some(days)) {
        let Some(text) = read(&path) else { continue };
        for e in parse(text.split('\n').filter(|l| l.contains("記録番号="))).into_iter().rev().filter(|e| !e.reference.is_empty()) {
            rows.push(json!({"at": e.at, "ref": e.reference, "level": e.level, "where": e.place(), "what": head(&e.message, 200), "pc": pc_of(&path), "file": path.display().to_string()}));
            if rows.len() >= limit {
                return rows;
            }
        }
    }
    rows
}

fn find(reference: &str, folders: &[PathBuf]) -> Option<(usize, Vec<Entry>, PathBuf)> {
    if !WHOLE_REF.is_match(reference) {
        return None;
    }
    let day = NaiveDate::parse_from_str(&reference[1..9], "%Y%m%d").ok();
    let mut all = files(folders, None);
    // 番号の日付(前後の日も)のファイルから探す
    all.sort_by_key(|(d, _)| day.is_some_and(|day| (*d - day).num_days().abs() > 1));
    all.into_iter().find_map(|(_, path)| {
        let text = read(&path).filter(|t| t.contains(reference))?;
        let entries = parse(text.split('\n'));
        Some((entries.iter().position(|e| e.reference == reference)?, entries, path))
    })
}

fn short(path: &str) -> String {
    let path = path.replace('\\', "/");
    ["/calendar_app/", "/app/", "/tools/"].iter().find_map(|m| path.split_once(m).map(|(_, rest)| format!("{}/{rest}", m.trim_matches('/')))).unwrap_or(path)
}

fn ours(path: &str) -> bool {
    let path = path.replace('\\', "/");
    path.contains("/calendar_app/") || path.contains("/app/routes/") || path.ends_with("/app/__init__.py") || path.ends_with("/start_app.py")
}

/// 例外の連鎖(根本に近い順)と、最後の例外が起きた場所
fn causes(e: &Entry) -> (Vec<String>, String) {
    if e.name.ends_with(".client") {
        let place = e.extra.iter().find_map(|l| strip(l).strip_prefix("場所: ")).unwrap_or("").to_string();
        return (vec![e.message.strip_prefix(CLIENT).unwrap_or(&e.message).into()], place);
    }
    let (mut chain, mut place) = (vec![], String::new());
    for segment in e.extra.split(|l| LINKS.contains(&strip(l))) {
        if let Some(last) = segment.iter().rfind(|l| !l.is_empty() && !l.starts_with([' ', '\t']) && !l.starts_with("Traceback ")) {
            chain.push(strip(last).to_string());
        }
        if let Some(f) = segment.iter().filter_map(|l| FRAME.captures(l)).rfind(|f| ours(&f["file"])) {
            place = format!("{} {}行目 ({})", short(&f["file"]), &f["line"], strip(&f["func"]));
        }
    }
    (chain, place)
}

/// エラーより前の、いちばん近い起動の記録
fn boot_lines(entries: &[Entry], upto: usize, path: &Path) -> Vec<String> {
    let pick = |items: &[Entry], upto: usize| -> Option<Vec<String>> {
        let launcher = |e: &&Entry| e.name.ends_with(".launcher");
        let at = items[..upto].iter().rposition(|e| launcher(&e) && MARKS.iter().any(|m| e.message.starts_with(m)))?;
        Some(items[at..].iter().take(40).filter(launcher).take(16).map(|e| format!("{}  {}", e.at, e.message)).collect())
    };
    pick(entries, upto).or_else(|| {
        let day = file_day(path)?;
        (1..=BOOT_DAYS).find_map(|back| {
            let text = read(&path.with_file_name(file_name(day - TimeDelta::days(back))))?;
            let items = parse(text.split('\n'));
            pick(&items, items.len())
        })
    }).unwrap_or_default()
}

/// 記録番号1つぶん。見つからなければ `None`
pub fn report(reference: &str, folders: &[PathBuf]) -> Option<String> {
    let (at, entries, path) = find(reference, folders)?;
    let e = &entries[at];
    let (chain, place) = causes(e);
    let traced = e.trace != "-";
    let mut out: Vec<String> = vec![];
    let mut add = |t: String| out.push(t);
    add(format!("なぜなぜ分析の材料 ── 記録番号 {}", e.reference));
    add("=".repeat(60));
    add("※ ログにあった事実だけを並べています。原因の推測は書いていません。".into());
    add(String::new());
    add("■ 何が起きたか".into());
    add(format!("  日時     : {}", e.at));
    let pc = pc_of(&path);
    if !pc.is_empty() {
        add(format!("  端末     : {pc}"));
    }
    add(format!("  どこで   : {}{}", e.place(), if traced { format!("(追跡番号 {})", e.trace) } else { String::new() }));
    add(format!("  出どころ : {}(スレッド {})", e.name, if e.thread.is_empty() { "-" } else { &e.thread }));
    add(format!("  重さ     : {}", e.level));
    add(format!("  内容     : {}", e.message));
    for l in e.extra.iter().filter(|l| !["Traceback", "  File", "    "].iter().any(|h| l.starts_with(h))) {
        let l = strip(l);
        if !l.is_empty() && !LINKS.contains(&l) && !chain.iter().any(|c| c == l) {
            add(format!("             {l}"));
        }
    }
    add(format!("  ファイル : {}", path.display()));
    add(String::new());
    add("■ 直接の原因(最後に起きた例外)".into());
    match chain.last() {
        Some(last) => {
            add(format!("  {last}"));
            if !place.is_empty() {
                add(format!("  場所: {place}"));
            }
        }
        None => add("  (例外の記録はありません ── 上の「内容」が全てです)".into()),
    }
    if chain.len() > 1 {
        add(String::new());
        add("■ 原因のつながり(上ほど根本に近い)".into());
        chain.iter().enumerate().for_each(|(i, c)| add(format!("  {}. {c}", i + 1)));
    }
    add(String::new());
    add(format!("■ 同じ操作の記録{}", if traced { format!("({})", e.trace) } else { String::new() }));
    let same: Vec<String> = entries.iter().enumerate().filter(|(i, o)| traced && *i != at && o.trace == e.trace)
        .map(|(_, o)| format!("  {}", o.text().replace('\n', "\n  "))).collect();
    if same.is_empty() { add("  (ほかの行はありません)".into()) } else { same.into_iter().for_each(&mut add) }
    add(String::new());
    let before: Vec<&Entry> = entries[..at].iter().filter(|e| e.told()).collect();
    let before = &before[before.len().saturating_sub(BEFORE_LINES)..];
    add(format!("■ 直前の流れ(この前の INFO 以上 {} 行)", before.len()));
    if before.is_empty() {
        add("  (ありません)".into());
    }
    before.iter().for_each(|e| add(format!("  {} | {} | {} | {}", e.at, e.level, e.trace, e.message)));
    add(String::new());
    add("■ 起動時の様子".into());
    let boot = boot_lines(&entries, at, &path);
    if boot.is_empty() {
        add(format!("  (起動の記録が見つかりません。{BOOT_DAYS}日より前に起動したままか、ログが消えています)"));
    }
    boot.iter().for_each(|l| add(format!("  {l}")));
    add(String::new());
    add("■ 例外の全文".into());
    if e.extra.is_empty() {
        add("  (ありません)".into());
    }
    e.extra.iter().for_each(|l| add(format!("  {l}")));
    add(String::new());
    add("■ なぜなぜ(ここから下を埋めてください)".into());
    add(format!("  起きたこと : {}", chain.last().unwrap_or(&e.message)));
    (1..6).for_each(|i| add(format!("  なぜ{i}     : ")));
    for l in ["  真因       : ", "  対策       : ", "  確かめ方   : (いつ・誰が・何を見て、効いたと判断するか)"] {
        add(l.into());
    }
    Some(out.join("\n"))
}
