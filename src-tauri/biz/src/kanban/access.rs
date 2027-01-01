//! アクセス権限の表(梱包資材マスタ)。元: `kanban/access_control.py`。
//!
//! ほかのツールと同じ表を使う。ここから触るのは、この表だけ

use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::{json, Value as J};

use super::board::mode_name;
use super::desk::{SITE, VIEW, WAREHOUSE};
use super::line_names;
use super::lines::display_name;
use super::shared::{is_usable, kanban_tables_in, SharedDb, Soft};
use super::store::{as_json, Store};
use super::{text, NAME};
use crate::access_rights::{is_administrator, tokens, ADMINISTRATOR, TABLE_NAME};
use crate::log;
use crate::pyjson::{dumps, py_str};
use crate::pynum::{strip, Value};
use crate::pyos;
use crate::pystr::{casefold, close_match};

pub const COL_LOGIN: &str = "ログインID";
pub const COL_PC: &str = "PC名";
pub const COL_PERMISSION: &str = "権限";
pub const COL_ENABLED: &str = "有効";
pub const PERM_FIELD: &str = "mode:field";
pub const PERM_MATERIAL: &str = "mode:material";
pub const KNOWN: [&str; 2] = [PERM_FIELD, PERM_MATERIAL];

const DDL: &str = "CREATE TABLE \"アクセス権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT DEFAULT '', \"PC名\" TEXT DEFAULT '', \"権限\" TEXT NOT NULL, \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')";

/// この PC
#[derive(Clone, Debug, Default)]
pub struct Identity {
    pub login: String,
    pub pc: String,
}

/// このツールでの意味。知らない権限なら `None`
pub fn permission_label(code: &str) -> Option<&'static str> {
    match code {
        PERM_FIELD => Some("現場モード"),
        PERM_MATERIAL => Some("資材モード(このツールでは倉庫モード)"),
        _ => None,
    }
}

/// このツールの権限の打ち間違いらしければ、正しい字
pub fn near_known(code: &str) -> Option<&'static str> {
    let code = strip(code);
    if code.is_empty() || KNOWN.contains(&code) { None } else { close_match(&casefold(code), &KNOWN, 0.8) }
}

/// そこをアクセス権限の置き場所にしてよいか。だめなら、そのわけ
pub fn path_problem(path: &str) -> Option<String> {
    let text = strip(path);
    if text.is_empty() || text == "." {
        return Some("場所が空です。".into());
    }
    let target = &pyos::plain(text);
    let text = target.display();
    match std::fs::metadata(target) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Some(format!("ファイルではありません: {text}")),
        Err(e) if pyos::is_missing(&e) => return Some(format!("その場所が見つかりません: {text}")),
        Err(e) => return Some(format!("その場所を確かめられません: {text}({})", pyos::error_text(&e, target))),
    }
    if !is_usable(target) {
        return Some(format!("sqlite3 として開けません: {text}"));
    }
    match kanban_tables_in(target) {
        Err(why) => Some(format!("中の表を確かめられません: {text}({why})")),
        Ok((kanban, _)) if kanban.is_empty() => None,
        Ok(_) => Some(format!("看板マスタ(看板_LVC などがあるファイル)です: {text}\nアクセス権限は梱包資材マスタに置きます(ほかのツールと同じ表を使うため)。")),
    }
}

/// 表が無ければ作る。(使えるか, 一言)
pub fn ensure_table(db: &SharedDb) -> Result<(bool, String), String> {
    if let Some(why) = path_problem(&db.path) {
        return Ok((false, why));
    }
    match db.table_names().soft()? {
        Ok(names) if names.iter().any(|n| n == TABLE_NAME) => return Ok((true, String::new())),
        Ok(_) => {}
        Err(why) => return Ok((false, why)),
    }
    if !db.exists() {
        return Ok((false, format!("{} に書けないので {TABLE_NAME} を作れません", db.path)));
    }
    let done = db.execute(&[(DDL.into(), Vec::new())]).map_err(|e| e.to_string())?;
    if !done[0].ok {
        return Ok((false, format!("{TABLE_NAME} を作れませんでした: {}", done[0].error)));
    }
    log::info(NAME, &format!("梱包資材マスタに {TABLE_NAME} を作りました: {}", db.path));
    Ok((true, format!("梱包資材マスタに {TABLE_NAME} の表を作りました")))
}

// -------------------------------------------------------------------- この PC に何を許すか
/// 手元に覚えておく、前回読めた表と、前に当てた担当ライン
const CACHE: &str = "access_rules";
const APPLIED_LINE: &str = "access_line_applied";
/// 共有フォルダに届かないとき、読むのを待つ上限
const READ_LIMIT: Duration = Duration::from_secs(8);
const MODES: [&str; 3] = [SITE, WAREHOUSE, VIEW];

impl Identity {
    pub fn label(&self) -> String {
        let shown = |t: &str| if t.is_empty() { "(不明)".to_string() } else { t.into() };
        format!("{} @ {}", shown(&self.login), shown(&self.pc))
    }
}

fn need(mode: &str) -> Option<&'static str> {
    match mode {
        SITE => Some(PERM_FIELD),
        WAREHOUSE => Some(PERM_MATERIAL),
        _ => None,
    }
}

/// 表の1行
#[derive(Clone, Debug)]
pub struct Rule {
    no: J,
    login: String,
    pc: String,
    permission: String,
    enabled: bool,
    note: String,
}
impl Rule {
    fn of(row: &J) -> Self {
        let clean = |k: &str| if row[k].is_null() { String::new() } else { strip(&py_str(&row[k])).to_string() };
        Self { no: row["no"].clone(), login: clean("login_id"), pc: clean("pc_name"), permission: clean("permission"), enabled: row["enabled"] != false, note: clean("note") }
    }
    fn has_condition(&self) -> bool {
        !(self.login.is_empty() && self.pc.is_empty())
    }
    fn matches(&self, me: &Identity) -> bool {
        let same = |cell: &str, mine: &str| cell.is_empty() || casefold(cell) == casefold(mine);
        self.enabled && self.has_condition() && same(&self.login, &me.login) && same(&self.pc, &me.pc)
    }
    fn is_admin(&self) -> bool {
        tokens(&self.permission).into_iter().any(is_administrator)
    }
    fn meaning(&self) -> String {
        if let Some(label) = permission_label(&self.permission) {
            return label.into();
        }
        let parts: Vec<String> = tokens(&self.permission).into_iter().map(|token| {
            if is_administrator(token) {
                return "管理者(現場モード・倉庫モードの両方)".into();
            }
            if let Some(d) = line_names::by_official(token) {
                return format!("担当ライン「{}」{}", d.official, if line_names::supported(d) { "" } else { "(このツールに看板なし)" });
            }
            match line_names::hint(token) {
                clue if clue.is_empty() => format!("{token}: ほかのツールの権限"),
                clue => format!("{token}: 読みません({clue})"),
            }
        }).collect();
        if parts.is_empty() { "ほかのツールの権限(このツールでは使いません)".into() } else { parts.join(" / ") }
    }
    fn json(&self) -> J {
        let on = [("ID", &self.login), ("PC", &self.pc)].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(" かつ ");
        let meaning = self.meaning();
        json!({"no": self.no, "login_id": self.login, "pc_name": self.pc, "permission": self.permission, "enabled": self.enabled, "note": self.note,
               "condition": if on.is_empty() { "(条件なし ── 効きません)".into() } else { on },
               "meaning": meaning, "known": KNOWN.contains(&self.permission.as_str()) || self.is_admin() || meaning.contains("担当ライン")})
    }
}

/// この PC に許したこと
#[derive(Clone, Debug, Default)]
pub struct Grant {
    pub me: Identity,
    codes: Vec<&'static str>,
    matched: Vec<Rule>,
    has_master: bool,
    /// 既定(現場モードだけ)にしたわけ・前回の内容で決めているわけ
    pub reason: String,
    path: String,
    /// `fresh` いま読んだ / `cache` 前回の内容 / `none` 読めない
    source: &'static str,
    read_at: String,
    /// 表から決まった担当ライン
    pub line: String,
    lines_found: Vec<&'static str>,
    line_problem: String,
    ignored: Vec<String>,
    admin: bool,
    direct: Vec<&'static str>,
}
impl Grant {
    fn resolve(rules: &[Rule], me: &Identity) -> Self {
        let mut g = Self { me: me.clone(), codes: vec![PERM_FIELD], has_master: !rules.is_empty(), ..Self::default() };
        if rules.is_empty() {
            g.reason = format!("{TABLE_NAME} にまだ行がありません(どの端末も現場モードだけになります)");
            return g;
        }
        g.matched = rules.iter().filter(|r| r.matches(me)).cloned().collect();
        let direct: Vec<&'static str> = KNOWN.into_iter().filter(|k| g.matched.iter().any(|r| r.permission == *k)).collect();
        let admin = g.matched.iter().any(Rule::is_admin);
        if admin || !direct.is_empty() {
            g.codes = if admin { KNOWN.into() } else { direct.clone() };
            (g.admin, g.direct) = (admin, direct);
        } else {
            g.reason = format!("{TABLE_NAME} に {} の{}がありません(現場モードだけ使えます)", me.label(), if g.matched.is_empty() { "登録" } else { "、このツールのモードの行" });
        }
        g.decide_line();
        g
    }
    fn decide_line(&mut self) {
        let mut found: Vec<&'static line_names::LineName> = Vec::new();
        for token in self.matched.iter().filter(|r| !KNOWN.contains(&r.permission.as_str())).flat_map(|r| tokens(&r.permission)) {
            if KNOWN.contains(&token) || is_administrator(token) {
                continue;
            }
            if let Some(d) = line_names::by_official(token) {
                if !found.contains(&d) {
                    found.push(d);
                }
                continue;
            }
            let clue = line_names::hint(token);
            let text = if clue.is_empty() { token.into() } else { format!("{token}({clue})") };
            if !self.ignored.contains(&text) {
                self.ignored.push(text);
            }
        }
        self.lines_found = found.iter().map(|d| d.official).collect();
        let mut codes: Vec<&str> = Vec::new();
        for d in &found {
            if !codes.contains(&d.code) {
                codes.push(d.code);
            }
        }
        match found.first() {
            _ if codes.len() > 1 => self.line_problem = format!("この端末の行にラインが {} つあります({})。どちらか分からないので、担当ラインは決めません", codes.len(), self.lines_found.join("・")),
            Some(d) if !line_names::supported(d) => self.line_problem = format!("{} はこのツールに看板が無いラインなので、担当ラインにはしません", d.official),
            Some(d) => self.line = d.code.into(),
            None => {}
        }
    }

    pub fn allows(&self, mode: &str) -> bool {
        need(mode).is_none_or(|n| self.codes.contains(&n))
    }
    /// 使えるモードのうち、権限の要るもの(倉庫参照は、いつでも使える)
    pub fn labels(&self) -> Vec<&'static str> {
        [SITE, WAREHOUSE].into_iter().filter(|m| self.allows(m)).map(mode_name).collect()
    }
    pub fn startup_mode<'a>(&self, asked: &'a str) -> &'a str {
        if self.allows(asked) { asked } else { MODES.into_iter().find(|m| self.allows(m)).unwrap_or(VIEW) }
    }
    /// 起動の記録に残す1行
    pub(super) fn describe(&self) -> String {
        let (names, reason) = (self.labels(), if self.reason.is_empty() { String::new() } else { format!(" / {}", self.reason) });
        let said = match self.source { "fresh" => "いま読んだ", "cache" => "前回読めた内容", "none" => "読めない", _ => "" };
        let source = if said.is_empty() { String::new() } else { format!("({said}: {})", self.path) };
        format!("{} → {}{source}{reason}", self.me.label(), if names.is_empty() { "なし".into() } else { names.join("・") })
    }
    /// 表のラインについて、言うことがあれば
    pub(super) fn line_note(&self) -> Option<String> {
        let unread = if self.ignored.is_empty() { String::new() } else { format!("(読まなかった権限: {})", self.ignored.join("・")) };
        (!self.line_problem.is_empty() || !unread.is_empty()).then(|| format!("{}{unread}", if self.line_problem.is_empty() { "決まり" } else { &self.line_problem }))
    }
    pub fn how_to_allow(&self, mode: &str) -> String {
        let Some(need) = need(mode) else {
            return String::new();
        };
        let or = |t: &str, other: &str| if t.is_empty() { other.to_string() } else { t.into() };
        format!("{}を使うには、梱包資材マスタの「{TABLE_NAME}」に次の行を足してください(設定 → マスタ管理 → {TABLE_NAME}): ログインID = {} / PC名 = {} / 権限 = {need} / 有効 = 1", mode_name(mode),
                or(&self.me.login, "(空でPC名だけでもよい)"), or(&self.me.pc, "(空でIDだけでもよい)"))
    }
    /// 表から決まった担当ライン。読めていなければ空
    pub fn line_at_startup(&self) -> &str {
        if self.source == "none" { "" } else { &self.line }
    }
    /// 当てる担当ライン。前に当てたものと同じなら空(画面で変えたものを、開くたびに戻さない)
    pub fn line_to_apply(&self, store: &Store) -> String {
        let line = self.line_at_startup();
        if !line.is_empty() && store.get_meta(APPLIED_LINE).unwrap_or_default() == line { String::new() } else { line.into() }
    }
    pub fn json(&self) -> J {
        let modes: Vec<J> = MODES.into_iter().map(|m| {
            let (ok, needs) = (self.allows(m), need(m).unwrap_or(""));
            let via = if !needs.is_empty() && self.admin && !self.direct.contains(&needs) { ADMINISTRATOR } else { needs };
            json!({"key": m, "label": mode_name(m), "allowed": ok, "permission": needs, "via": if ok { via } else { "" }, "how": if ok { String::new() } else { self.how_to_allow(m) }})
        }).collect();
        json!({
            "login_id": self.me.login, "pc_name": self.me.pc, "label": self.me.label(), "codes": self.codes, "matched": self.matched.iter().map(Rule::json).collect::<Vec<_>>(), "has_master": self.has_master,
            "reason": self.reason, "path": self.path, "source": self.source, "read_at": self.read_at, "allowed_modes": MODES.into_iter().filter(|m| self.allows(m)).collect::<Vec<_>>(), "line": self.line,
            "line_label": display_name(&self.line), "lines_found": self.lines_found, "line_problem": self.line_problem, "ignored": self.ignored, "admin": self.admin, "modes": modes,
        })
    }
}

pub fn mark_line_applied(store: &Store, line: &str) {
    if let Err(e) = store.set_meta(APPLIED_LINE, line) {
        log::error(NAME, &format!("当てた担当ラインを覚えられませんでした\n{}", String::from(e)));
    }
}

/// 表を読む。(行, 表があるか)。`Err` の中は、読めなかったわけ(外側は、思わぬ失敗)
pub fn read_rules(db: &SharedDb) -> Result<Result<(Vec<Rule>, bool), String>, String> {
    if !db.exists() {
        return Ok(Err(format!("梱包資材マスタが見つかりません: {}", db.path)));
    }
    let cannot = |why: String| Ok(Err(format!("梱包資材マスタを読めません: {why}")));
    match db.table_names().soft()? {
        Ok(names) if names.iter().any(|n| n == TABLE_NAME) => {}
        Ok(_) => return Ok(Ok((Vec::new(), false))),
        Err(why) => return cannot(why),
    }
    let sql = format!("SELECT \"管理番号\" AS no, \"{COL_LOGIN}\" AS login_id, \"{COL_PC}\" AS pc_name, \"{COL_PERMISSION}\" AS permission, \"{COL_ENABLED}\" AS enabled, \"備考\" AS note FROM \"{TABLE_NAME}\" ORDER BY \"管理番号\"");
    let off = |v: &Value| *v != Value::Null && ["0", "false", "no", "n", "×", "x", "無効", "off"].contains(&casefold(strip(&v.py_str())).as_str());
    Ok(Ok(match db.select(&sql, &[]).soft()? {
        Ok(rows) => (rows.iter().map(|r| {
            let mut row = as_json(r);
            row["enabled"] = (!off(r.get("enabled"))).into();
            Rule::of(&row)
        }).collect(), true),
        Err(why) => return cannot(why),
    }))
}

/// この PC の権限。読めなければ前回の内容で、それも無ければ現場モードだけ
pub fn grant_for(db: &SharedDb, store: &Store, me: &Identity) -> Grant {
    let now = store.now().format("%Y/%m/%d %H:%M:%S").to_string();
    let (tx, rx) = channel();
    let (reader, sink) = (db.clone(), log::here());
    std::thread::spawn(move || {
        let read = || read_rules(&reader).and_then(|r| r);
        let _ = tx.send(match sink {
            Some(sink) => log::with(sink, read),
            None => read(),
        });
    });
    let got = rx.recv_timeout(READ_LIMIT).unwrap_or_else(|_| Err(format!("梱包資材マスタを {} 秒待っても読めませんでした", READ_LIMIT.as_secs())));
    let why = match got {
        Ok((rules, _)) => {
            let kept = json!({"path": db.path, "at": now, "rules": rules.iter().map(Rule::json).collect::<Vec<_>>()});
            if let Err(e) = store.set_meta(CACHE, &dumps(&kept)) {
                log::error(NAME, &format!("アクセス権限を手元に覚えられませんでした\n{}", String::from(e)));
            }
            return Grant { path: db.path.clone(), source: "fresh", read_at: now, ..Grant::resolve(&rules, me) };
        }
        Err(why) => why,
    };
    let kept: J = store.get_meta(CACHE).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    if kept["path"] != db.path.as_str() {
        return Grant { path: db.path.clone(), source: "none", reason: format!("{why}(読めないので現場モードだけ使えます)"), ..Grant::resolve(&[], me) };
    }
    let (rules, at) = (kept["rules"].as_array().into_iter().flatten().map(Rule::of).collect::<Vec<_>>(), text(&kept, "at"));
    let g = Grant::resolve(&rules, me);
    let note = format!("梱包資材マスタを読めないので、前回読めた内容({at})で判断しています: {why}");
    Grant { path: db.path.clone(), source: "cache", read_at: at, reason: if g.reason.is_empty() { note } else { format!("{note} / {}", g.reason) }, ..g }
}

/// 表の書き方で、効いていないもの
pub fn problems(rules: &[Rule], me: &Identity) -> Vec<String> {
    let mut out = Vec::new();
    let blank = rules.iter().filter(|r| !r.permission.is_empty() && !r.has_condition()).count();
    if blank > 0 {
        out.push(format!("ログインID も PC名 も空の行が {blank} 件あります(全員への許可になるので効きません)。どちらか一方でも埋めれば効きます ── この端末なら ログインID = {} / PC名 = {}", me.login, me.pc));
    }
    let typos: Vec<String> = rules.iter().filter_map(|r| Some(format!("管理番号 {}: {} → {} のことですか?", py_str(&r.no), r.permission, near_known(&r.permission)?))).collect();
    if !typos.is_empty() {
        out.push(format!("このツールの権限の打ち間違いかもしれません(効いていません): {}", typos.join(" / ")));
    }
    let mut wrong = Vec::new();
    // (ログインID と PC名 の組, 出す字, 見つけたライン)
    type Pair<'a> = ((String, String), String, Vec<&'static line_names::LineName>);
    let mut pairs: Vec<Pair> = Vec::new();
    for r in rules.iter().filter(|r| r.enabled && !KNOWN.contains(&r.permission.as_str())) {
        for token in tokens(&r.permission) {
            let mistake = line_names::check(token);
            if !mistake.is_empty() {
                wrong.push(format!("管理番号 {}: {mistake}", py_str(&r.no)));
            }
            let Some(d) = line_names::by_official(token).filter(|_| r.has_condition()) else {
                continue;
            };
            let key = (casefold(&r.login), casefold(&r.pc));
            let at = pairs.iter().position(|p| p.0 == key).unwrap_or_else(|| {
                let shown = |t: &str| if t.is_empty() { "(空)".to_string() } else { t.into() };
                pairs.push((key, format!("{} / {}", shown(&r.login), shown(&r.pc)), Vec::new()));
                pairs.len() - 1
            });
            if !pairs[at].2.iter().any(|x| x.code == d.code) {
                pairs[at].2.push(d);
            }
        }
    }
    if !wrong.is_empty() {
        out.push(format!("ライン名として読まない書き方があります(担当ラインになりません): {}", wrong.join(" / ")));
    }
    let twice: Vec<String> = pairs.into_iter().filter(|p| p.2.len() > 1).map(|(_, who, lines)| {
        let mut names: Vec<&str> = lines.iter().map(|d| d.official).collect();
        names.sort();
        format!("{who}: {}", names.join("・"))
    }).collect();
    if !twice.is_empty() {
        out.push(format!("同じ ログインID・PC名 にラインが 2 つ以上あります(担当ラインを決めません): {}", twice.join(" / ")));
    }
    out
}
