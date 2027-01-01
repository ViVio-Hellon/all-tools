//! 梱包資材の重さの計算と、入力の確かめ(元: `tools/nippou/nippou/logic/gw_calculation.py`)

use super::masters::Rate;
use crate::pynum::strip;

/// 資材の並び。画面・帳票・計算で同じ順
pub const KEYS: [&str; 7] = ["dunplate", "outer_paper", "interleaf", "band", "poly_sheet", "angle", "hardboard"];
pub const LABELS: [&str; 7] = ["ダンプレート", "外装紙", "合紙", "バンド", "ポリシート", "縦バンドアングル", "ハードボード"];
pub const BAND: usize = 3;
pub const VC: &str = "VCフィルム";
const POLY_MARGIN: f64 = 200.0;
pub const HARDBOARD_MM: f64 = 5.0;
pub const CLEAT_MM: f64 = 40.0;
pub const ANGLES: i64 = 4;
pub const PER_PACK_ROWS: usize = 100;
pub const UNREADABLE: &str = "資材重量マスタを読めません(資材重量なし)。重量が計算できないので、参照設定の置き場所を確かめてください";

#[derive(Clone, Copy, Debug)]
pub struct Dims {
    pub t: f64,
    pub w: f64,
    pub l: f64,
    pub count: f64,
    pub vertical: f64,
    pub horizontal: f64,
    pub height: f64,
    pub pallet: f64,
    /// 何山に積むか(1〜3)
    pub columns: i64,
}

impl Dims {
    pub fn stack(&self) -> f64 {
        if self.columns == 1 { self.count } else { (self.count / self.columns as f64).ceil() }
    }

    pub fn poly(&self) -> [f64; 3] {
        [self.w * self.columns as f64 + POLY_MARGIN, self.l + POLY_MARGIN, self.t * self.stack() + POLY_MARGIN]
    }

    /// バンドの長さ(縦・横)
    pub fn bands(&self) -> [f64; 2] {
        let high = self.t * self.stack() + HARDBOARD_MM * 2.0 + CLEAT_MM;
        [(self.l + high) * 2.0 * self.vertical, (self.w * self.columns as f64 + self.height) * 2.0 * self.horizontal]
    }

    /// 重さの元になる量(m²・m・個)。並びは `KEYS`
    pub fn bases(&self) -> [f64; 7] {
        let (n, stack) = (self.columns as f64, self.stack());
        let [pw, pl, ph] = self.poly();
        let [band_l, band_w] = self.bands();
        [self.t * stack * (self.w * n + self.l) * 2.0 / 1e6,
         ((self.w * n + self.l) * 2.0 * (self.t * stack) + self.w * n * self.l * 2.0) / 1e6,
         self.w * self.l * (self.count + 1.0) / 1e6,
         (band_w + band_l) / 1e3,
         ((pw + pl) * 2.0 * ph + pw * pl) / 1e6,
         self.vertical.max(0.0) * ANGLES as f64,
         self.w * n * self.l * 2.0 / 1e6]
    }

    pub fn vc_base(&self) -> f64 {
        self.w * self.l * self.count / 1e6
    }
}

fn weight(base: f64, rate: Rate) -> f64 {
    base * rate.unit * rate.factor
}

/// VC の貼り方
#[derive(Clone, Debug)]
pub struct Film {
    pub used: bool,
    /// A面・B面を使うか
    pub sides: [bool; 2],
    pub names: [String; 2],
    pub rates: [Rate; 2],
}

impl Film {
    fn weight(&self, base: f64) -> f64 {
        let [a, b] = self.rates.map(|r| weight(base, r));
        match (self.used, self.sides) {
            (true, [true, true]) => a + b,
            (true, [true, false]) => a,
            (true, [false, true]) => b,
            _ => 0.0,
        }
    }
}

/// 資材ごとの重さ(並びは `KEYS`)と VC
#[derive(Clone, Copy, Debug)]
pub struct Weights {
    pub each: [f64; 7],
    pub vc: f64,
}

impl Weights {
    pub fn new(dims: &Dims, used: &[bool; 7], rates: &[Rate; 7], film: &Film) -> Self {
        let bases = dims.bases();
        Self { each: std::array::from_fn(|i| if used[i] { weight(bases[i], rates[i]) } else { 0.0 }), vc: film.weight(dims.vc_base()) }
    }

    pub fn total(&self) -> f64 {
        self.each[1..].iter().fold(self.each[0], |a, b| a + b) + self.vc
    }

    /// 1梱包ぶん: 資材ごと・VC・資材計・風袋総重量
    pub fn unit(&self, pallet: f64) -> [f64; 10] {
        let total = self.total();
        std::array::from_fn(|i| match i { 0..=6 => self.each[i], 7 => self.vc, 8 => total, _ => total + pallet })
    }
}

pub fn per_pack_columns() -> [&'static str; 10] {
    std::array::from_fn(|i| match i { 0..=6 => LABELS[i], 7 => VC, 8 => "資材計", _ => "風袋総重量" })
}

/// 直してほしい欄と、そのわけ
pub type Problem = (&'static str, String);

/// 入力の確かめ。`combined`: 積合せを使うときの重さ
pub fn check(d: &Dims, spec: &str, combined: Option<f64>, film: &Film) -> Vec<Problem> {
    let mut out: Vec<Problem> = Vec::new();
    let mut no = |field, text: &str| out.push((field, text.to_string()));
    for (field, label, v) in [("thickness_mm", "板厚", d.t), ("width_mm", "製品巾", d.w), ("length_mm", "製品丈", d.l)] {
        if v <= 0.0 {
            no(field, &format!("{label}の入力が不正です。"));
        }
    }
    if d.count <= 0.0 {
        no("count", "梱包総枚数を入力してください。");
    }
    if d.horizontal <= 1.0 {
        no("horizontal_bands", "横バンドの入力が不正です。");
    }
    if d.height <= 0.0 {
        no("pack_height_mm", "梱包高さを入力してください。");
    } else if d.height <= d.t * d.stack() {
        no("pack_height_mm", "梱包高さの数値が不正です");
    }
    if d.vertical < 0.0 || d.vertical != d.vertical.trunc() {
        no("vertical_bands", "縦バンドの入力が不正です。");
    } else if d.vertical > 2.0 {
        no("vertical_bands", "縦バンドは2本までです。");
    }
    if d.pallet <= 0.0 {
        no("pallet_weight_kg", "パレット重量を入力してください。");
    }
    if d.vertical == 1.0 && d.horizontal != 4.0 && !(1220.0..=1300.0).contains(&d.w) && strip(spec) != "7P0106" {
        no("horizontal_bands", "EX2方向は横バンド4本");
    }
    if film.used {
        for (i, field) in ["vc_name_a", "vc_name_b"].into_iter().enumerate() {
            if film.sides[i] && strip(&film.names[i]).is_empty() {
                no(field, "VCを選択してください");
            }
        }
        if film.sides == [false, false] {
            no("vc_name_a", "VCを選択してください");
        }
    }
    if combined.is_some_and(|v| v <= 0.0) {
        no("combined_load_kg", "積合せ重量を入れてください");
    }
    out
}

/// 使う資材なのに、マスタに重さが無いもの
pub fn missing(used: &[bool; 7], rates: &[Rate; 7], names: &[String; 7]) -> Vec<Problem> {
    (0..7).filter(|i| used[*i] && rates[*i].unit == 0.0).map(|i| {
        (if i == BAND { "band_kind" } else { KEYS[i] }, format!("{}: 資材重量マスタに「{}」がありません。重量が計算できないので設定登録してください", LABELS[i], names[i]))
    }).collect()
}

/// VC の重さが出せないわけ
pub fn missing_film(film: &Film, weight: f64) -> Vec<Problem> {
    if !film.used {
        return vec![];
    }
    if weight == 0.0 {
        return vec![("vc_name_a", "登録されていないVCです。VC重量が計算できないので設定登録してください".into())];
    }
    [("vc_name_a", "A面"), ("vc_name_b", "B面")].into_iter().enumerate().filter(|(i, _)| film.sides[*i] && film.rates[*i].unit == 0.0).map(|(i, (field, side))| {
        let label = if strip(&film.names[i]).is_empty() { String::new() } else { format!("「{}」", film.names[i]) };
        (field, format!("VCフィルム({side}){label}: 登録されていないVCです。VC重量が計算できないので設定登録してください"))
    }).collect()
}
