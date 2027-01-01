//! アクセス権限の表の読み方(土5。元: `tools/nippou/nippou/logic/access_rights.py`)。
//!
//! 表は渡してもらう。名前(ログイン名・PC名)は、返す文のほかには残さない

use crate::line_names::{check, hint, label, read};
use crate::pynum::{strip, Value};
use crate::pystr::fold;
use crate::sqlite_toolkit::Row;

pub const TABLE_NAME: &str = "アクセス権限";
const RIGHTS_COLUMN: &str = "権限";
pub const ADMINISTRATOR: &str = "Administrator";
pub const FULL_ACCESS: &str = "mode:fullaccess";
const LOGIN_COLUMNS: [&str; 11] = ["ログインid", "ログイン名", "ログオンid", "ユーザーid", "ユーザー名", "ユーザid", "ユーザ名", "userid",
    "username", "login", "loginid"];
const PC_COLUMNS: [&str; 9] = ["pc名", "pc", "コンピュータ名", "コンピューター名", "端末名", "端末", "computername", "hostname", "pcname"];
const OFF: [&str; 10] = ["0", "false", "no", "off", "いいえ", "無効", "×", "✕", "x", "n"];

fn fold_value(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { fold(&v.py_str()) }
}
/// `str(値 or "").strip()`
fn cell(row: &Row, column: Option<&str>) -> String {
    column.map_or_else(String::new, |c| strip(&row.get(c).text_or_empty()).into())
}

pub fn is_administrator(text: &str) -> bool {
    fold(text) == "administrator"
}
pub fn is_full_access(text: &str) -> bool {
    fold(text).replace(' ', "") == FULL_ACCESS
}

/// 権限の欄を語に分ける
pub fn tokens(text: &str) -> Vec<&str> {
    text.split([',', '\u{3001}', '/', '\u{ff0f}', '\u{30fb}', ';', '\u{ff1b}']).map(strip).filter(|t| !t.is_empty()).collect()
}

fn column<'a>(row: &'a Row, names: &[&str]) -> Option<&'a str> {
    row.0.iter().map(|(n, _)| n.as_str()).find(|n| names.contains(&fold(n).as_str()))
}

/// 「権限」の列
pub fn rights_column<'a>(mut names: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    names.find(|n| fold(n) == fold(RIGHTS_COLUMN))
}

/// 「有効」の欄。空は有効
pub fn is_valid(v: &Value) -> bool {
    !OFF.contains(&fold_value(v).as_str())
}

/// このPC
#[derive(Debug, Clone, Default)]
pub struct Identity {
    pub login: String,
    pub pc: String,
    pub office: String,
}

impl Identity {
    fn same(cell: &str, mine: &[&str]) -> bool {
        let text = fold(cell);
        let tail = text.rsplit('\\').next().unwrap_or("");
        !text.is_empty() && mine.iter().map(|m| fold(m)).any(|m| !m.is_empty() && (m == text || m == tail))
    }
    pub fn is_login(&self, cell: &str) -> bool {
        Self::same(cell, &[&self.login, &self.office])
    }
    pub fn is_pc(&self, cell: &str) -> bool {
        Self::same(cell, &[&self.pc])
    }
    pub fn matches(&self, cell: &str) -> bool {
        self.is_login(cell) || self.is_pc(cell)
    }
    fn is_unknown(&self) -> bool {
        [&self.login, &self.pc, &self.office].iter().all(|v| fold(v).is_empty())
    }
    pub fn describe(&self) -> String {
        [("ログイン名", &self.login), ("PC名", &self.pc), ("Officeのユーザー名", &self.office)].iter()
            .filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(" / ")
    }
}

/// 当たった行
#[derive(Debug, Clone, PartialEq)]
pub struct RightsRow {
    pub number: usize,
    pub matched_by: String,
    pub matched_value: String,
    pub rights: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Decision {
    pub admin: bool,
    pub full_access: bool,
    pub line: Option<&'static str>,
    pub number: String,
    pub lines: Vec<String>,
    pub rows: Vec<RightsRow>,
    pub ignored: Vec<String>,
    pub problem: String,
}

impl Decision {
    fn problem(text: String) -> Self {
        Self { problem: text, ..Default::default() }
    }
    /// 前に当てたラインと同じかを見る鍵
    pub fn applied_key(&self) -> String {
        match self.line {
            None => String::new(),
            Some(l) if self.number.is_empty() => l.into(),
            Some(l) => format!("{l}:{}", self.number),
        }
    }
    pub fn summary(&self) -> String {
        let mut text = self.problem.clone();
        if text.is_empty() {
            let mut parts = Vec::new();
            parts.extend(self.line.map(|l| format!("ライン {}", label(l, &self.number))));
            parts.extend(self.admin.then(|| ADMINISTRATOR.to_string()));
            parts.extend(self.full_access.then(|| FULL_ACCESS.to_string()));
            text = if parts.is_empty() { "ラインの指定なし".into() } else { parts.join("・") };
        }
        if !self.rows.is_empty() && !self.ignored.is_empty() {
            text += &format!("(読まなかった権限: {})", self.ignored.join("・"));
        }
        text
    }
}

struct Columns<'a> {
    rights: &'a str,
    login: Option<&'a str>,
    pc: Option<&'a str>,
    valid: Option<&'a str>,
}

fn columns(row: &Row) -> Option<Columns<'_>> {
    Some(Columns { rights: column(row, &[RIGHTS_COLUMN])?, login: column(row, &LOGIN_COLUMNS), pc: column(row, &PC_COLUMNS),
                   valid: column(row, &["有効"]) })
}

/// この行がこのPCのものなら (当たった列, 当たった値)
fn hit(row: &Row, me: &Identity, at: &Columns) -> Option<(String, String)> {
    if at.login.is_none() && at.pc.is_none() {
        return row.0.iter().find(|(n, v)| n != at.rights && *v != Value::Null && me.matches(&v.py_str()))
            .map(|(n, v)| (n.clone(), strip(&v.py_str()).into()));
    }
    let mut used = Vec::new();
    for (col, is_login) in [(at.login, true), (at.pc, false)] {
        let text = cell(row, col);
        if text.is_empty() {
            continue;
        }
        if !(if is_login { me.is_login(&text) } else { me.is_pc(&text) }) {
            return None;
        }
        used.push((col.unwrap_or(""), text));
    }
    if used.is_empty() {
        return None;
    }
    let join = |parts: Vec<&str>, by: &str| parts.join(by);
    Some((join(used.iter().map(|u| u.0).collect(), "・"), join(used.iter().map(|u| u.1.as_str()).collect(), " / ")))
}

fn push_new(list: &mut Vec<String>, text: String) {
    if !list.contains(&text) {
        list.push(text);
    }
}

/// 表とこのPCから、管理者か・ラインは何かを決める
pub fn decide(rows: &[Row], me: &Identity) -> Decision {
    let Some(first) = rows.first() else {
        return Decision::problem(format!("{TABLE_NAME} の表に行がありません"));
    };
    let Some(at) = columns(first) else {
        return Decision::problem(format!("{TABLE_NAME} の表に「{RIGHTS_COLUMN}」の列がありません"));
    };
    if me.is_unknown() {
        return Decision::problem("このPCのログイン名・PC名が分かりません".into());
    }
    let mut out = Decision::default();
    let mut found: Vec<(&'static str, String)> = Vec::new();
    let mut notes = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        if at.valid.is_some_and(|c| !is_valid(row.get(c))) {
            continue;
        }
        let Some((by, value)) = hit(row, me, &at) else {
            continue;
        };
        let rights = cell(row, Some(at.rights));
        for token in tokens(&rights) {
            if is_administrator(token) {
                out.admin = true;
                continue;
            }
            if is_full_access(token) {
                out.full_access = true;
                continue;
            }
            let reading = read(token);
            if !reading.code.is_empty() {
                if !reading.problem.is_empty() {
                    push_new(&mut notes, reading.problem);
                } else if !found.contains(&(reading.code, reading.number.clone())) {
                    found.push((reading.code, reading.number));
                }
                continue;
            }
            let clue = hint(token);
            push_new(&mut out.ignored, if !clue.is_empty() {
                format!("{token}({clue})")
            } else if !check(token).is_empty() {
                format!("{token}(中板3 のように続けて書きます)")
            } else {
                token.into()
            });
        }
        out.rows.push(RightsRow { number: i + 1, matched_by: by, matched_value: value, rights });
    }
    if out.rows.is_empty() {
        return Decision::problem(format!("{TABLE_NAME} の表に、このPC({})の行がありません", me.describe()));
    }
    out.lines = found.iter().map(|(c, n)| format!("{c}{n}")).collect();
    match found.as_slice() {
        [] if !notes.is_empty() => out.problem = notes.join("・") + "(ラインは決めません)",
        [] => {}
        [(code, number)] => (out.line, out.number) = (Some(*code), number.clone()),
        more => out.problem = format!("このPCの行にラインが{}つあります({})。どちらか分からないので、ラインは自動では決めません",
                                      more.len(), out.lines.join("・")),
    }
    out
}

/// 表の直すところ
#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub number: usize,
    pub key: String,
    pub message: String,
}

impl Finding {
    pub fn describe(&self) -> String {
        if self.key.is_empty() { format!("{}行目: {}", self.number, self.message) } else { format!("管理番号 {}: {}", self.key, self.message) }
    }
}

type Hit = (usize, String, String);

pub fn inspect(rows: &[Row]) -> Vec<Finding> {
    let Some(at) = rows.first().and_then(columns) else {
        return Vec::new();
    };
    let key_col = column(&rows[0], &["管理番号"]);
    let mut found = Vec::new();
    let mut by_pair: Vec<([String; 2], Vec<Hit>)> = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let (number, key) = (i + 1, cell(row, key_col));
        let mut add = |message: String| found.push(Finding { number, key: key.clone(), message });
        let rights = row.get(at.rights).text_or_empty();
        for token in tokens(&rights) {
            let mistake = check(token);
            if !mistake.is_empty() {
                add(format!("権限: {mistake}"));
            }
        }
        if (at.login.is_some() || at.pc.is_some()) && cell(row, at.login).is_empty() && cell(row, at.pc).is_empty() {
            add("ログインIDもPC名も空なので、どのPCの行にもなりません".into());
        }
        if at.valid.is_some_and(|c| !is_valid(row.get(c))) {
            continue;
        }
        let pair = [at.login, at.pc].map(|c| c.map_or_else(String::new, |c| fold_value(row.get(c))));
        for reading in tokens(&rights).into_iter().map(read).filter(|r| !r.code.is_empty() && r.problem.is_empty()) {
            let hit = (number, key.clone(), format!("{}{}", reading.code, reading.number));
            match by_pair.iter_mut().find(|(p, _)| *p == pair) {
                Some((_, hits)) => hits.push(hit),
                None => by_pair.push((pair.clone(), vec![hit])),
            }
        }
    }
    for (_, hits) in by_pair {
        let mut distinct: Vec<&str> = hits.iter().map(|h| h.2.as_str()).collect();
        distinct.sort();
        distinct.dedup();
        if distinct.len() > 1 {
            let places: Vec<String> = hits.iter().map(|(n, k, _)| if k.is_empty() { format!("{n}行目") } else { format!("管理番号 {k}") }).collect();
            let message = format!("同じログインID・PC名にラインが{}つあります({}、{})── どちらか分からないので決めません",
                                  distinct.len(), distinct.join("・"), places.join("・"));
            found.push(Finding { number: hits[0].0, key: hits[0].1.clone(), message });
        }
    }
    found.sort_by_key(|f| f.number);
    found
}

/// 表のラインを、この端末に当てるか(前に当てたものと違うときだけ)
pub fn should_apply(decided: &str, last_applied: &str) -> bool {
    !decided.is_empty() && decided != last_applied
}
