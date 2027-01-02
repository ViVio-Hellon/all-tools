//! 見本(`scripts/rust_golden.py` が Python で作る)を読む・比べる
#![allow(dead_code)]

pub mod kanban;
pub mod local;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use alltools_biz::pynum::{repr, Num, Value};
use regex::Regex;
use serde_json::{json, Value as J};

pub fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().to_path_buf()
}

/// 見本。`ALLTOOLS_GOLDEN_DIR` があればそちら(乱数をたくさん足したもの)
pub fn golden(name: &str) -> J {
    match std::env::var_os("ALLTOOLS_GOLDEN_DIR") {
        Some(dir) => golden_at(&PathBuf::from(dir).join(name)),
        None => golden_kept(name),
    }
}

/// リポジトリに置いてある見本。何番目の手かを決め打ちする試験は、いつもこちらを使う(乱数を足した見本では番号がずれる)
#[allow(dead_code)]
pub fn golden_kept(name: &str) -> J {
    golden_at(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden").join(name))
}

fn golden_at(path: &Path) -> J {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

pub fn list(v: &J) -> &Vec<J> {
    v.as_array().unwrap_or_else(|| panic!("一覧ではありません: {v}"))
}

pub fn s(v: &J) -> &str {
    v.as_str().unwrap_or_else(|| panic!("文字ではありません: {v}"))
}

pub fn float(v: &J) -> f64 {
    let t = s(&v["f"]);
    match t {
        "nan" => f64::NAN,
        "inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        _ => t.parse().unwrap(),
    }
}

/// 見本の値 → 入力
pub fn value(v: &J) -> Value {
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => Value::Int(n.as_i64().unwrap()),
        J::String(t) => Value::Text(t.clone()),
        J::Object(o) if o.contains_key("f") => Value::Float(float(v)),
        J::Object(o) if o.contains_key("b") => Value::Blob(unhex(s(&o["b"]))),
        _ => panic!("値ではありません: {v}"),
    }
}

pub fn unhex(t: &str) -> Vec<u8> {
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).unwrap()).collect()
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn f(v: f64) -> J {
    json!({"f": repr(v)})
}

pub fn enc(v: &Value) -> J {
    match v {
        Value::Null => J::Null,
        Value::Bool(b) => json!(b),
        Value::Int(i) => json!(i),
        Value::Float(x) => f(*x),
        Value::Text(t) => json!(t),
        Value::Blob(b) => json!({"b": hex(b)}),
    }
}

pub fn or_err<T>(r: Num<T>, show: impl Fn(T) -> J) -> J {
    r.map_or_else(|_| json!({"err": true}), show)
}

/// 最初に違う項目まで降りる
fn first<'a>(a: &'a J, b: &'a J) -> (String, &'a J, &'a J) {
    let below = match (a, b) {
        (J::Object(x), J::Object(y)) if x.len() == y.len() && x.keys().all(|k| y.contains_key(k)) => x.iter().find(|(k, v)| y[*k] != **v).map(|(k, v)| (format!(".{k}"), v, &y[k])),
        (J::Array(x), J::Array(y)) if x.len() == y.len() => x.iter().zip(y).enumerate().find(|(_, (v, w))| v != w).map(|(i, (v, w))| (format!("[{i}]"), v, w)),
        _ => None,
    };
    below.map_or((String::new(), a, b), |(at, v, w)| {
        let (rest, v, w) = first(v, w);
        (at + &rest, v, w)
    })
}

/// 違いを集めて、最後にまとめて出す
#[derive(Default)]
pub struct Diff {
    pub checked: usize,
    pub bad: Vec<String>,
}

impl Diff {
    pub fn same(&mut self, what: impl FnOnce() -> String, python: &J, rust: &J) {
        self.checked += 1;
        if python != rust {
            // 長いものは、違いはじめる所だけを出す
            let (at, python, rust) = first(python, rust);
            let (a, b) = (python.to_string(), rust.to_string());
            let same = a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count().saturating_sub(60);
            let part = |t: &str| t.chars().skip(same).take(600).collect::<String>();
            self.bad.push(format!("{} {at}\n    Python {}\n    Rust   {}", what(), part(&a), part(&b)));
        }
    }

    pub fn end(self, name: &str) {
        println!("{name}: {} 件を比べ、違い {} 件", self.checked, self.bad.len());
        assert!(self.checked > 0, "{name}: 1件も比べていません");
        assert!(self.bad.is_empty(), "{name}: {} 件中 {} 件が違います\n{}", self.checked, self.bad.len(),
                self.bad.iter().take(std::env::var("SHOW_BAD").ok().and_then(|n| n.parse().ok()).unwrap_or(40)).cloned().collect::<Vec<_>>().join("\n"));
    }
}

/// 使い捨てのフォルダ(終わったら消える)
pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(name: &str) -> Self {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{name}_{}_{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Windows の一時フォルダは `RUNNER~1` のような短い名前のことがある。答えに出るのは長い名前なので、はじめから長い名前で使う
        let long = dir.canonicalize().unwrap().display().to_string();
        Self(long.strip_prefix(r"\\?\").unwrap_or(&long).into())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 見本の文(SQL と値)を流して DB を作る
pub fn make_db(path: &Path, statements: &J) {
    let conn = rusqlite::Connection::open(path).unwrap();
    for st in list(statements) {
        conn.execute(s(&st[0]), rusqlite::params_from_iter(list(st)[1..].iter().map(value))).unwrap();
    }
}

/// ファイルを置く(相対の道 → 中身)
pub fn plant(root: &Path, files: &serde_json::Map<String, J>) {
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, s(text)).unwrap();
    }
}

/// フォルダの中のファイルぜんぶ(相対の道 → 中身。道の順)
pub fn tree(root: &Path) -> std::collections::BTreeMap<String, J> {
    let (mut out, mut dirs) = (std::collections::BTreeMap::new(), vec![root.to_path_buf()]);
    while let Some(dir) = dirs.pop() {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                dirs.push(p);
            } else {
                let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.insert(name, json!(std::fs::read_to_string(&p).unwrap().replace("\r\r\n", "\n").replace("\r\n", "\n")));
            }
        }
    }
    out
}

/// 道の違い(実行のたびに変わる場所・区切り)を消す
pub fn no_place(v: &J, root: &Path) -> J {
    match v {
        J::String(t) => json!(slashes(&hide(t, root)).replace('\\', "/")),
        J::Array(a) => J::Array(a.iter().map(|x| no_place(x, root)).collect()),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), no_place(x, root))).collect()),
        other => other.clone(),
    }
}

/// 列と値の並び(見本の `rows_of` と同じ形)
pub fn rows(r: &[alltools_biz::sqlite_toolkit::Row]) -> J {
    r.iter().map(|r| r.0.iter().map(|(k, v)| json!([k, enc(v)])).collect::<J>()).collect()
}

pub fn pairs(v: &J) -> Vec<(&str, Value)> {
    v.as_object().unwrap().iter().map(|(k, v)| (k.as_str(), value(v))).collect()
}

/// 断った文は `{"err": 文}`(見本の `said` と同じ形)
pub fn said<T, E: std::fmt::Display>(r: Result<T, E>, show: impl Fn(T) -> J) -> J {
    r.map_or_else(|e| json!({"err": e.to_string()}), show)
}

/// 見本の表(`schema` の文と、表の名前 → [列, 行])で、手元DB を作る
pub fn make_tables(path: &Path, schema: &J, tables: &J) -> rusqlite::Connection {
    let conn = rusqlite::Connection::open(path).unwrap();
    for sql in list(schema) {
        conn.execute_batch(s(sql)).unwrap();
    }
    for (name, t) in tables.as_object().unwrap() {
        let marks = vec!["?"; list(&t[0]).len()].join(",");
        for row in list(&t[1]) {
            conn.execute(&format!("INSERT INTO {name} VALUES ({marks})"), rusqlite::params_from_iter(list(row).iter().map(value))).unwrap();
        }
    }
    conn
}

/// 答えの JSON の小数を、見本と同じ書き方(`{"f": …}`)に
pub fn enc_all(v: &J) -> J {
    match v {
        J::Number(n) if n.is_f64() => f(n.as_f64().unwrap()),
        J::Array(a) => a.iter().map(enc_all).collect(),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), enc_all(x))).collect()),
        other => other.clone(),
    }
}

/// 見本の表ぜんぶ(表の名前 → [作る文, 列の数, 行])で DB を作る
pub fn build_db(path: &Path, tables: &J) {
    let mut conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
    let tx = conn.transaction().unwrap();
    for (name, t) in tables.as_object().unwrap() {
        tx.execute_batch(s(&t[0])).unwrap();
        let marks = vec!["?"; t[1].as_u64().unwrap() as usize].join(",");
        for row in list(&t[2]) {
            tx.execute(&format!("INSERT INTO \"{name}\" VALUES ({marks})"), rusqlite::params_from_iter(list(row).iter().map(value))).unwrap();
        }
    }
    tx.commit().unwrap();
}

/// 見本の書き方の値を、ふつうの JSON へ
pub fn plain(v: &J) -> J {
    match v {
        J::Object(o) if o.len() == 1 && o.contains_key("f") => json!(float(v)),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), plain(x))).collect()),
        J::Array(a) => a.iter().map(plain).collect(),
        v => v.clone(),
    }
}

/// `<場所>` に続く道の区切りだけを `/` に
pub fn slashes(t: &str) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"<場所>[^ "',)(:]*"#).unwrap());
    PLACE.replace_all(t, |c: &regex::Captures<'_>| c[0].replace("\\\\", "/").replace('\\', "/")).into_owned()
}

/// 試すたびに変わる場所を `<場所>` に。Python の断りの文の中では、`\` が2つずつになっている
fn hide(t: &str, root: &Path) -> String {
    let root = root.display().to_string();
    t.replace(&root.replace('\\', "\\\\"), "<場所>").replace(&root, "<場所>").replace(&root.replace('\\', "/"), "<場所>")
}

/// 文字で書くファイルの行の終わりは、Windows では Python も exe も `\r\n`。見本は Linux で作ったので、そろえてから比べる
/// (Windows の上での1バイトずつの比べは `tests/test_exe_*.py` が、本物の Python と並べて行う)
pub fn lines(text: &str) -> String {
    if cfg!(windows) { text.replace("\r\n", "\n") } else { text.into() }
}

/// 答えの中の、試すたびに変わる場所を消す。`<場所>` に続く道の区切りは `/` にそろえる(見本は Linux で作るので)
pub fn placed(v: &J, root: &Path) -> J {
    match v {
        J::String(t) => json!(slashes(&hide(t, root))),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), placed(x, root))).collect()),
        J::Array(a) => a.iter().map(|x| placed(x, root)).collect(),
        v => v.clone(),
    }
}

/// 下にあるファイル → 中身の印
pub fn files(root: &Path, tops: &[&str]) -> J {
    json!(files_if(root, tops, |_| true))
}

/// `files` のうち、`wanted` が選んだ名前のもの
pub fn files_if(root: &Path, tops: &[&str], wanted: impl Fn(&str) -> bool) -> std::collections::BTreeMap<String, J> {
    let full = std::env::var_os("GOLDEN_FULL").is_some();
    let mut out = std::collections::BTreeMap::new();
    for top in tops {
        let mut dirs = vec![root.join(top)];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                let name = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                if !wanted(&name) {
                    continue;
                }
                let mut body = std::fs::read(&p).unwrap();
                // 目標CSV も文字で書く(見本CSV と集計CSV は、どの OS でも `\r\n` と決めて書くので、そのまま比べる)
                if [".html", ".json", "目標.csv"].iter().any(|end| name.ends_with(end)) {
                    body = String::from_utf8(body).map_or_else(|e| e.into_bytes(), |t| lines(&t).into_bytes());
                }
                let shown = if full { String::from_utf8_lossy(&body).into_owned() } else { hex(&<sha2::Sha256 as sha2::Digest>::digest(&body)[..8]) };
                out.insert(name, json!(shown));
            }
        }
    }
    out
}
