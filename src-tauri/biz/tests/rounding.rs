//! 土1 丸め・自動計算・文字: Python の答えと全件同じか
mod common;

use std::collections::HashMap;

use alltools_biz::calculations::{self as calc, Rows};
use alltools_biz::pynum::Num;
use alltools_biz::{numeric as num, pystr};
use common::*;
use serde_json::{json, Value as J};

fn text(r: Num<String>) -> J {
    or_err(r, |t| json!(t))
}
fn number(r: Num<f64>) -> J {
    or_err(r, f)
}

#[test]
fn 数の読み方と四捨五入() {
    let g = golden("土1_丸め.json");
    let mut d = Diff::default();
    for r in list(&g["values"]) {
        let v = value(&r[0]);
        d.same(|| format!("読み方 {v:?}"), &json!([r[1], r[2]]), &json!([num::is_numeric(&v), number(num::to_float(&v))]));
    }
    for r in list(&g["floats"]) {
        let v = float(&r[0]);
        for n in 0..4usize {
            d.same(|| format!("四捨五入 {v:?} {n}"), &r[n + 1], &number(num::vba_round_half_away_from_zero(v, n as i32)));
            d.same(|| format!("書式 {v:?} {n}"), &r[n + 5], &text(num::format_fixed(v, n)));
        }
    }
    d.end("土1 数の読み方と四捨五入");
}

fn page(v: &J) -> Rows {
    Rows(list(v).iter().map(|r| {
        let cells: HashMap<String, String> = r[1].as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(v).into())).collect();
        (r[0].as_i64().unwrap(), cells)
    }).collect())
}

#[test]
fn 日報の自動計算() {
    let g = golden("土1_丸め.json");
    let mut d = Diff::default();
    for name in ["unit_weight", "package_count", "package_total", "tons"] {
        for r in list(&g[name]) {
            let a: Vec<&str> = list(&r[0]).iter().map(s).collect();
            let got = match name {
                "unit_weight" => calc::unit_weight(a[0], a[1], a[2], a[3]),
                "package_count" => calc::package_count(a[0], a[1]),
                "package_total" => calc::package_total(a[0], a[1]),
                _ => calc::tons(a[0]),
            };
            d.same(|| format!("{name} {}", r[0]), &r[1], &text(got));
        }
    }
    for r in list(&g["work_weight"]) {
        let a = &r[0];
        d.same(|| format!("重量 {a}"), &r[1], &text(calc::work_weight(s(&a[0]), float(&a[1]), s(&a[2]), s(&a[3]), s(&a[4]))));
    }
    let pair = |r: Num<(String, String)>| or_err(r, |(a, b)| json!([a, b]));
    for p in list(&g["pages"]) {
        let mut rows = page(&p[0]);
        for a in list(&p[1]) {
            let (n, key) = (a[0].as_i64().unwrap(), s(&a[1]));
            let got = json!([text(calc::weight_needs_asking(&rows, n, key)), text(calc::weight_if_recalculated(&rows, n)),
                             number(calc::previous_unit_weight(&rows, n))]);
            d.same(|| format!("聞くか {} {n} {key}", p[0]), &json!([a[2], a[3], a[4]]), &got);
        }
        d.same(|| format!("合計 {}", p[0]), &p[2], &pair(calc::totals(&rows)));
        d.same(|| format!("1画面 {}", p[0]), &p[3], &pair(calc::apply_weights(&mut rows, 8)));
        if !p[4].is_null() {
            assert!(rows == page(&p[4]), "1画面ぶんの欄が違います\n{}\n{rows:?}", p[4]);
        }
    }
    d.end("土1 日報の自動計算");
}

#[test]
fn 文字のそろえ方() {
    let g = golden("土1_丸め.json");
    let mut d = Diff::default();
    for r in list(&g["strings"]) {
        let t = s(&r[0]);
        d.same(|| format!("文字 {t:?}"), &json!([r[1], r[2], r[3], r[4], r[5]]),
               &json!([pystr::nfkc(t), pystr::casefold(t), pystr::fold(t), pystr::squeeze(t), pystr::head(t, 3)]));
    }
    d.end("土1 文字のそろえ方");
}
