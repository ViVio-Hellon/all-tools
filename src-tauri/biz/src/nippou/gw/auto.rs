//! 受注から、VC・合紙・バンドを選ぶ(元: `tools/nippou/nippou/logic/gw_autoselect.py`)

use serde_json::{json, Value as J};

use crate::pynum::strip;

pub const BANDS: [&str; 3] = ["シール無", "シール有", "PETバンド"];
pub const PET: &str = BANDS[2];

/// 輸出の決まりの表(`rules`)と、いつも PETバンドの取引先・包装仕様。名前が入るので、日報(Python)が渡す
pub struct Rules {
    pub exports: J,
    pub customers: J,
    pub specs: J,
}

pub struct Order<'a> {
    pub front: &'a str,
    pub back: &'a str,
    pub interleaf: &'a str,
    pub customer: &'a str,
    pub delivery: &'a str,
    pub spec: &'a str,
}

/// `vertical`: 画面に入っている縦バンドの本数(無い・0 なら無し)
pub fn select(o: &Order<'_>, of: &Rules, vertical: Option<f64>) -> J {
    let (front, back, customer, delivery) = (strip(o.front), strip(o.back), strip(o.customer), strip(o.delivery));
    let mut decided: Vec<&str> = Vec::new();
    let mut decide = |name| if !decided.contains(&name) { decided.push(name) };
    let vc = !(front.is_empty() && back.is_empty());
    if vc {
        decide("vc");
    }
    let mut interleaf = strip(o.interleaf) == "1";
    if interleaf {
        decide("interleaf");
    }
    let has = |names: &J, one: &str| names.as_array().into_iter().flatten().any(|n| n == one);
    let rule = of.exports.as_array().into_iter().flatten().find(|r| r["customer"] == customer && (r["delivery"] == "" || r["delivery"] == delivery));
    let spec = has(&of.specs, strip(o.spec));
    let mut band = if has(&of.customers, customer) || spec { PET } else { BANDS[0] };
    if let Some(r) = rule.filter(|_| !spec) {
        band = r["band_kind"].as_str().unwrap_or(PET);
    }
    if band != BANDS[0] || rule.is_some() {
        decide("band_kind");
    }
    let mut bands = None;
    if let Some(r) = rule {
        if let Some(use_it) = r["interleaf"].as_bool() {
            interleaf = use_it;
            decide("interleaf");
        }
        bands = r["vertical_bands"].as_i64();
        if bands.is_some() {
            decide("vertical_bands");
        }
    }
    if spec {
        bands = Some(1);
        decide("vertical_bands");
    }
    let angle = bands.map(|b| b as f64).or(vertical).is_some_and(|b| b >= 1.0);
    if angle {
        decide("angle");
    }
    json!({"use_vc": vc, "vc_side_a": !front.is_empty(), "vc_side_b": !back.is_empty(), "vc_name_a": front, "vc_name_b": back, "interleaf": interleaf, "band_kind": band,
           "vertical_bands": bands, "angle": angle, "decided": decided, "note": rule.map_or("", |r| r["note"].as_str().unwrap_or(""))})
}
