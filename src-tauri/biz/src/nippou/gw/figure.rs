//! 梱包の図(元: `tools/nippou/nippou/logic/packing_figure.py`)。入力の確かめ(`weigh::check`)を通ったものだけを描く

use serde_json::{json, Value as J};

use super::auto::PET;
use super::weigh::{Dims, ANGLES};
use crate::pynum::{round, strip};

const DEPTH: f64 = 0.354;
const LID: f64 = 2.0;
const CLEAT_W: f64 = 8.0;
const CLEAT_H: f64 = 2.5;
const CROSS_D: f64 = 5.0;
const OVERHANG: f64 = 2.0;
const ANGLE: f64 = 3.0;
const BAND_W: f64 = 2.0;

/// 描く順に並べた箱
struct Boxes(Vec<J>);

impl Boxes {
    /// `at`: 横・縦・幅・高さ・奥行き。`whole` は、そのうち整数で出すもの(いつも決まった数)
    fn add(&mut self, kind: &str, at: [f64; 5], whole: &[usize], label: &str, tone: &str) {
        let mut at = at.map(|v| json!(round(v, 3)));
        for &i in whole {
            at[i] = (at[i].as_f64().unwrap_or(0.0) as i64).into();
        }
        let [x, y, w, h, depth] = at;
        self.0.push(json!({"kind": kind, "x": x, "y": y, "w": w, "h": h, "depth": depth, "label": label, "tone": tone}));
    }

    fn angles(&mut self, places: &[f64], top: f64, place: &str, shift: f64) {
        for x in places {
            self.add("angle", [x - 0.5 + shift, top - shift, BAND_W + 1.0, ANGLE, ANGLE], &[], &format!("縦バンドアングル({place})"), "");
        }
    }
}

fn timbers(width: f64, columns: i64, four_way: bool) -> i64 {
    let each = if four_way && !(600.0 < width && width < 1300.0) { (width / 330.0).ceil() as i64 } else { 3 };
    (each * columns.max(1)).max(1)
}

pub fn draw(d: &Dims, use_angle: bool, band: &str) -> J {
    let columns = d.columns.max(1);
    let (t, take, wide) = (d.t / 10.0, d.l / 10.0, d.w / 10.0 * columns as f64);
    let stack = (d.count / columns as f64).ceil();
    let high = stack * t;
    let across = (d.horizontal as i64).max(2);
    let along = (d.vertical as i64).max(0);
    let (tone, word) = if strip(band) == PET { ("pet", "緑") } else { ("steel", "青") };
    let y = timbers(d.w, columns, along == 2);
    let angles = use_angle && along > 0;
    let lid_top = -0.3 - LID;
    let cleat_top = lid_top - CLEAT_H;
    let cross_top = cleat_top - CLEAT_H;
    let bottom = high + 0.3;
    let double = (across * 2) as f64;
    let odd = || (1..across * 2).rev().step_by(2).map(|i| i as f64);
    let mut b = Boxes(Vec::new());
    for i in odd() {
        let slide = (take + 4.0 - 12.0) * DEPTH / double * i;
        b.add("pallet", [-2.0 - 2.0 * DEPTH + slide, high + 8.0 - 2.0 * DEPTH - slide + 0.3, wide + 4.0, 16.0, 12.0], &[3, 4], "パレット脚", "");
    }
    let span = (wide + 4.0 - 8.0) / y as f64;
    for i in 0..=y {
        b.add("pallet", [-2.0 - 2.0 * DEPTH + span * i as f64, high + 2.0 * DEPTH + 0.3, 8.0, 8.0, take + 4.0], &[], "パレット角材", "");
    }
    b.add("hardboard", [0.0, high, wide, 0.3, take], &[0], "ハードボード(下)", "");
    let places = match along {
        0 => vec![],
        1 => vec![wide / 2.0 - BAND_W / 2.0],
        _ => {
            let right = -2.0 + 8.0 + 4.0 + span * (y - 1) as f64;
            vec![wide - right - BAND_W, right]
        }
    };
    let corners = if angles { places.as_slice() } else { &[] };
    let back = (take - ANGLE) * DEPTH;
    b.angles(corners, bottom - ANGLE + 0.5, "底・奥", back);
    b.add("product", [0.0, 0.0, wide, high, take], &[0, 1], "製品", "");
    b.add("hardboard", [0.0, -0.3, wide, 0.3, take], &[0], "ハードボード(上)", "");
    b.add("lid", [0.0, lid_top, wide, LID, take], &[0], "蓋", "");
    let cleats = y + 1;
    for i in 0..cleats {
        b.add("lid-cleat", [(wide - CLEAT_W) * i as f64 / (cleats - 1).max(1) as f64, cleat_top, CLEAT_W, CLEAT_H, take], &[], "蓋の縦桟", "");
    }
    b.angles(corners, cross_top - 0.5, "天・奥", back);
    let depth = |i: f64| 3.0 + (take + 4.0 - 12.0) / double * i;
    for i in odd() {
        let at = depth(i) + 1.0 - CROSS_D / 2.0;
        b.add("lid-cleat", [-OVERHANG + at * DEPTH, cross_top - at * DEPTH, wide + OVERHANG * 2.0, CLEAT_H, CROSS_D], &[], "蓋の横桟", "");
    }
    let band_top = cross_top - 1.0;
    let band_high = bottom + 1.0 - band_top;
    for x in &places {
        b.add("band", [*x, band_top, BAND_W, 1.0, take], &[3], "縦バンド(天面)", tone);
        b.add("band", [*x, band_top, BAND_W, band_high, 1.0], &[4], "縦バンド(端面)", tone);
    }
    for x in corners {
        b.angles(&[*x], cross_top - 0.5, "天・手前", 0.0);
        b.angles(&[*x], bottom - ANGLE + 0.5, "底・手前", 0.0);
    }
    for i in odd() {
        let at = depth(i);
        let (left, top) = (-2.0 + at * DEPTH, band_top - at * DEPTH);
        b.add("band", [left, top, wide + 4.0, 1.0, 2.0], &[3, 4], "横バンド(上)", tone);
        b.add("band", [left + wide + 4.0, top, 1.0, high + 24.0 - band_top, 2.0], &[2, 4], "横バンド(横)", tone);
    }
    let place = match along { 1 => "(中央)", 2 => "(左右)", _ => "" };
    let corner = if angles { format!("{} 個(縦バンド {along} 本 × {ANGLES})", along * ANGLES) } else { "なし".into() };
    let mut facts = vec![("積み形態", format!("{columns}山積み")), ("積み枚数", format!("{stack:.0} 枚")), ("外寸(幅×高さ×奥行)", format!("{wide:.1} × {high:.1} × {take:.1} cm")), ("横バンド", format!("{across} 本")),
        ("縦バンド", format!("{along} 本{place}")), ("縦バンドアングル", corner), ("蓋", format!("あり(縦桟 {cleats} 本・横桟 {across} 本)")), ("パレット角材", format!("{} 本", y + 1))];
    if !band.is_empty() {
        facts.push(("バンド種別", format!("{band}({word})")));
    }
    let facts: Vec<J> = facts.into_iter().map(|(label, value)| json!({"label": label, "value": value})).collect();
    json!({"boxes": b.0, "width_cm": round(wide, 2), "height_cm": round(high, 2), "depth_cm": round(take, 2), "depth_ratio": DEPTH, "facts": facts, "problems": [], "drawable": true})
}
