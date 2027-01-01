//! 梱包資材の重さ(GW)の計算(元: `tools/nippou/app/routes/gw.py`)
//!
//! 読む場所・ライン・版は、日報(Python)が設定から決めて渡す。記録(CSV・JSON Lines)は、ここが書く

mod auto;
mod breakdown;
pub(super) mod course;
mod figure;
pub(super) mod masters;
mod print;
mod record;
mod weigh;

use std::path::PathBuf;
use std::time::Duration;

use chrono::NaiveDateTime;
use serde_json::{json, Map, Value as J};

pub use self::auto::BANDS;
use self::masters::{get, rate, Places, Rate};
use self::record::{Book, Entry, Kept};
use self::weigh::{Dims, Film, Problem, Weights, BAND, KEYS, LABELS};
use super::{copier, paths, text};
use crate::log;
use crate::pyjson::{py_str, truthy};
use crate::pynum::{py_float, round, strip, NumError};
use crate::pystr::nfkc;

/// 計算に使った値と、答え
pub struct Sheet {
    pub dims: Dims,
    pub used: [bool; 7],
    pub rates: [Rate; 7],
    /// マスタで引いた名前
    pub names: [String; 7],
    pub band: String,
    pub film: Film,
    pub weights: Weights,
    /// 積合せ重量(使うときだけ)
    pub combined: Option<f64>,
    pub input: Option<f64>,
    pub tare: f64,
    pub gross: Option<f64>,
    material: J,
    stamp: String,
}

/// 読めなかったときに、読み直すまで待つ秒
pub(super) const WAIT: f64 = 0.5;

pub(super) fn places(given: &J) -> Places {
    Places { copier: copier(text(given, "copies").as_ref()), lots: paths(&given["lots"]), allocations: paths(&given["allocations"]), orders: paths(&given["orders"]), table: text(given, "table").into(), material: text(given, "material").into(),
             material_table: text(given, "material_table").into(), vc_table: text(given, "vc_table").into(), wait: Duration::from_secs_f64(given["wait"].as_f64().unwrap_or(WAIT)),
             rules: auto::Rules { exports: given["rules"].clone(), customers: given["pet_customers"].clone(), specs: given["pet_specs"].clone() }, notes: Default::default() }
}

/// 手元の記録の置き場所。候補(`local`)のうち、もうあるもの。無ければ、作れる所
fn kept_at(given: &J) -> PathBuf {
    let all = paths(&given["record"]["local"]);
    let found = all.iter().find(|p| p.exists()).or_else(|| all.iter().find(|p| p.parent().is_some_and(|up| up.exists()))).or(all.last());
    found.cloned().unwrap_or_default()
}

fn book(given: &J) -> Book {
    let of = &given["record"];
    Book { local: kept_at(given), shared: Some(text(of, "shared")).filter(|t| !t.is_empty()).map(Into::into), pc: text(of, "pc").into(), user: text(of, "user").into(), line: text(of, "line").into(), versions: of["versions"].clone(), format: text(of, "format").into() }
}

/// 画面の頼みごと1つ。答えは `{"status": 番号, "body": 本文}`。記録したときは `problems`(書けなかったわけ)も
pub fn answer(given: &J, now: NaiveDateTime) -> Result<J, String> {
    let (at, body) = (places(given), &given["body"]);
    if !body.is_object() {
        return Err("本文の形が違います".into());
    }
    let ok = |body: J| Ok(json!({"status": 200, "body": body}));
    match text(given, "act") {
        "names" => ok(json!(at.vc_rows().iter().map(|r| get(r, "品名")).filter(|n| !n.is_empty()).collect::<Vec<_>>())),
        "stamp" => ok(json!({"stamp": record::stamp(&at.material)})),
        "records" => ok(record::recent(&kept_at(given), 300)?),
        "lot" => lot(&at, body),
        "order" => order(&at, body),
        "calculate" => calculate(&at, &book(given), body, now),
        "print" => print_page(&at, &book(given), body, now),
        other => Err(format!("知らない仕事です: {other}")),
    }
}

// ------------------------------------------------------------------ 入力を読む
fn number(v: &J) -> Result<f64, String> {
    let v = match v {
        J::Null => 0.0,
        v => py_float(strip(&py_str(v))).unwrap_or(0.0),
    };
    if v.is_finite() { Ok(v) } else { Err("数ではない入力です".into()) }
}

fn on(v: &J) -> bool {
    match v {
        J::Bool(b) => *b,
        v => truthy(v) && !["", "0", "false", "off", "no"].contains(&strip(&py_str(v)).to_lowercase().as_str()),
    }
}

/// Python の `str(payload.get(名前, 決まり))`
fn word(body: &J, name: &str, default: &str) -> String {
    body.get(name).map_or(default.into(), py_str)
}

fn refuse(problems: Vec<Problem>) -> J {
    let each: Vec<J> = problems.iter().map(|(field, message)| json!({"field": field, "message": message})).collect();
    json!({"error": {"code": "bad_input", "message": problems[0].1, "field": problems[0].0}, "problems": each})
}

/// 計算する。`Ok(Err(断り))` は、入力かマスタを直してもらうとき
fn compute(at: &Places, body: &J, flags: &J, now: NaiveDateTime) -> Result<Result<Sheet, J>, String> {
    let n = |name: &str| number(&body[name]);
    let pattern = Some(n("stack_pattern")?).filter(|v| *v != 0.0).unwrap_or(1.0) as i64;
    let dims = Dims { t: n("thickness_mm")?, w: n("width_mm")?, l: n("length_mm")?, count: n("count")?, vertical: n("vertical_bands")?, horizontal: n("horizontal_bands")?, height: n("pack_height_mm")?, pallet: n("pallet_weight_kg")?,
                      columns: if (1..=3).contains(&pattern) { pattern } else { 1 } };
    let mut film = Film { used: on(&body["use_vc"]), sides: [on(&body["vc_side_a"]), on(&body["vc_side_b"])], names: [word(body, "vc_name_a", ""), word(body, "vc_name_b", "")], rates: [Rate::default(); 2] };
    let load = n("combined_load_kg")?;
    let combined = on(&body["use_combined_load"]).then_some(load);
    let problems = weigh::check(&dims, &word(body, "pack_spec_no", ""), combined, &film);
    if !problems.is_empty() {
        return Ok(Err(refuse(problems)));
    }
    if truthy(flags) && !flags.is_object() {
        return Err("資材の形が違います".into());
    }
    let used = KEYS.map(|k| flags.get(k).is_none_or(on));
    let band = word(body, "band_kind", auto::BANDS[0]);
    let mut names = LABELS.map(str::to_string);
    names[BAND] = if auto::BANDS[..2].contains(&band.as_str()) { format!("帯鉄{band}") } else { band.clone() };
    let (material, stamp) = (record::material(&at.material, now), record::stamp(&at.material));
    let rows = at.material_rows();
    if rows.is_empty() {
        return Ok(Err(refuse(vec![("materials", weigh::UNREADABLE.into())])));
    }
    let rates: [Rate; 7] = std::array::from_fn(|i| rate(&rows, "梱包資材名", &names[i]));
    let problems = weigh::missing(&used, &rates, &names);
    if !problems.is_empty() {
        return Ok(Err(refuse(problems)));
    }
    let rows = at.vc_rows();
    film.rates = std::array::from_fn(|i| rate(&rows, "品名", &film.names[i]));
    let weights = Weights::new(&dims, &used, &rates, &film);
    let problems = weigh::missing_film(&film, weights.vc);
    if !problems.is_empty() {
        return Ok(Err(refuse(problems)));
    }
    let tare = dims.pallet + weights.total() + combined.unwrap_or(0.0);
    let input = Some(n("input_weight_kg")?).filter(|v| *v != 0.0);
    let gross = input.map(|v| tare + v);
    let whole = dims.bases().into_iter().chain([dims.vc_base(), (tare + weights.total()) * weigh::PER_PACK_ROWS as f64, gross.unwrap_or(0.0)]).chain(rates.iter().chain(&film.rates).flat_map(|r| [r.unit, r.factor]));
    if !whole.into_iter().all(f64::is_finite) {
        return Err("数が大きすぎます".into());
    }
    Ok(Ok(Sheet { dims, used, rates, names, band, film, weights, combined, input, tare, gross, material, stamp }))
}

fn results(s: &Sheet) -> J {
    json!({"material_total": round(s.weights.total(), 2), "tare_weight": round(s.tare, 2), "gross_weight": s.gross.map(|v| round(v, 2))})
}

fn keep(book: &Book, s: &Sheet, body: &J, kind: &'static str, packs: i64, now: NaiveDateTime) -> Kept {
    let value = |r: &Rate| json!({"単位質量": r.unit, "係数": r.factor});
    let mut rates: Map<String, J> = (0..7).filter(|i| s.used[*i]).map(|i| (s.names[i].clone(), value(&s.rates[i]))).collect();
    if s.film.used {
        rates.extend((0..2).filter(|i| s.film.sides[*i] && !s.film.names[*i].is_empty()).map(|i| (format!("VC {}", s.film.names[i]), value(&s.film.rates[i]))));
    }
    let subject: Map<String, J> = ["lot_no", "order_no", "pack_spec_no"].iter().map(|k| (k.to_string(), json!(record::or_empty(&body[*k])))).collect();
    book.record(Entry { kind, material: s.material.clone(), rates, subject: J::Object(subject), results: results(s), packs }, now)
}

// ------------------------------------------------------------------ 計算と印刷
fn calculate(at: &Places, book: &Book, body: &J, now: NaiveDateTime) -> Result<J, String> {
    let s = match compute(at, body, &body["flags"], now)? {
        Ok(s) => s,
        Err(no) => return Ok(json!({"status": 422, "body": no})),
    };
    let product: Vec<(&str, String)> = [("lot_no", "LotNo"), ("order_no", "オーダーNo"), ("pack_spec_no", "包装仕様")].into_iter().map(|(key, label)| (label, strip(&word(body, key, "")).to_string())).collect();
    let (shown, text) = breakdown::build(&s, &product);
    let unit = s.weights.unit(s.dims.pallet);
    let table: Vec<Vec<f64>> = (1..=weigh::PER_PACK_ROWS).map(|n| unit.iter().map(|v| round(v * n as f64, 2)).collect()).collect();
    let mut weights: Map<String, J> = (0..7).map(|i| (LABELS[i].to_string(), json!(round(s.weights.each[i], 2)))).collect();
    weights.insert(weigh::VC.into(), json!(round(s.weights.vc, 2)));
    let stack = if s.dims.columns == 1 { json!(s.dims.stack()) } else { json!(s.dims.stack() as i64) };
    let mut out = json!({"stack_count": stack, "breakdown": shown, "breakdown_text": text, "weights": weights, "per_pack": {"columns": weigh::per_pack_columns(), "rows": table}, "master_stamp": s.stamp,
                         "figure": figure::draw(&s.dims, s.used[5], &s.band), "message": "計算しました"});
    for (k, v) in results(&s).as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    let kept = keep(book, &s, body, "計算", 0, now);
    out["record"] = kept.view;
    Ok(json!({"status": 200, "body": out, "problems": kept.problems}))
}

/// 印刷画面。`body` は、URL に付いた字のまま
fn print_page(at: &Places, book: &Book, body: &J, now: NaiveDateTime) -> Result<J, String> {
    let packs = match py_float(Some(strip(&word(body, "packs", "None"))).filter(|t| !t.is_empty()).unwrap_or("1")) {
        Some(v) if v.is_infinite() => return Err("梱包数が大きすぎます".into()),
        Some(v) if !v.is_nan() => (v as i64).clamp(1, 100),
        _ => 1,
    };
    let flags = body.get("flags").map_or(J::Null, |v| {
        let chosen = py_str(v);
        let chosen: Vec<&str> = chosen.split(',').map(strip).collect();
        json!(KEYS.map(|k| (k.to_string(), json!(chosen.contains(&k)))).into_iter().collect::<Map<_, _>>())
    });
    let html = |text: String| json!({"status": 200, "body": {"html": text}});
    let s = match compute(at, body, &flags, now)? {
        Ok(s) => s,
        Err(no) => return Ok(html(print::missing(&format!("{} 画面に戻って直してから、もう一度開いてください。", text(&no["error"], "message"))))),
    };
    log::info("nippou.ui", &format!("button_click name=gw_print line= {packs}梱包"));
    let field = |name: &str| strip(&word(body, name, "")).to_string();
    let mut paper = print::Paper { field: &field, packs, provenance: vec![], at: now.format("%Y-%m-%d %H:%M:%S").to_string(), auto: body.get("print").is_some_and(|v| v == "1") };
    let broken = |e: NumError| e.0.to_string();
    print::build(&s, &paper).map_err(broken)?;                  // 刷れないものは、記録しない
    let kept = keep(book, &s, body, "印刷画面", packs, now);
    paper.provenance = record::provenance(&kept.view);
    let mut out = html(print::build(&s, &paper).map_err(broken)?);
    out["problems"] = kept.problems;
    Ok(out)
}

// ------------------------------------------------------------------ ロット・受注
fn empty(field: &str, message: &str) -> J {
    json!({"status": 400, "body": {"error": {"code": "empty", "message": message, "field": field}}})
}

fn lot(at: &Places, body: &J) -> Result<J, String> {
    let lot: String = nfkc(&word(body, "lot_no", "")).to_uppercase().chars().filter(char::is_ascii_alphanumeric).take(super::lots::LOT_LENGTH).collect();
    if lot.is_empty() {
        return Ok(empty("lot_no", "LotNoを入力してください"));
    }
    let none = |more: J, message: String| {
        let mut out = json!({"found": false, "allocations": [], "message": message});
        if more == true {
            out["unreadable"] = more;
        }
        Ok(json!({"status": 200, "body": out}))
    };
    let info = match at.lot(&lot) {
        Err(why) => return none(json!(true), format!("仕掛ロットを読めませんでした: {why}。手入力してください。")),
        Ok(None) => return none(J::Null, "該当データがありません。手入力してください。".into()),
        Ok(Some(info)) => info,
    };
    if !info.plain() {
        return Err("数ではない寸法です".into());
    }
    let (found, unread) = match at.allocations(&lot) {
        Ok(found) => (found, String::new()),
        Err(why) => {
            log::warn("nippou.app.routes.gw", &format!("仕掛引当を読めませんでした lot_no={lot}: {why}"));
            (vec![], format!("仕掛引当を読めませんでした: {why}。"))
        }
    };
    let (shown, size, g) = info.json();
    let mut out = json!({"found": true, "lot": shown, "size": size, "g_course": g, "allocations": found.iter().map(|a| a.json()).collect::<Vec<_>>(), "message": ""});
    match &found[..] {
        [] => out["message"] = json!(format!("{}オーダーNoが分からないので、ＶＣ・合紙・単重は手で入れてください。", if unread.is_empty() { "SIKAHIKI にこのロットの引当がありません。" } else { &unread })),
        [one] => {
            for (k, v) in order_body(at, &one.order, &json!({}))?.as_object().into_iter().flatten() {
                out[k] = v.clone();
            }
        }
        many => out["message"] = json!(format!("引当が{}件あります。オーダーNoを選んでください。", many.len())),
    }
    Ok(json!({"status": 200, "body": out}))
}

fn order_body(at: &Places, order: &str, body: &J) -> Result<J, String> {
    let none = |message: String| Ok(json!({"order": null, "auto": null, "message": message}));
    let row = match at.order(order) {
        Err(why) => return none(format!("仕掛受注を読めませんでした: {why}。ＶＣ・合紙・単重は手で入れてください。")),
        Ok(None) => return none(format!("SIKAODR に受注 {order} がありません。ＶＣ・合紙・単重は手で入れてください。")),
        Ok(Some(row)) => row,
    };
    let shown = masters::order_json(&row).ok_or("数ではない単重です")?;
    let t = |name| get(&row, name);
    let chosen = auto::select(&auto::Order { front: t("VC_表"), back: t("VC_裏"), interleaf: t("合紙"), customer: t("取引先名称"), delivery: t("納入先名称"), spec: t("包装仕様NO") }, &at.rules, Some(number(&body["vertical_bands"])?).filter(|v| *v != 0.0));
    Ok(json!({"order": shown, "auto": chosen, "message": ""}))
}

fn order(at: &Places, body: &J) -> Result<J, String> {
    let order = word(body, "order_no", "");
    let order = strip(&order);
    if order.is_empty() {
        return Ok(empty("order_no", "オーダーNoを選んでください"));
    }
    let mut out = order_body(at, order, body)?;
    out["found"] = json!(!out["order"].is_null());
    Ok(json!({"status": 200, "body": out}))
}
