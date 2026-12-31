//! アクセス権限の表と、この端末のライン(元: `calendar_app/access_control.py` )

use std::collections::BTreeSet;

use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::local::Local;
use super::store::{exec, find, Sql};
use crate::calendar_source_db::{Source, SourceConnection};
use crate::log;
use crate::pynum::{strip, Value};
use crate::pystr::{casefold, close_match, nfkc};
use crate::sqlite_toolkit::Row;

const NAME: &str = "access_control";
pub const TABLE: &str = "アクセス権限";
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS \"アクセス権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT DEFAULT '', \
\"PC名\" TEXT DEFAULT '', \"権限\" TEXT NOT NULL, \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')";
/// ラインの名前(画面に並べる順)
pub const ALL_LINES: [&str; 9] = ["コイル", "LVC", "HVC", "機側", "L-1", "AIM", "NS1", "大板小板", "作業長"];
/// 決まりが2つ以上のラインに合うときに選ぶ順
pub const LINES: [&str; 9] = ["作業長", "コイル", "HVC", "機側", "LVC", "L-1", "AIM", "NS1", "大板小板"];
const DISABLED: [&str; 8] = ["0", "false", "no", "n", "×", "x", "無効", "off"];

fn text(v: &Value) -> String {
    if *v == Value::Null { String::new() } else { strip(&v.py_str()).into() }
}
fn enabled(v: &Value) -> bool {
    !DISABLED.contains(&casefold(&text(v)).as_str())
}

/// 共有のマスタに表が無ければ作る
pub fn ensure_table(source: &SourceConnection) -> Source<()> {
    if !source.has_table(TABLE)? {
        source.execute(SCHEMA, &[])?;
        log::info(NAME, &format!("取り込み元に {TABLE} 表を作りました"));
    }
    Ok(())
}

/// 手元の写しを入れ替える
pub fn import(conn: &Connection, rows: &[Row]) -> Sql<usize> {
    exec(conn, &format!("DELETE FROM \"{TABLE}\""), &[])?;
    let mut n = 0;
    for row in rows {
        let right = text(row.get("権限"));
        if right.is_empty() {
            continue;
        }
        exec(conn, &format!("INSERT INTO \"{TABLE}\" (\"管理番号\",\"ログインID\",\"PC名\",\"権限\",\"有効\",\"備考\") VALUES (?,?,?,?,?,?)"),
             &[row.get("管理番号").clone(), text(row.get("ログインID")).into(), text(row.get("PC名")).into(), right.into(),
               Value::Int(enabled(row.get("有効")).into()), text(row.get("備考")).into()])?;
        n += 1;
    }
    Ok(n)
}

struct Rule {
    login: String,
    pc: String,
    right: String,
    enabled: bool,
}

fn rules(conn: &Connection) -> Vec<Rule> {
    let rows = find(conn, &format!("SELECT \"ログインID\", \"PC名\", \"権限\", \"有効\" FROM \"{TABLE}\" ORDER BY \"管理番号\""), &[]).unwrap_or_default();
    rows.iter().map(|r| Rule { login: text(r.get("ログインID")), pc: text(r.get("PC名")), right: text(r.get("権限")), enabled: enabled(r.get("有効")) }).collect()
}

/// この端末に許されたライン(決まりが無ければ空)
pub struct Grant {
    login: String,
    pc: String,
    pub lines: Vec<&'static str>,
    has_table: bool,
}

pub fn resolve(conn: &Connection, login: &str, pc: &str) -> Grant {
    let rules = rules(conn);
    let same = |cell: &str, mine: &str| cell.is_empty() || casefold(cell) == casefold(mine);
    let hit = |r: &&Rule| r.enabled && !(r.login.is_empty() && r.pc.is_empty()) && same(&r.login, login) && same(&r.pc, pc);
    let rights: Vec<&str> = rules.iter().filter(hit).map(|r| r.right.as_str()).collect();
    let there = || find(conn, "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", &[TABLE.into()]).is_ok_and(|r| !r.is_empty());
    Grant { login: login.into(), pc: pc.into(), lines: LINES.into_iter().filter(|n| rights.contains(n)).collect(), has_table: !rules.is_empty() || there() }
}

fn or<'a>(t: &'a str, none: &'a str) -> &'a str {
    if t.is_empty() { none } else { t }
}

impl Grant {
    pub fn managed(&self) -> bool {
        !self.lines.is_empty()
    }
    pub fn fixed(&self) -> bool {
        self.lines.len() == 1
    }
    pub fn allows(&self, line: &str) -> bool {
        self.lines.contains(&line)
    }
    pub fn label(&self) -> String {
        format!("{} @ {}", or(&self.login, "(不明)"), or(&self.pc, "(不明)"))
    }

    fn explain(&self) -> String {
        let me = self.label();
        if self.fixed() {
            return format!("この端末({me})は、アクセス権限で「{}」に固定されています。ほかのラインにするには、マスタ管理の「アクセス権限」を直してください(管理者パスワードが要ります)。", self.lines[0]);
        }
        if self.managed() {
            return format!("この端末({me})は、アクセス権限で「{}」のどれかに限られます。この中で切り替えるにも管理者パスワードが要ります。ほかのラインは選べません。", self.lines.join("・"));
        }
        let head = if self.has_table { format!("アクセス権限にこの端末({me})のラインの登録がありません。") } else { "アクセス権限の表がまだ取り込まれていません。".into() };
        format!("{head}いまは管理者パスワードで切り替えます。マスタ管理の「アクセス権限」に、ログインID = {} / PC名 = {} / 権限 = ライン名 の行を足すと、この端末はそのラインに固定されます。",
                or(&self.login, "(空でPC名だけでもよい)"), or(&self.pc, "(空でIDだけでもよい)"))
    }

    pub fn to_json(&self) -> J {
        json!({"login_id": self.login, "pc_name": self.pc, "label": self.label(), "lines": self.lines, "managed": self.managed(), "fixed": self.fixed(),
               "has_table": self.has_table, "explain": self.explain()})
    }
}

/// 表の、直したほうがよいところ
pub fn problems(conn: &Connection) -> Vec<String> {
    let (rules, mut out) = (rules(conn), Vec::new());
    let is_line = |t: &str| ALL_LINES.contains(&t);
    let codes: BTreeSet<&str> = rules.iter().map(|r| r.right.as_str()).filter(|r| !(r.is_empty() || is_line(r) || r.contains(':'))).collect();
    let near: Vec<String> = codes.into_iter().filter_map(|code| {
        let folded = nfkc(code);
        let folded = strip(&folded);
        let guess = if is_line(folded) { Some(folded) } else { close_match(folded, &ALL_LINES, 0.5) };
        guess.map(|g| format!("{code} → {g} のことですか?"))
    }).collect();
    if !near.is_empty() {
        out.push(format!("ライン名に近いが一致しない権限があります(このツールでは効きません): {}", near.join(", ")));
    }
    let blank = rules.iter().filter(|r| is_line(&r.right) && r.login.is_empty() && r.pc.is_empty()).count();
    if blank > 0 {
        out.push(format!("ログインID も PC名 も空のライン権限が {blank} 件あります(全員への許可になるので効かせていません)。"));
    }
    out
}

/// 表で決まっているラインに合わせる。変えたら (前のライン, いまのライン)
pub fn enforce(conn: &Connection, local: &Local) -> Result<Option<(String, &'static str)>, String> {
    let (grant, now) = (resolve(conn, &local.boot.login, &local.boot.pc), local.my_line());
    let Some(line) = grant.lines.first().copied().filter(|_| !grant.allows(&now)) else {
        return Ok(None);
    };
    local.save_line(line)?;
    log::info(NAME, &format!("アクセス権限に合わせてラインを変えました: {} → {line} ({})", or(&now, "(未設定)"), grant.label()));
    Ok(Some((now, line)))
}
