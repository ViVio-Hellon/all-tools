//! 計算・印刷の記録(どの資材マスタの、どの値で計算したか)。元: `tools/nippou/nippou/services/gw_record.py`

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Local, NaiveDateTime};
use serde_json::{json, Map, Value as J};

use crate::access_bridge::{dict_rows, is_sqlite};
use crate::event_log::split_lines;
use crate::log;
use crate::pyjson::{dumps, truthy};
use crate::pynum::{py_float, repr, strip};
use crate::pyos;

const NAME: &str = "nippou.services.gw_record";
const PREFIX: &str = "GW計算記録";
const STAMP: &str = "%Y-%m-%d %H:%M:%S";
const COLUMNS: [&str; 20] = ["時刻", "種類", "LotNo", "オーダーNo", "包装仕様", "梱包数", "梱包資材重量(kg)", "風袋総重量(kg)", "GW(kg)", "PC", "ライン", "利用者", "日報の版", "日報複合ツールの版", "画面の中身の印",
    "資材マスタの取得元", "資材マスタの場所", "資材マスタの時点", "資材マスタを読んだ時刻", "使った値(単位質量×係数)"];
const UNKNOWN_TIME: &str = "日時不明";

/// 資材マスタの場所と時点。計算の前に控える
pub fn material(path: &Path, now: NaiveDateTime) -> J {
    let mut out = json!({"source": if is_sqlite(path) { "sqlite3" } else { "Access" }, "path": path.display().to_string(), "asOf": "", "size": null, "readAt": now.format(STAMP).to_string()});
    match std::fs::metadata(path).and_then(|m| Ok((m.len(), m.modified()?))) {
        Ok((size, at)) => {
            out["asOf"] = json!(DateTime::<Local>::from(at).format(STAMP).to_string());
            out["size"] = json!(size);
        }
        Err(e) => out["problem"] = json!(format!("ファイルの日時を読めません: {}", pyos::error_text(&e, path))),
    }
    out
}

/// 資材マスタが変わったかを見分ける印。読めなければ空
pub fn stamp(path: &Path) -> String {
    std::fs::metadata(path).and_then(|m| Ok((m.modified()?, m.len()))).map_or_else(|_| String::new(), |(at, size)| format!("{}-{size}", DateTime::<Local>::from(at).timestamp_nanos_opt().unwrap_or(0)))
}

fn text<'a>(v: &'a J, name: &str) -> &'a str {
    v[name].as_str().unwrap_or("")
}

fn as_of(material: &J) -> &str {
    Some(text(material, "asOf")).filter(|t| !t.is_empty()).unwrap_or(UNKNOWN_TIME)
}

fn material_label(m: &J) -> String {
    format!("{} {}({} 時点)", text(m, "source"), text(m, "path"), as_of(m))
}

fn version_label(nippou: &str, app: &str) -> String {
    let parts: Vec<String> = [("日報", nippou), ("日報複合ツール", app)].iter().filter(|p| !p.1.is_empty()).map(|(n, v)| format!("{n} {v}")).collect();
    if parts.is_empty() { "(記録なし)".into() } else { parts.join(" / ") }
}

/// 記録する所(日報の設定から)
pub struct Book {
    pub local: PathBuf,
    pub shared: Option<PathBuf>,
    pub pc: String,
    pub user: String,
    pub line: String,
    /// `nippou` `app` `stamp`
    pub versions: J,
    /// `csv` `jsonl` `both`
    pub format: String,
}

/// 記録1件の中身
pub struct Entry {
    pub kind: &'static str,
    pub material: J,
    pub rates: Map<String, J>,
    pub subject: J,
    pub results: J,
    pub packs: i64,
}

/// 書けた記録: 画面に出す分と、場所ごとの書けなかったわけ
pub struct Kept {
    pub view: J,
    pub problems: J,
}

fn csv_cells(e: &J) -> Vec<String> {
    let number = |v: &J| v.as_f64().map_or_else(String::new, |v| format!("{v:.2}"));
    let rates: Vec<String> = e["rates"].as_object().into_iter().flatten().map(|(name, v)| {
        let n = |k: &str| v[k].as_f64().map_or("None".into(), repr);
        format!("{name} {}×{}", n("単位質量"), n("係数"))
    }).collect();
    let (s, r, w, v, m) = (&e["subject"], &e["results"], &e["who"], &e["version"], &e["material"]);
    let mut out: Vec<String> = [(e, "at"), (e, "kind"), (s, "lot_no"), (s, "order_no"), (s, "pack_spec_no")].iter().map(|(of, k)| text(of, k).into()).collect();
    out.push(e["packs"].as_i64().filter(|n| *n != 0).map_or_else(String::new, |n| n.to_string()));
    out.extend(["material_total", "tare_weight", "gross_weight"].map(|k| number(&r[k])));
    out.extend([(w, "pc"), (w, "line"), (w, "user"), (v, "nippou"), (v, "app"), (v, "stamp"), (m, "source"), (m, "path"), (m, "asOf"), (m, "readAt")].iter().map(|(of, k)| text(of, k).to_string()));
    out.push(rates.join("・"));
    out
}

fn csv_line(cells: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    let quoted = |c: &str| if c.contains([',', '"', '\r', '\n']) { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.into() };
    cells.into_iter().map(|c| quoted(c.as_ref())).collect::<Vec<String>>().join(",") + "\r\n"
}

fn add(path: &Path, text: &str) -> io::Result<()> {
    std::fs::OpenOptions::new().append(true).create(true).open(path)?.write_all(text.as_bytes())
}

impl Book {
    fn append(&self, entry: &J, when: NaiveDateTime) -> J {
        static ONE: Mutex<()> = Mutex::new(());
        let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = json!({"local": "", "shared": ""});
        let places = [("local", Some(&self.local), String::new()), ("shared", self.shared.as_ref(), format!("_{}", self.pc))];
        for (key, folder, pc) in places {
            let Some(folder) = folder else { continue };
            let mut problems = Vec::new();
            for suffix in [".csv", ".jsonl"] {
                if self.format != "both" && suffix[1..] != self.format {
                    continue;
                }
                let path = folder.join(format!("{PREFIX}{pc}_{}{suffix}", when.format("%Y-%m")));
                let write = || -> Result<(), String> {
                    std::fs::create_dir_all(folder).map_err(|e| pyos::error_text(&e, folder))?;
                    let line = if suffix == ".csv" {
                        let fresh = std::fs::metadata(&path).map_or(true, |m| m.len() == 0);
                        let head = if fresh { format!("\u{feff}{}", csv_line(COLUMNS)) } else { String::new() };
                        head + &csv_line(csv_cells(entry))
                    } else {
                        dumps(entry) + "\n"
                    };
                    add(&path, &line).map_err(|e| pyos::error_text(&e, &path))
                };
                if let Err(why) = write() {
                    log::warn(NAME, &format!("GW計算の記録を書けませんでした({key}): {why}"));
                    problems.push(format!("{}: {why}", path.display()));
                }
            }
            out[key] = json!(problems.join(" / "));
        }
        out
    }

    /// 1件を残す。書けなくても、計算は止めない
    pub fn record(&self, e: Entry, now: NaiveDateTime) -> Kept {
        let (at, who) = (now.format(STAMP).to_string(), json!({"pc": self.pc, "line": self.line, "user": self.user}));
        let version = version_label(text(&self.versions, "nippou"), text(&self.versions, "app"));
        let label = material_label(&e.material);
        let subject = [text(&e.subject, "lot_no"), text(&e.subject, "order_no")].into_iter().find(|t| !t.is_empty()).unwrap_or("").to_string();
        let mut entry = json!({"at": at, "kind": e.kind, "version": self.versions, "who": who, "material": e.material, "rates": e.rates, "subject": e.subject, "results": e.results});
        if e.packs != 0 {
            entry["packs"] = json!(e.packs);
        }
        let problems = self.append(&entry, now);
        log::info(NAME, &format!("[GW計算の記録] {} {subject} 資材マスタ={label} {version}", e.kind));
        Kept { view: json!({"at": at, "version": self.versions, "version_label": version, "material": e.material, "material_label": label, "who": who}), problems }
    }
}

/// 紙に出す、計算の出どころ
pub fn provenance(view: &J) -> Vec<(&'static str, String)> {
    let (m, who) = (&view["material"], &view["who"]);
    let line = text(who, "line");
    vec![("版", text(view, "version_label").into()), ("資材マスタ", format!("{} {}", text(m, "source"), text(m, "path"))), ("資材マスタの時点", as_of(m).into()),
         ("計算", format!("{} {}{}", text(view, "at"), text(who, "pc"), if line.is_empty() { String::new() } else { format!("({line})") }))]
}

// ------------------------------------------------------------------ 記録の一覧
fn shown(cells: &[String]) -> Result<J, String> {
    let c = |name: &str| COLUMNS.iter().position(|k| *k == name).map_or("", |i| cells[i].as_str());
    let number = |name| {
        let v = py_float(c(name));
        if v.is_some_and(|v| !v.is_finite()) { Err("数ではない重さです".to_string()) } else { Ok(json!(v)) }
    };
    let subject: Vec<String> = ["LotNo", "オーダーNo", "包装仕様"].iter().filter(|n| !c(n).is_empty()).map(|n| format!("{n} {}", c(n))).collect();
    let line = c("ライン");
    let time = c("資材マスタの時点");
    Ok(json!({"at": c("時刻"), "kind": c("種類"), "subject": subject.join(" / "), "gross": number("GW(kg)")?, "tare": number("風袋総重量(kg)")?, "packs": c("梱包数"), "who": format!("{}{}", c("PC"), if line.is_empty() { String::new() } else { format!("({line})") }),
              "version": version_label(c("日報の版"), c("日報複合ツールの版")), "stamp": c("画面の中身の印"), "source": strip(&format!("{} {}", c("資材マスタの取得元"), c("資材マスタの場所"))), "as_of": if time.is_empty() { UNKNOWN_TIME } else { time },
              "rates": c("使った値(単位質量×係数)")}))
}

/// 手元の記録を、新しい2か月ぶんから `most` 件。読めない形のものがあれば `Err`(日報が、いままでどおりに扱う)
pub fn recent(folder: &Path, most: usize) -> Result<J, String> {
    let mut months: Vec<String> = std::fs::read_dir(folder).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        let (stem, _) = name.strip_prefix(&format!("{PREFIX}_"))?.rsplit_once('.')?;
        Some(stem.rsplit('_').next().unwrap_or("").to_string())
    }).collect();
    months.sort();
    months.dedup();
    let mut rows: Vec<J> = Vec::new();
    for month in months.iter().rev().take(2) {
        let read = |suffix: &str| std::fs::read(folder.join(format!("{PREFIX}_{month}{suffix}"))).ok().map(|b| String::from_utf8(b).map_err(|_| "UTF-8 ではない記録です".to_string())).transpose();
        let mut twins: HashMap<(String, String, String), usize> = HashMap::new();
        let key = |r: &J| (text(r, "at").to_string(), text(r, "kind").to_string(), text(r, "subject").to_string());
        if let Some(all) = read(".csv")? {
            for r in dict_rows(all.strip_prefix('\u{feff}').unwrap_or(&all)) {
                let cells = COLUMNS.map(|n| r.iter().find(|(k, _)| k == n).map_or_else(String::new, |(_, v)| v.clone()));
                let row = shown(&cells)?;
                *twins.entry(key(&row)).or_default() += 1;
                rows.push(row);
            }
        }
        // 両方の形で残していれば、同じ計算は1行にする
        for line in read(".jsonl")?.iter().flat_map(|t| split_lines(t)) {
            let Ok(entry) = serde_json::from_str::<J>(line) else { continue };
            if !entry.is_object() {
                return Err("記録の形が違います".into());
            }
            let row = shown(&csv_cells(&entry))?;
            match twins.get_mut(&key(&row)).filter(|n| **n > 0) {
                Some(n) => *n -= 1,
                None => rows.push(row),
            }
        }
    }
    rows.sort_by(|a, b| text(b, "at").cmp(text(a, "at")));
    rows.truncate(most);
    Ok(json!(rows))
}

/// Python の `value or ''` を通した字
pub fn or_empty(v: &J) -> String {
    if truthy(v) { strip(&crate::pyjson::py_str(v)).into() } else { String::new() }
}
