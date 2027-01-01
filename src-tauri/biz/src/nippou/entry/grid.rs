//! 入力の紙1枚(元: `presenters/entry.py` と、それが使う `logic/`)

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value as J};

use super::checks::{self, Page, Row, CELLS};
use super::times::{self, Problem};
use super::{get, trim, Fields, STOPS};
use crate::calculations::{self, Rows};
use crate::pynum::format_g;
use crate::pyjson::{py_str, truthy};
use crate::pynum::{py_int, strip, Num};
use crate::pystr::nfkc;
use crate::nippou::rest::{self, Range};

pub const ROWS: i64 = 12;
pub const TEST_SPLIT: &str = " / ";
/// 画面の欄(`keisu` は画面に無い)
pub fn families() -> impl Iterator<Item = &'static str> {
    CELLS.into_iter().filter(|n| *n != "keisu")
}
pub const HEADER: [&str; 6] = ["worker", "lot_count", "count", "weight_kg", "coefficient_lot_count", "reason"];

const HDCH: [&str; 9] = ["HdCh1", "HdCh2", "HdCh3", "HdCh4", "HdCh5", "HdCh6", "HdCh7", "HdCh8", "HdCh9"];
const BOXES: [&str; 12] = ["CheckBox8", "CheckBox9", "CheckBox10", "CheckBox11", "CheckBox12", "CheckBox13", "CheckBox75", "CheckBox76", "CheckBox77", "CheckBox78", "CheckBox79", "CheckBox80"];
/// `HdCh` を入れると外れる `HdCh`
const HDCH_OFF: [[usize; 4]; 9] = [[2, 3, 4, 7], [1, 3, 5, 8], [1, 2, 6, 9], [1, 7, 5, 6], [2, 8, 4, 6], [3, 9, 4, 5], [1, 4, 8, 9], [2, 5, 7, 9], [3, 6, 7, 8]];
/// `CheckBox` を入れると外れる `CheckBox`
const BOX_OFF: [[u8; 5]; 12] = [[9, 10, 11, 75, 78], [8, 10, 12, 76, 79], [8, 9, 13, 77, 80], [8, 12, 13, 75, 78], [9, 11, 13, 76, 79], [10, 11, 12, 77, 80],
                                [8, 76, 77, 11, 78], [9, 75, 77, 12, 79], [10, 75, 76, 13, 80], [8, 79, 80, 11, 75], [9, 78, 80, 12, 76], [10, 78, 79, 13, 77]];

/// 表の上の押しボタン(印)。鍵と、etc に入る字
pub const MARKS: [(&str, &str); 7] = [("store", "ストア"), ("ear", "耳付き"), ("outsource", "外注出荷"), ("ex", "EX"), ("flip", "反転作業"), ("spot", "スポット有"), ("nobundle", "同梱なし")];

/// 欄に入れられる長さ
fn max_length(family: &str) -> Option<usize> {
    match family {
        "LOT" => Some(7),
        "KZ" | "KH" | "SZ" | "SH" => Some(2),
        "HIT" => Some(1),
        "TH" | "THS" | "THT" | "TH4" | "TH5" => Some(3),
        _ => None,
    }
}

/// 打った字をそろえる(元: `input_rules.normalize`)
fn normalize(family: &str, text: &str) -> String {
    let fixed = if family == "LOT" { nfkc(text).to_uppercase().chars().filter(char::is_ascii_alphanumeric).collect() } else { text.to_string() };
    match max_length(family) {
        Some(n) => fixed.chars().take(n).collect(),
        None => fixed,
    }
}

fn clean(value: &J) -> String {
    if value.is_null() { String::new() } else { strip(&py_str(value)).to_string() }
}

/// 印を付ける・外す
pub fn toggle_mark(etc: &str, key: &str) -> String {
    let Some((_, text)) = MARKS.iter().find(|m| m.0 == key) else { return etc.into() };
    if etc.contains(text) {
        return etc.replace(text, " ").split(crate::pynum::is_space).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ");
    }
    add_mark(etc, key)
}

pub fn add_mark(etc: &str, key: &str) -> String {
    let Some((_, text)) = MARKS.iter().find(|m| m.0 == key) else { return etc.into() };
    let current = etc.trim_end_matches(crate::pynum::is_space);
    match current {
        _ if etc.contains(text) => etc.into(),
        "" => (*text).into(),
        _ => strip(&format!("{current} {text}")).into(),
    }
}

/// 行が、どこまで打たれているか(元: `logic/pages.row_state`)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowState { Empty, StartOnly, Unfinished, Filled }

impl RowState {
    pub fn of(row: &Fields) -> Self {
        let has = |name: &str| !trim(row, name).is_empty();
        if has("SZ") && has("SH") {
            Self::Filled
        } else if ["LOT", "SZ", "SH", "MAI", "TUT", "WEI"].iter().any(|n| has(n)) {
            Self::Unfinished
        } else if has("KZ") || has("KH") {
            Self::StartOnly
        } else {
            Self::Empty
        }
    }
    pub fn counts(self) -> bool {
        matches!(self, Self::Filled | Self::Unfinished)
    }
}

/// 新しいページを出せるか
pub struct NewPage {
    pub refusal: String,
    pub used: usize,
    pub gaps: Vec<i64>,
}

impl NewPage {
    pub fn ready(&self) -> bool {
        self.refusal.is_empty()
    }
    pub fn gap_question(&self) -> String {
        if self.gaps.is_empty() {
            return String::new();
        }
        let rows: Vec<String> = self.gaps.iter().map(|r| format!("{r}行目")).collect();
        format!("{}が空のまま、次のページへ進みます。\n空けたままでよければ OK、打つときは「キャンセル」を押してから打ってください。", rows.join("・"))
    }
}

pub fn new_page_warning(page: i64) -> String {
    if page < 3 {
        return String::new();
    }
    format!("この直はすでに{page}ページあります(3ページ = 36行が、いつもの上限です)。\n続けて新しいページを出しますか?")
}

/// 書いたページの理由(「3行目: …」)をまとめる
pub fn combine(by_row: impl Iterator<Item = (i64, String)>) -> String {
    by_row.filter_map(|(row, text)| Some(strip(&text)).filter(|t| !t.is_empty()).map(|t| format!("{row}行目: {t}"))).collect::<Vec<_>>().join(TEST_SPLIT)
}

/// まとめた理由を、行ごとに戻す。0 は行の決まらない分
pub(crate) fn split_reasons(text: &str) -> BTreeMap<i64, String> {
    let (mut out, mut plain) = (BTreeMap::new(), Vec::new());
    for piece in text.split(TEST_SPLIT).map(strip).filter(|p| !p.is_empty()) {
        let found = piece.split_once(':').and_then(|(head, tail)| Some((py_int(strip(head).strip_suffix("行目")?)?, strip(tail).to_string())));
        match found {
            Some((row, tail)) => { out.insert(row, tail); }
            None => plain.push(piece),
        }
    }
    if !plain.is_empty() {
        out.insert(0, plain.join(TEST_SPLIT));
    }
    out
}

/// G の付く行の印
fn g_mark(stored: &str) -> Option<J> {
    let text = strip(stored);
    if text.is_empty() {
        return None;
    }
    let (course, detail) = match (text.strip_suffix("/製造"), text.strip_suffix("/設計")) {
        (Some(c), _) => (c, "BOX最終実績の寸法が無いので、製造の寸法のまま"),
        (None, Some(c)) => (c, "寸法は2つ目の SIKALOT の BOX設計(1つ目に BOX最終実績が無い)"),
        _ => (text, "寸法は BOX最終実績"),
    };
    Some(json!({"text": "G", "course": course, "title": format!("Gコース({course})のロット ── {detail}")}))
}

/// 直の終わりの時刻か(次の行へ写さない)
fn ends_shift(sz: &str, sh: &str, shift: &str, ends: &[(String, String)]) -> bool {
    let at = format!("{sz}:{sh}");
    ends.iter().any(|(_, end)| *end == at) || shift == super::clock::DAY_SHIFT && super::clock::OVERTIME_ENDS.contains(&at.as_str())
}

#[derive(Clone)]
pub struct Grid {
    pub rows: BTreeMap<i64, Fields>,
    pub header: BTreeMap<String, String>,
    pub day_shift: bool,
    pub checks: BTreeMap<String, bool>,
}

/// 画面に添えること
pub struct Shown<'a> {
    pub key: (&'a str, &'a str, &'a str),
    pub page: i64,
    pub page_count: i64,
    pub pages: Vec<i64>,
    pub recall: bool,
    pub recall_other: bool,
    pub read_only: bool,
    pub package_calc: bool,
    pub message: &'a str,
    pub others: &'a BTreeSet<String>,
    pub bad_rows: usize,
}

impl Grid {
    pub fn empty() -> Self {
        let blank: Fields = families().map(|f| (f.to_string(), String::new())).collect();
        Self {
            rows: (1..=ROWS).map(|r| (r, blank.clone())).collect(),
            header: HEADER.iter().map(|n| (n.to_string(), String::new())).collect(),
            day_shift: false,
            checks: HDCH.iter().chain(&BOXES).map(|n| (n.to_string(), false)).collect(),
        }
    }

    /// 画面から来た中身
    pub fn parse(payload: &J) -> Self {
        let mut grid = Self::empty();
        for (key, values) in payload["rows"].as_object().into_iter().flatten() {
            let (Some(row), Some(values)) = (py_int(key).filter(|r| (1..=ROWS).contains(r)), values.as_object()) else { continue };
            for family in families() {
                if let Some(v) = values.get(family) {
                    grid.set(row, family, &normalize(family, &clean(v)));
                }
            }
        }
        for (name, cell) in &mut grid.header {
            if let Some(v) = payload["header"].get(name) {
                *cell = clean(v);
            }
        }
        grid.day_shift = truthy(&payload["day_shift"]);
        for (name, cell) in &mut grid.checks {
            if let Some(v) = payload["checks"].get(name) {
                *cell = truthy(v);
            }
        }
        grid
    }

    /// 受け渡しの形から、字を変えずに
    pub fn given(v: &J) -> Self {
        let mut grid = Self::empty();
        for (key, values) in v["rows"].as_object().into_iter().flatten() {
            let Some(row) = py_int(key) else { continue };
            values.as_object().into_iter().flatten().for_each(|(f, text)| grid.set(row, f, text.as_str().unwrap_or("")));
        }
        for (name, text) in v["header"].as_object().into_iter().flatten() {
            grid.header.insert(name.clone(), text.as_str().unwrap_or("").into());
        }
        grid.day_shift = v["day_shift"] == true;
        for (name, on) in v["checks"].as_object().into_iter().flatten() {
            grid.checks.insert(name.clone(), *on == true);
        }
        grid
    }

    /// 手元に保存した1ページ
    pub fn from_page(page: &Page) -> Self {
        let mut grid = Self::empty();
        let head = |i: usize| page.head.get(i).cloned().unwrap_or_default();
        for (i, name) in ["worker", "", "count", "weight_kg", "lot_count", "coefficient_lot_count"].iter().enumerate().filter(|(_, n)| !n.is_empty()) {
            grid.header.insert((*name).into(), head(i));
        }
        grid.day_shift = head(1) == "有";
        for row in page.rows.iter().filter(|r| (1..=ROWS).contains(&r.row_no)) {
            families().for_each(|f| grid.set(row.row_no, f, row.get(f)));
        }
        let mut found = split_reasons(&head(6));
        grid.header.insert("reason".into(), found.remove(&0).unwrap_or_default());
        for (row, text) in found.into_iter().filter(|(r, _)| (1..=ROWS).contains(r)) {
            if grid.value(row, "reason").is_empty() {
                grid.set(row, "reason", &text);
            }
        }
        grid
    }

    /// 保存する形
    pub fn to_page(&self, page: i64) -> Page {
        let head = vec![self.head("worker").into(), if self.day_shift { "有" } else { "無" }.into(), self.head("count").into(), self.head("weight_kg").into(), self.head("lot_count").into(),
                        self.head("coefficient_lot_count").into(), self.combined_reason()];
        let rows = self.rows.iter().map(|(row_no, values)| {
            let cells = CELLS.iter().map(|n| (n.to_string(), if *n == "break_range" { rest::normalize(get(values, n)) } else { get(values, n).to_string() })).collect();
            Row { page, row_no: *row_no, cells }
        }).collect();
        Page { page, head, rows }
    }

    pub fn value(&self, row: i64, family: &str) -> &str {
        self.rows.get(&row).map_or("", |r| get(r, family))
    }
    pub fn set(&mut self, row: i64, family: &str, text: &str) {
        self.rows.entry(row).or_default().insert(family.into(), text.into());
    }
    pub fn head(&self, name: &str) -> &str {
        self.header.get(name).map_or("", String::as_str)
    }

    /// 自動計算: 枚数・単重・重量・合計・作業時間
    pub fn recalculate(&mut self, limit: i64) -> Num<Option<Problem>> {
        for row in 1..=ROWS {
            if !strip(self.value(row, "MAI")).is_empty() && !strip(self.value(row, "TUT")).is_empty() {
                let con = calculations::package_total(self.value(row, "MAI"), self.value(row, "TUT"))?;
                self.set(row, "CON", &con);
            }
        }
        for row in 1..=ROWS {
            if strip(self.value(row, "UNI")).is_empty() && !strip(self.value(row, "WEI")).is_empty() {
                let unit = calculations::unit_weight(self.value(row, "CON"), self.value(row, "WEI"), "", self.value(row, "LOT"))?;
                self.set(row, "UNI", &unit);
            }
        }
        let mut rows = self.as_rows();
        let (count, weight) = calculations::apply_weights(&mut rows, ROWS)?;
        self.rows = rows.0.into_iter().collect();
        self.header.insert("count".into(), count);
        self.header.insert("weight_kg".into(), weight);
        let result = times::compute(&self.rows, limit);
        for row in 1..=ROWS {
            let time = result.as_ref().ok().and_then(|t| t.get(&row)).cloned().unwrap_or_default();
            self.set(row, "TIM", &time);
        }
        Ok(result.err())
    }

    fn as_rows(&self) -> Rows {
        Rows(self.rows.iter().map(|(r, v)| (*r, v.clone())).collect())
    }

    /// 「重量を変更しますか」と聞くこと
    pub fn weight_question(&self, payload: &J) -> Num<Option<J>> {
        let changed = payload.get("changed").map_or(String::new(), py_str);
        let Some(row) = row_of(payload) else { return Ok(None) };
        let next = calculations::weight_needs_asking(&self.as_rows(), row, &changed)?;
        let now = strip(self.value(row, "WEI"));
        Ok((!next.is_empty()).then(|| json!({"row": row, "now": now, "next": next, "message": format!("{row}行目の重量を {next} に変更しますか？\n(いまは {now})")})))
    }

    /// 上の行と同じ・包数の 1(元: `_apply_shortcuts`)。返すのは (写したこと, 入れたこと)
    pub fn shortcuts(&mut self, payload: &J) -> (Option<J>, Vec<J>) {
        let copied = payload["copy_above"].is_object().then(|| {
            let row = loose_int(&payload["copy_above"]["row"]).unwrap_or(0);
            self.copy_above(row)
        });
        let changed = payload.get("changed").map_or(String::new(), py_str);
        let mut filled = Vec::new();
        if let Some(row) = row_of(payload) {
            if calculations::WEIGHT_SOURCES.contains(&changed.as_str()) && !strip(self.value(row, "MAI")).is_empty() && strip(self.value(row, "TUT")).is_empty() {
                self.set(row, "TUT", "1");
                filled.push(json!({"row": row, "family": "TUT", "value": "1"}));
            }
        }
        (copied, filled)
    }

    fn copy_above(&mut self, row: i64) -> J {
        let no = |message: String| json!({"ok": false, "row": row, "from_row": 0, "values": {}, "message": message});
        if !(2..=ROWS).contains(&row) {
            return no("上に行がありません".into());
        }
        for above in (1..row).rev() {
            let [mai, tut] = ["MAI", "TUT"].map(|n| strip(self.value(above, n)).to_string());
            if mai.is_empty() && tut.is_empty() {
                continue;
            }
            let text: Vec<String> = [("枚数", &mai), ("包数", &tut)].iter().filter(|(_, v)| !v.is_empty()).map(|(n, v)| format!("{n} {v}")).collect();
            self.set(row, "MAI", &mai);
            self.set(row, "TUT", &tut);
            return json!({"ok": true, "row": row, "from_row": above, "values": {"MAI": mai, "TUT": tut}, "message": format!("{row}行目に {above}行目と同じ {} を入れました", text.join(" / "))});
        }
        no(format!("{row}行目より上に、枚数の入った行がありません"))
    }

    /// 終了の時刻を、次の行の開始へ写す。返すのは、写した行
    pub fn carry_end(&mut self, row: i64, shift: &str, ends: &[(String, String)], mut carried: BTreeSet<i64>) -> BTreeSet<i64> {
        let (sz, sh) = (self.value(row, "SZ").to_string(), self.value(row, "SH").to_string());
        if sh.chars().count() == 2 && !sz.is_empty() && row != ROWS && !ends_shift(&sz, &sh, shift, ends) {
            self.set(row + 1, "KZ", &sz);
            self.set(row + 1, "KH", &sh);
            carried.insert(row + 1);
        } else if row < ROWS && carried.remove(&(row + 1)) {
            self.set(row + 1, "KZ", "");
            self.set(row + 1, "KH", "");
        }
        carried
    }

    /// 前のページの最後の終了を、1行目の開始へ写す
    pub fn carry_from(&mut self, previous: &Self, shift: &str, ends: &[(String, String)]) -> bool {
        if self.has_anything() || !strip(self.value(1, "KZ")).is_empty() || !strip(self.value(1, "KH")).is_empty() {
            return false;
        }
        let Some((_, last)) = previous.rows.iter().rev().find(|(r, v)| (1..=ROWS).contains(*r) && RowState::of(v).counts()) else { return false };
        let (sz, sh) = (trim(last, "SZ").to_string(), trim(last, "SH").to_string());
        if RowState::of(last) != RowState::Filled || sh.chars().count() != 2 || ends_shift(&sz, &sh, shift, ends) {
            return false;
        }
        self.set(1, "KZ", &sz);
        self.set(1, "KH", &sh);
        true
    }

    /// 1つだけ選べるチェック
    pub fn exclude(&mut self, name: &str) {
        if !self.checks.get(name).copied().unwrap_or(false) {
            return;
        }
        let off: Vec<String> = if let Some(i) = HDCH.iter().position(|n| *n == name) {
            let base = [8 + i % 3, 11 + i % 3, 75 + i % 3, 78 + i % 3];
            HDCH_OFF[i].iter().map(|n| format!("HdCh{n}")).chain(base.iter().map(|n| format!("CheckBox{n}"))).collect()
        } else if let Some(i) = BOXES.iter().position(|n| *n == name) {
            [1, 4, 7].iter().map(|n| format!("HdCh{}", n + i % 3)).chain(BOX_OFF[i].iter().map(|n| format!("CheckBox{n}"))).collect()
        } else {
            return;
        };
        off.into_iter().for_each(|n| { self.checks.insert(n, false); });
    }
    pub fn knows_check(name: &str) -> bool {
        HDCH.contains(&name) || BOXES.contains(&name)
    }

    pub fn used_rows(&self) -> usize {
        self.rows.values().filter(|r| RowState::of(r).counts()).count()
    }

    /// 1行でも打ってあるか(1行目の開始だけは、前のページから写ったもの)
    pub fn has_anything(&self) -> bool {
        self.rows.iter().any(|(row, values)| families().any(|f| !trim(values, f).is_empty() && !(*row == 1 && ["KZ", "KH"].contains(&f))))
    }

    pub fn new_page_check(&self) -> NewPage {
        let state = |r: i64| self.rows.get(&r).map_or(RowState::Empty, RowState::of);
        let used = self.used_rows();
        let refusal = match state(ROWS) {
            _ if used == 0 => return NewPage { refusal: "いまのページはまだ空です。打ってから出してください。".into(), used, gaps: Vec::new() },
            RowState::Empty => format!("12行目まで打ってから出してください(いま {used}/12行)。"),
            RowState::StartOnly => "12行目はまだ開始時刻だけです(11行目の終了から写ったもの)。終了まで打つと出せます。".into(),
            RowState::Unfinished => "12行目の終了時刻がまだです。終了まで打つと出せます。".into(),
            RowState::Filled => String::new(),
        };
        NewPage { refusal, used, gaps: (1..ROWS).filter(|r| !state(*r).counts()).collect() }
    }

    pub fn combined_reason(&self) -> String {
        let (rows, left) = (combine(self.rows.iter().map(|(r, v)| (*r, get(v, "reason").to_string()))), strip(self.head("reason")));
        [rows.as_str(), left].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(TEST_SPLIT)
    }

    fn guide(&self, shown: &Shown) -> J {
        let (check, page) = (self.new_page_check(), shown.page);
        let latest = if shown.page_count == 0 { 1 } else { shown.page_count }.max(if page == 0 { 1 } else { page });
        let left = if check.ready() { String::new() } else { format!("(あと{}行)", 12 - check.used) };
        let mut out = json!({"mode": "filling", "ready": false, "reason": check.refusal, "used": check.used, "rows_text": format!("{}/12行使用{left}", check.used), "text": "", "detail": "", "action": "", "confirm": "", "gaps": check.gaps});
        let mut put = |pairs: &[(&str, J)]| pairs.iter().for_each(|(k, v)| out[*k] = v.clone());
        if shown.read_only || shown.recall_other {
            put(&[("mode", json!("none")), ("reason", json!("過去データを開いているあいだは、新しいページを出せません。"))]);
        } else if shown.recall {
            put(&[("mode", json!("editing")), ("reason", json!("前のページを開いているあいだは、新しいページを出せません。先に「最新のページに戻る」を押してください。")),
                  ("text", json!(format!("第{page}ページを直しています ─ 直したら「保存(確定)」、続きは「最新のページに戻る」"))),
                  ("detail", json!(format!("「最新のページに戻る」で第{latest}ページへ戻ります(戻る前に、このページも保存します)。ほかのページは表の下の「ページ」で選びます"))), ("action", json!("back"))]);
        } else if check.ready() && shown.bad_rows > 0 {
            let n = shown.bad_rows;
            put(&[("mode", json!("fix")), ("reason", json!(format!("赤い行が{n}行あります。直してから「次ページ発行」を押してください。"))), ("text", json!(format!("12行目まで埋まりました ─ 先に赤い行({n}行)を直してください"))),
                  ("detail", json!("直すところが残っていると、次のページは出せません(行の赤い印にマウスを乗せると理由が出ます)"))]);
        } else if check.ready() {
            let next = latest + 1;
            let confirm: Vec<String> = [check.gap_question(), new_page_warning(page), format!("第{page}ページを保存して、第{next}ページを出します。よろしいですか?")].into_iter().filter(|t| !t.is_empty()).collect();
            put(&[("mode", json!("ready")), ("ready", json!(true)), ("text", json!(format!("12行目まで埋まりました ─「次ページ発行」で第{next}ページへ(作業者・昼稼働は引き継ぎます)"))),
                  ("detail", json!(format!("押すと第{page}ページを保存して、空の第{next}ページを開きます(1行目の開始には、このページの最後の終了が入ります)。直すところが残っていると出せません"))),
                  ("action", json!("goto-new-page")), ("confirm", json!(confirm.join("\n\n")))]);
        } else if page > 1 && page >= latest && check.used == 0 {
            put(&[("mode", json!("issued")), ("text", json!(format!("第{page}ページを打てます ─ 前のページを直すときは、表の下の「ページ」で番号を選びます"))),
                  ("detail", json!("直したら「保存(確定)」、続きは「最新のページに戻る」でこのページへ戻ります")), ("action", json!("goto-pages"))]);
        }
        out
    }

    fn needs_reason(values: &Fields, others: &BTreeSet<String>) -> bool {
        STOPS.iter().any(|(code, _)| others.iter().any(|o| !o.is_empty() && trim(values, code) == o))
    }

    fn reason_entries(&self, others: &BTreeSet<String>) -> Vec<J> {
        self.rows.iter().filter_map(|(row, values)| {
            let (text, wanted) = (trim(values, "reason"), Self::needs_reason(values, others));
            (wanted || !text.is_empty()).then(|| json!({"row": row, "label": format!("{row}行目"), "text": text, "needed": wanted, "empty": wanted && text.is_empty(), "lot": trim(values, "LOT")}))
        }).collect()
    }

    /// 休憩の時刻を書く行
    pub fn break_entries(&self, window: Option<(i64, i64)>, shift: &str, pages: &[(String, Vec<Range>)]) -> Vec<J> {
        let rows: Vec<(i64, rest::Line, bool)> = self.rows.iter().map(|(row, values)| (*row, line_of(*row, values))).map(|(row, line)| {
            let wanted = line.stops.iter().any(|(code, _)| rest::is_rest(code));
            (row, line, wanted)
        }).filter(|(_, line, wanted)| *wanted || !strip(&line.range).is_empty()).collect();
        let mine: Vec<(i64, Vec<Range>)> = rows.iter().map(|(row, line, _)| (*row, rest::parse(strip(&line.range)).unwrap_or_default())).collect();
        rows.iter().map(|(row, line, wanted)| {
            let mut others: Vec<(String, Vec<Range>)> = mine.iter().filter(|(r, found)| r != row && !found.is_empty()).map(|(r, found)| (format!("{r}行目"), found.clone())).collect();
            others.extend(pages.iter().cloned());
            let minutes = line.minutes();
            let fields: Vec<&str> = STOPS.iter().zip(&line.stops).filter(|(_, (code, _))| rest::is_rest(code)).map(|((_, m), _)| *m).collect();
            json!({"row": row, "label": format!("{row}行目"), "text": rest::normalize(strip(&line.range)), "needed": wanted, "empty": *wanted && strip(&line.range).is_empty(),
                   "minutes": if minutes == 0.0 { String::new() } else { format_g(minutes, 6) }, "minute_fields": fields, "problems": line.issues(window, shift, &others)})
        }).collect()
    }

    fn steps(&self) -> J {
        let done = [!strip(self.head("worker")).is_empty(), self.used_rows() > 0, false];
        let current = done.iter().position(|d| !d).unwrap_or(2);
        let names = [("worker", "作業者", "「作業者を選ぶ」から"), ("rows", "日報を入力", "上の行から順に"), ("save", "保存(確定)", "12行を使い切ったら新しいページ")];
        names.iter().enumerate().map(|(i, (key, label, note))| json!({"key": key, "label": label, "note": note, "done": done[i], "current": i == current})).collect()
    }

    /// 画面へ返す形
    pub fn view(&self, shown: &Shown) -> Num<Map<String, J>> {
        let (used, guide) = (self.used_rows(), self.guide(shown));
        let reasons: Vec<i64> = self.rows.iter().filter(|(_, v)| Self::needs_reason(v, shown.others)).map(|(r, _)| *r).collect();
        let by_row = |make: &dyn Fn(&Fields) -> Option<J>| -> J { J::Object(self.rows.iter().filter_map(|(r, v)| make(v).map(|m| (r.to_string(), m))).collect()) };
        let marks = by_row(&|v| Some(MARKS.iter().filter(|(_, text)| get(v, "ET").contains(text)).map(|m| m.0).collect()));
        let out = json!({
            "used_rows": used, "row_count": ROWS, "rows_left": ROWS - used as i64, "sheet_full": guide["ready"], "page_guide": guide, "weight_t": calculations::tons(self.head("weight_kg"))?,
            "reason_open": shown.others.is_empty() || !reasons.is_empty(), "reason_rows": reasons, "reason_entries": self.reason_entries(shown.others), "reason_combined": self.combined_reason(), "reason_legacy": strip(self.head("reason")),
            "break_entries": [], "steps": self.steps(), "marks": marks, "g_marks": by_row(&|v| g_mark(get(v, "box_course"))), "report_date": shown.key.0, "line": shown.key.1, "shift": shown.key.2,
            "page": shown.page, "page_count": shown.page_count, "pages": shown.pages, "recall": shown.recall, "recall_other": shown.recall_other, "read_only": shown.read_only, "package_calc": shown.package_calc,
            "rows": by_row(&|v| Some(json!(v))), "header": self.header, "day_shift": self.day_shift, "checks": self.checks, "focus": "", "message": shown.message,
        });
        Ok(match out { J::Object(map) => map, _ => Map::new() })
    }

    /// 同じロット№の行。打った順
    pub fn duplicates(&self) -> Vec<(String, Vec<i64>)> {
        let mut found: Vec<(String, Vec<i64>)> = Vec::new();
        for (row, values) in &self.rows {
            let lot = trim(values, "LOT");
            if lot.is_empty() {
                continue;
            }
            match found.iter_mut().find(|(l, _)| l == lot) {
                Some((_, rows)) => rows.push(*row),
                None => found.push((lot.into(), vec![*row])),
            }
        }
        found.retain(|(_, rows)| rows.len() > 1);
        found.sort();
        found
    }
}

/// 休憩を確かめる形
pub fn line_of(row: i64, values: &Fields) -> rest::Line {
    checks::rest_line(&Row { page: 0, row_no: row, cells: values.clone() })
}

/// `payload["row"]` が整数で、紙の中の行(真偽も Python では整数)
pub fn row_of(payload: &J) -> Option<i64> {
    let row = match &payload["row"] {
        J::Bool(b) => i64::from(*b),
        v => v.as_i64()?,
    };
    (1..=ROWS).contains(&row).then_some(row)
}

/// Python の `int(値)`。読めなければ `None`
pub fn loose_int(value: &J) -> Option<i64> {
    match value {
        J::Bool(b) => Some(i64::from(*b)),
        J::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f.trunc() as i64)),
        J::String(s) => py_int(s),
        _ => None,
    }
}

/// 直し所があるときの案内(元: `guide_after_findings`)
pub fn guide_after(guide: &mut J, count: usize) {
    for (key, value) in [("mode", json!("fix")), ("ready", json!(false)), ("reason", json!(format!("直すところが{count}件あります。直してから「次ページ発行」を押してください。"))),
                         ("text", json!(format!("12行目まで埋まりました ─ 先に直すところ({count}件)を直してください"))), ("detail", json!("直すところは上の帯に出ています。直すと「次ページ発行」を押せます")), ("action", json!("")), ("confirm", json!(""))] {
        guide[key] = value;
    }
}
