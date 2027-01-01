//! 日8 日報が読むマスタ: Python の答えと全件同じか
mod common;

use std::collections::BTreeMap;
use std::sync::Arc;

use alltools_biz::nippou::conf::Conf;
use alltools_biz::nippou::masters::{Masters, Stops};
use alltools_biz::source_db::Copier;
use common::*;
use serde_json::{json, Map, Value as J};

fn flat(all: &[Vec<alltools_biz::nippou::masters::Reason>; 3]) -> J {
    J::Object(Stops::NAMES.iter().zip(all).map(|(n, rows)| (n.to_string(), json!(rows.iter().map(|r| [&r.code, &r.label]).collect::<Vec<_>>()))).collect::<Map<_, _>>())
}

#[test]
fn 日報が読むマスタが全件同じ() {
    let (g, mut d) = (golden("日8_マスタ.json"), Diff::default());
    for (n, x) in list(&g["場面"]).iter().enumerate() {
        let root = Temp::new("biz_masters");
        let (hand, folder) = (root.0.join("手元"), root.0.join("家/NippouGwRef"));
        for dir in [&hand, &folder] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let c = Conf::new(&root.0.join("アプリ"), &hand, &root.0.join("家"), Arc::new(|_| None));
        let (copier, masters) = (Copier::new(&hand.join("cache/source")), Masters::default());
        for (i, step) in list(&x["steps"]).iter().enumerate() {
            let act = s(&step["act"]);
            let path = folder.join(step["name"].as_str().unwrap_or("無し"));
            let said = match act {
                "置く" => {
                    let _ = std::fs::remove_file(&path);
                    match step["bytes"].as_str() {
                        Some(raw) => std::fs::write(&path, unhex(raw)).unwrap(),
                        None => make_db(&path, &step["sql"]),
                    }
                    J::Null
                }
                "消す" => {
                    let _ = std::fs::remove_file(&path);
                    J::Null
                }
                "停止" => {
                    let got = masters.stops(&c, &copier, step["master"] == true);
                    // 画面が使うのは、もう一度読んだもの(Python も、読むたびに確かめる)
                    let again = masters.stops(&c, &copier, false);
                    let (labels, problem) = again.labels();
                    // Python は、確かめた分類だけを持つ
                    let asked = |at: usize| step["said"]["表"].get(Stops::NAMES[at]).is_some();
                    let seen = Map::from_iter((0..3).filter(|i| asked(*i)).map(|i| (Stops::NAMES[i].to_string(), flat(&got.master)[Stops::NAMES[i]].clone())));
                    json!({"使う": flat(&got.reasons), "元": got.origins.iter().zip(Stops::NAMES).map(|(o, n)| (n.to_string(), json!(o))).collect::<Map<_, _>>(), "あり": got.csv_exists, "だめ": got.csv_error, "道": got.csv_path,
                        "表": seen, "表のだめ": got.master_errors.iter().map(|(n, e)| (n.to_string(), json!(e))).collect::<Map<_, _>>(),
                        "直す": got.problems.iter().map(|p| json!([p.line, p.reason, p.skipped])).collect::<Vec<_>>(), "名": labels, "名のだめ": problem,
                        "選ぶ": again.choices(), "記号": again.codes(), "その他": again.others(), "知る": again.codes()})
                }
                "係数" => {
                    let (table, why) = masters.factors(&c, &copier);
                    json!([table.iter().map(|(k, v)| (k.clone(), f(*v))).collect::<Map<_, _>>(), why])
                }
                "除く" => {
                    let got = masters.exclude(&c, &copier, step["at"].as_f64().unwrap(), step["force"] == true);
                    let sorted = |v: &std::collections::HashSet<String>| { let mut v: Vec<_> = v.iter().cloned().collect(); v.sort(); v };
                    if step["表"].is_array() {
                        let conn = rusqlite::Connection::open(folder.join("梱包資材マスタ.sqlite3")).unwrap();
                        let cols: Vec<String> = conn.prepare("SELECT * FROM \"集計から除く\"").map(|st| st.column_names().iter().map(|c| c.to_string()).collect()).unwrap_or_default();
                        d.same(|| format!("場面{n} 手順{i} 表の列"), &step["表"][0][0], &if cols.is_empty() { J::Null } else { json!(cols) });
                    }
                    json!({"workers": sorted(&got.workers), "teams": sorted(&got.teams), "roster": got.roster.iter().collect::<BTreeMap<_, _>>()})
                }
                "名簿" => {
                    let (found, why) = masters.staff(&c, &copier);
                    json!([found.iter().map(|m| [&m.name, &m.team, &m.reading, &m.operator]).collect::<Vec<_>>(), why])
                }
                "目標" => {
                    let t = masters.targets(&c, &copier);
                    json!({"values": t.values.iter().map(|(k, v)| (k.clone(), f(*v))).collect::<Map<_, _>>(), "origins": t.origins.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>(), "source": t.source,
                        "problems": t.problems.iter().map(|p| json!([p.line_no, p.text, p.reason])).collect::<Vec<_>>(),
                        "of": json!(["L-1", "L1", "中板", "HVC", "トット", "別の所", ""]).as_array().unwrap().iter().map(|t2| json!([t2, t.of(s(t2)).map_or(J::Null, f)])).collect::<Vec<_>>()})
                }
                other => panic!("{other}"),
            };
            if step.get("said").is_some() {
                d.same(|| format!("場面{n} 手順{i} {act}"), &step["said"], &no_place(&said, &root.0));
            }
        }
    }
    d.end("日8 マスタ");
}
