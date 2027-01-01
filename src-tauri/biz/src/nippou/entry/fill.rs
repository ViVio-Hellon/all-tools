//! ロットの自動入力と全停入力(元: `services/lot_lookup.py` `logic/lot_fill.py` `logic/pack_note.py` `logic/lot_carry.py` `app/routes/staff.py`)

use chrono::{Datelike, NaiveDate};
use serde_json::{json, Value as J};

use super::around::previous_of;
use super::checks::Page;
use super::clock::date_text;
use super::grid::{add_mark, loose_int, Grid, ROWS};
use super::screen::{error, error_at, grid_json, option_json, said, with, Out, Screen};
use super::times::hhmm;
use super::{number, DAY};
use crate::access_bridge::TextRow;
use crate::log;
use crate::nippou::gw::masters::{get, Allocation, Lot, Places};
use crate::nippou::gw::{course, places};
use crate::nippou::lots::day_of;
use crate::nippou::store::{Done, Key};
use crate::nippou::{paths, text};
use crate::numeric::format_fixed;
use crate::pynum::{py_float, repr, strip};

const LOT: &str = "nippou.services.lot_lookup";
/// 前の値を消す欄
const CLEARED: [&str; 24] = ["ZAI", "SIZ", "KEN", "SZ", "SH", "HIT", "MAI", "TUT", "VC", "S", "TH", "SS", "THS", "STH", "THT", "S4", "TH4", "S5", "TH5", "CON", "WEI", "ET", "TIM", "UNI"];

fn coil_line(line: &str) -> bool {
    ["機側", "NS1"].contains(&line)
}

// -------------------------------------------------------------- 包装仕様の注意
const FLAGS: [(&str, &str); 6] = [("用途コード", "用途コード"), ("寸法", "寸法"), ("納入先", "納入先"), ("納入", "納入先"), ("取引先", "取引先"), ("取引", "取引先")];

/// 条件の名前(重なりなし)と、読めなかった残り
fn parse_flag(flag: &str) -> (Vec<&'static str>, String) {
    let (mut rest, mut found) = (strip(flag), Vec::new());
    while let Some((word, name)) = FLAGS.iter().find(|(w, _)| rest.starts_with(w)) {
        if !found.contains(name) {
            found.push(*name);
        }
        rest = strip(&rest[word.len()..]);
    }
    (found, rest.into())
}

/// `*` は何でもよい。前後は決めない
fn wild(pattern: &str, value: &str) -> bool {
    value.split('\n').any(|line| {
        let mut rest = line;
        pattern.split('*').all(|part| rest.find(part).map(|at| rest = &rest[at + part.len()..]).is_some())
    })
}

fn hit(term: &str, value: &str) -> bool {
    !value.is_empty() && if term.contains('*') { wild(term, value) } else { value.contains(term) || term.contains(value) }
}

/// 名前の条件(「A,B,≠C」)。(当てはまる語, 除く語)
fn terms(expression: &str) -> (Vec<&str>, Vec<&str>) {
    let (mut yes, mut no) = (Vec::new(), Vec::new());
    for part in expression.split(',').map(strip) {
        match part.strip_prefix('≠').map(strip) {
            Some(t) if !t.is_empty() => no.push(t),
            None if !part.is_empty() => yes.push(part),
            _ => {}
        }
    }
    (yes, no)
}

fn excluded(expression: &str, value: &str) -> bool {
    terms(expression).1.iter().any(|t| hit(t, value))
}

fn named(expression: &str, value: &str) -> bool {
    let (yes, no) = terms(expression);
    !value.is_empty() && !no.iter().any(|t| hit(t, value)) && if yes.is_empty() { !no.is_empty() } else { yes.iter().any(|t| hit(t, value)) }
}

struct Goods<'a> {
    usage: &'a str,
    size: [f64; 3],
    delivery: &'a str,
    customer: &'a str,
}

fn matches(row: &TextRow, goods: &Goods) -> bool {
    let t = |name| strip(get(row, name));
    let (conditions, rest) = parse_flag(t("フラグ"));
    if !rest.is_empty() {
        log::warn("nippou.logic.pack_note", &format!("注意_包装仕様: 読めないフラグなので出しません 包装仕様NO={} フラグ={} 残り={rest}", t("包装仕様NO"), t("フラグ")));
        return false;
    }
    if excluded(t("納入先"), goods.delivery) || excluded(t("取引先"), goods.customer) {
        return false;
    }
    let value = |name| number(t(name)).unwrap_or(0.0);
    conditions.into_iter().all(|c| match c {
        "用途コード" => !t("用途コード").is_empty() && goods.usage == t("用途コード"),
        "寸法" => [("厚下", "厚上"), ("板幅下", "板幅上"), ("板丈下", "板丈上")].into_iter().zip(goods.size).all(|((low, high), v)| value(low) <= v && v <= value(high)),
        "納入先" => named(t("納入先"), goods.delivery),
        _ => named(t("取引先"), goods.customer),
    })
}

/// 包装仕様の注意
#[derive(Default)]
struct Note {
    number: String,
    shape: String,
    comments: Vec<String>,
    rows: usize,
}

impl Note {
    fn build(number: &str, rows: &[TextRow], goods: &Goods) -> Self {
        let mut note = Self { number: number.into(), rows: rows.len(), ..Self::default() };
        if let Some(first) = rows.first() {
            note.shape = strip(get(first, "形状")).into();
        }
        for row in rows.iter().filter(|r| matches(r, goods)) {
            let comment = strip(get(row, "コメント")).to_string();
            if !comment.is_empty() && !note.comments.contains(&comment) {
                note.comments.insert(0, comment);
            }
        }
        note
    }
    fn json(&self) -> J {
        let (text, coil) = (self.comments.join(" / "), self.shape == "コイル");
        let message = if text.is_empty() { String::new() } else { format!("{}({}): {text}", if coil { "コイルの注意" } else { "包装仕様の注意" }, self.number) };
        json!({"pack_spec_no": self.number, "shape": self.shape, "comments": self.comments, "text": text, "found": self.rows > 0, "has_note": !self.comments.is_empty(), "is_coil": coil, "message": message})
    }
}

// -------------------------------------------------------------- 1行に入れる値
fn order_name<'a>(order: Option<&'a TextRow>, name: &str) -> &'a str {
    order.map_or("", |o| get(o, name))
}

/// 枚数。半分は切り上げ
fn sheet_count(value: &str) -> String {
    let text = strip(value);
    match number(text) {
        Some(v) if v.is_finite() => {
            let n = (v.abs() + 0.5).floor();
            format!("{}{n:.0}", if v < 0.0 && n > 0.0 { "-" } else { "" })
        }
        _ => text.into(),
    }
}

fn unit_weight(value: &str, line: &str) -> String {
    let text = strip(value);
    if coil_line(line) || number(text).is_none() { String::new() } else { text.into() }
}

struct Fill {
    values: Vec<(&'static str, String)>,
    marks: Vec<&'static str>,
    order: String,
    number: String,
    note: Note,
    course: Option<J>,
}

struct Source<'a> {
    line: &'a str,
    lot: &'a Lot,
    picked: Option<&'a Allocation>,
    order: Option<&'a TextRow>,
    coil: Option<(String, String)>,
}

impl Fill {
    fn build(s: Source, note: Note) -> Done<Self> {
        let t = |name| get(&s.lot.row, name);
        let mut values: Vec<(&'static str, String)> = CLEARED.into_iter().map(|f| (f, String::new())).collect();
        let mut put = |name: &'static str, v: String| match values.iter_mut().find(|x| x.0 == name) {
            Some(found) => found.1 = v,
            None => values.push((name, v)),
        };
        let bad = |e| format!("計算できません: {e:?}");
        let (size, told) = course::read(t("設計_設備ｺｰｽ"), s.lot.made(), s.lot.boxed, s.lot.source);
        let length = if coil_line(s.line) && size[2] == 0.0 { "ｺｲﾙ".into() } else { format_fixed(size[2], 1).map_err(bad)? };
        put("ZAI", format!("{}- {}", strip(t("製造材質")), strip(t("製造調質"))).trim_end_matches(crate::pynum::is_space).into());
        put("SIZ", format!("{}×{}×{length}", format_fixed(size[0], 3).map_err(bad)?, format_fixed(size[1], 1).map_err(bad)?));
        put("box_course", told.as_ref().map_or(String::new(), |g| text(g, "stored").into()));
        put("KEN", sheet_count(s.lot.box_sheets()));
        let decided = [order_name(s.order, "合紙"), t("梱包_合紙")].into_iter().find_map(|f| match strip(f) { "1" => Some("有"), "0" => Some("無"), _ => None });
        if let Some(v) = decided {
            put("AI", v.into());
        }
        if let Some(o) = s.order {
            let (a, b) = (strip(get(o, "VC_表")), strip(get(o, "VC_裏")));
            let sides: Vec<String> = [("A", a), ("B", b)].iter().filter(|x| !x.1.is_empty()).map(|(side, v)| format!("{side}:{v}")).collect();
            put("VC", sides.join("_"));
            let weight = py_float(strip(get(o, "製品単重"))).unwrap_or(0.0);
            put("UNI", if weight == 0.0 { String::new() } else { unit_weight(&repr(weight), s.line) });
        }
        let (v, h) = s.coil.unwrap_or_default();
        for (name, value) in [("others1", t("用途ｺｰﾄﾞ")), ("others2", t("用途名")), ("others3", t("納入先名")), ("others4", order_name(s.order, "包装仕様NO")), ("others5", &v), ("others6", &h)] {
            put(name, strip(value).into());
        }
        let order = s.picked.map_or(String::new(), |a| a.order.clone());
        let mut marks = Vec::new();
        if ["GFS", "GCT", "GSS"].iter().any(|c| t("設計_設備ｺｰｽ").contains(c)) {
            marks.push("outsource");
        }
        if strip(&order).chars().nth(2) == Some('1') || strip(order_name(s.order, "EX_輸出区分")) == "1" {
            marks.push("ex");
        }
        put("ET", marks.iter().fold(note.comments.join(" / "), |etc, m| add_mark(&etc, m)));
        Ok(Self { values, marks, order, number: s.picked.map_or(String::new(), |a| a.number.clone()), note, course: told })
    }
}

/// 探した結果
enum Found {
    /// 入れない(理由の名前・文)
    Refused(&'static str, String),
    Choose(Vec<J>),
    Filled(Box<Fill>, String),
}

struct Lookup<'a> {
    at: Places,
    given: &'a J,
    line: &'a str,
    month: String,
}

impl Lookup<'_> {
    fn note(&self, lot: &Lot, order: Option<&TextRow>) -> Note {
        let number = strip(order_name(order, "包装仕様NO"));
        if number.is_empty() {
            return Note::default();
        }
        let t = |name| get(&lot.row, name);
        let either = |name, other| Some(order_name(order, name)).filter(|v| !v.is_empty()).unwrap_or(t(other));
        let size = course::read(t("設計_設備ｺｰｽ"), lot.made(), lot.boxed, lot.source).0;
        let goods = Goods { usage: t("用途ｺｰﾄﾞ"), size, delivery: either("納入先名称", "納入先名"), customer: either("取引先名称", "取引先名") };
        Note::build(number, &self.at.pack_notes(text(self.given, "note_table"), number), &goods)
    }

    fn coil(&self, lot: &str) -> Option<(String, String)> {
        coil_line(self.line).then(|| self.at.coil(&paths(&self.given["coils"]), lot, &self.month)).flatten()
    }

    fn find(&self, lot_no: &str, wanted: &str) -> Done<Found> {
        let unreadable = |what: &str, why: String| {
            log::error(LOT, &format!("{what} lot_no={lot_no}: {why}"));
            Ok(Found::Refused("unreadable", format!("{what}: {why}")))
        };
        let lot = match self.at.lot(lot_no) {
            Err(why) => return unreadable("仕掛ロット(SIKALOT)を読めませんでした", why),
            Ok(None) => return Ok(Found::Refused("no_lot", format!("SIKALOT に ロット {lot_no} がありません。手で入れてください。"))),
            Ok(Some(lot)) => lot,
        };
        let allocations = match self.at.allocations(lot_no) {
            Err(why) => return unreadable("仕掛引当(SIKAHIKI)を読めませんでした", why),
            Ok(found) => found,
        };
        if allocations.is_empty() {
            let mut fill = Fill::build(Source { line: self.line, lot: &lot, picked: None, order: None, coil: self.coil(lot_no) }, Note::default())?;
            let unit = unit_weight(get(&lot.row, "製品単重"), self.line);
            log::info(LOT, &format!("SIKAHIKI に引当が無いので SIKALOT の製品単重を使います lot_no={lot_no} 単重={}", if unit.is_empty() { "(なし)" } else { &unit }));
            let said = if unit.is_empty() { "単重は SIKALOT にも無いので空のままです。" } else { "単重は SIKALOT の製品単重を入れました。" };
            fill.values.iter_mut().filter(|v| v.0 == "UNI" && !unit.is_empty()).for_each(|v| v.1 = unit.clone());
            return Ok(Found::Filled(fill.into(), format!("ロット {lot_no}: SIKAHIKI に引当が無いので、{said}ＶＣ・合紙は手で入れてください。")));
        }
        let picked = if !wanted.is_empty() { allocations.iter().find(|a| a.number == wanted) } else if allocations.len() == 1 { allocations.first() } else { None };
        let Some(picked) = picked else {
            return Ok(Found::Choose(allocations.iter().map(|a| {
                let told = a.json();
                json!({"hiki_no": told["hiki_no"], "order_no": told["order_no"], "quantity": told["quantity"], "adjust_no": told["adjust_no"], "label": told["label"]})
            }).collect()));
        };
        let (order, unread) = match self.at.order(&picked.order) {
            Ok(order) => (order, String::new()),
            Err(why) => {
                log::error(LOT, &format!("SIKAODR を読めませんでした order_no={}: {why}", picked.order));
                (None, format!("仕掛受注を読めませんでした: {why}。"))
            }
        };
        let (coil, note) = (self.coil(lot_no), self.note(&lot, order.as_ref()));
        let fill = Fill::build(Source { line: self.line, lot: &lot, picked: Some(picked), order: order.as_ref(), coil }, note)?;
        let hiki = if picked.number.is_empty() { String::new() } else { format!(" / 引当 {}", picked.number) };
        let missing = if order.is_some() { String::new() } else { format!("({unread}受注が引けませんでした。ＶＣ・単重は空のままです)") };
        Ok(Found::Filled(fill.into(), format!("ロット {lot_no} / 受注 {}{hiki}{missing}", picked.order)))
    }
}

// -------------------------------------------------------------- 前の直からの続き
fn count(text: &str) -> f64 {
    number(text).unwrap_or(0.0)
}

fn sheets_of(pages: &[Page], lot: &str) -> i64 {
    let (mut total, mut current) = (0.0, String::new());
    for row in pages.iter().flat_map(|p| &p.rows) {
        if !row.trim("LOT").is_empty() {
            current = row.trim("LOT").into();
        }
        if lot.is_empty() || current != lot {
            continue;
        }
        let con = count(row.get("CON"));
        total += if con != 0.0 { con } else { count(row.get("MAI")) * count(row.get("TUT")) };
    }
    total.round_ties_even() as i64
}

fn carry(s: &Screen, key: &Key, row: i64, lot: &str, ken: &str) -> Done<J> {
    let Some(today) = day_of(&key.0) else { return Ok(J::Null) };
    let mut worked: Vec<(&str, NaiveDate, i64)> = Vec::new();
    let mut here: (&str, NaiveDate) = (&key.2, today);
    for _ in 0..3 {
        let Some(before) = previous_of(here.0, here.1) else { break };
        let n = sheets_of(&s.store.entry_pages(&(date_text(before.1), key.1.clone(), before.0.into()))?, strip(lot));
        if n <= 0 {
            break;
        }
        worked.insert(0, (before.0, before.1, n));
        here = before;
    }
    let total: i64 = worked.iter().map(|w| w.2).sum();
    if total <= 0 {
        return Ok(J::Null);
    }
    let place = worked.iter().map(|(name, day, _)| if *day == today { name.to_string() } else { format!("{name}({}/{})", day.month(), day.day()) }).collect::<Vec<_>>().join("・");
    let said = if worked.len() > 1 {
        format!("{place}で、合わせて{total}枚作業しています({})", worked.iter().map(|w| format!("{} {}枚", w.0, w.2)).collect::<Vec<_>>().join("・"))
    } else {
        format!("{place}で{total}枚作業しています")
    };
    let (current, head) = (count(ken), format!("{row}行目 ロット {lot}: {said}。"));
    let mut out = json!({"row": row, "lot_no": lot, "worked": total, "where": place, "ken": ken});
    if current == 0.0 || total as f64 >= current || current.is_nan() {
        out["ask"] = json!(false);
        out["message"] = json!(head + &if current == 0.0 { String::new() } else { format!("検入枚数({ken})以上です。") });
        return Ok(out);
    }
    let left = (current - total as f64).round_ties_even() as i64;
    out["ask"] = json!(true);
    out["next"] = json!(left.to_string());
    out["message"] = json!(format!("{head}\n検入数を変えますか?({ken}枚 → {left}枚)"));
    Ok(out)
}

/// ロット№を打ったとき
pub fn lookup(s: &mut Screen) -> Done<Out> {
    let row = s.payload.get("row").map_or(Some(0), loose_int).unwrap_or(0);
    if !(1..=ROWS).contains(&row) {
        return Ok(Out::Reply(400, error_at("bad_row", "行が分かりません", "row")));
    }
    if let Some(found) = s.mismatch()? {
        return Ok(Screen::moved(found, false));
    }
    let (key, mut grid) = (s.screen_key()?, Grid::parse(s.payload));
    let lot_no = strip(grid.value(row, "LOT")).to_string();
    grid.set(row, "box_course", "");
    let plain = |grid: &mut Grid, lot: J| -> Done<Out> { Ok(Out::Reply(200, with(s.view(grid, key.as_ref(), "", J::Null)?, &[("lot", lot)]))) };
    if lot_no.chars().count() != 7 {
        return plain(&mut grid, json!({"row": row, "state": "short"}));
    }
    let line = s.ctx.line.clone();
    let search = Lookup { at: places(&s.given["gw"]), given: &s.given["gw"], line: &line, month: s.now.format("%Y-%m").to_string() };
    let found = search.find(&lot_no, strip(&said(s.payload, "hiki_no")))?;
    let extra = search.at.notes.borrow().join(" / ");
    let more = |text: String| if extra.is_empty() { text } else if text.is_empty() { format!("※{extra}") } else { format!("{text} ※{extra}") };
    let (fill, message) = match found {
        Found::Refused(why, text) => return plain(&mut grid, json!({"row": row, "state": why, "message": if extra.is_empty() { text } else { format!("{text} ※{extra}") }})),
        Found::Choose(choices) => return plain(&mut grid, json!({"row": row, "state": "choose", "lot_no": lot_no, "choices": choices, "message": format!("引当が{}件あります。選んでください。", choices.len())})),
        Found::Filled(fill, text) => (fill, more(text)),
    };
    for (family, value) in &fill.values {
        grid.set(row, family, value);
    }
    grid.set(row, "hiki_no", &fill.number);
    let at = match &key {
        Some(key) => key.clone(),
        None => s.target()?,
    };
    let problem = s.recalculate(&mut grid, key.as_ref().map_or(&at.2, |k| &k.2))?;
    let ken = grid.value(row, "KEN").to_string();
    let told = json!({"row": row, "state": "filled", "lot_no": lot_no, "order_no": fill.order, "hiki_no": fill.number, "auto_marks": fill.marks, "note": fill.note.json(), "message": message, "g_course": fill.course,
        "carry": carry(s, &(at.0, at.1, at.2), row, &lot_no, &ken).unwrap_or_else(|e| { log::error("nippou.app.routes.entry", &format!("前の直のロットを数えられませんでした: {lot_no}: {e}")); J::Null })});
    let body = with(s.view(&mut grid, key.as_ref(), "", option_json(problem.as_ref()))?, &[("lot", told)]);
    s.button("lot_lookup", &line, &lot_no);
    Ok(Out::Reply(200, body))
}

// -------------------------------------------------------------- 全停入力
/// 1行目に始まり・終わり・停止だけがあるページ
fn is_all_stop(page: &Page) -> bool {
    page.rows.iter().find(|r| r.row_no == 1).is_some_and(|r| r.trim("LOT").is_empty() && ["KZ", "KH", "SZ", "SH", "S"].iter().all(|f| !r.trim(f).is_empty()))
}

pub fn all_stop(s: &mut Screen) -> Done<Out> {
    let p = s.payload;
    let t = |name| strip(&said(p, name)).to_string();
    let no = |code: &str, why: &str| Ok(Out::Reply(422, error(code, why)));
    let (label, mut code, worker) = (t("reason"), t("code"), t("worker"));
    if label.is_empty() && code.is_empty() {
        return no("empty", "停止理由を選んでください");
    }
    if let Some(out) = s.line_refusal() {
        return Ok(out);
    }
    if worker.is_empty() {
        return no("no_worker", "先に「作業者を選ぶ」で、この直の作業者を決めてください。\n全停入力は、押した時点でその直の1ページとして保存されます。");
    }
    if code.is_empty() {
        let found = s.given["labels"].as_array().into_iter().flatten().find(|r| r[0].as_str().is_some_and(|l| strip(l) == label) && r[1].as_str().is_some_and(|c| !c.is_empty()));
        code = found.and_then(|r| r[1].as_str()).unwrap_or("").into();
        if code.is_empty() {
            return no("unknown_reason", &format!("「{label}」の記号が内訳マスタに見つかりません。一覧から選び直してください"));
        }
    }
    let ((date, shift), line) = (s.clock_key(), s.ctx.line.clone());
    let (start_text, end_text) = super::clock::Clock::for_line(&s.shifts, &line).bounds_text(&shift);
    let (Some(start), Some(end)) = (hhmm(&start_text), hhmm(&end_text)) else {
        return no("no_shift", "いまの直の開始・終了時刻が分かりません。設定画面で時間マスタを取り込んでください。");
    };
    let key: Key = (date.clone(), line.clone(), shift.clone());
    let pages = s.store.entry_pages(&key)?;
    if let Some(at) = pages.iter().find(|p| is_all_stop(p)).map(|p| p.page) {
        log::info("nippou.app.routes.staff", &format!("全停入力を断りました(既に第{at}ページにあります) line={line} shift={shift}"));
        let mut body = error("already_all_stop", &format!("この直には、すでに全停入力があります(第{at}ページ)。\n理由を変えるときは、下の「第{at}ページを開く」を押し、1行目の停止理由を選び直して「保存(確定)」してください。\n全停そのものを取り消すときは、同じページの1行目を行番号の横の ✕ で空にしてから「保存(確定)」すると、もう一度「全停入力」を押せるようになります。"));
        body["page"] = json!(at);
        return Ok(Out::Reply(422, body));
    }
    let gate = s.gate(&key, false)?;
    if gate.blocked {
        let mut body = error("handover_required", &gate.message());
        body["handover"] = gate.json();
        return Ok(Out::Reply(422, body));
    }
    // いちばん後ろのページが空なら、そこへ。打ってあれば次のページへ
    let page = pages.last().map_or(1, |last| if last.rows.iter().any(|r| !r.trim("LOT").is_empty()) { last.page + 1 } else { last.page });
    let mut grid = Grid::empty();
    grid.header.insert("worker".into(), worker);
    let length = if end < start { end - start + DAY } else { end - start };
    for (family, value) in [("KZ", format!("{:02}", start / 60)), ("KH", format!("{:02}", start % 60)), ("SZ", format!("{:02}", end / 60)), ("SH", format!("{:02}", end % 60)), ("S", code), ("TH", length.to_string())] {
        grid.set(1, family, &value);
    }
    Ok(Out::Go(json!({"key": [date, line, shift, page], "state": grid_json(&grid)})))
}
