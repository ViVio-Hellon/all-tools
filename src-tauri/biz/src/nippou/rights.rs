//! この端末のアクセス権限(元: `services/access_rights.py`)
//!
//! 表は3つのマスタの順に探す。読めなかったときは、前に読めた結果のまま使う

use std::sync::{Arc, Mutex};

use serde_json::{json, Value as J};

use super::conf::Conf;
use super::work::Work;
use crate::access_bridge::{failed_to_read, import_table, is_sqlite, Runner, TextRow};
use crate::access_rights::{decide, inspect, should_apply, Decision, Finding, Identity, TABLE_NAME};
use crate::connection::file_state;
use crate::line_names::{label, upgrade_key};
use crate::log;
use crate::pynum::Value;
use crate::pystr::fold;
use crate::pyos;
use crate::source_db::Copier;
use crate::sqlite_toolkit::Row;

const NAME: &str = "nippou.services.access_rights";
pub const UNREAD: &str = "アクセス権限の表を読めませんでした";

/// この PC の名乗り
pub fn identity() -> Identity {
    let named = |n: &str| std::env::var(n).ok().filter(|t| !t.is_empty());
    Identity { login: named("USERNAME").or_else(pyos::user_name).unwrap_or_default(), pc: pyos::host_name(), office: office_name() }
}

#[cfg(not(windows))]
fn office_name() -> String {
    String::new()
}

/// Office に登録した名前(レジストリ)
#[cfg(windows)]
fn office_name() -> String {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(root: isize, key: *const u16, name: *const u16, flags: u32, kind: *mut u32, data: *mut u16, size: *mut u32) -> i32;
    }
    const CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const TEXT: u32 = 0x0002;
    let wide = |t: &str| t.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, name, mut buf) = (wide(r"Software\Microsoft\Office\Common\UserInfo"), wide("UserName"), [0u16; 512]);
    let mut size = std::mem::size_of_val(&buf) as u32;
    // 渡すのは、この中で生きている領域とその大きさだけ
    let done = unsafe { RegGetValueW(CURRENT_USER, key.as_ptr(), name.as_ptr(), TEXT, std::ptr::null_mut(), buf.as_mut_ptr(), &mut size) };
    if done != 0 {
        return String::new();
    }
    String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or(&[]))
}

/// 読んだ結果
#[derive(Clone, Default)]
pub struct Status {
    pub decision: Decision,
    pub identity: Identity,
    pub source: String,
    pub problem: String,
    pub applied: String,
    pub findings: Vec<Finding>,
    pub checked: usize,
}

impl Status {
    pub fn summary(&self) -> String {
        if self.problem.is_empty() { self.decision.summary() } else { self.problem.clone() }
    }
    pub fn all_tabs(&self) -> bool {
        self.checked == 0 || self.decision.full_access || self.decision.admin
    }
    pub fn json(&self) -> J {
        let d = &self.decision;
        let rows: Vec<String> = d.rows.iter().map(|r| format!("{}行目({} = {}、権限 = {})", r.number, r.matched_by, r.matched_value, r.rights)).collect();
        json!({"admin": d.admin, "full_access": d.full_access, "all_tabs": self.all_tabs(), "line": d.line.unwrap_or(""), "number": d.number, "lines": d.lines, "rows": rows, "ignored": d.ignored,
            "identity": self.identity.describe(), "source": self.source, "problem": if self.problem.is_empty() { &d.problem } else { &self.problem }, "summary": self.summary(), "applied": self.applied,
            "findings": self.findings.iter().map(Finding::describe).collect::<Vec<_>>(), "checked": self.checked})
    }
}

/// 表の中身・どこの表か・読めなかったわけ
type Found = (Vec<Row>, String, String);

fn rows_of(rows: Vec<TextRow>) -> Vec<Row> {
    rows.into_iter().map(|r| Row(r.into_iter().map(|(k, v)| (k, Value::Text(v))).collect())).collect()
}

fn read(conf: &Conf, copier: &Copier, me: &Identity) -> Found {
    let (mut looked, mut first, mut unread): (Vec<&str>, Option<Found>, Vec<String>) = (vec![], None, vec![]);
    for (name, path) in [("伝送用ファイル", conf.transmission()), ("梱包資材マスタ", conf.material()), ("VC計算マスタ", conf.vc_master())] {
        match file_state(&path) {
            Ok(true) => looked.push(name),
            Ok(false) => continue,
            Err(e) => {
                unread.push(format!("{name}: {e}"));
                continue;
            }
        }
        let table = if is_sqlite(&path) {
            match copier.list_tables(&path) {
                Ok(names) => names.into_iter().find(|n| fold(n) == fold(TABLE_NAME)),
                Err(e) => {
                    log::warn(NAME, &format!("表の一覧を読めませんでした: {}: {e}", path.display()));
                    unread.push(format!("{name}: {e}"));
                    continue;
                }
            }
        } else {
            Some(TABLE_NAME.into())
        };
        let Some(table) = table else { continue };
        let done = import_table(copier, &Runner::default(), &path, &table, "", false);
        let failed = failed_to_read(&path, &done);
        match done {
            Ok(rows) => {
                let found = (rows_of(rows), format!("{name} の {table}"), String::new());
                if !found.0.is_empty() && !decide(&found.0, me).rows.is_empty() {
                    if !unread.is_empty() {
                        break;
                    }
                    return found;
                }
                first = first.or(Some(found));
            }
            Err(e) => {
                log::info(NAME, &format!("アクセス権限を読めませんでした({name}): {e}"));
                if failed {
                    unread.push(format!("{name}: {e}"));
                }
            }
        }
    }
    if !unread.is_empty() {
        return (vec![], String::new(), format!("{UNREAD}({})", unread.join(" / ")));
    }
    first.unwrap_or_else(|| {
        let at = if looked.is_empty() { "マスタのファイル".into() } else { looked.join("・") };
        (vec![], String::new(), format!("{at} に「{TABLE_NAME}」の表がありません(または読めません)"))
    })
}

/// 最後に読んだ結果
#[derive(Default)]
pub struct Rights(Mutex<Option<Arc<Status>>>);

impl Rights {
    fn seen(&self) -> Option<Arc<Status>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn keep(&self, status: Status) -> Status {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(status.clone()));
        status
    }

    pub fn current(&self, me: &Identity) -> Status {
        self.seen().map_or_else(|| Status { identity: me.clone(), problem: "アクセス権限はまだ読んでいません(「読み直す」で読みます)".into(), ..Default::default() }, |s| (*s).clone())
    }
    /// 表でラインが決まらなかったわけ
    pub fn gate_reason(&self) -> String {
        self.seen().filter(|s| s.decision.line.is_none()).map_or_else(String::new, |s| format!("アクセス権限の表では決まりませんでした: {}", s.summary()))
    }
    pub fn is_admin(&self) -> bool {
        self.seen().is_some_and(|s| s.decision.admin)
    }
    /// 管理者用の画面も出してよいか
    pub fn all_tabs(&self) -> bool {
        self.seen().is_none_or(|s| s.all_tabs())
    }

    pub fn load(&self, conf: &Conf, copier: &Copier, me: &Identity) -> Status {
        let (rows, source, problem) = read(conf, copier, me);
        if problem.starts_with(UNREAD) {
            log::warn(NAME, &format!("{problem}(前に読めた結果のまま。次に読み直します)"));
            if let Some(before) = self.seen().filter(|s| s.checked > 0) {
                return self.keep(Status { identity: me.clone(), problem: format!("{problem}。前に読めた結果のまま使っています"), applied: String::new(), ..(*before).clone() });
            }
        }
        let (decision, findings) = if rows.is_empty() { Default::default() } else { (decide(&rows, me), inspect(&rows)) };
        if !findings.is_empty() {
            log::warn(NAME, &format!("アクセス権限の表に気になる行が{}行あります: {}", findings.len(), findings.iter().map(Finding::describe).collect::<Vec<_>>().join(" / ")));
        }
        self.keep(Status { decision, identity: me.clone(), source, problem, applied: String::new(), findings, checked: rows.len() })
    }

    /// 読み直して、表のラインが前に当てたものと違えば、この端末に当てる
    pub fn apply(&self, conf: &Conf, copier: &Copier, me: &Identity, work: &mut Work) -> Status {
        let mut status = self.load(conf, copier, me);
        let d = &status.decision;
        let (key, last) = (d.applied_key(), upgrade_key(&conf.text_as_is("access_rights_line")));
        if let Some(line) = d.line.filter(|_| should_apply(&key, &last)) {
            let kept = if work.recall.active {
                (work.terminal_line, work.terminal_sub) = (line.into(), d.number.clone());
                conf.keep(&[("terminal_line", json!(line)), ("terminal_maru_sub", json!(d.number))])
            } else {
                work.set_terminal_line(conf, line, &d.number).is_ok()
            };
            let mut told = format!("アクセス権限の表({})から、この端末のラインを {} にしました", status.source, label(line, &d.number));
            if !(kept && conf.keep(&[("access_rights_line", json!(key))])) {
                told += "(覚えられませんでした。次の起動でもう一度当てます)";
            }
            log::info(NAME, &told);
            status.applied = told;
            return self.keep(status);
        }
        if !d.rows.is_empty() || !status.problem.is_empty() || !d.problem.is_empty() {
            log::info(NAME, &format!("アクセス権限: {}({})", status.summary(), me.describe()));
        }
        status
    }
}
