//! 仕掛(ロット・引当・受注)と、資材・VC の重量マスタを読む(元: `tools/nippou/nippou/access_bridge/gw_master.py`)
//!
//! 仕掛は、1つ目の場所に無ければ2つ目を探す。1つも読めなければ「読めない」。「無い」とは言わない

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value as J};

use super::course::{self, Size};
use crate::access_bridge::{import_table, sql_literal, AccessError, Runner, TextRow};
use crate::connection::file_state;
use crate::log;
use crate::pynum::{digit, is_space, py_float, py_int, strip};
use crate::pyos::file_name;
use crate::source_db::Copier;

const NAME: &str = "nippou.access_bridge.gw_master";
const TRIES: usize = 3;
const DIMENSIONS: [&str; 3] = ["板厚", "板幅", "板丈"];
const DESIGN_SECOND: &str = "BOX設計(2つ目)";

/// 読む場所(日報の設定から)
pub struct Places {
    pub copier: Arc<Copier>,
    /// 仕掛ロット・引当・受注を探す順
    pub lots: Vec<PathBuf>,
    pub allocations: Vec<PathBuf>,
    pub orders: Vec<PathBuf>,
    pub table: String,
    /// 資材と VC の重量マスタ
    pub material: PathBuf,
    pub material_table: String,
    pub vc_table: String,
    /// 読めなかったときに、読み直すまで待つ長さ
    pub wait: Duration,
    pub rules: super::auto::Rules,
    /// 2つ目の値を使ったときの断り
    pub notes: RefCell<Vec<String>>,
}

/// 単位質量と係数
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rate {
    pub unit: f64,
    pub factor: f64,
}

pub fn get<'a>(row: &'a TextRow, name: &str) -> &'a str {
    row.iter().find(|(k, _)| k == name).map_or("", |(_, v)| v)
}

fn number(text: &str) -> f64 {
    py_float(strip(text)).unwrap_or(0.0)
}

fn no_such_table(e: &AccessError) -> bool {
    e.message.to_lowercase().contains("no such table")
}

fn unread(path: &Path, e: &AccessError) -> String {
    let name = file_name(path);
    if e.message.contains("見つかりません") {
        match file_state(path) {
            Ok(false) => return format!("{name} がありません({})", path.display()),
            Ok(true) => {}
            Err(why) => return format!("{name} を読めません: {why}"),
        }
    }
    format!("{name} を読めません({}): {}", path.display(), e.message)
}

const COIL_TABLES: [&str; 2] = ["仕掛", "実績"];
const COIL_DATE: &str = "BOX実績_作業開始_日付";

/// 頭の数字(`least`〜`most` 桁)と残り
fn digits(text: &str, least: usize, most: usize) -> Option<(&str, &str)> {
    let end = text.char_indices().take(most).take_while(|(_, c)| digit(*c).is_some()).map(|(i, c)| i + c.len_utf8()).last().unwrap_or(0);
    (text[..end].chars().count() >= least).then(|| text.split_at(end))
}

fn two(text: &str) -> String {
    format!("{:02}", py_int(text).unwrap_or(0))
}

/// 「2026-08」
fn year_month(text: &str) -> String {
    let found = digits(text.trim_start_matches(is_space), 4, 4).and_then(|(year, rest)| Some((year, digits(rest.strip_prefix(['-', '/', '.'])?, 1, 2)?.0)));
    found.map_or(String::new(), |(year, month)| format!("{year}-{}", two(month)))
}

/// 日付を、字の並びで比べられる形に
fn sortable_date(text: &str) -> String {
    let text = strip(text).replace('/', "-");
    let found = digits(&text, 4, 4).and_then(|(year, rest)| {
        let (month, rest) = digits(rest.strip_prefix('-')?, 1, 2)?;
        let (day, rest) = digits(rest.strip_prefix('-')?, 1, 2)?;
        (!rest.contains('\n')).then(|| format!("{year}-{}-{}{rest}", two(month), two(day)))
    });
    found.unwrap_or(text)
}

type Keep = fn(&TextRow) -> bool;

impl Places {
    fn table(&self, path: &Path, table: &str, filter: &str) -> Result<Vec<TextRow>, AccessError> {
        import_table(&self.copier, &Runner::default(), path, table, filter, false)
    }

    /// 探す順に見て、最初に見つかった行と、何番目だったか。**どこも読めなければ理由**
    fn search(&self, paths: &[PathBuf], filter: &str, label: &str, keep: Keep, first: usize) -> Result<Option<(Vec<TextRow>, usize)>, String> {
        let (mut problems, mut answered) = (Vec::new(), false);
        for (index, path) in paths.iter().enumerate() {
            let tries = if index + 1 < paths.len() { TRIES } else { 1 };
            let mut attempt = 1;
            let found = loop {
                match self.table(path, &self.table, filter) {
                    Err(e) if attempt < tries && !no_such_table(&e) && !matches!(file_state(path), Ok(false)) => {
                        log::warn(NAME, &format!("{label}: {}つ目 {} を読めませんでした({attempt}回目)。{:.1}秒おいて読み直します: {e}", index + first, path.display(), self.wait.as_secs_f64()));
                        std::thread::sleep(self.wait);
                        attempt += 1;
                    }
                    done => break done,
                }
            };
            let rows = match found {
                Ok(rows) => rows,
                Err(e) => {
                    log::warn(NAME, &format!("{label}で読めませんでした({}つ目 {}): {e}", index + first, path.display()));
                    problems.push(unread(path, &e));
                    continue;
                }
            };
            answered = true;
            let rows: Vec<TextRow> = rows.into_iter().filter(keep).collect();
            if !rows.is_empty() {
                if index > 0 {
                    log::info(NAME, &format!("{label}: 1つ目に無かったので {}つ目で見つけました({})", index + 1, path.display()));
                    if let Some(why) = problems.first() {
                        let note = format!("第1パスの {} を読めなかったので、第2パス({})の値です(古いかもしれません): {why}", file_name(&paths[0]), path.display());
                        log::warn(NAME, &format!("{label}: {note}"));
                        if !self.notes.borrow().contains(&note) {
                            self.notes.borrow_mut().push(note);
                        }
                    }
                }
                return Ok(Some((rows, index)));
            }
        }
        if !problems.is_empty() && !answered { Err(problems.join(" / ")) } else { Ok(None) }
    }

    /// ロット1つ。`Ok(None)` は「無い」と確かめたとき
    pub fn lot(&self, lot: &str) -> Result<Option<Lot>, String> {
        let filter = format!("[ﾛｯﾄ番号]={}", sql_literal(lot, "TEXT"));
        let Some((rows, at)) = self.search(&self.lots, &filter, &format!("LotNo検索 lot_no={lot}"), |_| true, 1)? else { return Ok(None) };
        let row = rows.into_iter().next().unwrap_or_default();
        let (boxed, source) = self.box_size(&row, at, &filter, lot);
        Ok(Some(Lot { row, boxed, source }))
    }

    /// BOX の寸法。1つ目の最終実績 → 2つ目の設計 → 1つ目の実績
    fn box_size(&self, row: &TextRow, at: usize, filter: &str, lot: &str) -> (Size, &'static str) {
        let sizes = |r: &TextRow, head: &str| {
            let v = DIMENSIONS.map(|n| number(get(r, &format!("{head}_{n}"))));
            v.iter().any(|v| *v != 0.0).then_some(v)
        };
        if at == 0 {
            if let Some(v) = sizes(row, "BOX最終実績") {
                return (v, "");
            }
        }
        let second = if at > 0 {
            Some(row.clone())
        } else if self.lots.len() > 1 {
            let found = self.search(&self.lots[1..], filter, &format!("BOX設計の検索 lot_no={lot}"), |_| true, 2).unwrap_or_else(|why| {
                log::warn(NAME, &format!("2つ目の SIKALOT を読めませんでした(BOX設計) lot_no={lot}: {why}"));
                None
            });
            found.and_then(|(rows, _)| rows.into_iter().next())
        } else {
            None
        };
        if let Some(v) = second.and_then(|r| sizes(&r, "BOX設計")) {
            log::info(NAME, &format!("BOX最終実績が無いので、2つ目の SIKALOT の BOX設計の寸法を使います lot_no={lot}"));
            return (v, DESIGN_SECOND);
        }
        (DIMENSIONS.map(|n| number(box_final(row, n))), "")
    }

    /// ロットの引当(受注番号のあるものだけ。引当番号の順)
    pub fn allocations(&self, lot: &str) -> Result<Vec<Allocation>, String> {
        let filter = format!("[ﾛｯﾄ番号]={}", sql_literal(lot, "TEXT"));
        let found = self.search(&self.allocations, &filter, &format!("引当の検索 lot_no={lot}"), |r| !strip(get(r, "受注番号")).is_empty(), 1)?;
        let text = |r: &TextRow, name| strip(get(r, name)).to_string();
        let mut out: Vec<Allocation> = found.map_or(vec![], |f| f.0).iter().map(|r| Allocation {
            lot: get(r, "ﾛｯﾄ番号").into(), order: text(r, "受注番号"), number: text(r, "引当番号"), quantity: text(r, "引当数量"), adjust: text(r, "引当調整NO"),
        }).collect();
        out.sort_by(|a, b| a.number.cmp(&b.number));
        Ok(out)
    }

    pub fn order(&self, order: &str) -> Result<Option<TextRow>, String> {
        let filter = format!("[受注番号]={}", sql_literal(order, "TEXT"));
        Ok(self.search(&self.orders, &filter, &format!("オーダーNo検索 order_no={order}"), |_| true, 1)?.and_then(|f| f.0.into_iter().next()))
    }

    /// コイルの割り数(縦・横)。読めない・無いときは `None`
    pub fn coil(&self, paths: &[PathBuf], lot: &str, month: &str) -> Option<(String, String)> {
        let filter = format!("[ﾛｯﾄ番号]={}", sql_literal(lot, "TEXT"));
        for (index, path) in paths.iter().enumerate() {
            let named = path.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == "ls4lot");
            let found = match self.table(path, COIL_TABLES[0], &filter) {
                Err(e) if no_such_table(&e) => self.table(path, COIL_TABLES[1], &filter),
                found => found,
            };
            let rows = match found {
                Ok(rows) => rows,
                Err(e) => {
                    log::warn(NAME, &format!("コイル割り数を読めませんでした({}つ目 {}) lot_no={lot}: {}", index + 1, path.display(), unread(path, &e)));
                    continue;
                }
            };
            let (row, names) = if named {
                (rows.last(), ["当工程設計_縦割数", "当工程設計_横割数"])
            } else {
                let mut best: Option<(&TextRow, String)> = None;
                for row in rows.iter().filter(|r| year_month(get(r, COIL_DATE)) == month) {
                    let day = sortable_date(get(row, COIL_DATE));
                    if best.as_ref().is_none_or(|(_, b)| day > *b) {
                        best = Some((row, day));
                    }
                }
                (best.map(|b| b.0), ["BOX設計_縦割数", "BOX設計_横割数"])
            };
            if let Some(row) = row {
                let [v, h] = names.map(|n| strip(get(row, n)).to_string());
                return Some((v, h));
            }
        }
        log::info(NAME, &format!("コイル割り数にヒットなし lot_no={lot}(今の年月 {month})"));
        None
    }

    /// 包装仕様の注意の行。読めなければ空
    pub fn pack_notes(&self, table: &str, number: &str) -> Vec<TextRow> {
        let filter = format!("[包装仕様NO]={}", sql_literal(number, "TEXT"));
        self.table(&self.material, table, &filter).unwrap_or_else(|e| {
            log::warn("nippou.access_bridge.pack_note_master", &format!("注意_包装仕様 の取得に失敗しました 包装仕様NO={number} error={e}"));
            vec![]
        })
    }

    fn weights(&self, table: &str, name: &str) -> Vec<TextRow> {
        self.table(&self.material, table, "").unwrap_or_else(|e| {
            log::warn(NAME, &format!("{name}マスタの取得に失敗しました error={e}"));
            vec![]
        })
    }

    pub fn material_rows(&self) -> Vec<TextRow> {
        self.weights(&self.material_table, "資材重量")
    }

    pub fn vc_rows(&self) -> Vec<TextRow> {
        self.weights(&self.vc_table, "VC重量")
    }
}

/// その名前の行の値。無ければ 0
pub fn rate(rows: &[TextRow], column: &str, name: &str) -> Rate {
    rows.iter().find(|r| r.iter().any(|(k, v)| k == column && v == name)).map_or(Rate::default(), |r| Rate { unit: number(get(r, "単位質量")), factor: number(get(r, "係数")) })
}

fn box_final<'a>(row: &'a TextRow, name: &str) -> &'a str {
    let last = strip(get(row, &format!("BOX最終実績_{name}")));
    if number(last) != 0.0 { last } else { strip(get(row, &format!("BOX実績_{name}"))) }
}

pub struct Allocation {
    lot: String,
    pub order: String,
    pub number: String,
    quantity: String,
    adjust: String,
}

impl Allocation {
    pub fn json(&self) -> J {
        let amount = [&self.adjust, &self.quantity].into_iter().find(|t| !t.is_empty()).map_or("全量", |t| t);
        json!({"lot_no": self.lot, "order_no": self.order, "hiki_no": self.number, "quantity": self.quantity, "adjust_no": self.adjust, "label": format!("引当 {} / 受注 {} / {amount}", self.number, self.order)})
    }
}

pub struct Lot {
    pub row: TextRow,
    pub boxed: Size,
    pub source: &'static str,
}

impl Lot {
    /// 画面の `lot` と `size` と `g_course`
    pub fn json(&self) -> (J, J, J) {
        let t = |name| get(&self.row, name);
        let made = self.made();
        let (size, g) = course::read(t("設計_設備ｺｰｽ"), made, self.boxed, self.source);
        let lot = json!({"lot_no": t("ﾛｯﾄ番号"), "order_no": t("ｵｰﾀﾞｰ番号"), "inspection_no": t("検査番号"), "material": t("製造材質"), "temper": t("製造調質"), "thickness_mm": made[0], "width_mm": made[1], "length_mm": made[2],
                         "usage_code": t("用途ｺｰﾄﾞ"), "course": t("設計_設備ｺｰｽ"), "customer": t("取引先名"), "delivery": t("納入先名"), "sender": t("送り先名"), "usage_name": t("用途名"), "box_sheets": self.box_sheets(),
                         "interleaf_flag": t("梱包_合紙"), "cast_no": t("鋳造番号"), "box_thickness_mm": self.boxed[0], "box_width_mm": self.boxed[1], "box_length_mm": self.boxed[2], "box_source": self.source, "unit_weight": strip(t("製品単重"))});
        (lot, json!({"thickness_mm": size[0], "width_mm": size[1], "length_mm": size[2]}), json!(g))
    }

    pub fn made(&self) -> Size {
        ["製造板厚", "製造板幅", "製造板丈"].map(|n| number(get(&self.row, n)))
    }
    pub fn box_sheets(&self) -> &str {
        box_final(&self.row, "枚本数")
    }

    /// JSON に書けない数(無限大など)が無いか
    pub fn plain(&self) -> bool {
        self.boxed.iter().all(|v| v.is_finite()) && self.made().iter().all(|v| v.is_finite())
    }
}

/// 受注1件を、画面の形に
pub fn order_json(row: &TextRow) -> Option<J> {
    let t = |name| get(row, name);
    let weight = number(t("製品単重"));
    weight.is_finite().then(|| json!({"order_no": t("受注番号"), "vc_front": t("VC_表"), "vc_back": t("VC_裏"), "has_interleaf": strip(t("合紙")) == "1", "unit_weight_kg": weight, "customer": t("取引先名称"), "delivery": t("納入先名称"),
        "sender": t("送り先名称"), "pack_spec_no": t("包装仕様NO"), "interleaf_flag": t("合紙"), "export_flag": t("EX_輸出区分")}))
}
