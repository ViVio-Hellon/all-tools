//! VC の長さ・肉厚・枚数の計算(元: `tools/nippou/nippou/vc/calc.py` `vba_compat.py`)

use std::f64::consts::PI;

use serde_json::{json, Value as J};

use crate::pyjson::py_str;
use crate::pynum::{digit, format_g, py_float, strip, Dec15, Num, NumError, Rounding};
use crate::pystr::nfkc;

/// VBA の `Format(値, "0.0…")`(有効数字 15 桁で見て四捨五入)
pub fn fixed(value: f64, decimals: usize) -> Num<String> {
    let d = Dec15::new(value)?;
    let digits = d.quantize(decimals as i32, Rounding::HalfUp)?;
    let zero = digits.bytes().all(|b| b == b'0');
    let digits = format!("{digits:0>width$}", width = decimals + 1);
    let (whole, rest) = digits.split_at(digits.len() - decimals);
    let sign = if d.negative && !zero { "-" } else { "" };
    Ok(if decimals == 0 { format!("{sign}{whole}") } else { format!("{sign}{whole}.{rest}") })
}

/// 早見表の長さ(整数 m)
pub fn to_int(value: f64, mode: &str) -> Num<i64> {
    let d = Dec15::new(value)?;
    let text = d.quantize(0, if mode == "四捨五入" { Rounding::HalfUp } else { Rounding::Down })?;
    let n: i64 = text.parse().map_err(|_| NumError("桁が多すぎます"))?;
    Ok(if d.negative { -n } else { n })
}

pub fn normalize(text: &str) -> String {
    strip(&nfkc(text)).to_string()
}

/// 数として読む。`[+-]数[.数][e数]` だけ(`1_0` や `inf` は読まない)
pub fn parse_number(text: &str) -> Option<f64> {
    let s = normalize(text);
    let count = |t: &str| t.chars().take_while(|c| digit(*c).is_some()).count();
    let skip = |t: &str, n: usize| t.chars().skip(n).collect::<String>();
    let body = s.strip_prefix(['+', '-']).unwrap_or(&s);
    let whole = count(body);
    let mut rest = skip(body, whole);
    let mut parts = 0;
    if let Some(after) = rest.strip_prefix('.') {
        parts = count(after);
        rest = skip(after, parts);
    }
    if whole + parts == 0 {
        return None;
    }
    if let Some(power) = rest.strip_prefix(['e', 'E']) {
        let power = power.strip_prefix(['+', '-']).unwrap_or(power);
        let n = count(power);
        if n == 0 || n != power.chars().count() {
            return None;
        }
    } else if !rest.is_empty() {
        return None;
    }
    py_float(&s).filter(|v| v.is_finite())
}

/// 画面の5つの欄
#[derive(Clone, Default)]
pub struct Fields {
    pub coatu: String,
    pub vcatu: String,
    pub inside: String,
    pub vclen: String,
    pub prolen: String,
}

impl Fields {
    pub fn of(data: &J) -> Self {
        let text = |name: &str| if data[name].is_null() { String::new() } else { py_str(&data[name]) };
        Self { coatu: text("coatu"), vcatu: text("vcatu"), inside: text("inside"), vclen: text("vclen"), prolen: text("prolen") }
    }

    pub fn json(&self) -> J {
        json!({"coatu": self.coatu, "vcatu": self.vcatu, "inside": self.inside, "vclen": self.vclen, "prolen": self.prolen})
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Sheet {
    pub key: String,
    pub label: String,
    pub length: f64,
}

pub fn vc_length(coatu: f64, vcatu: f64, inside: f64) -> f64 {
    PI * ((coatu * 2.0 + inside) * (coatu * 2.0 + inside) - inside * inside) / (4.0 * vcatu) / 1000.0
}

fn wall_thickness(length: f64, vcatu: f64, inside: f64) -> f64 {
    (-inside + (inside * inside + 4.0 * vcatu * length * 1000.0 / PI).abs().sqrt()) / 2.0
}

fn sheet_count(length: f64, sheet: f64) -> f64 {
    length * 1000.0 / sheet
}

fn two(text: &str) -> Num<f64> {
    Ok(fixed(parse_number(text).unwrap_or(0.0), 2)?.parse().expect("小数2桁"))
}

fn g(v: f64) -> String {
    format_g(v, 6)
}

/// 桁区切り付き。小数の終わりの 0 は落とす
fn n(value: f64, digits: usize) -> String {
    let text = format!("{value:.digits$}");
    let (sign, body) = text.strip_prefix('-').map_or(("", text.as_str()), |t| ("-", t));
    let (whole, rest) = body.split_once('.').unwrap_or((body, ""));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    let rest = rest.trim_end_matches('0');
    if rest.is_empty() { format!("{sign}{out}") } else { format!("{sign}{out}.{rest}") }
}

fn step(title: &str, formula: &str, work: String, value: String, unit: &str, part: &str, note: String) -> J {
    json!({"title": title, "formula": formula, "work": work, "value": value, "unit": unit, "part": part, "note": note})
}

/// 計算した答え(`result`)。`ran` でなければ `reason` と `message` が断り
pub fn calculate(given: &Fields, sheets: &[Sheet], reverse: bool) -> Num<(Fields, J)> {
    let mut f = Fields {
        coatu: normalize(&given.coatu),
        vcatu: normalize(&given.vcatu),
        inside: normalize(&given.inside),
        vclen: normalize(&given.vclen),
        prolen: normalize(&given.prolen),
    };
    let refused = |f: Fields, reason: &str, message: &str, errors: J| {
        let body = json!({"ran": false, "fields": f.json(), "computed": [], "counts": [], "mk": "", "errors": errors, "notes": [], "trace": [], "steps": [], "geometry": {},
                          "message": message, "reason": reason});
        Ok((f, body))
    };
    let mut errors = serde_json::Map::new();
    for (name, label, text) in [("coatu", "肉厚", &f.coatu), ("vcatu", "VC厚", &f.vcatu), ("inside", "内径", &f.inside), ("vclen", "VC長さ", &f.vclen)] {
        if text.is_empty() {
            continue;
        }
        match parse_number(text) {
            None => errors.insert(name.into(), json!(format!("{label}は数値で入れてください。"))),
            Some(v) if v < 0.0 => errors.insert(name.into(), json!(format!("{label}に負の数は使えません。"))),
            _ => None,
        };
    }
    if !errors.is_empty() {
        return refused(f, "bad_value", "入力を確かめてください。", J::Object(errors));
    }
    for (text, decimals) in [(&mut f.coatu, 1), (&mut f.vcatu, 2), (&mut f.inside, 1), (&mut f.vclen, 1)] {
        if let Some(v) = parse_number(text) {
            *text = fixed(v, decimals)?;
        }
    }
    let mut need = Vec::new();
    if f.coatu.is_empty() && !(reverse && !f.vclen.is_empty()) {
        need.push(if reverse { "肉厚かVC長さ" } else { "肉厚" });
    }
    if f.vcatu.is_empty() {
        need.push("VC厚");
    }
    if f.inside.is_empty() {
        need.push("内径");
    }
    if !need.is_empty() {
        return refused(f, "missing", &format!("{}を入れてから計算してください。", need.join("・")), json!({}));
    }
    let (a, b) = (two(&f.vcatu)?, two(&f.inside)?);
    if a == 0.0 {
        return refused(f, "bad_value", "入力を確かめてください。", json!({"vcatu": "VC厚が 0(小数2桁に丸めて 0.00)では計算できません。"}));
    }
    let (mut computed, mut trace, mut counts, mut notes, mut mk) = (vec![], vec![], vec![], vec![], String::new());
    let y = two(&f.coatu)?;
    if f.vclen.is_empty() && !f.coatu.is_empty() {
        f.vclen = fixed(vc_length(y, a, b), 1)?;
        computed.push("vclen");
        trace.push(format!("VC長さ = π×((2×{}+{})² − {}²) ÷ (4×{}) ÷ 1000 = {} m", g(y), g(b), g(b), g(a), f.vclen));
    }
    let y = two(&f.vclen)?;
    if f.coatu.is_empty() && !f.vclen.is_empty() {
        f.coatu = fixed(wall_thickness(y, a, b), 1)?;
        computed.push("coatu");
        trace.push(format!("肉厚 = (−{} + √({}² + 4×{}×{}×1000÷π)) ÷ 2 = {} mm", g(b), g(b), g(a), g(y), f.coatu));
    }
    for s in sheets {
        counts.push((s, fixed(sheet_count(y, s.length), 1)?));
    }
    if !f.prolen.is_empty() {
        match parse_number(&f.prolen) {
            None => notes.push("経寸丈が数値ではないので、経寸丈の枚数は出していません。"),
            Some(v) if v <= 0.0 => notes.push("経寸丈は 0 より大きい数で入れてください(経寸丈の枚数は出していません)。"),
            Some(v) => mk = fixed(sheet_count(y, v), 1)?,
        }
    }
    let (steps, geometry) = explain(&f, &computed, &counts, &mk, a, b)?;
    let counts: Vec<J> = counts.iter().map(|(s, v)| json!({"key": s.key, "label": s.label, "length_mm": s.length, "value": v})).collect();
    let body = json!({"ran": true, "fields": f.json(), "computed": computed, "counts": counts, "mk": mk, "errors": {}, "notes": notes, "trace": trace, "steps": steps, "geometry": geometry,
                      "message": "", "reason": ""});
    Ok((f, body))
}

/// 計算の順と、図に使う数
fn explain(f: &Fields, computed: &[&str], counts: &[(&Sheet, String)], mk: &str, a: f64, b: f64) -> Num<(Vec<J>, J)> {
    let (y, length) = (two(&f.coatu)?, two(&f.vclen)?);
    if y <= 0.0 || length <= 0.0 {
        return Ok((vec![], json!({})));
    }
    let outer = b + 2.0 * y;
    let area = PI * (outer * outer - b * b) / 4.0;
    let (turns, mean_round) = (y / a, PI * (b + y));
    let mut steps = Vec::new();
    if computed.contains(&"coatu") {
        let back = length * 1000.0 * a;
        let outer_back = (b * b + 4.0 * back / PI).sqrt();
        steps.push(step("巻きの断面積", "断面積 = 長さ × VC厚", format!("{} m × 1000 × {} mm", n(length, 1), g(a)), n(back, 1), "mm²", "film", "長さを mm にして、フィルム1枚の厚さを掛ける".into()));
        steps.push(step("外径", "外径 = √(内径² + 4 × 断面積 ÷ π)", format!("√({}² + 4 × {} ÷ π)", g(b), n(back, 1)), n(outer_back, 2), "mm", "outer", String::new()));
        steps.push(step("肉厚", "肉厚 = (外径 − 内径) ÷ 2", format!("({} − {}) ÷ 2", n(outer_back, 2), g(b)), f.coatu.clone(), "mm", "film", "小数1桁に四捨五入".into()));
    } else {
        steps.push(step("外径", "外径 = 内径 + 2 × 肉厚", format!("{} + 2 × {}", g(b), g(y)), n(outer, 1), "mm", "outer", String::new()));
        steps.push(step("巻きの断面積", "断面積 = π × (外径² − 内径²) ÷ 4", format!("π × ({}² − {}²) ÷ 4", n(outer, 1), g(b)), n(area, 1), "mm²", "film",
                        "外径の円から内径(紙管)の円を引いたドーナツの面積".into()));
        let note = if computed.contains(&"vclen") { format!("画面の VC長さは小数1桁に四捨五入して {} m", f.vclen) } else { format!("VC長さは入力の {} m をそのまま使う", f.vclen) };
        steps.push(step("VC長さ", "長さ = 断面積 ÷ VC厚 ÷ 1000", format!("{} ÷ {} ÷ 1000", n(area, 1), g(a)), n(area / a / 1000.0, 2), "m", "layer", note));
    }
    steps.push(step("検算(巻き数)", "長さ = 巻き数 × 平均の1周", format!("({} ÷ {}) 巻 × π × ({} + {}) ÷ 1000", g(y), g(a), g(b), g(y)), n(turns * mean_round / 1000.0, 2), "m", "layer",
                    format!("巻き数 {} 巻、平均の1周 {} mm", n(turns, 1), n(mean_round, 1))));
    for (s, value) in counts {
        let name = if s.label.is_empty() { &s.key } else { &s.label };
        steps.push(step(&format!("枚数 {name}"), "枚数 = VC長さ × 1000 ÷ 製品の丈", format!("{} × 1000 ÷ {}", f.vclen, n(s.length, 0)), value.clone(), "枚", "", "小数1桁に四捨五入".into()));
    }
    if !mk.is_empty() {
        steps.push(step("枚数 経寸丈", "枚数 = VC長さ × 1000 ÷ 経寸丈", format!("{} × 1000 ÷ {}", f.vclen, f.prolen), mk.into(), "枚", "", String::new()));
    }
    Ok((steps, json!({"inside": b, "wall": y, "outer": outer, "film": a, "turns": turns, "length_m": length, "mean_round": mean_round, "area": area})))
}
