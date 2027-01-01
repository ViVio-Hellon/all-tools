//! この端末の、いまの作業(元: `work_context.py`)

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use super::conf::Conf;
use super::entry::around::Anchor;
use super::entry::clock::{date_text, Clock};
use super::entry::screen::Recall;
use super::rights::Rights;
use super::shift::ShiftRow;
use super::store::Key;
use crate::line_names::{upgrade, LINE_NAMES, NUMBERS};

const MARU: &str = "中板";
/// 日勤だけのライン
pub const DAY_SHIFT_LINES: [&str; 3] = ["バランサー", "中板", "トット"];

#[derive(Clone)]
pub struct Work {
    pub line: String,
    pub maru_sub: String,
    pub recall: Recall,
    pub last_autosave: Option<NaiveDateTime>,
    pub admin: bool,
    pub master_edit: bool,
    /// 最後に見た時計の(ライン・報告日・直)
    seen: (String, String, String),
    pub anchor: Anchor,
    pub terminal_line: String,
    pub terminal_sub: String,
    pub from_settings: bool,
    /// 実績の画面で見ているライン
    pub records_line: String,
}

fn sub_of(line: &str, sub: &str) -> String {
    if line == MARU && NUMBERS.contains(&sub) { sub.into() } else { String::new() }
}

/// 設定にある、この端末のライン
pub fn stored_line(conf: &Conf) -> String {
    upgrade(&conf.text_as_is("terminal_line"))
}

pub fn decided(conf: &Conf) -> bool {
    LINE_NAMES.contains(&stored_line(conf).as_str())
}

impl Work {
    pub fn from_settings(conf: &Conf) -> Self {
        let first = LINE_NAMES[0].to_string();
        let mut out = Self {
            line: first.clone(), maru_sub: String::new(), recall: Recall::default(), last_autosave: None, admin: false, master_edit: false, seen: Default::default(), anchor: Anchor::default(),
            terminal_line: first, terminal_sub: String::new(), from_settings: false, records_line: String::new(),
        };
        out.adopt_stored(conf);
        out
    }

    /// 起動のあとで設定にラインが入ったら、それに合わせる
    pub fn adopt_stored(&mut self, conf: &Conf) {
        if self.from_settings {
            return;
        }
        let line = stored_line(conf);
        if !LINE_NAMES.contains(&line.as_str()) {
            return;
        }
        let (sub, other) = (sub_of(&line, &conf.text_as_is("terminal_maru_sub")), self.line != self.terminal_line);
        (self.terminal_line, self.terminal_sub) = (line, sub);
        if !other {
            self.return_to_terminal();
        }
        self.from_settings = true;
    }

    /// 設定に覚えられなければ、そのわけ
    pub fn set_terminal_line(&mut self, conf: &Conf, line: &str, sub: &str) -> Result<(), String> {
        (self.terminal_line, self.terminal_sub) = (line.into(), sub_of(line, sub));
        self.return_to_terminal();
        self.from_settings = true;
        conf.try_keep(&[("terminal_line", json!(line)), ("terminal_maru_sub", json!(self.terminal_sub))])
    }

    pub fn return_to_terminal(&mut self) {
        (self.line, self.maru_sub) = (self.terminal_line.clone(), self.terminal_sub.clone());
    }

    /// 直せる人(管理者モードか、アクセス権限の管理者)
    pub fn editor(&self, rights: &Rights) -> bool {
        self.admin || rights.is_admin()
    }

    pub fn day_shift(&self) -> bool {
        DAY_SHIFT_LINES.contains(&self.line.as_str())
    }

    pub fn line_known(&self, conf: &Conf) -> bool {
        decided(conf) || self.recall.active
    }

    /// 時計の直が進んだら、管理者モードとマスタ編集の許可を外す。知らせの文(無ければ空)
    pub fn roll_over(&mut self, rows: &[ShiftRow], now: NaiveDateTime) -> String {
        let (clock, day) = (self.clock(rows), self.day_shift());
        let key = (self.line.clone(), date_text(clock.today(now, day)), clock.now(now, day));
        if self.seen == key {
            return String::new();
        }
        let before = std::mem::replace(&mut self.seen, key);
        if before.2.is_empty() || before.0 != self.line {
            return String::new();
        }
        let dropped: Vec<&str> = [(&mut self.admin, "管理者モード"), (&mut self.master_edit, "マスタ編集の許可")].into_iter().filter_map(|(on, name)| std::mem::take(on).then_some(name)).collect();
        if dropped.is_empty() { String::new() } else { format!("直が変わったので、{}を解除しました({} {})", dropped.join("と"), self.seen.0, self.seen.1) }
    }

    /// いまの直の決まり。時間用の直(4直・5直)に固定してあれば、それも
    pub fn clock(&self, rows: &[ShiftRow]) -> Clock {
        let (clock, a) = (Clock::for_line(rows, &self.line), &self.anchor);
        match super::lots::day_of(&a.date).filter(|_| a.filled() && a.line == self.line && clock.extra(&a.shift).is_some()) {
            Some(day) => clock.pinned(day, &a.shift),
            None => clock,
        }
    }

    /// いま打つ直。呼び出した直 → 固定した直 → 時計の直
    pub fn current_key(&self, rows: &[ShiftRow], now: NaiveDateTime) -> Key {
        let (r, a) = (&self.recall, &self.anchor);
        if r.active {
            return (r.date.clone(), r.line.clone(), r.shift.clone());
        }
        if a.filled() && a.line == self.line {
            return (a.date.clone(), a.line.clone(), a.shift.clone());
        }
        let (clock, day) = (self.clock(rows), self.day_shift());
        (date_text(clock.today(now, day)), self.line.clone(), clock.now(now, day))
    }

    /// 入力画面の要求に渡す形
    pub fn json(&self, conf: &Conf, rights: &Rights) -> J {
        let r = &self.recall;
        json!({"line": self.line, "maru_sub": self.maru_sub, "decided": decided(conf), "admin": self.admin, "editor": self.editor(rights), "anchor": self.anchor.json(),
            "recall": {"active": r.active, "report_date": r.date, "line": r.line, "shift": r.shift, "page": r.page, "was_current": r.was_current},
            "last_autosave": self.last_autosave.map(super::hand::iso), "terminal_line": self.terminal_line, "terminal_maru_sub": self.terminal_sub})
    }
}

/// ラインが決まっていないことの知らせ
pub fn terminal_line_note(conf: &Conf, rights: &Rights) -> String {
    if decided(conf) {
        return String::new();
    }
    let reason = Some(rights.gate_reason()).filter(|r| !r.is_empty()).map_or_else(String::new, |r| format!("\n{r}"));
    format!("この端末のラインがまだ決まっていません(上の帯のラインは「未設定」)。決まるまで日報は打てません(保存もしません)── どのラインの日報か分からないまま保存すると、別のラインの紙に混ざります。\
             L1 の端末でも1度決めてください。決める場所: マスタの「アクセス権限」の表にこのPCの行を書くか、設定・管理者 →「この端末と配布」→「この端末のライン」(管理者モード)。{reason}")
}
