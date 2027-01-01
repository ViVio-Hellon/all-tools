//! 計算結果の印刷画面(元: `tools/nippou/nippou/reporting/gw_print.py` `app/routes/gw.py` の `_print_data`)

use super::weigh::{per_pack_columns, LABELS, BAND, VC};
use super::{course, Sheet};
use crate::numeric::format_fixed;
use crate::pynum::Num;
use crate::pystr::html_escape as esc;

const TITLE: &str = "梱包資材重量計算結果";
const STYLE: &str = include_str!("print.css");
const TOOLBAR: &str = include_str!("toolbar.html");
const AUTO: &str = "<script>\nwindow.addEventListener(\"load\", function () { setTimeout(function () { window.print(); }, 200); });\n</script>";

#[derive(Default)]
struct Row {
    label: String,
    value: String,
    unit: &'static str,
    unused: bool,
    strong: bool,
    sub: String,
}

fn said(label: &str, value: impl Into<String>) -> Row {
    Row { label: label.into(), value: value.into(), ..Row::default() }
}

fn weighed(label: &str, v: f64, unit: &'static str) -> Num<Row> {
    Ok(Row { unit, ..said(label, format_fixed(v, 2)?) })
}

fn counted(label: &str, v: f64, unit: &'static str) -> Num<Row> {
    Ok(Row { unit, ..said(label, format_fixed(v, 0)?) })
}

fn table(rows: &[Row]) -> String {
    let each: String = rows.iter().map(|r| {
        let class = match (r.strong, r.unused) { (true, true) => " class=\"strong unused\"", (true, _) => " class=\"strong\"", (_, true) => " class=\"unused\"", _ => "" };
        let sub = if r.sub.is_empty() { String::new() } else { format!("<span class=\"sub\">{}</span>", esc(&r.sub)) };
        format!("<tr{class}><td class=\"label\">{}{sub}</td><td class=\"value\">{}</td><td class=\"unit\">{}</td></tr>", esc(&r.label), esc(&r.value), esc(r.unit))
    }).collect();
    format!("<table><tbody>{each}</tbody></table>")
}

pub struct Paper<'a> {
    /// 画面の欄の字(空白を落としたもの)
    pub field: &'a dyn Fn(&str) -> String,
    pub packs: i64,
    pub provenance: Vec<(&'static str, String)>,
    pub at: String,
    pub auto: bool,
}

pub fn build(s: &Sheet, p: &Paper<'_>) -> Num<String> {
    let product: Vec<Row> = [("lot_no", "LotNo"), ("order_no", "オーダーNo"), ("material", "材質"), ("temper", "調質"), ("usage_code", "用途コード"), ("pack_spec_no", "包装仕様"), ("unit_weight_kg", "単重(kg)"), ("course", "コース"), ("customer", "得意先"),
        ("delivery", "納入先"), ("sender", "送り先")].iter().map(|(key, label)| said(label, Some((p.field)(key)).filter(|t| !t.is_empty()).unwrap_or("－".into()))).collect();
    let g = course::mark(&(p.field)("g_course"));
    let d = &s.dims;
    let dimensions = [Row { sub: g.as_ref().map_or_else(String::new, |g| g.1.clone()), ..weighed("板厚", d.t, "mm")? }, weighed("板幅", d.w, "mm")?, weighed("板丈", d.l, "mm")?, counted("梱包締枚数", d.count, "枚")?, counted("縦バンド本数", d.vertical, "本")?,
        counted("横バンド本数", d.horizontal, "本")?, weighed("梱包高さ(パレット含)", d.height, "mm")?, weighed("パレット+蓋の重量", d.pallet, "kg")?, said("積み形態", format!("{}山積み", d.columns)),
        Row { sub: "1山なら梱包締枚数そのまま".into(), ..counted("積み枚数", d.stack(), "枚")? }];
    let used_row = |label: &str, used: bool, v: f64, sub: String| -> Num<Row> { Ok(Row { unused: !used, sub, ..if used { weighed(label, v, "kg")? } else { said(label, "－") } }) };
    let mut materials = (0..7).map(|i| used_row(LABELS[i], s.used[i], s.weights.each[i], if i == BAND { s.band.clone() } else { String::new() })).collect::<Num<Vec<Row>>>()?;
    let sides: Vec<String> = (0..2).filter(|i| s.film.sides[*i]).map(|i| format!("{} {}", ["上面", "下面"][i], s.film.names[i])).collect();
    materials.push(used_row(VC, s.film.used, s.weights.vc, sides.join(" / "))?);
    let strong = |r: Row| Row { strong: true, ..r };
    let mut totals = vec![strong(weighed("梱包資材重量", s.weights.total(), "kg")?)];
    if let Some(v) = s.combined {
        totals.push(weighed("積合せ重量", v, "kg")?);
    }
    totals.push(strong(weighed("風袋総重量", s.tare, "kg")?));
    match (s.input, s.gross) {
        (Some(input), Some(gross)) => totals.extend([weighed("Aインプット重量", input, "kg")?, strong(weighed("GW(総重量)", gross, "kg")?)]),
        _ => totals.push(Row { unused: true, ..said("GW(総重量)", "Aインプット重量が未入力") }),
    }
    let (lot, order) = ((p.field)("lot_no"), (p.field)("order_no"));
    let subject: Vec<String> = [(!lot.is_empty()).then(|| format!("LotNo {lot}")), (!order.is_empty()).then(|| format!("オーダーNo {order}")), g.map(|g| format!("Gコース({})", g.0))].into_iter().flatten().collect();
    let subject = subject.join(" / ");
    let heading = if subject.is_empty() { String::new() } else { format!("<span class=\"subject\">{}</span>", esc(&subject)) };
    let origin: String = p.provenance.iter().map(|(k, v)| format!("<span><b>{}</b> {}</span>", esc(k), esc(v))).collect();
    Ok(format!(
        "<!DOCTYPE html>\n<html lang=\"ja\">\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n{TOOLBAR}\n<div class=\"paper\">\n<div class=\"head\">\n  <h1>{TITLE}</h1>\n  {heading}\n</div>\n\
         <div class=\"cols\">\n  <section>\n    <h2>製品情報</h2>\n    {}\n    <h2 style=\"margin-top:8px\">梱包の形</h2>\n    {}\n  </section>\n  <section>\n    <h2>使う資材と重量(1梱包ぶん)</h2>\n    {}\n    \
         <h2 style=\"margin-top:8px\">合計(1梱包ぶん)</h2>\n    {}\n  </section>\n</div>\n{}\n<div class=\"provenance\">{origin}</div>\n<div class=\"generated-at\">生成日時: {}</div>\n</div>\n{}\n</body>\n</html>\n",
        esc(crate::pynum::strip(&format!("{TITLE} {subject}"))), table(&product), table(&dimensions), table(&materials), table(&totals), packs(s, p.packs)?, esc(&p.at), if p.auto { AUTO } else { "" }))
}

/// 「◯梱包ぶん」の段。1梱包なら無し
fn packs(s: &Sheet, packs: i64) -> Num<String> {
    if packs <= 1 {
        return Ok(String::new());
    }
    let rows = per_pack_columns().iter().zip(s.weights.unit(s.dims.pallet)).enumerate().map(|(i, (label, v))| {
        let used = match i { 0..=6 => s.used[i], 7 => s.film.used, _ => true };
        Ok(Row { strong: i > 7, unused: !used, ..weighed(label, v * packs as f64, "kg")? })
    }).collect::<Num<Vec<Row>>>()?;
    let (left, right) = rows.split_at(rows.len().div_ceil(2));
    Ok(format!("\n<div class=\"packs\">\n  <h2>{packs}梱包ぶんの資材重量</h2>\n  <div class=\"cols\">\n    <section>{}</section>\n    <section>{}</section>\n  </div>\n  <p class=\"note\">\n    1梱包ぶんに梱包数を掛けたものです。積合せ重量・Aインプット重量・GWは\n    \
                梱包の数で増えるものではないので、ここには入れていません。\n  </p>\n</div>\n", table(left), table(right)))
}

/// 計算できないときの紙
pub fn missing(message: &str) -> String {
    format!("<!DOCTYPE html>\n<html lang=\"ja\">\n<head>\n<meta charset=\"utf-8\">\n<title>{TITLE}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<div class=\"head\"><h1>{TITLE}</h1></div>\n<p class=\"note\">{}</p>\n</body>\n</html>\n", esc(message))
}
