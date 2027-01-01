//! 計算の内訳(式・数字・出どころ)。元: `tools/nippou/nippou/presenters/gw_breakdown.py`

use serde_json::{json, Value as J};

use super::masters::Rate;
use super::weigh::{Dims, Film, ANGLES, BAND, CLEAT_MM, HARDBOARD_MM, KEYS, LABELS, VC};
use super::Sheet;
use crate::nippou::dashboard::commas;
use crate::pynum::round;

const AREA: [&str; 2] = ["m²", "kg/m²"];
const LENGTH: [&str; 2] = ["m", "kg/m"];
const COUNT: [&str; 2] = ["個", "kg/個"];

/// 整数なら小数点なし。3けたごとに「,」
fn num(v: f64, digits: usize) -> String {
    if v == v.trunc() && v.abs() < 1e15 {
        return commas(&(v as i64).to_string());
    }
    commas(&format!("{v:.digits$}")).trim_end_matches('0').trim_end_matches('.').into()
}

fn n2(v: f64) -> String {
    num(v, 2)
}

struct Line {
    key: &'static str,
    label: String,
    used: bool,
    skipped: &'static str,
    formula: String,
    substituted: String,
    base: f64,
    units: [&'static str; 2],
    rate: Rate,
    /// 係数を式に出すか(A面と B面で違うときは出さない)
    factor: bool,
    source: String,
    weight: f64,
    note: String,
}

impl Line {
    fn last(&self) -> String {
        if !self.used {
            return String::new();
        }
        let mut parts = vec![format!("{} {}", num(self.base, 4), self.units[0]), format!("{} {}", num(self.rate.unit, 4), self.units[1])];
        if self.factor {
            parts.push(format!("係数 {}", num(self.rate.factor, 3)));
        }
        format!("{} = {} kg", parts.join(" × "), n2(self.weight))
    }

    fn json(&self) -> J {
        json!({"key": self.key, "label": self.label, "used": self.used, "skipped": self.skipped, "formula": self.formula, "substituted": self.substituted, "base": round(self.base, 6), "base_unit": self.units[0],
               "unit_mass": self.rate.unit, "unit_mass_unit": self.units[1], "coefficient": self.rate.factor, "uses_coefficient": self.factor, "source": self.source, "weight": round(self.weight, 2), "last_step": self.last(), "note": self.note})
    }
}

/// 資材7つの 式・数字・単位・覚え書き
fn formulas(d: &Dims) -> [(String, String, [&'static str; 2], String); 7] {
    let (n, stack, t, w, l) = (d.columns, n2(d.stack()), n2(d.t), n2(d.w), n2(d.l));
    let (board, cleat) = (num(HARDBOARD_MM, 0), num(CLEAT_MM, 0));
    let [pw, pl, ph] = d.poly().map(n2);
    let [down, across] = d.bands().map(|v| num(v / 1000.0, 3));
    let (vertical, horizontal) = (n2(d.vertical), n2(d.horizontal));
    [("板厚 × 積み枚数 × (板幅 × 列 + 板丈) × 2 ÷ 1,000,000".into(), format!("{t} × {stack} × ({w} × {n} + {l}) × 2 ÷ 1,000,000"), AREA, String::new()),
     ("((板幅 × 列 + 板丈) × 2 × 板厚 × 積み枚数 + 板幅 × 列 × 板丈 × 2) ÷ 1,000,000".into(), format!("(({w} × {n} + {l}) × 2 × {t} × {stack} + {w} × {n} × {l} × 2) ÷ 1,000,000"), AREA, "側面ぐるり + 上下面".into()),
     ("板幅 × 板丈 × (梱包締枚数 + 1) ÷ 1,000,000".into(), format!("{w} × {l} × ({} + 1) ÷ 1,000,000", n2(d.count)), AREA, "板と板のあいだ + 上下で、枚数より1枚多い".into()),
     (format!("(縦: (板丈 + 板厚 × 積み枚数 + ハードボード {board} × 2 + 蓋・桟 {cleat}) × 2 × 縦本数 + 横: (板幅 × 列 + 梱包高さ) × 2 × 横本数) ÷ 1,000"),
      format!("(({l} + {t} × {stack} + {board} × 2 + {cleat}) × 2 × {vertical} + ({w} × {n} + {}) × 2 × {horizontal}) ÷ 1,000", n2(d.height)), LENGTH, format!("縦 {down} m / 横 {across} m")),
     ("((幅 + 丈) × 2 × 高さ + 幅 × 丈) ÷ 1,000,000  ※ 幅 = 板幅 × 列 + 200 / 丈 = 板丈 + 200 / 高さ = 板厚 × 積み枚数 + 200".into(), format!("(({pw} + {pl}) × 2 × {ph} + {pw} × {pl}) ÷ 1,000,000"), AREA,
      "側面ぐるり + 天面。大きめに包むので各寸法 +200mm".into()),
     (format!("縦バンド本数 × {ANGLES}"), format!("{} × {ANGLES}", num(d.vertical, 0)), COUNT, "縦バンドが角を回る4か所(天面・底面の手前と奥)のコーナー保護".into()),
     ("板幅 × 列 × 板丈 × 2 ÷ 1,000,000".into(), format!("{w} × {n} × {l} × 2 ÷ 1,000,000"), AREA, "上下2枚".into())]
}

fn film_line(d: &Dims, film: &Film, weight: f64) -> Line {
    let sides: Vec<(&str, &str, Rate)> = (0..2).filter(|i| film.sides[*i]).map(|i| (["A面", "B面"][i], if film.names[i].is_empty() { "(未選択)" } else { &film.names[i] }, film.rates[i])).collect();
    let blank = Line { key: "vc_film", label: VC.into(), used: false, skipped: "", formula: String::new(), substituted: String::new(), base: 0.0, units: AREA, rate: Rate { unit: 0.0, factor: 1.0 }, factor: false, source: String::new(), weight: 0.0, note: String::new() };
    if !film.used {
        return Line { skipped: "使用しない(VC使用がOFF)", ..blank };
    }
    let Some(first) = sides.first() else { return Line { skipped: "A面・B面のどちらも選ばれていません", ..blank } };
    let base = d.vc_base();
    let note: Vec<String> = sides.iter().map(|(side, name, r)| format!("{side}: {} m² × {} kg/m² × 係数 {}({name})", num(base, 4), num(r.unit, 4), num(r.factor, 3))).collect();
    let same = sides.iter().all(|s| s.2.factor == first.2.factor);
    let names: Vec<String> = sides.iter().map(|(side, name, _)| format!("{side} {name}")).collect();
    Line { used: true, formula: "板幅 × 板丈 × 梱包締枚数 ÷ 1,000,000 × 単位質量 × 係数(面ごと)".into(), substituted: format!("{} × {} × {} ÷ 1,000,000", n2(d.w), n2(d.l), n2(d.count)), base,
           rate: Rate { unit: crate::pynum::sum(sides.iter().map(|s| s.2.unit)), factor: if same { first.2.factor } else { 1.0 } }, factor: same, source: format!("VC重量マスタ({})", names.join(" / ")), weight, note: note.join(" + "), ..blank }
}

fn fact(label: &str, value: String, note: impl Into<String>) -> J {
    json!({"label": label, "value": value, "note": note.into()})
}

/// 合計の1行: 名前・式・数字・値・覚え書き
type Total = (&'static str, String, String, Option<f64>, &'static str);

fn totals(s: &Sheet, lines: &[Line]) -> [Total; 3] {
    let heavy: Vec<&Line> = lines.iter().filter(|l| l.used && l.weight != 0.0).collect();
    let (labels, values): (Vec<&str>, Vec<String>) = heavy.iter().map(|l| (l.label.as_str(), n2(l.weight))).unzip();
    let or = |joined: String, none: &str| if heavy.is_empty() { none.to_string() } else { joined };
    let total = s.weights.total();
    let more = s.combined.map_or(String::new(), |v| format!(" + {}", n2(v)));
    let gross = if s.gross.is_some() { format!("{} + {}", n2(s.tare), n2(s.input.unwrap_or(0.0))) } else { String::new() };
    [("梱包資材重量(資材計)", or(labels.join(" + "), "(使った資材なし)"), or(values.join(" + "), "0"), Some(total), ""),
     ("風袋総重量", format!("パレット+蓋 + 資材計{}", if s.combined.is_some() { " + 積合せ" } else { "" }), format!("{} + {}{more}", n2(s.dims.pallet), n2(total)), Some(s.tare), if s.combined.is_some() { "" } else { "積合せは無し" }),
     ("GW", "風袋総重量 + Aインプット重量".into(), gross, s.gross, if s.gross.is_none() { "Aインプット重量が空(または0)なので出しません" } else { "" })]
}

/// 画面の形と、写し取れる字の形
pub fn build(s: &Sheet, product: &[(&str, String)]) -> (J, String) {
    let d = &s.dims;
    let stack = n2(d.stack());
    let how = if d.columns == 1 { "1山なので梱包締枚数そのまま".to_string() } else { format!("梱包締枚数 {} ÷ {} を切り上げ", n2(d.count), d.columns) };
    let common = vec![fact("積み形態", format!("{} 山", d.columns), "板を横に何列並べるか。式の「列」"), fact("積み枚数", format!("{stack} 枚"), how), fact("板の高さ", format!("{} mm", n2(d.t * d.stack())), format!("板厚 {} × 積み枚数 {stack}", n2(d.t)))];
    let bare = |label: &str, v: f64, unit: &str| json!({"label": label, "value": format!("{} {unit}", n2(v))});
    let mut inputs = vec![bare("板厚", d.t, "mm"), bare("板幅", d.w, "mm"), bare("板丈", d.l, "mm"), bare("梱包締枚数", d.count, "枚"), bare("縦バンド本数", d.vertical, "本"), bare("横バンド本数", d.horizontal, "本"),
        fact("梱包高さ", format!("{} mm", n2(d.height)), "パレット含む。バンド(横)の長さに効く"), fact("パレット+蓋の重量", format!("{} kg", n2(d.pallet)), "風袋総重量に足す。資材計には入らない"),
        fact("バンドの種別", if s.band.is_empty() { "(未選択)".into() } else { s.band.clone() }, if s.names[BAND].is_empty() { String::new() } else { format!("マスタでは「{}」で引く", s.names[BAND]) })];
    inputs.extend(product.iter().filter(|p| !p.1.is_empty()).map(|(label, value)| fact(label, value.clone(), "ロット・受注から引いた値")));
    let bases = d.bases();
    let mut lines: Vec<Line> = formulas(d).into_iter().enumerate().map(|(i, (formula, substituted, units, note))| {
        let used = s.used[i];
        let on = |text: String| if used { text } else { String::new() };
        let label = if i == BAND && !s.band.is_empty() { format!("バンド({})", s.band) } else { LABELS[i].into() };
        let name = if i == BAND { if s.names[i].is_empty() { "バンド" } else { &s.names[i] } } else { LABELS[i] };
        Line { key: KEYS[i], label, used, skipped: if KEYS[i] == "angle" { "使用しない(縦バンドが無い・チェックOFF)" } else { "使用しない(チェックOFF)" }, formula: on(formula), substituted: on(substituted), base: if used { bases[i] } else { 0.0 }, units,
               rate: s.rates[i], factor: true, source: format!("資材重量マスタ「{name}」"), weight: s.weights.each[i], note }
    }).collect();
    lines.push(film_line(d, &s.film, s.weights.vc));
    let mut notes = vec!["重量(kg) = 基準量 × 単位質量 × 係数。単位質量と係数は資材重量マスタから引いた値です。".to_string(),
        "÷1,000,000 は mm² を m² に、÷1,000 は mm を m に直す換算です(だから単位質量が kg/m² か kg/m かで意味が変わります)。".into(),
        "VCフィルムにも係数を掛けます(VBA は係数 1 のため省略していました)。".into(),
        format!("梱包高さ(パレット含)はバンド(横)にだけ効きます。バンド(縦)は製品の山にハードボード上下({}mm × 2)と蓋・桟({}mm)を足した高さを回ります(パレットは通りません)。", num(HARDBOARD_MM, 0), num(CLEAT_MM, 0)),
        "パレット+蓋の重量は資材計に入らず、風袋総重量で足します。".into()];
    if lines.iter().any(|l| l.used && l.rate.unit == 0.0) {
        notes.push("単位質量が 0 の資材があります ── マスタにその名前の行が無いか、マスタを読めていません。".into());
    }
    let sums = totals(s, &lines);
    let shown: Vec<J> = sums.iter().map(|(label, formula, put, v, note)| json!({"label": label, "formula": formula, "substituted": put, "value": v.map(|v| round(v, 2)), "note": note})).collect();
    let text = plain(&inputs, &common, &lines, &sums, &notes);
    (json!({"common": common, "inputs": inputs, "lines": lines.iter().map(Line::json).collect::<Vec<_>>(), "totals": shown, "notes": notes}), text)
}

fn plain(inputs: &[J], common: &[J], lines: &[Line], sums: &[Total], notes: &[String]) -> String {
    let list = |rows: &[J]| -> Vec<String> {
        rows.iter().map(|r| {
            let note = r["note"].as_str().unwrap_or("");
            format!("  {}: {}{}", r["label"].as_str().unwrap_or(""), r["value"].as_str().unwrap_or(""), if note.is_empty() { String::new() } else { format!("  ({note})") })
        }).collect()
    };
    let mut out = vec!["■ 入力".to_string()];
    out.extend(list(inputs));
    out.extend([String::new(), "■ 先に決まる値".into()]);
    out.extend(list(common));
    out.extend([String::new(), "■ 資材ごと".into()]);
    for l in lines {
        if !l.used {
            out.push(format!("  {}: 0 kg ({})", l.label, l.skipped));
            continue;
        }
        out.extend([format!("  {}: {} kg", l.label, n2(l.weight)), format!("    式   {}", l.formula), format!("    数字 {}", l.substituted), format!("    {}", l.last()), format!("    出どころ {}", l.source)]);
    }
    out.extend([String::new(), "■ 合計".into()]);
    out.extend(sums.iter().filter_map(|(label, _, put, v, _)| v.map(|v| format!("  {label}: {} kg   ({put})", n2(v)))));
    out.extend([String::new(), "■ 注記".into()]);
    out.extend(notes.iter().map(|n| format!("  ・{n}")));
    out.join("\n")
}
