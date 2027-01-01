//! 早見表の枠とマスを、画面から足す・消す・出し方を変える(元: `tools/nippou/nippou/vc/grid.py`)

use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::calc::{to_int, vc_length};
use super::db::{self, float, int, json_of, put, q, row, rows, Bad, Desk, Done};
use super::master::{Reader, ROUNDINGS};
use super::seed::TONES;
use crate::log;
use crate::pyjson::py_str;
use crate::pynum::{format_g, py_float, strip, NumError, Value};
use crate::pystr::nfkc;

const NAME: &str = "nippou.vc.grid";
const MAX_INSIDES: usize = 10;
const MAX_THICKNESSES: usize = 40;
const LIMIT_MM: f64 = 1000.0;
const VCATU_MAX_MM: f64 = 1.0;
const VCATU_UM: std::ops::RangeInclusive<f64> = 20.0..=1000.0;

pub const BAD_VALUE: &str = "bad_value";

/// 画面に返す結び。断りなら `reason` が付く
pub struct Reply {
    pub message: String,
    pub reason: &'static str,
}

impl Reply {
    fn ok(message: String) -> Self {
        Self { message, reason: "" }
    }

    fn no(message: String) -> Self {
        Self { message, reason: BAD_VALUE }
    }
}

impl From<NumError> for Bad {
    fn from(e: NumError) -> Self {
        Bad::Shape(e.0.into())
    }
}

fn g(v: f64) -> String {
    format_g(v, 6)
}

fn film(mm: f64) -> String {
    format!("{}mm({}μm)", g(mm), g(mm * 1000.0))
}

fn shown(values: &[f64]) -> Vec<String> {
    values.iter().map(|v| g(*v)).collect()
}

/// 欄の字。無ければ空(`null` は Python の `str(None)`)
fn field(body: &J, name: &str) -> String {
    body.get(name).map_or_else(String::new, py_str)
}

fn name_of(body: &J, name: &str) -> String {
    strip(&field(body, name)).to_string()
}

/// 空白・読点・斜線などで区切った数の並び(小さい順・同じ数は1つ)
fn numbers(text: &str, label: &str, most: usize) -> Result<Vec<f64>, String> {
    let raw = nfkc(text).replace(['、', ',', '，', ';', '\n', '\t', '/'], " ");
    let mut out: Vec<f64> = Vec::new();
    for w in raw.split(' ').filter(|w| !w.is_empty()) {
        let v = py_float(w).ok_or_else(|| format!("{label}に数でないものがあります: {w}"))?;
        if !(v > 0.0 && v <= LIMIT_MM) {
            return Err(format!("{label}は 0 より大きく {} 以下の mm で入れてください: {w}", g(LIMIT_MM)));
        }
        if !out.contains(&v) {
            out.push(v);
        }
    }
    if out.is_empty() {
        return Err(format!("{label}を1つ以上入れてください(例: 5, 8, 10)。"));
    }
    if out.len() > most {
        return Err(format!("{label}は一度に {most} 個までです(いま {} 個)。", out.len()));
    }
    out.sort_by(f64::total_cmp);
    Ok(out)
}

fn sides(body: &J) -> Result<(Vec<f64>, Vec<f64>), String> {
    Ok((numbers(&field(body, "insides"), "内径", MAX_INSIDES)?, numbers(&field(body, "thicknesses"), "肉厚", MAX_THICKNESSES)?))
}

/// VC厚。mm でも μm でも入れられる(単位が無ければ、1 より大きい数は μm)
fn thickness_of(text: &str, empty: &str) -> Result<f64, String> {
    let whole = nfkc(text);
    let raw = strip(&whole);
    if raw.is_empty() {
        return Err(empty.into());
    }
    let lower = raw.to_lowercase().replace(' ', "");
    let (body, unit) = [("μm", "um"), ("µm", "um"), ("um", "um"), ("mm", "mm")].iter().find_map(|(tail, unit)| lower.strip_suffix(tail).map(|b| (b, *unit))).unwrap_or((&lower, ""));
    let value = py_float(body).ok_or_else(|| format!("VC厚が数ではありません: {raw}"))?;
    let hint = "(mm なら 0.10 のように、μm なら 100 のように)";
    if value.is_nan() || value <= 0.0 {
        return Err(format!("VC厚は 0 より大きく入れてください{hint}: {raw}"));
    }
    let (low, high) = (g(*VCATU_UM.start()), g(*VCATU_UM.end()));
    if unit == "um" || (unit.is_empty() && value > VCATU_MAX_MM) {
        if VCATU_UM.contains(&value) {
            return Ok(value / 1000.0);
        }
        return Err(if unit == "um" {
            format!("VC厚 {raw} は μm として {low}〜{high} の外です{hint}")
        } else if value > *VCATU_UM.end() {
            format!("VC厚 {raw} は μm としても厚すぎます({high}μm まで){hint}")
        } else {
            format!("VC厚 {raw} は mm なら厚すぎ({}mm まで)、μm なら薄すぎ({low}μm から)です{hint}", g(VCATU_MAX_MM))
        });
    }
    if value <= VCATU_MAX_MM { Ok(value) } else { Err(format!("VC厚は {}mm 以下で入れてください{hint}: {raw}", g(VCATU_MAX_MM))) }
}

// ------------------------------------------------------------------ 一覧
type Cell = (f64, f64, Value);

fn cells_of(conn: &Connection, block: &str) -> Done<Vec<Cell>> {
    rows(conn, "SELECT 内径, 肉厚, 長さ FROM \"早見表値\" WHERE 品種名 = ? ORDER BY 内径, 肉厚", &[block.into()])?.into_iter().map(|r| Ok((float(&r[0])?, float(&r[1])?, r[2].clone()))).collect()
}

fn cells_text<'a>(cells: impl IntoIterator<Item = &'a Cell>) -> J {
    cells.into_iter().map(|(i, t, length)| json!([g(*i), g(*t), json_of(length)])).collect()
}

/// 小さい順・同じ数は1つ
fn distinct(values: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut out: Vec<f64> = values.collect();
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

fn count_by(values: impl Iterator<Item = f64>) -> J {
    let mut out: Map<String, J> = Map::new();
    for v in values {
        let n = out.entry(g(v)).or_insert(json!(0));
        *n = json!(n.as_i64().unwrap_or(0) + 1);
    }
    J::Object(out)
}

/// 早見表の枠の一覧(設定の画面)
pub fn blocks(conn: &Connection) -> Done<J> {
    let mut out = Vec::new();
    for r in rows(conn, "SELECT b.品種名, b.計算品種, b.業者名, b.枠色, p.VC厚 FROM \"早見表ブロック\" b LEFT JOIN \"VC品種\" p ON p.品種名 = b.計算品種 ORDER BY b.表示順, b.rowid", &[])? {
        let cells = rows(conn, "SELECT 内径, 肉厚, 長さ FROM \"早見表値\" WHERE 品種名 = ?", &[r[0].clone()])?.into_iter().map(|c| Ok((float(&c[0])?, float(&c[1])?, c[2].clone()))).collect::<Done<Vec<Cell>>>()?;
        let product = r[1].text_or_empty();
        let vcatu = if r[4] == Value::Null { None } else { Some(float(&r[4])?) };
        let kind = if product.is_empty() {
            "固定値: マスに入れた長さをそのまま出す(VC品種と結びついていない)".to_string()
        } else {
            format!("式: VC品種「{product}」の VC厚 {} から出す", vcatu.map_or("?mm".into(), film))
        };
        let empty = if product.is_empty() { cells.iter().filter(|c| c.2 == Value::Null).count() } else { 0 };
        out.push(json!({"name": r[0].py_str(), "product": product, "vcatu": vcatu.map_or_else(String::new, g), "vendor": r[2].text_or_empty(), "tone": r[3].text_or_empty(), "kind": kind,
                        "insides": shown(&distinct(cells.iter().map(|c| c.0))), "thicknesses": shown(&distinct(cells.iter().map(|c| c.1))), "cells": cells.len(),
                        "inside_cells": count_by(cells.iter().map(|c| c.0)), "thickness_cells": count_by(cells.iter().map(|c| c.1)), "empty": empty}));
    }
    Ok(json!(out))
}

/// VC品種の一覧(設定の画面)
pub fn products(conn: &Connection) -> Done<J> {
    let count = |sql: &str, name: &Value| -> Done<i64> { row(conn, sql, std::slice::from_ref(name))?.map_or(Ok(0), |r| int(&r[0])) };
    let mut out = Vec::new();
    for r in rows(conn, "SELECT 品種名, VC厚, 業者名, 有効 FROM \"VC品種\" ORDER BY 表示順, rowid", &[])? {
        let used: Vec<String> = rows(conn, "SELECT 品種名 FROM \"早見表ブロック\" WHERE 計算品種 = ? ORDER BY 表示順, rowid", &[r[0].clone()])?.iter().map(|b| b[0].py_str()).collect();
        let mut cells = 0;
        for b in &used {
            cells += count("SELECT COUNT(*) FROM \"早見表値\" WHERE 品種名 = ?", &b.as_str().into())?;
        }
        let choices = count("SELECT COUNT(*) FROM \"VC内径選択肢\" WHERE 品種名 = ?", &r[0])?;
        out.push(json!({"name": r[0].py_str(), "vcatu": g(float(&r[1])?), "vendor": r[2].text_or_empty(), "active": r[3].truthy(), "blocks": used, "cells": cells, "choices": choices}));
    }
    Ok(json!(out))
}

// ------------------------------------------------------------------ 書く
fn rounding(conn: &Connection) -> Done<&'static str> {
    let mode = row(conn, "SELECT 値 FROM \"アプリ設定\" WHERE キー = ?", &["早見表の丸め".into()])?.map_or_else(String::new, |r| r[0].py_str());
    Ok(ROUNDINGS.into_iter().find(|r| *r == strip(&mode)).unwrap_or(ROUNDINGS[0]))
}

fn next_order(conn: &Connection, table: &str) -> Done<i64> {
    row(conn, &format!("SELECT MAX(表示順) FROM {}", q(table)), &[])?.map_or(Ok(1), |r| Ok(db::int_or_zero(&r[0])? + 1))
}

fn exists(conn: &Connection, table: &str, name: &str) -> Done<bool> {
    Ok(row(conn, &format!("SELECT 1 FROM {} WHERE 品種名 = ?", q(table)), &[name.into()])?.is_some())
}

fn put_cell(conn: &Connection, desk: &Desk<'_>, block: &str, inside: f64, thickness: f64, length: Option<i64>) -> Done<()> {
    put(conn, "INSERT INTO \"早見表値\" (品種名, 内径, 肉厚, 長さ, 更新日時) VALUES (?, ?, ?, ?, ?)", &[block.into(), inside.into(), thickness.into(), length.map_or(Value::Null, Value::Int), desk.stamp().into()])?;
    Ok(())
}

fn set_length(conn: &Connection, desk: &Desk<'_>, block: &str, inside: f64, thickness: f64, length: i64) -> Done<()> {
    put(conn, "UPDATE \"早見表値\" SET 長さ = ?, 更新日時 = ? WHERE 品種名 = ? AND 内径 = ? AND 肉厚 = ?", &[length.into(), desk.stamp().into(), block.into(), inside.into(), thickness.into()])?;
    Ok(())
}

fn gone(block: &str) -> Bad {
    Bad::Refused(format!("早見表に「{block}」の枠がありません(もう消えています)。"))
}

/// 書けなかったわけを、画面の断りに。`what` は「〜ません」まで。思わぬものは `Err`
fn failed(what: &str, why: Bad) -> Result<Reply, String> {
    let message = why.to_string();
    Ok(match why {
        Bad::Refused(_) => Reply::no(message),
        Bad::Locked(_) => Reply { message, reason: "db_locked" },
        Bad::Unavailable(_) => Reply { message, reason: "no_source" },
        Bad::Sqlite(_) => {
            log::warn(NAME, &format!("{what}でした: {message}"));
            Reply { message: format!("マスタへ書けませんでした: {message}"), reason: "write_failed" }
        }
        Bad::Shape(_) => return Err(message),
    })
}

/// 1つの取引で直す。直せたら更新番号を上げて、すぐ読み直す
fn apply(reader: &Reader<'_>, what: &str, work: impl FnOnce(&Connection) -> Done<String>) -> Result<Reply, String> {
    let done = db::writing(&reader.desk, |conn| {
        let message = work(conn)?;
        db::bump(conn)?;
        Ok(message)
    });
    match done {
        Ok(message) => {
            reader.forget();
            log::info(NAME, &format!("{what}: {message}"));
            Ok(Reply::ok(message))
        }
        Err(why) => failed(&format!("{what}できません"), why),
    }
}

/// 枠にマスをまとめて足す・長さを入れる
pub fn make(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let desk = &reader.desk;
    let block = field(body, "block");
    let (insides, thicknesses) = match sides(body) {
        Ok(found) => found,
        Err(why) => return Ok(Reply::no(why)),
    };
    let (fill, overwrite) = (body.get("fill_empty") != Some(&J::Bool(false)), body.get("overwrite") == Some(&J::Bool(true)));
    struct Made {
        computed: bool,
        film: Option<(f64, String)>,
        mode: &'static str,
        added: usize,
        filled: usize,
        replaced: usize,
        skipped: usize,
    }
    let done = db::writing(desk, |conn| {
        let Some(found) = row(conn, "SELECT 計算品種 FROM \"早見表ブロック\" WHERE 品種名 = ?", &[block.as_str().into()])? else {
            return Err(Bad::Refused(format!("早見表ブロックに「{block}」がありません。先に枠を足してください。")));
        };
        let computed = found[0].truthy();
        let source = if computed { None } else { source_of(conn, body)? };
        let mode = rounding(conn)?;
        let have = cells_of(conn, &block)?;
        let (mut added, mut filled, mut replaced) = (0, 0, 0);
        for &inside in &insides {
            for &thickness in &thicknesses {
                let length = source.as_ref().map(|(v, _)| to_int(vc_length(thickness, *v, inside), mode)).transpose()?;
                let Some(old) = have.iter().find(|c| c.0 == inside && c.1 == thickness) else {
                    put_cell(conn, desk, &block, inside, thickness, length)?;
                    added += 1;
                    continue;
                };
                let Some(length) = length else { continue };
                if old.2 == Value::Null {
                    if fill {
                        set_length(conn, desk, &block, inside, thickness, length)?;
                        filled += 1;
                    }
                } else if overwrite && int(&old.2)? != length {
                    set_length(conn, desk, &block, inside, thickness, length)?;
                    replaced += 1;
                }
            }
        }
        if added + filled + replaced > 0 {
            let mut change = json!({"品種名": block, "内径": shown(&insides), "肉厚": shown(&thicknesses), "足したマス": added});
            if let Some((_, text)) = &source {
                change["長さ"] = json!(format!("{text}から式で({mode})"));
                change["長さを入れたマス"] = json!(filled);
                change["置き換えたマス"] = json!(replaced);
            }
            db::record(conn, desk, "早見表値", "まとめて足す", None, &J::Null, &change)?;
            db::bump(conn)?;
        }
        Ok(Made { computed, film: source, mode, added, filled, replaced, skipped: insides.len() * thicknesses.len() - added })
    });
    let m = match done {
        Ok(m) => m,
        Err(why) => return failed("早見表のマスを足せません", why),
    };
    if m.added + m.filled + m.replaced == 0 {
        return Ok(Reply::ok(format!("「{block}」には {} マスともすでにあります(書いていません)。", m.skipped)));
    }
    reader.forget();
    log::info(NAME, &format!("早見表のマスをまとめて足しました: {block} 足した{} 入れた{} 置き換えた{}", m.added, m.filled, m.replaced));
    let mut parts = Vec::new();
    if m.added > 0 {
        parts.push(format!("{} マス足しました", m.added));
    }
    if m.filled > 0 {
        parts.push(format!("長さが空だった {} マスに長さを入れました", m.filled));
    }
    if m.replaced > 0 {
        parts.push(format!("{} マスの長さを置き換えました", m.replaced));
    }
    let note = match &m.film {
        _ if m.computed => "長さは計算品種の VC厚 から式で出ます。".to_string(),
        Some((_, text)) => format!("長さは、{text} から式で出しました(丸め: {})。", m.mode),
        None => "この枠は計算品種が空なので、長さは空欄です。VC厚 を選ぶか入れてもう一度押すと、空のマスに長さを入れます。".into(),
    };
    let kept = if m.skipped > 0 && m.filled + m.replaced == 0 { format!("すでにあった {} マスはそのままです。", m.skipped) } else { String::new() };
    Ok(Reply::ok(format!("「{block}」{}{}。{kept}{note}", if m.added > 0 { "に" } else { "の" }, parts.join("。"))))
}

/// 固定値の枠に入れる長さの元(VC厚と、その言い方)。入れないなら無し
fn source_of(conn: &Connection, body: &J) -> Done<Option<(f64, String)>> {
    match field(body, "length").as_str() {
        "product" => {
            let product = field(body, "product");
            let found = row(conn, "SELECT VC厚 FROM \"VC品種\" WHERE 品種名 = ?", &[product.as_str().into()])?.filter(|r| r[0].truthy());
            let Some(found) = found else { return Err(Bad::Refused(format!("VC品種に「{product}」がありません。"))) };
            let v = float(&found[0])?;
            Ok(Some((v, format!("VC品種「{product}」の VC厚 {}", film(v)))))
        }
        "value" => {
            let v = thickness_of(&field(body, "vcatu"), "VC厚(mm か μm)を入れてください(または「長さは入れない」を選ぶ)。").map_err(Bad::Refused)?;
            Ok(Some((v, format!("入れた VC厚 {}", film(v)))))
        }
        _ => Ok(None),
    }
}

/// 早見表に品種(枠)を足す。新しい VC品種 も一緒に足せる
pub fn add(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let desk = &reader.desk;
    let (fresh, picked, tone) = (name_of(body, "new_product"), name_of(body, "product"), name_of(body, "tone"));
    let formula = body.get("length").map_or("formula".into(), py_str) != "fixed";
    let check = || -> Result<(Vec<f64>, Vec<f64>, f64), String> {
        let (insides, thicknesses) = sides(body)?;
        if fresh.is_empty() && picked.is_empty() {
            return Err("VC品種を選ぶか、新しい VC品種の名前を入れてください。".into());
        }
        let vcatu = if fresh.is_empty() { 0.0 } else { thickness_of(&field(body, "new_vcatu"), "新しい VC品種の VC厚(mm か μm)を入れてください。")? };
        if !tone.is_empty() && !TONES.iter().any(|t| t.0 == tone) {
            return Err(format!("枠の色は {} のどれかです。", TONES.map(|t| t.1).join(" / ")));
        }
        Ok((insides, thicknesses, vcatu))
    };
    let (insides, thicknesses, fresh_vcatu) = match check() {
        Ok(found) => found,
        Err(why) => return Ok(Reply::no(why)),
    };
    apply(reader, "早見表に品種を足しました", |conn| {
        let (name, vcatu, vendor) = if fresh.is_empty() {
            let Some(found) = row(conn, "SELECT VC厚, 業者名 FROM \"VC品種\" WHERE 品種名 = ?", &[picked.as_str().into()])? else {
                return Err(Bad::Refused(format!("VC品種に「{picked}」がありません(消えたかもしれません)。")));
            };
            (&picked, float(&found[0])?, found[1].text_or_empty())
        } else {
            if exists(conn, "VC品種", &fresh)? {
                return Err(Bad::Refused(format!("VC品種に「{fresh}」はもうあります。「VC品種」の一覧から選んでください。")));
            }
            let vendor = name_of(body, "new_vendor");
            let inside = if let [one] = insides[..] { Value::Float(one) } else { Value::Null };
            put(conn, "INSERT INTO \"VC品種\" (表示順, 品種名, 業者名, VC厚, 内径, 有効, 備考, 更新日時) VALUES (?, ?, ?, ?, ?, 1, ?, ?)",
                &[next_order(conn, "VC品種")?.into(), fresh.as_str().into(), vendor.as_str().into(), fresh_vcatu.into(), inside, "VC長さ計算の設定(早見表に品種を足す)で足しました".into(), desk.stamp().into()])?;
            (&fresh, fresh_vcatu, vendor)
        };
        let typed = name_of(body, "block");
        let block = if typed.is_empty() { name } else { &typed };
        if exists(conn, "早見表ブロック", block)? {
            return Err(Bad::Refused(format!("早見表に「{block}」の枠はもうあります。マスを足すなら下の「選んだ枠を直す」で。別の枠にするなら枠の名前を変えてください。")));
        }
        let used: Vec<String> = rows(conn, "SELECT 枠色 FROM \"早見表ブロック\"", &[])?.iter().map(|r| r[0].py_str()).collect();
        let free = TONES.iter().find(|t| !used.iter().any(|u| u == t.0)).map_or(TONES[0].0, |t| t.0);
        let color = if tone.is_empty() { free } else { &tone };
        put(conn, "INSERT INTO \"早見表ブロック\" (表示順, 品種名, 業者名, 枠色, 有効, 更新日時, 計算品種) VALUES (?, ?, ?, ?, 1, ?, ?)",
            &[next_order(conn, "早見表ブロック")?.into(), block.as_str().into(), vendor.into(), color.into(), desk.stamp().into(), if formula { name.as_str().into() } else { Value::Null }])?;
        let mode = rounding(conn)?;
        for &inside in &insides {
            for &thickness in &thicknesses {
                let length = if formula { None } else { Some(to_int(vc_length(thickness, vcatu, inside), mode)?) };
                put_cell(conn, desk, block, inside, thickness, length)?;
            }
        }
        let count = insides.len() * thicknesses.len();
        let change = json!({"品種名": block, "VC品種": name, "新しいVC品種": !fresh.is_empty(), "VC厚": g(vcatu), "長さ": if formula { "式".into() } else { format!("固定値({mode})") }, "内径": shown(&insides),
                            "肉厚": shown(&thicknesses), "マス": count});
        db::record(conn, desk, "早見表ブロック", "品種を足す", None, &J::Null, &change)?;
        let also = if fresh.is_empty() { String::new() } else { format!("VC品種「{name}」も足しました(計算の品種一覧にも出ます)。") };
        let note = if formula {
            format!("長さは VC品種「{name}」の VC厚 {} から式で出します。", film(vcatu))
        } else {
            format!("長さは VC厚 {} から計算して入れました({mode})。固定値なので、VC厚 を直しても変わりません。", film(vcatu))
        };
        Ok(format!("早見表に「{block}」を足しました(マス {count})。{also}{note}"))
    })
}

fn drop_block(conn: &Connection, block: &str) -> Done<()> {
    put(conn, "DELETE FROM \"早見表値\" WHERE 品種名 = ?", &[block.into()])?;
    put(conn, "DELETE FROM \"早見表ブロック\" WHERE 品種名 = ?", &[block.into()])?;
    Ok(())
}

/// 枠をマスごと消す
pub fn remove(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let block = name_of(body, "block");
    apply(reader, "早見表の枠を消しました", |conn| {
        let found = row(conn, "SELECT rowid, 計算品種, 業者名, 枠色 FROM \"早見表ブロック\" WHERE 品種名 = ?", &[block.as_str().into()])?.ok_or_else(|| gone(&block))?;
        let cells = cells_of(conn, &block)?;
        drop_block(conn, &block)?;
        let product = found[1].text_or_empty();
        let linked = if product.is_empty() { J::Null } else { json!(product) };
        let before = json!({"品種名": block, "計算品種": linked, "業者名": json_of(&found[2]), "枠色": json_of(&found[3]), "マス": cells_text(&cells)});
        db::record(conn, &reader.desk, "早見表ブロック", "枠を消す", Some(int(&found[0])?), &before, &J::Null)?;
        let keep = if product.is_empty() { String::new() } else { format!("VC品種「{product}」は残しています(計算の品種一覧に出ます。要らなければ「VC品種を消す」で)。") };
        Ok(format!("早見表から「{block}」の枠とマス {} を消しました。{keep}", cells.len()))
    })
}

/// 内径・肉厚で選んだマスを消す
pub fn remove_cells(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let block = name_of(body, "block");
    let side = |name: &str, label: &str, most| {
        let text = field(body, name);
        if strip(&text).is_empty() { Ok(vec![]) } else { numbers(&text, label, most) }
    };
    let (insides, thicknesses) = match side("insides", "内径", MAX_INSIDES).and_then(|i| Ok((i, side("thicknesses", "肉厚", MAX_THICKNESSES)?))) {
        Ok((i, t)) if i.is_empty() && t.is_empty() => return Ok(Reply::no("消す内径か肉厚を入れてください(枠ごと消すなら「この枠を消す」)。".into())),
        Ok(found) => found,
        Err(why) => return Ok(Reply::no(why)),
    };
    let hit = |value: f64, wanted: &[f64]| wanted.is_empty() || wanted.iter().any(|w| (value - w).abs() < 1e-9);
    apply(reader, "早見表のマスを消しました", |conn| {
        if !exists(conn, "早見表ブロック", &block)? {
            return Err(gone(&block));
        }
        let cells = cells_of(conn, &block)?;
        let out: Vec<&Cell> = cells.iter().filter(|c| hit(c.0, &insides) && hit(c.1, &thicknesses)).collect();
        let (i, t) = (shown(&insides).join("・"), shown(&thicknesses).join("・"));
        let label = match (i.is_empty(), t.is_empty()) {
            (false, false) => format!("内径 {i} × 肉厚 {t} のマス"),
            (false, true) => format!("内径 {i} の行"),
            _ => format!("肉厚 {t} の列"),
        };
        if out.is_empty() {
            let list = |at: fn(&Cell) -> f64| {
                let mut all = shown(&distinct(cells.iter().map(at)));
                all.dedup();
                if all.is_empty() { "なし".to_string() } else { all.join(", ") }
            };
            return Err(Bad::Refused(format!("「{block}」に {label}はありません(いま 内径: {} / 肉厚: {})。", list(|c| c.0), list(|c| c.1))));
        }
        for c in &out {
            put(conn, "DELETE FROM \"早見表値\" WHERE 品種名 = ? AND 内径 = ? AND 肉厚 = ?", &[block.as_str().into(), c.0.into(), c.1.into()])?;
        }
        db::record(conn, &reader.desk, "早見表値", "マスを消す", None, &json!({"品種名": block, "マス": cells_text(out.iter().copied())}), &J::Null)?;
        let left = cells.len() - out.len();
        let tail = if left > 0 { format!("残りのマスは {left} です。") } else { "この枠のマスは無くなりました。枠ごと消すなら「この枠を消す」で。".into() };
        Ok(format!("「{block}」から {label}(マス {})を消しました。{tail}", out.len()))
    })
}

/// 長さの出し方を、式(VC品種を選ぶ)か固定値(空)にする
pub fn set_source(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let desk = &reader.desk;
    let (block, product) = (name_of(body, "block"), name_of(body, "product"));
    apply(reader, "早見表の長さの出し方を変えました", |conn| {
        let found = row(conn, "SELECT b.rowid, b.計算品種, p.VC厚 FROM \"早見表ブロック\" b LEFT JOIN \"VC品種\" p ON p.品種名 = b.計算品種 WHERE b.品種名 = ?", &[block.as_str().into()])?.ok_or_else(|| gone(&block))?;
        let (line, now) = (int(&found[0])?, found[1].text_or_empty());
        let cells = cells_of(conn, &block)?;
        if product.is_empty() {
            if now.is_empty() {
                return Err(Bad::Refused(format!("「{block}」はもう固定値です。")));
            }
            if found[2] == Value::Null {
                return Err(Bad::Refused(format!("計算品種「{now}」が VC品種 に無いので、いまの数が出せません。")));
            }
            let (vcatu, mode) = (float(&found[2])?, rounding(conn)?);
            for c in &cells {
                set_length(conn, desk, &block, c.0, c.1, to_int(vc_length(c.1, vcatu, c.0), mode)?)?;
            }
            put(conn, "UPDATE \"早見表ブロック\" SET 計算品種 = NULL, 更新日時 = ? WHERE 品種名 = ?", &[desk.stamp().into(), block.as_str().into()])?;
            db::record(conn, desk, "早見表ブロック", "固定値にする", Some(line), &json!({"品種名": block, "計算品種": now, "マス": cells_text(&cells)}),
                       &json!({"品種名": block, "計算品種": null, "長さ": format!("VC厚 {} の式({mode})で入れた", film(vcatu))}))?;
            return Ok(format!("「{block}」を固定値にしました。いま出ていた数(VC品種「{now}」の VC厚 {}mm の式)をそのまま長さとして入れました(マス {})。これからは VC厚 を直しても変わりません。", g(vcatu), cells.len()));
        }
        let Some(target) = row(conn, "SELECT VC厚 FROM \"VC品種\" WHERE 品種名 = ?", &[product.as_str().into()])? else {
            return Err(Bad::Refused(format!("VC品種に「{product}」がありません。")));
        };
        if now == product {
            return Err(Bad::Refused(format!("「{block}」はもう VC品種「{product}」の式で出しています。")));
        }
        put(conn, "UPDATE \"早見表ブロック\" SET 計算品種 = ?, 更新日時 = ? WHERE 品種名 = ?", &[product.as_str().into(), desk.stamp().into(), block.as_str().into()])?;
        let typed: Vec<&Cell> = cells.iter().filter(|c| c.2 != Value::Null).collect();
        let (linked, lost) = if now.is_empty() { (J::Null, cells_text(typed.iter().copied())) } else { (json!(now), J::Null) };
        db::record(conn, desk, "早見表ブロック", "式にする", Some(line), &json!({"品種名": block, "計算品種": linked, "マス": lost}), &json!({"品種名": block, "計算品種": product}))?;
        let unused = if now.is_empty() && !typed.is_empty() { format!("マスに入れてあった長さ({} マス)は使わなくなります(変更履歴に残しています)。", typed.len()) } else { String::new() };
        Ok(format!("「{block}」の長さを VC品種「{product}」の VC厚 {}mm から式で出すようにしました。{unused}", g(float(&target[0])?)))
    })
}

/// VC品種を、使っている枠・内径の選択肢ごと消す
pub fn remove_product(reader: &Reader<'_>, body: &J) -> Result<Reply, String> {
    let product = name_of(body, "product");
    apply(reader, "VC品種を消しました", |conn| {
        let key = [Value::from(product.as_str())];
        let found = row(conn, "SELECT rowid, * FROM \"VC品種\" WHERE 品種名 = ?", &key)?.ok_or_else(|| Bad::Refused(format!("VC品種に「{product}」がありません(もう消えています)。")))?;
        let names: Vec<String> = conn.prepare("SELECT * FROM \"VC品種\" LIMIT 0")?.column_names().iter().map(|n| n.to_string()).collect();
        let before: Map<String, J> = names.into_iter().zip(found[1..].iter().map(json_of)).collect();
        let (mut blocks, mut parts) = (Map::new(), Vec::new());
        for r in rows(conn, "SELECT 品種名 FROM \"早見表ブロック\" WHERE 計算品種 = ? ORDER BY 表示順, rowid", &key)? {
            let b = r[0].py_str();
            let cells = cells_of(conn, &b)?;
            drop_block(conn, &b)?;
            parts.push(format!("早見表の枠「{b}」(マス {})", cells.len()));
            blocks.insert(b, cells_text(&cells));
        }
        let choices = rows(conn, "SELECT 表示名, 内径 FROM \"VC内径選択肢\" WHERE 品種名 = ? ORDER BY 表示順", &key)?.iter().map(|r| Ok(json!([json_of(&r[0]), g(float(&r[1])?)]))).collect::<Done<Vec<J>>>()?;
        put(conn, "DELETE FROM \"VC内径選択肢\" WHERE 品種名 = ?", &key)?;
        put(conn, "DELETE FROM \"VC品種\" WHERE 品種名 = ?", &key)?;
        db::record(conn, &reader.desk, "VC品種", "品種ごと消す", Some(int(&found[0])?), &json!({"VC品種": before, "内径選択肢": choices, "早見表の枠": blocks}), &J::Null)?;
        if !choices.is_empty() {
            parts.push(format!("内径の選択肢 {}", choices.len()));
        }
        let with = if parts.is_empty() { String::new() } else { format!("一緒に消したもの: {}。", parts.join("・")) };
        Ok(format!("VC品種「{product}」を消しました(計算の品種一覧からも消えます)。{with}"))
    })
}
