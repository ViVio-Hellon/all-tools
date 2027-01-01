//! VC長さ計算(元: `tools/nippou/nippou/vc/` `app/routes/vc.py`)
//!
//! 管理者パスワードの確かめと、置き場所の説明は日報(Python)に残る(台帳の 日8)。ここは、確かめたあとの仕事だけを受ける

mod calc;
pub(super) mod db;
mod grid;
mod master;
mod seed;

use std::path::Path;

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

pub use self::master::restart;
pub use self::seed::TONES;
use self::calc::{calculate, fixed, parse_number, Fields};
use self::master::{Reader, Snapshot};
use super::{paths, text};
use crate::log;
use crate::pyjson::text_or_empty;
use crate::pystr::head;

const ROUTES: &str = "nippou.app.routes.vc";

/// 画面の頼みごと1つ。答えは `{"status": 番号, "body": 本文}`
pub fn answer(given: &J, now: NaiveDateTime) -> Result<J, String> {
    let reader = Reader {
        desk: db::Desk { path: Path::new(text(given, "path")), now, who: (given["who"][0].as_str().unwrap_or(""), given["who"][1].as_str().unwrap_or("")) },
        copies: text(given, "copies").into(),
        caches: paths(&given["caches"]),
    };
    reader.heard(given["edits"].as_i64().unwrap_or(0));
    let body = &given["body"];
    let (status, body) = match text(given, "act") {
        "state" => (200, json!({"state": master::state(&reader.current()).map_err(|e| e.0)?})),
        "select" => select(&reader.current(), body)?,
        "inside" => inside(&reader.current(), body)?,
        "run" => run(&reader.current(), body)?,
        "quick" => (200, quick(&reader, "")?),
        "quick-grid" => write(&reader, body, "早見表のマスを足す", "vc_quick_grid", grid::make)?,
        "quick-block" => write(&reader, body, "早見表に品種を足す", "vc_quick_block_add", grid::add)?,
        "quick-block/delete" => write(&reader, body, "早見表の枠を消す", "vc_quick_block_delete", grid::remove)?,
        "quick-block/source" => write(&reader, body, "長さの出し方を変える", "vc_quick_block_source", grid::set_source)?,
        "quick-cells/delete" => write(&reader, body, "早見表のマスを消す", "vc_quick_cells_delete", grid::remove_cells)?,
        "product/delete" => write(&reader, body, "VC品種を消す", "vc_product_delete", grid::remove_product)?,
        other => return Err(format!("知らない仕事です: {other}")),
    };
    Ok(json!({"status": status, "body": body}))
}

fn reply(snap: &Snapshot, fields: &Fields, product: Option<&str>) -> Result<J, String> {
    Ok(json!({"state": master::state(snap).map_err(|e| e.0)?, "fields": fields.json(), "product": product}))
}

fn refuse(body: &mut J, code: &str, message: String) {
    body["error"] = json!({"code": code, "message": message});
}

/// 品種を選んだ。経寸丈のほかは入れ直し
fn select(snap: &Snapshot, body: &J) -> Result<(u16, J), String> {
    let (given, name) = (Fields::of(&body["fields"]), text_or_empty(&body["product"]));
    let Some(product) = snap.product(&name) else {
        let mut out = reply(snap, &given, None)?;
        refuse(&mut out, "no_product", format!("「{name}」はいまのマスタにありません。一覧を読み直しました。"));
        return Ok((422, out));
    };
    let inside = if product.choices.is_empty() { product.inside } else { None };
    let write = |v: f64, n| fixed(v, n).map_err(|e| e.0);
    let fields = Fields { vcatu: write(product.vcatu, 2)?, inside: inside.map_or(Ok(String::new()), |v| write(v, 1))?, prolen: given.prolen, ..Fields::default() };
    let mut out = reply(snap, &fields, Some(&product.name))?;
    out["cleared"] = json!(true);
    Ok((200, out))
}

/// 内径の選択肢から選んだ
fn inside(snap: &Snapshot, body: &J) -> Result<(u16, J), String> {
    let mut fields = Fields::of(&body["fields"]);
    let product = snap.product(&text_or_empty(&body["product"]));
    let one = |v: f64| fixed(v, 1).map_err(|e| e.0);
    let mut found = None;
    if let (Some(p), Some(wanted)) = (product, parse_number(&text_or_empty(&body["inside"]))) {
        for c in &p.choices {
            if one(c.inside)? == one(wanted)? {
                found = Some(one(c.inside)?);
                break;
            }
        }
    }
    let name = product.map(|p| p.name.as_str());
    let Some(choice) = found else {
        let mut out = reply(snap, &fields, name)?;
        refuse(&mut out, "no_choice", "その内径はいまのマスタの選択肢にありません。一覧を読み直しました。".into());
        return Ok((422, out));
    };
    fields.inside = choice.clone();
    let mut out = reply(snap, &fields, name)?;
    out["choice"] = json!(choice);
    Ok((200, out))
}

fn run(snap: &Snapshot, body: &J) -> Result<(u16, J), String> {
    let (fields, result) = calculate(&Fields::of(&body["fields"]), &snap.sheets, snap.reverse()).map_err(|e| e.0)?;
    let product = text_or_empty(&body["product"]);
    let mut out = reply(snap, &fields, Some(product.as_str()).filter(|p| !p.is_empty()))?;
    let ran = result["ran"] == true;
    if !ran {
        refuse(&mut out, result["reason"].as_str().unwrap_or(""), result["message"].as_str().unwrap_or("").into());
    }
    out["result"] = result;
    Ok((if ran { 200 } else { 422 }, out))
}

/// 早見表と、設定に出す枠・品種の一覧。`can_edit` は日報が埋める
fn quick(reader: &Reader<'_>, message: &str) -> Result<J, String> {
    let snap = reader.current();
    let mut body = master::quick(&snap).map_err(|e| e.0)?;
    body["grid"] = json!({"can_edit": null, "blocks": [], "products": [], "message": message});
    if snap.source == "db" {
        let mut list = || -> db::Done<()> {
            body["grid"]["blocks"] = reader.look(grid::blocks)?;
            body["grid"]["products"] = reader.look(grid::products)?;
            Ok(())
        };
        if let Err(e) = list() {
            log::warn(ROUTES, &format!("早見表の枠の一覧を読めませんでした: {e}"));
        }
    }
    Ok(body)
}

fn write(reader: &Reader<'_>, body: &J, what: &str, button: &str, work: fn(&Reader<'_>, &J) -> Result<grid::Reply, String>) -> Result<(u16, J), String> {
    let snap = reader.current();
    if snap.source != "db" {
        let mut out = quick(reader, "")?;
        refuse(&mut out, "no_source", format!("マスタに書けないので{what}ません。{}", snap.problem));
        return Ok((422, out));
    }
    let done = work(reader, body)?;
    log::info("nippou.ui", &format!("button_click name={button} line= {}", head(&done.message, 120)));
    if done.reason.is_empty() {
        let mut out = quick(reader, &done.message)?;
        out["message"] = json!(done.message);
        return Ok((200, out));
    }
    let mut out = quick(reader, "")?;
    refuse(&mut out, done.reason, done.message);
    Ok((match done.reason { grid::BAD_VALUE => 400, "db_locked" => 409, _ => 422 }, out))
}
