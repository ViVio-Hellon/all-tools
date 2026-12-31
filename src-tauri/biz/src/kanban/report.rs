//! 印刷用の帳票の HTML(元: `kanban/domain/printing.py`・`app/routes/report.py`)。
//!
//! 紙を直しても、共有DB には書かない。雛形の文字は Python から1字も変えていない(`texts/kanban_report*`)

use chrono::NaiveDateTime;

use super::lines::display_name;
use super::models::KanbanItem;
use super::stats::sum;
use crate::pynum::{repr, strip};
use crate::pystr::html_escape;

const PAGE: &str = include_str!("../texts/kanban_report.html.txt");
const EDITOR_CSS: &str = include_str!("../texts/kanban_report_editor.css.txt");
const EDITOR_JS: &str = include_str!("../texts/kanban_report_editor.js.txt");
const TOOLBAR: &str = include_str!("../texts/kanban_report_toolbar.html.txt");
const FIT_JS: &str = include_str!("../texts/kanban_report_fit.js.txt");
const EMPTY: &str = include_str!("../texts/kanban_report_empty.html.txt");

/// 表の幅(mm)。A4 から左右の余白 7mm ずつを引き、右端の罫線が切れないよう 1mm 狭くする
const TABLE_WIDTH_MM: f64 = 195.0;
/// 余った幅を回す、先頭の列の数(資材・サイズ)
const WIDE_COLUMNS: usize = 2;
const HEADER_FONT_PT: f64 = 12.0;
/// マスの左右の余白と罫線(mm)
const CELL_PAD_MM: f64 = 4.0 + 0.6;
const PT_MM: f64 = 25.4 / 72.0;
const PICK_WIDTH_MM: f64 = 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Site,
    Warehouse,
    NonPermanent,
}

impl Kind {
    pub fn find(name: &str) -> Option<Self> {
        [Self::Site, Self::Warehouse, Self::NonPermanent].into_iter().find(|k| k.name() == name)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Site => "site",
            Self::Warehouse => "warehouse",
            Self::NonPermanent => "non_permanent",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Site => "注文票",
            Self::Warehouse => "発送明細",
            Self::NonPermanent => "非常設品リスト",
        }
    }
    /// その画面で出せる帳票。倉庫参照には無い
    pub fn of_mode(mode: &str) -> &'static [Self] {
        match mode {
            "site" => &[Self::Site],
            "warehouse" => &[Self::Warehouse, Self::NonPermanent],
            _ => &[],
        }
    }
}

pub struct Document {
    pub title: String,
    pub headers: [&'static str; 4],
    /// None は、資材の区切りの空行
    pub rows: Vec<Option<[String; 4]>>,
    pub created_at: String,
    pub font_size_pt: i64,
    pub highlight_title: bool,
}

/// `"2200 × 50M : 3本"` → `("2200 × 50M", "3本")`。`:` が無ければ、全部を数の側へ
fn split_size(raw: &str) -> (String, String) {
    let text = strip(raw);
    text.split_once(':').map_or_else(|| (String::new(), text.into()), |(a, b)| (strip(a).into(), strip(b).into()))
}

/// 非常設品の状態。注文中(黄)> 発送(緑)> 受付(赤だけ)
fn non_permanent_state(item: &KanbanItem) -> &'static str {
    match (item.is_held(), item.is_shipped()) {
        (true, _) => "注文中",
        (_, true) => "発送",
        _ => "受付",
    }
}

pub fn build(kind: Kind, line: &str, items: &[KanbanItem], now: NaiveDateTime) -> Document {
    let name = display_name(line);
    let size_first = |i: &KanbanItem, state: &str| {
        let (size, count) = split_size(&i.size);
        [i.material.clone(), size, count, state.into()]
    };
    let found = items.iter().filter_map(|i| match kind {
        Kind::Site => (i.is_ordered() && !i.is_shipped() && !i.is_held()).then(|| [i.material.clone(), i.size.clone(), "注文".into(), i.ordered_at.clone()]),
        Kind::Warehouse => (!i.is_held() && i.is_ordered() && i.is_shipped()).then(|| size_first(i, "発送")),
        Kind::NonPermanent => (i.is_ordered() && i.is_non_permanent()).then(|| size_first(i, non_permanent_state(i))),
    });
    // 資材が変わる所に空行を入れる
    let mut rows: Vec<Option<[String; 4]>> = Vec::new();
    let mut previous = String::new();
    for cells in found {
        if !previous.is_empty() && previous != cells[0] {
            rows.push(None);
        }
        previous.clone_from(&cells[0]);
        rows.push(Some(cells));
    }
    let (title, headers, font_size_pt) = match kind {
        Kind::Site => (name.into(), ["資材", "サイズ", "状態", "更新日時"], 15),
        Kind::Warehouse => (format!("{name} (倉庫発送明細)"), ["資材", "サイズ", "数", "状態"], 22),
        Kind::NonPermanent => (format!("{name} (非常設品)"), ["資材", "サイズ", "数", "状態"], 25),
    };
    Document { title, headers, rows, created_at: now.format("%Y/%m/%d %H:%M").to_string(), font_size_pt, highlight_title: kind == Kind::NonPermanent }
}

/// 文字の幅の見積もり(全角 = 1)
fn text_width_em(text: &str) -> f64 {
    text.chars().fold(0.0, |w, c| w + if c == ' ' { 0.3 } else if c.is_ascii() { 0.55 } else { 1.0 })
}

/// 小数2桁(末尾の 0 は落とす)
fn mm(v: f64) -> String {
    let t = format!("{v:.2}");
    t.trim_end_matches('0').trim_end_matches('.').into()
}

impl Document {
    pub fn count(&self) -> usize {
        self.rows.iter().flatten().count()
    }

    /// 各列の幅(mm)。短い列は中身の幅のまま、残りを資材とサイズに配る。足すと表の幅ちょうど
    pub fn column_widths(&self) -> [f64; 4] {
        let need: [f64; 4] = std::array::from_fn(|i| {
            let widest = self.rows.iter().flatten().map(|r| text_width_em(&r[i]) * self.font_size_pt as f64)
                .fold(text_width_em(self.headers[i]) * HEADER_FONT_PT, |a, b| if b > a { b } else { a });
            widest * PT_MM + CELL_PAD_MM
        });
        let mut widths = need;
        let mut narrow = sum(need[WIDE_COLUMNS..].iter().copied());
        // 短い列だけで半分を越えるなら、短い列も縮める
        if narrow > TABLE_WIDTH_MM / 2.0 {
            for i in WIDE_COLUMNS..4 {
                widths[i] = need[i] * (TABLE_WIDTH_MM / 2.0) / narrow;
            }
            narrow = TABLE_WIDTH_MM / 2.0;
        }
        let wide = sum(need[..WIDE_COLUMNS].iter().copied());
        for i in 0..WIDE_COLUMNS {
            widths[i] = (TABLE_WIDTH_MM - narrow) * need[i] / wide;
        }
        let round2 = |v: f64| format!("{v:.2}").parse::<f64>().unwrap_or(v);
        widths = widths.map(round2);
        widths[3] = round2(TABLE_WIDTH_MM - sum(widths[..3].iter().copied()));
        widths
    }

    fn table(&self) -> String {
        let heads: String = self.headers.iter().zip(self.column_widths()).map(|(h, w)| format!("<th style=\"width:{}mm\">{}</th>", mm(w), html_escape(h))).collect();
        let mut lines = vec![format!("<table class=\"report editable\"><thead><tr><th class=\"pick\" style=\"width:{}mm\"></th>{heads}</tr></thead><tbody>", mm(PICK_WIDTH_MM))];
        lines.extend(self.rows.iter().map(|row| match row {
            None => "<tr class=\"separator\"><td colspan=\"5\"></td></tr>".into(),
            Some(cells) => {
                let body: String = cells.iter().map(|c| html_escape(c)).map(|c| format!("<td contenteditable=\"true\" data-orig=\"{c}\">{c}</td>")).collect();
                format!("<tr><td class=\"pick\"><input type=\"checkbox\" checked aria-label=\"この行を印刷する\"></td>{body}</tr>")
            }
        }));
        lines.push("</tbody></table>".into());
        lines.join("\n")
    }

    /// 印刷用の HTML。出す前に、マスを直せる
    pub fn html(&self, auto_print: bool) -> String {
        let some = self.count() > 0;
        let on = |t: &'static str| if some { t } else { "" };
        let mut scripts = Vec::new();
        if some {
            scripts.push(EDITOR_JS);
        }
        if auto_print {
            scripts.push("<script>window.addEventListener('load',()=>window.print());</script>");
        }
        let (table, script) = (if some { self.table() } else { "<p class=\"empty\">対象の明細はありません。</p>".into() }, scripts.join("\n"));
        let (title, created, size) = (html_escape(&self.title), html_escape(&self.created_at), self.font_size_pt.to_string());
        fill(PAGE, |name| match name {
            "title" => &title,
            "created_at" => &created,
            "font_size" => &size,
            "title_color" => if self.highlight_title { "color:#c83200;" } else { "" },
            "editor_css" => on(EDITOR_CSS),
            "toolbar" => on(TOOLBAR),
            "body" => &table,
            "fit_script" => on(FIT_JS),
            "script" => &script,
            other => unreachable!("雛形の知らない名前: {other}"),
        })
    }
}

/// 雛形の `@@名前@@` を埋める。埋めた中身は、もう一度見ない
fn fill<'a>(template: &str, value: impl Fn(&str) -> &'a str) -> String {
    template.split("@@").enumerate().map(|(i, part)| if i % 2 == 0 { part } else { value(part) }).collect::<Vec<_>>().concat()
}

/// 明細が無いときの頁(白紙を出さない)
pub fn empty_page(kind: Kind, line: &str) -> String {
    let line = html_escape(display_name(line));
    fill(EMPTY, |name| if name == "label" { kind.label() } else { &line })
}

/// 見本と比べるための、幅の書き方
pub fn widths_text(doc: &Document) -> Vec<String> {
    doc.column_widths().iter().map(|w| repr(*w)).collect()
}
