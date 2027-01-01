//! 看板(元: `tools/kanban/kanban/`)

pub mod access;
pub mod board;
pub mod browse;
pub mod closed_day;
pub mod comments;
pub mod conf;
pub mod desk;
pub mod diary;
pub mod dist;
mod doors;
pub mod events;
pub mod front;
pub mod keys;
pub mod line_names;
pub mod lines;
pub mod marks;
pub mod master;
pub mod models;
pub mod panel;
pub mod presence;
pub mod refresh;
pub mod report;
pub mod screens;
pub mod settings;
pub mod shared;
pub mod site;
pub mod state;
pub mod stats;
pub mod store;
pub mod sync;
pub mod trace;

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDateTime;
use serde_json::{json, Value as J};

use models::KanbanItem;
use report::Kind;
use shared::SharedDb;
use trace::{py_text, Place};

/// `applog` に直接書くときの名前
const NAME: &str = "kanban";

fn text(v: &J, key: &str) -> String {
    v[key].as_str().unwrap_or("").into()
}

/// 候補のうち、実際にある場所(Store 版の Python は、書いた先が見えている道と変わる)。無ければ最後の候補
fn first_there(places: &J) -> PathBuf {
    let all: Vec<PathBuf> = places.as_array().into_iter().flatten().filter_map(|p| p.as_str().map(PathBuf::from)).collect();
    all.iter().find(|p| p.exists()).or(all.last()).cloned().unwrap_or_default()
}

/// Python に頼まれた仕事。答えは画面へ返す形(`status` `body`)。`Err` なら Python が自分で計算する
pub fn ask(what: &str, given: &J, now: NaiveDateTime) -> Result<J, String> {
    match what {
        "stats" | "stats_csv" => stats_work(what, given, now),
        "trace" | "trace_item" | "trace_csv" => trace_work(what, given, now),
        "reports" | "report" => Ok(report_work(what, given, now)),
        _ => Err(format!("知らない仕事です: {what}")),
    }
}

fn refused(status: u16, code: &str, message: &str) -> J {
    json!({"status": status, "body": {"error": {"code": code, "message": message}}})
}

fn stats_work(what: &str, given: &J, now: NaiveDateTime) -> Result<J, String> {
    let minutes = given["minutes"].as_i64().ok_or("分がありません")?;
    let db = |key: &str| {
        let path = text(&given[key], "path");
        shared::follow_generation(&path, given[key]["generation"].as_i64().unwrap_or(0));
        SharedDb { path, cache: Path::new(&text(given, "cache")).into(), busy: Duration::from_millis(given["busy_ms"].as_u64().unwrap_or(10_000)), max_retry: 3, copies: Default::default() }
    };
    stats_of(what, &given["args"], minutes, &db("shared"), &db("history"), now)
}

/// 看板集計(`stats`)と、その CSV(`stats_csv`)
fn stats_of(what: &str, args: &J, minutes: i64, shared: &SharedDb, history: &SharedDb, now: NaiveDateTime) -> Result<J, String> {
    let arg = |k: &str| if args[k].is_null() { String::new() } else { py_text(&args[k]) };
    let kind = arg("kind");
    if what == "stats_csv" && !stats::CSV_KINDS.iter().any(|(k, _)| *k == kind) {
        return Ok(refused(400, "bad_kind", "その種類の CSV はありません"));
    }
    let (from, to) = stats::default_months(now.date(), 12);
    let mut months = stats::months_between(&stats::parse_month(&arg("from")).unwrap_or(from), &stats::parse_month(&arg("to")).unwrap_or(to));
    months.drain(..months.len().saturating_sub(36)); // 3年を上限に
    let line = Some(arg("line")).map(|l| crate::pynum::strip(&l).to_string()).filter(|l| lines::line_info(l).is_some()).unwrap_or_default();
    let data = stats::load(shared, history)?;
    if what == "stats" {
        return Ok(json!({"status": 200, "body": stats::view(&data, &months, &line, minutes, now)}));
    }
    if !data.available {
        return Ok(refused(503, "unavailable", &data.why));
    }
    let csv = stats::build_csv(&kind, &data, &months, &line, minutes).ok_or("CSV を作れません")?;
    Ok(json!({"status": 200, "name": format!("{}.csv", stats::csv_file_name(&kind, &months, &line)), "text": csv}))
}

fn trace_work(what: &str, given: &J, now: NaiveDateTime) -> Result<J, String> {
    let place = Place { shown: text(given, "root").into(), read: first_there(&given["reads"]) };
    let (args, me) = (&given["args"], text(given, "me"));
    if what == "trace_item" {
        let raw = if args["ref"].is_null() { String::new() } else { py_text(&args["ref"]) };
        let number = crate::pynum::strip(&raw);
        return Ok(match trace::find(number, &place, now.date())? {
            Some(found) => json!({"status": 200, "body": trace::item_view(&found)}),
            None => refused(404, "not_found", &format!("記録番号 {number} の記録が見つかりません(置き場所を変える前の記録・ほかの置き場所の記録かもしれません)")),
        });
    }
    let q = trace::query(args, &me, now.date())?;
    if what == "trace" {
        return Ok(json!({"status": 200, "body": trace::list_view(&q, &place, &me)?}));
    }
    let name = format!("記録_{}_{}.csv", q.since.format("%Y%m%d"), q.until.format("%Y%m%d"));
    Ok(json!({"status": 200, "name": name, "text": trace::to_csv(&trace::search(&q, &place)?)}))
}

/// 看板の行は Python が渡す(手元DB の持ち主は、まだ Python)
fn report_work(what: &str, given: &J, now: NaiveDateTime) -> J {
    let items: Vec<KanbanItem> = given["items"].as_array().into_iter().flatten().map(|i| KanbanItem {
        material: text(i, "material"), size: text(i, "size"), want: text(i, "want"), shipped: text(i, "shipped"), hold: text(i, "hold"),
        permanent: text(i, "permanent"), ordered_at: text(i, "ordered_at"), ..KanbanItem::default()
    }).collect();
    let kind = (what == "report").then(|| given["kind"].as_str().unwrap_or(""));
    report_page(kind, &text(given, "line"), &text(given, "mode"), &items, given["auto_print"] == true, now)
}

/// 帳票(`kind`)。無ければ、いま出せる帳票の一覧
fn report_page(kind: Option<&str>, line: &str, mode: &str, items: &[KanbanItem], auto_print: bool, now: NaiveDateTime) -> J {
    let kinds = Kind::of_mode(mode);
    let Some(kind) = kind else {
        let found: Vec<J> = kinds.iter().map(|k| json!({"kind": k.name(), "label": k.label(), "count": report::build(*k, line, items, now).count(),
                                                        "url": format!("/report/{}?line={line}", k.name())})).collect();
        return json!({"status": 200, "body": {"line": line, "reports": found}});
    };
    match kinds.iter().find(|k| k.name() == kind) {
        None => json!({"status": 404}),
        Some(kind) => {
            let doc = report::build(*kind, line, items, now);
            let html = if doc.count() == 0 { report::empty_page(*kind, line) } else { doc.html(auto_print) };
            json!({"status": 200, "count": doc.count(), "text": html})
        }
    }
}
