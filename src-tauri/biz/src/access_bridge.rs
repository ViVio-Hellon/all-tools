//! 土6 Access を ADODB(ACE)で読み書きする(日報の `access_bridge/`)。
//!
//! 作りは前と同じ: VBScript の文を作って一時ファイルに置き、`cscript.exe` で動かし、出てきた1行を読む。
//! Rust から COM や ODBC を直接は呼ばない(ラインPC に何も足さない)。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::event_log::split_lines;
use crate::pynum::{py_int, strip, Value};
use crate::source_db::{self, Copier};
use crate::{log, pyos};

const NAME: &str = "nippou.access_bridge";
const IMPORTER: &str = "nippou.access_bridge.importer";

// ---- 失敗の分け方(`errors.py`)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    LockConflict,
    DriverMismatch,
    NetworkUnreachable,
    SqlSyntax,
    Timeout,
    Unknown,
}

impl ErrorKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::LockConflict => "LOCK_CONFLICT",
            Self::DriverMismatch => "DRIVER_MISMATCH",
            Self::NetworkUnreachable => "NETWORK_UNREACHABLE",
            Self::SqlSyntax => "SQL_SYNTAX",
            Self::Timeout => "TIMEOUT",
            Self::Unknown => "UNKNOWN",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AccessError {
    pub kind: ErrorKind,
    pub number: Option<i64>,
    pub message: String,
    pub raw_stderr: String,
}

impl std::fmt::Display for AccessError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let number = self.number.map_or_else(|| "None".into(), |n| n.to_string());
        write!(f, "[{}] {number}: {}", self.kind.name(), self.message)
    }
}

impl AccessError {
    pub fn unknown(message: impl Into<String>) -> Self {
        Self { kind: ErrorKind::Unknown, number: None, message: message.into(), raw_stderr: String::new() }
    }
}

const LOCK_NUMBERS: [i64; 7] = [-2147467259, -2147217887, 3260, 3261, 3045, 3050, 3218];

pub fn is_lock_error(number: Option<i64>, text: &str) -> bool {
    number.is_some_and(|n| LOCK_NUMBERS.contains(&n)) || text.to_lowercase().contains("lock") || text.contains("ロック")
}

pub fn classify(number: Option<i64>, text: &str, raw_stderr: &str) -> AccessError {
    let low = text.to_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| low.contains(w) || text.contains(w));
    let kind = if is_lock_error(number, text) {
        ErrorKind::LockConflict
    } else if ["provider cannot be found", "class not registered", "がインストールされていません", "acedao", "ace.oledb"].iter().any(|w| low.contains(w)) {
        ErrorKind::DriverMismatch
    } else if any(&["network path was not found", "ネットワークパス", "could not find file", "見つかりません", "unreachable"]) {
        ErrorKind::NetworkUnreachable
    } else if any(&["syntax error", "構文エラー"]) {
        ErrorKind::SqlSyntax
    } else {
        ErrorKind::Unknown
    };
    AccessError { kind, number, message: text.into(), raw_stderr: raw_stderr.into() }
}

// ---- ほかの人が開いているか(`lock.py`)

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Concurrency {
    pub laccdb_present: bool,
    pub exclusively_locked: bool,
}

impl Concurrency {
    pub fn others_may_be_editing(self) -> bool {
        self.laccdb_present || self.exclusively_locked
    }

    pub fn message(self) -> &'static str {
        if self.exclusively_locked {
            "現在他の人が使用中です。しばらく待ってから再度お試しください。"
        } else if self.laccdb_present {
            "他の利用者がこのファイルを開いています。書き込みは可能ですが競合に注意してください。"
        } else {
            ""
        }
    }
}

pub fn check_concurrent_access(path: &Path) -> Concurrency {
    Concurrency {
        laccdb_present: path.with_extension("laccdb").exists(),
        exclusively_locked: path.exists() && std::fs::OpenOptions::new().append(true).open(path).is_err(),
    }
}

// ---- 文を作る(`script_gen.py`)

fn vbs(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn connection(path: &str) -> String {
    vbs(&format!("Provider=Microsoft.ACE.OLEDB.12.0;Data Source={path};"))
}

/// Access の SQL に書く値(VBA `BuildSQLLiteral`)
pub fn sql_literal(value: &str, category: &str) -> String {
    match category {
        "NUMBER" | "DATE" if strip(value).is_empty() => "NULL".into(),
        "NUMBER" => value.into(),
        "DATE" => format!("#{value}#"),
        _ => format!("'{}'", value.replace('\'', "''")),
    }
}

/// 雛形の `@@名前@@` を埋める。埋めた中身に印と同じ字があっても、もう一度は見ない
fn fill(form: &str, parts: &[(&str, String)]) -> String {
    let (mut out, mut rest) = (String::new(), form);
    while let Some(at) = rest.find("@@") {
        out += &rest[..at];
        let end = at + 2 + rest[at + 2..].find("@@").unwrap();
        out += &parts.iter().find(|(n, _)| *n == &rest[at + 2..end]).unwrap().1;
        rest = &rest[end + 2..];
    }
    out + rest
}

/// 1つの表を UTF-8 の CSV に書き出す VBScript
pub fn build_import_script(accdb: &str, table: &str, csv: &str, filter: &str) -> String {
    let filter = if filter.is_empty() { String::new() } else { format!(" WHERE {filter}") };
    fill(include_str!("texts/access_import.vbs.txt"), &[("CONN", connection(accdb)), ("SQL", vbs(&format!("SELECT * FROM [{table}]{filter}"))), ("CSV", vbs(csv))])
}

/// いくつかの文を、1つのまとまりとして流す VBScript(途中で失敗したら全部戻す)
pub fn build_push_script(accdb: &str, statements: &[String]) -> String {
    let lines: Vec<String> = statements.iter().map(|s| format!("Statements.Add {}", vbs(s))).collect();
    fill(include_str!("texts/access_push.vbs.txt"), &[("CONN", connection(accdb)), ("STATEMENTS", lines.join("\n"))])
}

// ---- 動かす(`runner.py`)

/// 動かし終わったもの
#[derive(Debug, Clone, Default)]
pub struct Done {
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
}

/// 動かせなかったわけ
#[derive(Debug, Clone)]
pub enum NotRun {
    NotFound,
    TimedOut,
    Os(String),
}

/// 台本の道と待つ時間から、動かした結果。試験では作り物に替える
pub type Executor<'a> = &'a dyn Fn(&Path, Duration) -> Result<Done, NotRun>;

/// `cscript.exe` で動かす。時間を過ぎたら止める
pub fn cscript(script: &Path, limit: Duration) -> Result<Done, NotRun> {
    execute(Command::new("cscript.exe").args(["//nologo", "//B"]).arg(script), limit)
}

fn execute(command: &mut Command, limit: Duration) -> Result<Done, NotRun> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let os = |e: std::io::Error| if e.kind() == std::io::ErrorKind::NotFound { NotRun::NotFound } else { NotRun::Os(pyos::strerror(&e)) };
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(os)?;
    let gather = |mut from: Box<dyn Read + Send>| std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = from.read_to_end(&mut all);
        String::from_utf8_lossy(&all).replace("\r\n", "\n").replace('\r', "\n")
    });
    let (out, err) = (gather(Box::new(child.stdout.take().unwrap())), gather(Box::new(child.stderr.take().unwrap())));
    let end = Instant::now() + limit;
    let status = loop {
        if let Some(s) = child.try_wait().map_err(os)? {
            break s;
        }
        if Instant::now() >= end {
            let _ = child.kill();
            let _ = child.wait();
            return Err(NotRun::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(Done { stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default(), code: status.code().unwrap_or(-1).into() })
}

#[derive(Debug, Clone, PartialEq)]
pub struct ScriptResult {
    pub success: bool,
    pub stdout: String,
    pub stderr: String,
    pub code: i64,
    pub number: Option<i64>,
    pub text: String,
    pub rows: Option<i64>,
    pub attempts: u32,
    pub error: Option<AccessError>,
}

impl Default for ScriptResult {
    fn default() -> Self {
        Self { success: false, stdout: String::new(), stderr: String::new(), code: -1, number: None, text: String::new(), rows: None, attempts: 1, error: None }
    }
}

impl ScriptResult {
    fn failed(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Self::default() }
    }
}

fn parse_output(stdout: &str) -> ScriptResult {
    let base = ScriptResult { stdout: stdout.into(), ..Default::default() };
    for line in split_lines(stdout).map(strip) {
        if let Some(body) = line.strip_prefix("ERRCODE=") {
            let (code, text) = body.split_once("|ERRDESC=").unwrap_or((body, ""));
            return ScriptResult { number: py_int(code), text: text.into(), ..base };
        }
        if line.starts_with("OK") {
            return ScriptResult { success: true, rows: line.split_once(':').and_then(|(_, n)| py_int(n)), ..base };
        }
    }
    ScriptResult { text: "スクリプトの出力を解釈できませんでした。".into(), ..base }
}

pub struct Runner<'a> {
    pub timeout: Duration,
    /// 書き込みの取り合いのときだけ、何回までやり直すか
    pub max_retry: u32,
    pub base_wait: Duration,
    pub execute: Executor<'a>,
    pub sleep: &'a dyn Fn(Duration),
}

impl Default for Runner<'_> {
    fn default() -> Self {
        Self { timeout: Duration::from_secs(60), max_retry: 3, base_wait: Duration::from_secs(1), execute: &cscript, sleep: &std::thread::sleep }
    }
}

/// 使い終わったら消す一時ファイル
struct Scratch(PathBuf);

impl Scratch {
    fn new(prefix: &str, suffix: &str, text: &str) -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!("{prefix}{}{suffix}", pyos::unique()));
        std::fs::write(&path, text)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Runner<'_> {
    /// 1回だけ動かす
    pub fn once(&self, script: &str) -> ScriptResult {
        let text = if cfg!(windows) { script.replace('\n', "\r\n") } else { script.into() };
        let file = match Scratch::new("nippou_", ".vbs", &text) {
            Ok(f) => f,
            Err(e) => {
                log::error(NAME, "一時スクリプトファイルの作成に失敗しました");
                return ScriptResult::failed(format!("一時ファイルの作成に失敗しました: {}", pyos::open_strerror(&e)));
            }
        };
        let done = match (self.execute)(&file.0, self.timeout) {
            Ok(d) => d,
            Err(NotRun::NotFound) => {
                log::error(NAME, "cscript.exe not found; cannot reach Access on this OS");
                return ScriptResult::failed("cscript.exe が見つかりません（ドライバ未導入またはWindows以外の環境です）。");
            }
            Err(NotRun::TimedOut) => {
                log::error(NAME, &format!("Access bridge script timed out after {}s", self.timeout.as_secs()));
                return ScriptResult::failed("タイムアウトしました。");
            }
            Err(NotRun::Os(e)) => {
                log::error(NAME, "cscript.exe の実行中に予期しないエラーが発生しました");
                return ScriptResult::failed(format!("プロセス起動時に予期しないエラーが発生しました: {e}"));
            }
        };
        let mut r = ScriptResult { stderr: done.stderr, code: done.code, ..parse_output(&done.stdout) };
        if r.code != 0 && r.success {
            r = ScriptResult { stdout: r.stdout, stderr: r.stderr, code: r.code, ..ScriptResult::failed("プロセスが異常終了しました。") };
        }
        r
    }

    /// 書き込みの取り合いなら、少しずつ長く待ってやり直す
    pub fn run(&self, script: &str) -> ScriptResult {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut r = self.once(script);
            r.attempts = attempt;
            if r.success {
                return r;
            }
            let e = classify(r.number, &r.text, &r.stderr);
            if e.kind != ErrorKind::LockConflict || attempt > self.max_retry {
                log::error(NAME, &format!("access bridge script failed permanently: {e}"));
                return ScriptResult { error: Some(e), ..r };
            }
            let wait = self.base_wait * attempt;
            log::warn(NAME, &format!("lock conflict, retry {attempt}/{} in {:.1}s: {e}", self.max_retry, wait.as_secs_f64()));
            (self.sleep)(wait);
        }
    }

    /// 文を1つのまとまりとして流す
    pub fn push(&self, accdb: &Path, statements: &[String]) -> ScriptResult {
        self.run(&build_push_script(&accdb.to_string_lossy(), statements))
    }
}

// ---- 表を読む(`importer.py`)

/// 列の名前と、文字にした値
pub type TextRow = Vec<(String, String)>;

/// sqlite3 の値を、Access から来るのと同じ「文字」にする。整数になっている小数は `1` と書く
pub fn as_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "1" } else { "0" }.into(),
        Value::Float(v) if v.fract() == 0.0 => crate::pynum::int_str(*v).unwrap_or_default(),
        v => v.py_str(),
    }
}

/// Access の `[列名]` を、sqlite3 の `"列名"` にする(引用符の中は触らない)
pub fn to_sqlite_filter(filter: &str) -> String {
    let mut quoted = false;
    filter.chars().map(|c| {
        quoted ^= c == '\'';
        if !quoted && matches!(c, '[' | ']') { '"' } else { c }
    }).collect()
}

/// Access の答えが「その表が無い」か(ファイルは開けている)
pub fn missing_table(e: Option<&AccessError>) -> bool {
    e.is_some_and(|e| e.number == Some(-2147217865) || ["入力テーブルまたはクエリ", "input table or query"].iter().any(|w| e.message.contains(w) || e.message.to_lowercase().contains(w)))
}

pub(crate) fn is_sqlite(path: &Path) -> bool {
    path.extension().is_some_and(|e| source_db::SUFFIXES.contains(&format!(".{}", e.to_string_lossy().to_lowercase()).as_str()))
}

/// 失敗が「その場の事情で読めなかった」ものか(「表が無い・空」とみなしてはいけない)
pub fn failed_to_read(path: &Path, result: &Result<Vec<TextRow>, AccessError>) -> bool {
    let Err(e) = result else { return false };
    is_sqlite(path) || (!missing_table(Some(e)) && matches!(e.kind, ErrorKind::LockConflict | ErrorKind::NetworkUnreachable | ErrorKind::Timeout))
}

/// 1つの表を読む。道の拡張子で、sqlite3(手元へ写して読む)と Access(cscript)を分ける
pub fn import_table(copier: &Copier, runner: &Runner, path: &Path, table: &str, filter: &str, missing_ok: bool) -> Result<Vec<TextRow>, AccessError> {
    if is_sqlite(path) {
        let filter = if strip(filter).is_empty() { String::new() } else { format!(" WHERE {}", to_sqlite_filter(filter)) };
        return match copier.read_query(path, &format!("SELECT * FROM {}{filter}", source_db::quote_identifier(table)), &[]) {
            Ok(rows) => {
                log::info(IMPORTER, &format!("import ok (sqlite3) table={table} rows={}", rows.len()));
                Ok(rows.into_iter().map(|r| r.0.into_iter().map(|(k, v)| (k, as_text(&v))).collect()).collect())
            }
            Err(e) => {
                if missing_ok && e.to_lowercase().contains("no such table") {
                    log::debug(IMPORTER, &format!("sqlite3 に表 {table} がありません(次の名前を試します): {e}"));
                } else {
                    log::warn(IMPORTER, &format!("sqlite3 の取り込みに失敗しました table={table}: {e}"));
                }
                Err(AccessError::unknown(e))
            }
        };
    }
    let csv = Scratch::new("nippou_import_", ".csv", "").map_err(|e| {
        log::error(IMPORTER, &format!("一時CSVファイルの作成に失敗しました table={table}"));
        AccessError::unknown(pyos::open_strerror(&e))
    })?;
    let done = runner.run(&build_import_script(&path.to_string_lossy(), table, &csv.0.to_string_lossy(), filter));
    if !done.success {
        let e = done.error.unwrap_or_else(|| AccessError::unknown(done.text));
        log::error(IMPORTER, &format!("import failed table={table} error={e}"));
        return Err(e);
    }
    // 囲みの中の改行は、書いてあるとおりに残す
    let read = || std::fs::read(&csv.0).and_then(|b| String::from_utf8(b).map_err(std::io::Error::other));
    let text = read().map_err(|e| {
        log::error(IMPORTER, &format!("CSVファイルの読み込みに失敗しました table={table}"));
        AccessError::unknown(pyos::open_text(&e, &csv.0))
    })?;
    let rows = dict_rows(text.strip_prefix('\u{feff}').unwrap_or(&text));
    log::info(IMPORTER, &format!("import ok table={table} rows={}", rows.len()));
    Ok(rows)
}

/// Python の `csv.DictReader`。空の行は飛ばす。足りない欄は空、多い欄は捨てる。同じ名前の列は後の値
pub(crate) fn dict_rows(text: &str) -> Vec<TextRow> {
    let mut rows = csv_rows(text).into_iter().filter(|r| !r.is_empty());
    let Some(head) = rows.next() else { return vec![] };
    rows.map(|mut r| {
        r.resize(r.len().max(head.len()), String::new());
        let mut out = TextRow::new();
        for (k, v) in head.iter().zip(r) {
            match out.iter_mut().find(|(n, _)| n == k) {
                Some(one) => one.1 = v,
                None => out.push((k.clone(), v)),
            }
        }
        out
    }).collect()
}

/// CSV の字を、行と欄に
pub(crate) fn csv_rows(text: &str) -> Vec<Vec<String>> {
    let (mut rows, mut row, mut cell) = (Vec::new(), Vec::new(), String::new());
    // quoted: 引用符の中 / started: この行に欄が始まっている
    let (mut quoted, mut fresh, mut started) = (false, true, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c != '"' {
                cell.push(c);
            } else if chars.next_if_eq(&'"').is_some() {
                cell.push('"');
            } else {
                quoted = false;
            }
            continue;
        }
        match c {
            '"' if fresh => (quoted, fresh, started) = (true, false, true),
            ',' => {
                row.push(std::mem::take(&mut cell));
                (fresh, started) = (true, true);
            }
            '\r' | '\n' => {
                if c == '\r' {
                    chars.next_if_eq(&'\n');
                }
                if started {
                    row.push(std::mem::take(&mut cell));
                }
                rows.push(std::mem::take(&mut row));
                (fresh, started) = (true, false);
            }
            c => {
                cell.push(c);
                (fresh, started) = (false, true);
            }
        }
    }
    if started {
        row.push(cell);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 無いプログラムと止まらないプログラム() {
        assert!(matches!(execute(&mut Command::new("無いプログラム.exe"), Duration::from_secs(1)), Err(NotRun::NotFound)));
        let mut slow = if cfg!(windows) { Command::new("ping") } else { Command::new("sleep") };
        slow.args(if cfg!(windows) { vec!["-n", "30", "127.0.0.1"] } else { vec!["30"] });
        let from = Instant::now();
        assert!(matches!(execute(&mut slow, Duration::from_millis(300)), Err(NotRun::TimedOut)));
        assert!(from.elapsed() < Duration::from_secs(10));
    }

    /// 本物の cscript で、答えの行と、止まったときの番号を読めるか
    #[cfg(windows)]
    #[test]
    fn 本物のcscriptで動く() {
        let runner = Runner::default();
        let ok = runner.once("WScript.StdOut.WriteLine \"OK:3\"\nWScript.Quit 0\n");
        assert!(ok.success, "{ok:?}");
        assert_eq!(ok.rows, Some(3));
        let bad = runner.once("WScript.StdOut.WriteLine \"ERRCODE=-2147217865|ERRDESC=x\"\nWScript.Quit 1\n");
        assert_eq!((bad.success, bad.number, bad.code), (false, Some(-2147217865), 1));
        // ACE があっても無くても、無いファイルへは書けない
        let none = runner.push(&std::env::temp_dir().join("alltools_none.accdb"), &["DELETE FROM [x]".into()]);
        assert!(!none.success && none.number.is_some(), "{none:?}");
    }
}
