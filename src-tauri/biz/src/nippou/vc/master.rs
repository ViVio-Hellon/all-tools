//! VC計算マスタの中身を読む(元: `tools/nippou/nippou/vc/masters.py` `quick_table.py` `presenters/vc.py`)
//!
//! 読めなければ「最後に読めた中身 → その控え → VBA の初期値」で計算を続ける。読めなかったら 30秒は読み直さない

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use chrono::NaiveDateTime;
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::calc::{fixed, to_int, vc_length, Sheet};
use super::super::copier;
use super::db::{self, float, int, int_or_zero, rows, Bad, Desk, Done};
use crate::log;
use crate::pyjson::dumps;
use crate::pynum::{format_g, repr, strip, Num, Value};
use crate::pyos;
use crate::source_db::Copier;

const NAME: &str = "nippou.vc.masters";
const RETRY_AFTER_SEC: i64 = 30;
pub const ROUNDINGS: [&str; 2] = ["切り捨て", "四捨五入"];

#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub label: String,
    pub inside: f64,
    order: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Product {
    pub name: String,
    vendor: String,
    pub vcatu: f64,
    pub inside: Option<f64>,
    order: i64,
    note: String,
    pub choices: Vec<Choice>,
}

/// 早見表の1行: 内径と、肉厚ごとの長さ
#[derive(Clone, Debug, PartialEq)]
struct Line {
    inside: f64,
    cells: Vec<(f64, Option<i64>)>,
}

#[derive(Clone, Debug, PartialEq)]
struct Block {
    name: String,
    vendor: String,
    tone: String,
    order: i64,
    rows: Vec<Line>,
    /// 計算品種。あれば、その VC厚 から式で出す
    product: String,
    vcatu: Option<f64>,
}

/// ある時点のマスタの中身
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Snapshot {
    revision: i64,
    products: Vec<Product>,
    pub sheets: Vec<Sheet>,
    quick: Vec<Block>,
    settings: Vec<(String, String)>,
    path: String,
    read_at: String,
    /// `db` `cache` `seed`
    pub source: String,
    pub problem: String,
}

impl Snapshot {
    pub fn product(&self, name: &str) -> Option<&Product> {
        self.products.iter().find(|p| p.name == name)
    }

    fn setting<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.settings.iter().find(|(k, _)| k == key).map_or(default, |(_, v)| v)
    }

    pub fn reverse(&self) -> bool {
        strip(self.setting("肉厚の逆算", "0")) == "1"
    }

    fn rounding(&self) -> &str {
        let mode = strip(self.setting("早見表の丸め", ROUNDINGS[0]));
        ROUNDINGS.into_iter().find(|r| *r == mode).unwrap_or(ROUNDINGS[0])
    }
}

// ------------------------------------------------------------------ 読む
fn or_none(v: &Value) -> Done<Option<f64>> {
    if *v == Value::Null { Ok(None) } else { float(v).map(Some) }
}

fn read_all(conn: &Connection, desk: &Desk<'_>) -> Done<Snapshot> {
    let mut snap = Snapshot { revision: db::revision(conn)?, path: desk.path.display().to_string(), read_at: desk.stamp(), source: "db".into(), ..Snapshot::default() };
    let mut choices: HashMap<String, Vec<Choice>> = HashMap::new();
    for r in rows(conn, "SELECT 品種名, 表示順, 表示名, 内径 FROM \"VC内径選択肢\" ORDER BY 品種名, 表示順, 内径", &[])? {
        choices.entry(r[0].py_str()).or_default().push(Choice { label: r[2].py_str(), inside: float(&r[3])?, order: int_or_zero(&r[1])? });
    }
    for r in rows(conn, "SELECT 品種名, 業者名, VC厚, 内径, 表示順, 備考 FROM \"VC品種\" WHERE 有効 = 1 ORDER BY 表示順, rowid", &[])? {
        let name = r[0].py_str();
        let own = choices.get(&name).cloned().unwrap_or_default();
        snap.products.push(Product { name, vendor: r[1].text_or_empty(), vcatu: float(&r[2])?, inside: or_none(&r[3])?, order: int_or_zero(&r[4])?, note: r[5].text_or_empty(), choices: own });
    }
    for r in rows(conn, "SELECT 記号, 表示名, 長さmm FROM \"枚数定尺\" WHERE 有効 = 1 ORDER BY 表示順, rowid", &[])? {
        let key = r[0].py_str();
        let label = if r[1].truthy() { r[1].py_str() } else { key.clone() };
        snap.sheets.push(Sheet { key, label, length: float(&r[2])? });
    }
    let mut cells: HashMap<String, Vec<Line>> = HashMap::new();
    for r in rows(conn, "SELECT 品種名, 内径, 肉厚, 長さ FROM \"早見表値\"", &[])? {
        let (inside, thickness) = (float(&r[1])?, float(&r[2])?);
        let length = if r[3] == Value::Null { None } else { Some(int(&r[3])?) };
        let lines = cells.entry(r[0].py_str()).or_default();
        let at = lines.iter().position(|l| l.inside == inside).unwrap_or_else(|| {
            lines.push(Line { inside, cells: vec![] });
            lines.len() - 1
        });
        match lines[at].cells.iter_mut().find(|c| c.0 == thickness) {
            Some(c) => c.1 = length,
            None => lines[at].cells.push((thickness, length)),
        }
    }
    for r in rows(conn, "SELECT b.品種名, b.業者名, b.枠色, b.表示順, b.計算品種, p.VC厚 FROM \"早見表ブロック\" b LEFT JOIN \"VC品種\" p ON p.品種名 = b.計算品種 WHERE b.有効 = 1 ORDER BY b.表示順, b.rowid", &[])? {
        let name = r[0].py_str();
        let mut lines = cells.get(&name).cloned().unwrap_or_default();
        lines.sort_by(|a, b| a.inside.total_cmp(&b.inside));
        lines.iter_mut().for_each(|l| l.cells.sort_by(|a, b| a.0.total_cmp(&b.0)));
        snap.quick.push(Block { name, vendor: r[1].text_or_empty(), tone: r[2].text_or_empty(), order: int_or_zero(&r[3])?, rows: lines, product: r[4].text_or_empty(), vcatu: or_none(&r[5])? });
    }
    for r in rows(conn, "SELECT キー, 値 FROM \"アプリ設定\"", &[])? {
        snap.settings.push((r[0].py_str(), r[1].text_or_empty()));
    }
    Ok(snap)
}

/// VBA に直書きされていた初期値
fn seeded(desk: &Desk<'_>, problem: &str) -> Snapshot {
    let make = || -> Done<Snapshot> {
        let conn = Connection::open_in_memory()?;
        db::fill(&conn, &desk.stamp())?;
        read_all(&conn, desk)
    };
    Snapshot { source: "seed".into(), problem: problem.into(), revision: 0, ..make().expect("初期値は読める") }
}

// ------------------------------------------------------------------ 最後に読めた中身の控え
fn saved(snap: &Snapshot) -> J {
    let products: Vec<J> = snap.products.iter().map(|p| json!({"name": p.name, "vendor": p.vendor, "vcatu": p.vcatu, "inside": p.inside, "order": p.order, "note": p.note,
        "choices": p.choices.iter().map(|c| json!({"label": c.label, "inside": c.inside, "order": c.order})).collect::<Vec<_>>()})).collect();
    let sheets: Vec<J> = snap.sheets.iter().map(|s| json!({"key": s.key, "label": s.label, "length_mm": s.length})).collect();
    let quick: Vec<J> = snap.quick.iter().map(|b| json!({"name": b.name, "vendor": b.vendor, "tone": b.tone, "order": b.order,
        "rows": b.rows.iter().map(|l| json!({"inside": l.inside, "cells": l.cells.iter().map(|(t, v)| (repr(*t), json!(v))).collect::<Map<_, _>>()})).collect::<Vec<_>>(),
        "product": b.product, "vcatu": b.vcatu})).collect();
    let settings: Map<String, J> = snap.settings.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    json!({"revision": snap.revision, "products": products, "sheets": sheets, "quick": quick, "settings": settings, "path": snap.path, "read_at": snap.read_at, "source": snap.source, "problem": snap.problem})
}

fn restored(raw: &J) -> Option<Snapshot> {
    let text = |v: &J| v.as_str().map(str::to_string);
    let each = |v: &J| v.as_array().cloned().unwrap_or_default();
    let mut snap = Snapshot { revision: raw["revision"].as_i64().unwrap_or(0), path: text(&raw["path"])?, read_at: text(&raw["read_at"])?, source: "cache".into(), ..Snapshot::default() };
    for p in each(&raw["products"]) {
        let choices = each(&p["choices"]).iter().map(|c| Some(Choice { label: text(&c["label"])?, inside: c["inside"].as_f64()?, order: c["order"].as_i64()? })).collect::<Option<_>>()?;
        snap.products.push(Product { name: text(&p["name"])?, vendor: text(&p["vendor"])?, vcatu: p["vcatu"].as_f64()?, inside: p["inside"].as_f64(), order: p["order"].as_i64()?, note: text(&p["note"])?, choices });
    }
    for s in each(&raw["sheets"]) {
        snap.sheets.push(Sheet { key: text(&s["key"])?, label: text(&s["label"])?, length: s["length_mm"].as_f64()? });
    }
    for b in each(&raw["quick"]) {
        let mut lines = Vec::new();
        for l in each(&b["rows"]) {
            let cells = l["cells"].as_object()?.iter().map(|(k, v)| Some((k.parse().ok()?, v.as_i64()))).collect::<Option<_>>()?;
            lines.push(Line { inside: l["inside"].as_f64()?, cells });
        }
        snap.quick.push(Block { name: text(&b["name"])?, vendor: text(&b["vendor"])?, tone: text(&b["tone"])?, order: b["order"].as_i64()?, rows: lines, product: text(&b["product"])?, vcatu: b["vcatu"].as_f64() });
    }
    snap.settings = raw["settings"].as_object()?.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect();
    Some(snap)
}

fn save(places: &[PathBuf], snap: &Snapshot) {
    let Some(target) = places.iter().find(|p| p.is_file()).or(places.last()) else { return };
    let tmp = target.with_extension(format!("{}.tmp", pyos::unique()));
    let put = || {
        std::fs::create_dir_all(target.parent().unwrap_or(Path::new("")))?;
        std::fs::write(&tmp, dumps(&saved(snap)))?;
        std::fs::rename(&tmp, target)
    };
    if let Err(e) = put() {
        log::warn(NAME, &format!("VC計算マスタの控えを書けませんでした: {}", pyos::open_text(&e, target)));
    }
}

fn load(places: &[PathBuf]) -> Option<Snapshot> {
    let raw: J = serde_json::from_str(&places.iter().find_map(|p| pyos::read_text(p).ok())?).ok()?;
    let found = restored(&raw);
    if found.is_none() {
        log::warn(NAME, "VC計算マスタの控えが壊れています");
    }
    found
}

// ------------------------------------------------------------------ いまの中身
#[derive(Default)]
struct Kept {
    current: Option<Snapshot>,
    ensured: HashSet<PathBuf>,
    /// 読めなかった時刻と、わけ
    failed: Option<(NaiveDateTime, String)>,
    /// 最後に出した「読めない」わけ(同じわけを何度も記録しない)
    told: String,
    /// マスタ管理・設定が直した回数(変わったら、待たずに読み直す)
    edits: i64,
}

fn kept() -> MutexGuard<'static, Kept> {
    static KEPT: OnceLock<Mutex<Kept>> = OnceLock::new();
    KEPT.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// 開き直した。前に開いていたときの覚えは使わない(Python では、プロセスが新しくなる)
pub fn restart() {
    *kept() = Kept::default();
}

/// 頼みごと1つぶんの、読む先
pub struct Reader<'a> {
    pub desk: Desk<'a>,
    pub copies: PathBuf,
    pub caches: Vec<PathBuf>,
}

impl Reader<'_> {
    /// Python の側が直した回数。変わっていたら、覚えを捨てる
    pub fn heard(&self, edits: i64) {
        let mut k = kept();
        if k.edits != edits {
            k.edits = edits;
            drop(k);
            self.forget();
        }
    }

    /// すぐ読み直す
    pub fn forget(&self) {
        self.copier().forget(Some(self.desk.path));
        kept().failed = None;
    }

    fn copier(&self) -> Arc<Copier> {
        copier(&self.copies)
    }

    /// 手元へ写したマスタを読む
    pub fn look<T>(&self, work: impl FnOnce(&Connection) -> Done<T>) -> Done<T> {
        let conn = self.copier().open(self.desk.path).map_err(Bad::Unavailable)?;
        work(&conn).map_err(|e| match e {
            Bad::Sqlite(_) => Bad::Unavailable(format!("{} を読めません: {e}", pyos::file_name(self.desk.path))),
            e => e,
        })
    }

    fn read(&self) -> Result<Snapshot, String> {
        let path = self.desk.path;
        let ensured = kept().ensured.contains(path);
        let first = if ensured { Ok(()) } else {
            static ONE: Mutex<()> = Mutex::new(());
            let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
            db::ensure(&self.desk).map(|done| {
                kept().ensured.insert(path.into());
                if done != "ok" {
                    log::info(NAME, &format!("VC計算マスタ: {done} ({})", path.display()));
                }
            })
        };
        first.and_then(|()| self.look(|conn| read_all(conn, &self.desk))).map_err(|e| match e {
            Bad::Locked(_) | Bad::Unavailable(_) => format!("VC計算マスタを読めません: {e}"),
            _ => format!("VC計算マスタの中身を読めません: {e}"),
        })
    }

    pub fn current(&self) -> Snapshot {
        let waiting = kept().failed.clone().filter(|(at, _)| (0..RETRY_AFTER_SEC * 1000).contains(&(self.desk.now - *at).num_milliseconds()));
        if let Some((_, why)) = waiting {
            return self.fallback(&why);
        }
        match self.read() {
            Ok(snap) => {
                let mut k = kept();
                let timeless = |s: &Snapshot| Snapshot { read_at: String::new(), ..s.clone() };
                let changed = k.current.as_ref().is_none_or(|old| timeless(old) != timeless(&snap));
                k.current = Some(snap.clone());
                (k.failed, k.told) = (None, String::new());
                drop(k);
                if changed {
                    log::info(NAME, &format!("VC計算マスタを読みました: 更新番号 {} ({})", snap.revision, self.desk.path.display()));
                    save(&self.caches, &snap);
                }
                snap
            }
            Err(why) => {
                let mut k = kept();
                // 届かないのは同じわけを1回だけ。中身がおかしいのは、読むたびに残す
                if k.told != why || why.contains("の中身を") {
                    log::warn(NAME, &why);
                }
                (k.failed, k.told) = (Some((self.desk.now, why.clone())), why.clone());
                drop(k);
                self.fallback(&why)
            }
        }
    }

    fn fallback(&self, why: &str) -> Snapshot {
        let path = self.desk.path.display().to_string();
        let same = |s: &Snapshot| s.path == path;
        let found = kept().current.clone().filter(same).or_else(|| load(&self.caches).filter(same));
        match found {
            Some(snap) => Snapshot { source: "cache".into(), problem: why.into(), ..snap },
            None => seeded(&self.desk, why),
        }
    }
}

// ------------------------------------------------------------------ 画面の形
fn master_view(snap: &Snapshot) -> J {
    let (label, note) = match snap.source.as_str() {
        "db" => ("マスタ", String::new()),
        "cache" => ("最後に読めたマスタの控え", format!("マスタを読めないので、最後に読めた中身({})で計算しています。理由: {}", snap.read_at, snap.problem)),
        _ => ("VBA の初期値", format!("マスタを読めないので、VBA に直書きされていた初期値で計算しています(マスタで直した値は効いていません)。理由: {}", snap.problem)),
    };
    json!({"revision": snap.revision, "source": snap.source, "source_label": label, "read_at": snap.read_at, "problem": snap.problem, "path": snap.path, "usable": true, "note": note})
}

fn or_blank(v: Option<f64>) -> Num<String> {
    v.map_or(Ok(String::new()), |v| fixed(v, 1))
}

fn product_view(p: &Product) -> Num<J> {
    let choices = p.choices.iter().map(|c| Ok(json!({"label": c.label, "inside": fixed(c.inside, 1)?}))).collect::<Num<Vec<J>>>()?;
    let picks = !p.choices.is_empty();
    Ok(json!({"name": p.name, "vendor": p.vendor, "vcatu": fixed(p.vcatu, 2)?, "inside": or_blank(p.inside)?, "chooses_inside": picks, "choices": choices, "note": p.note,
              "inside_missing": !picks && p.inside.is_none()}))
}

pub fn state(snap: &Snapshot) -> Num<J> {
    let products = snap.products.iter().map(product_view).collect::<Num<Vec<J>>>()?;
    let sheets = snap.sheets.iter().map(|s| Ok(json!({"key": s.key, "label": s.label, "length_mm": fixed(s.length, 0)?}))).collect::<Num<Vec<J>>>()?;
    Ok(json!({"products": products, "sheets": sheets, "reverse": snap.reverse(), "master": master_view(snap)}))
}

/// 整数なら小数点なし
fn plain(v: f64) -> String {
    if v.fract() == 0.0 { format!("{v:.0}") } else { format_g(v, 6) }
}

/// 早見表
pub fn quick(snap: &Snapshot) -> Num<J> {
    let mode = snap.rounding();
    let (mut blocks, mut width) = (Vec::new(), 0);
    for b in &snap.quick {
        let order = |v: f64| v.to_bits();                 // 正の数だけなので、並びは数の順と同じ
        let heads: Vec<f64> = b.rows.iter().flat_map(|l| &l.cells).map(|c| order(c.0)).collect::<BTreeSet<_>>().into_iter().map(f64::from_bits).collect();
        let typed = b.product.is_empty();
        let problem = if !typed && b.vcatu.is_none() { format!("計算品種「{}」が VC品種 にありません。マスタ管理 → 早見表ブロック で直してください。", b.product) } else { String::new() };
        let mut lines = Vec::new();
        for l in &b.rows {
            let mut values = Vec::new();
            for t in &heads {
                let value = match l.cells.iter().find(|c| c.0 == *t) {
                    None => None,
                    Some(c) if typed => c.1,
                    Some(_) => match b.vcatu.filter(|v| *v > 0.0) {
                        Some(v) => Some(to_int(vc_length(*t, v, l.inside), mode)?),
                        None => None,
                    },
                };
                values.push(value.map_or_else(String::new, |v| v.to_string()));
            }
            lines.push(json!({"inside": plain(l.inside), "label": format!("内径{}mm", plain(l.inside)), "cells": values}));
        }
        width = width.max(heads.len());
        blocks.push(json!({"name": b.name, "vendor": b.vendor, "tone": b.tone, "source": if typed { "固定値" } else { "式" }, "vcatu": b.vcatu.map(|v| format_g(v, 6)), "problem": problem,
                           "headers": heads.iter().map(|t| plain(*t)).collect::<Vec<_>>(), "rows": lines}));
    }
    let table = json!({"title": snap.setting("早見表タイトル", "VCフィルム長さ早見表"), "revision_label": snap.setting("早見表改訂", ""), "rounding": mode, "columns": width, "blocks": blocks});
    Ok(json!({"quick": table, "master": master_view(snap)}))
}
