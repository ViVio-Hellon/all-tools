//! 直の紙(印刷)・下見・控えにある直の一覧
//!
//! 元: `app/routes/printing.py` `services/paper_files.py` `reporting/print_format.py` `services/local_backup.py` の `list_shifts`。
//! 直のページは、手元 → 控え → 共有の日報データ の順に探す。書くのは、出力先に残す紙(HTML)だけ

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use nippou_core::date::Date;
use serde_json::{json, Value as J};

use super::shared_reports::{Shared, Status};
use super::store::{Done, Kept, Saved, Sheet, Store, Which};
use super::summary::{first_file, rollup, rows, Reading, Stop};
use super::entry_doors::button;
use super::text;
use crate::line_names;
use crate::log;
use crate::numeric::{format_fixed, is_numeric_str, to_float_str};
use crate::pynum::{is_space, strip, Num, NumError};
use crate::pyos;
use crate::pystr::html_escape as esc;

const NAME: &str = "nippou.app.routes.printing";
const STYLE: &str = include_str!("paper.css");
const ROWS: i64 = 12;
const TEST_NOT_SAVED: &str = "テストの直なので、印刷用HTMLは出力先へ残していません";

/// 列: 明細の欄・見出し・上の段の見出し
type Column = (&'static str, &'static str, &'static str);
const COLUMNS: [Column; 26] = [
    ("lot", "ロット№", ""), ("zai", "材・調質", ""), ("siz", "厚×幅×丈", "製品寸法"), ("ken", "検入枚数", ""), ("kz", "開始 時", "梱包作業時間"), ("kh", "開始 分", "梱包作業時間"), ("sz", "終了 時", "梱包作業時間"), ("sh", "終了 分", "梱包作業時間"),
    ("hit", "作業人数", ""), ("ai", "合紙", ""), ("mai", "個装単位 枚数", "梱包数量"), ("tut", "梱包単位 包数", "梱包数量"), ("vc", "両面・片面", "ＶＣ種別"), ("et", "反転・EX etc", "etc"), ("s", "記号", "作業停止①"), ("th", "時間(分)", "作業停止①"),
    ("ss", "記号", "作業停止②"), ("ths", "時間(分)", "作業停止②"), ("sth", "記号", "作業停止③"), ("tht", "時間(分)", "作業停止③"), ("s4", "記号", "作業停止④"), ("th4", "時間(分)", "作業停止④"), ("s5", "記号", "作業停止⑤"), ("th5", "時間(分)", "作業停止⑤"),
    ("con", "枚数", "実績合計"), ("wei", "重量", "実績合計"),
];
/// 紙の用紙に無い欄。使っているページだけに出す
const ADDED: [&str; 4] = ["s4", "th4", "s5", "th5"];

fn broken(e: NumError) -> String {
    format!("{e:?}")
}

// ------------------------------------------------------------------ 紙を作る
/// 紙に載せるもの(ページのほか)
struct Extra {
    /// その直の集計
    summary: Option<Kept>,
    /// ページ → 後日作成・テストなどの印
    stamps: BTreeMap<i64, String>,
    at: String,
}

fn head(s: &Sheet) -> String {
    let rows: String = [("作業日・直", format!("{}{}", s.report_date, s.shift)), ("梱包ライン", line_names::label(&s.line, "")), ("作業者名", s.worker.clone())].iter()
        .map(|(label, value)| format!("<tr><th>{label}</th><td>{}</td></tr>", esc(value))).collect();
    format!("<div class=\"head\">\n<table class=\"head__keys\">{rows}</table>\n<div class=\"head__title\"><h1>梱　包　実　績　日　報　表</h1></div>\n<div class=\"head__right\">\n<div class=\"head__box\"><b>ページ</b>{}</div>\n\
             <div class=\"head__box\"><b>昼稼働</b>{}</div>\n<div class=\"head__box head__box--reason\"><b>その他</b>{}</div>\n</div>\n</div>", s.page, esc(if s.day_shift.is_empty() { "無" } else { &s.day_shift }), esc(&s.reason))
}

/// Kg をトンに。数でなければ空
fn tons(kg: &str) -> Num<String> {
    let kg = strip(kg);
    if !is_numeric_str(kg) {
        return Ok(String::new());
    }
    let v = to_float_str(kg)? / 1000.0;
    if v == 0.0 { Ok(String::new()) } else { format_fixed(v, 2) }
}

/// 表の下の合計。打っていない所は、直の集計から入れる
fn totals(s: &Sheet, summary: Option<&Kept>) -> Num<String> {
    let (mut lots, mut coefficient, mut count, mut weight) = (s.lot_count.clone(), s.coefficient_lot_count.clone(), s.count.clone(), s.weight_kg.clone());
    if let Some(Kept { sum, .. }) = summary {
        if strip(&lots).is_empty() {
            lots = sum.lot_count.to_string();
        }
        if strip(&coefficient).is_empty() {
            coefficient = format_fixed(sum.coefficient_lot_count, 2)?;
        }
        if sum.quantity != 0.0 {
            count = format_fixed(sum.quantity, 0)?;
        }
        if sum.weight_kg != 0.0 {
            weight = format_fixed(sum.weight_kg, 1)?;
        }
    }
    let ton = tons(&weight)?;
    let ton = if ton.is_empty() { ton } else { format!("<span class=\"ton\">{} T</span>", esc(&ton)) };
    Ok(format!("<div class=\"totals\">\n<table>\n<thead>\n<tr><th>負荷計算後</th><th colspan=\"3\">直実績合計</th></tr>\n<tr><th>係数Lot数</th><th>ﾛｯﾄ数</th><th>枚数</th><th>重量</th></tr>\n</thead>\n<tbody>\n<tr>\n\
                <td>{}</td>\n<td>{}</td>\n<td>{}</td>\n<td><span class=\"kg\">{} Kg</span>{ton}</td>\n</tr>\n</tbody>\n</table>\n</div>", esc(&coefficient), esc(&lots), esc(&count), esc(&weight)))
}

/// 紙には無い、その直の集計の段
fn summary_block(one: &Kept) -> Num<String> {
    let s = &one.sum;
    let mut pairs = vec![
        ("枚数", format_fixed(s.quantity, 0)?), ("重量(Kg)", format_fixed(s.weight_kg, 1)?), ("Lot数", s.lot_count.to_string()), ("係数Lot数", format_fixed(s.coefficient_lot_count, 2)?), ("作業(分)", format_fixed(s.work_minutes, 0)?),
        ("管理ロス(分)", format_fixed(s.management_loss, 0)?), ("突発(分)", format_fixed(s.sudden_stop, 0)?), ("ﾊﾝﾄﾞﾘﾝｸﾞ(分)", format_fixed(s.handling_stop, 0)?),
    ];
    if s.other_stop != 0.0 {
        pairs.push(("その他(分)", format_fixed(s.other_stop, 0)?));
    }
    pairs.extend([("稼働(分)", format_fixed(one.operating, 0)?), ("稼働率(%)", format_fixed(one.rate, 1)?), ("生産性(t/h)", format_fixed(one.productivity, 2)?)]);
    let body: String = pairs.iter().map(|(label, value)| format!("<div><b>{label}:</b> {}</div>", esc(value))).collect();
    let all = rows(std::slice::from_ref(one));
    let stops = rollup(&all).iter().map(|i| Ok(format!("{} {}分×{}", esc(&i.text()), esc(&format_fixed(i.minutes, 0)?), i.times))).collect::<Num<Vec<String>>>()?;
    let stops = if stops.is_empty() { String::new() } else { format!("<div class=\"stops\"><b>停止:</b> {}</div>", stops.join(" / ")) };
    let pages = if s.pages > 1 { format!("({}ページぶん)", s.pages) } else { String::new() };
    Ok(format!("<div class=\"agg\"><h2>{} の集計(紙には無い、このツールの追加){pages}</h2><dl>{body}</dl>{stops}</div>", esc(&s.shift)))
}

fn title(s: &Sheet) -> String {
    format!("日報 {} {} {} 第{}ページ", s.report_date, line_names::label(&s.line, ""), s.shift, s.page)
}

/// 紙1枚
fn sheet(s: &Sheet, x: &Extra) -> Num<String> {
    let used = s.details.iter().any(|d| ADDED.iter().any(|name| !strip(d.get(name)).is_empty()));
    let columns: Vec<&Column> = COLUMNS.iter().filter(|c| used || !ADDED.contains(&c.0)).collect();
    let mut top = String::new();
    let mut at = 0;
    while let Some((_, label, group)) = columns.get(at) {
        let span = if group.is_empty() { 1 } else { columns[at..].iter().take_while(|c| c.2 == *group).count() };
        top += &if group.is_empty() { format!("<th rowspan=\"2\">{label}</th>") } else { format!("<th colspan=\"{span}\">{group}</th>") };
        at += span;
    }
    let bottom: String = columns.iter().filter(|c| !c.2.is_empty()).map(|c| format!("<th>{}</th>", c.1)).collect();
    // 同じ行番号があれば、あとのもの
    let found: BTreeMap<i64, _> = s.details.iter().map(|d| (d.row_no, d)).collect();
    let outside = found.keys().copied().filter(|n| !(1..=ROWS).contains(n));
    let body: String = (1..=ROWS).chain(outside).map(|n| {
        let cells: String = columns.iter().map(|c| format!("<td>{}</td>", esc(found.get(&n).map_or("", |d| d.get(c.0))))).collect();
        format!("<tr><td>{n}</td>{cells}</tr>")
    }).collect();
    let stamp = x.stamps.get(&s.page).filter(|t| !t.is_empty()).map_or_else(String::new, |t| format!("<div class=\"backfill-stamp\">{}</div>", esc(t)));
    Ok(format!("<section class=\"sheet\">\n{}\n{stamp}\n<div class=\"note\">※作業停止時間は5分以上で時間を記入</div>\n<table>\n<thead>\n<tr><th rowspan=\"2\">行</th>{top}</tr>\n<tr>{bottom}</tr>\n</thead>\n<tbody>\n{body}\n</tbody>\n</table>\n\
                {}\n{}\n<div class=\"generated-at\">生成日時: {} / {}</div>\n</section>\n",
               head(s), totals(s, x.summary.as_ref())?, x.summary.as_ref().map_or(Ok(String::new()), summary_block)?, esc(&x.at), esc(&title(s))))
}

/// 紙の外側。上に「印刷する」の帯(紙には出ない)
fn document(title: &str, body: &str, pages: usize, note: &str) -> String {
    let many = if pages > 1 { format!("全{pages}ページ ─ A4 横で{pages}枚に分かれて刷れます。") } else { "A4 横1枚で刷れます。".into() };
    let note = if note.is_empty() { String::new() } else { format!("<div class=\"toolbar\"><span class=\"hint\">{}</span></div>\n", esc(note)) };
    format!("<!doctype html>\n<html lang=\"ja\">\n<head>\n<meta charset=\"utf-8\">\n<title>{}</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<div class=\"toolbar\">\n  <button type=\"button\" onclick=\"window.print()\">印刷する</button>\n  \
             <span class=\"hint\">{many}刷り終わったら、この窓は閉じてかまいません</span>\n</div>\n{note}{body}</body>\n</html>\n", esc(title))
}

fn one_page(s: &Sheet, x: &Extra, note: &str) -> Num<String> {
    Ok(document(&title(s), &sheet(s, x)?, 1, note))
}

fn whole_shift(pages: &[Sheet], x: &Extra, note: &str) -> Num<String> {
    let body = pages.iter().map(|s| sheet(s, x)).collect::<Num<String>>()?;
    let s = &pages[0];
    Ok(document(&format!("日報 {} {} {} 全{}ページ", s.report_date, line_names::label(&s.line, ""), s.shift, pages.len()), &body, pages.len(), note))
}

// ------------------------------------------------------------------ 出力先へ残す
/// フォルダとファイルの名前に使えない字を除く
fn safe(text: &str, default: &str) -> String {
    let kept: String = text.chars().filter(|c| !r#"\/:*?"<>|"#.contains(*c)).collect();
    match strip(&kept) { "" => default.into(), kept => kept.into() }
}

fn saved_path(base: &Path, s: &Sheet) -> PathBuf {
    let line = safe(&s.line, "Unknown");
    let mut folder = if s.line.is_empty() { base.to_path_buf() } else { base.join(&line).join("印刷") };
    if let Some(d) = Date::parse(&s.report_date) {
        folder = folder.join(format!("{:04}.{:02}", d.year, d.month)).join(format!("{:02}", d.day));
    }
    folder.join(format!("印刷_{}_{line}_{}_{}.html", safe(&s.report_date, ""), s.shift, s.page))
}

fn save(base: &Path, pages: &[Sheet], x: &Extra, test: bool) -> Num<J> {
    let (mut files, mut errors, mut dir) = (Vec::new(), Vec::new(), String::new());
    if test {
        return Ok(json!({"files": files, "errors": errors, "dir": dir, "skipped": TEST_NOT_SAVED}));
    }
    for s in pages {
        let path = saved_path(base, s);
        let text = one_page(s, x, "")?;
        let folder = path.parent().unwrap_or(base);
        let wrote = pyos::make_dirs(folder).and_then(|()| std::fs::write(&path, pyos::os_text(&text)).map_err(|e| pyos::open_text(&e, &path)));
        match wrote {
            Ok(()) => {
                dir = folder.display().to_string();
                files.push(path.display().to_string());
            }
            Err(why) => {
                log::error("nippou.services.paper_files", &format!("印刷用HTMLを残せませんでした {}/{}/{}/{}\n{why}", s.report_date, s.line, s.shift, s.page));
                errors.push(format!("{}ページ: {why}", s.page));
            }
        }
    }
    Ok(json!({"files": files, "errors": errors, "dir": dir}))
}

/// 残したことの一言(紙の窓の帯に出す)
fn saved_note(got: &J) -> String {
    let all = |name: &str| got[name].as_array().into_iter().flatten().filter_map(J::as_str).collect::<Vec<_>>();
    let (files, errors) = (all("files"), all("errors"));
    if files.is_empty() {
        return match (got["skipped"].as_str(), errors.first()) {
            (Some(why), _) => why.into(),
            (None, Some(why)) => format!("印刷用HTMLを出力先へ残せませんでした: {why}"),
            (None, None) => String::new(),
        };
    }
    let lost = if errors.is_empty() { String::new() } else { format!("(残せなかったページ: {})", errors.join("・")) };
    format!("印刷用HTMLを {}ページぶん残しました: {}{lost}", files.len(), text(got, "dir"))
}

// ------------------------------------------------------------------ 直のページを探す
struct Found {
    pages: Vec<Sheet>,
    /// `local` `backup` `shared`
    from: &'static str,
    /// 共有を読めなかったわけ
    why: String,
}

/// 渡された直
struct Asked<'a> {
    given: &'a J,
    date: &'a str,
    line: &'a str,
    shift: &'a str,
}

impl<'a> Asked<'a> {
    fn of(given: &'a J) -> Self {
        Self { given, date: text(given, "report_date"), line: text(given, "line"), shift: text(given, "shift") }
    }

    fn find(&self, local: &Store) -> Done<Found> {
        let pages = local.sheets(self.date, self.line, self.shift)?;
        if !pages.is_empty() {
            return Ok(Found { pages, from: "local", why: String::new() });
        }
        // 控えの場所は、読んでよい PC のときだけ渡される
        let backup = first_file(&self.given["backup"]);
        if backup.is_file() {
            match Store::look(backup).and_then(|s| s.sheets(self.date, self.line, self.shift)) {
                Ok(pages) if !pages.is_empty() => return Ok(Found { pages, from: "backup", why: String::new() }),
                Ok(_) => {}
                Err(why) => log::error(NAME, &format!("控えを読めませんでした {}/{}/{}\n{why}", self.date, self.line, self.shift)),
            }
        }
        let shared = Shared::of(&self.given["shared"]);
        let (status, pages) = shared.shift_sheets(self.date, self.line, self.shift);
        Ok(Found { pages, from: "shared", why: if status == Status::Ok { String::new() } else { shared.reason(status) } })
    }

    /// その直の集計(足りなければ、日報が先に作ってある)
    fn summary(&self) -> Done<Option<Kept>> {
        let Some(day) = Date::parse(self.date) else { return Ok(None) };
        match Reading::open(self.given, self.line)?.shifts(day, day) {
            Ok(all) => Ok(all.into_iter().find(|k| k.sum.shift == self.shift)),
            Err(Stop::Failed(why)) => Err(why),
            Err(Stop::Lacking | Stop::Missing) => Ok(None),
        }
    }

    fn extra(&self) -> Done<Extra> {
        let stamps = self.given["stamps"].as_object().into_iter().flatten().filter_map(|(page, t)| Some((page.parse().ok()?, t.as_str()?.to_string()))).collect();
        Ok(Extra { summary: self.summary()?, stamps, at: text(self.given, "at").into() })
    }
}

/// 紙(印刷用HTML)。`page` が無ければ、その直ぜんぶ。`save` が置き場所なら、そこにも残す
fn report(a: &Asked<'_>, local: &Store) -> Done<J> {
    let found = a.find(local)?;
    let page = a.given["page"].as_i64();
    let pages: Vec<Sheet> = found.pages.into_iter().filter(|s| page.is_none_or(|n| s.page == n)).collect();
    if pages.is_empty() {
        return Ok(json!({"missing": found.why}));
    }
    // 押した記録は、残すより先に
    if a.given["press"] == true {
        let what = page.map_or_else(|| format!("全{}ページ", pages.len()), |n| n.to_string());
        button("print_report", a.line, &format!("{}/{}/{what}", a.date, a.shift));
    }
    let x = a.extra()?;
    let note = match text(a.given, "save") {
        "" => String::new(),
        base => saved_note(&save(base.as_ref(), &pages, &x, a.given["test"] == true).map_err(broken)?),
    };
    let html = if page.is_some() { one_page(&pages[0], &x, &note) } else { whole_shift(&pages, &x, &note) };
    Ok(json!({"html": html.map_err(broken)?, "pages": pages.len()}))
}

/// 手元の直の紙を残すだけ(共有へ送ったあと・DB から戻したあと)
fn keep(a: &Asked<'_>, local: &Store) -> Done<J> {
    let pages = local.sheets(a.date, a.line, a.shift)?;
    if pages.is_empty() {
        return Ok(json!({"files": [], "errors": [], "dir": ""}));
    }
    save(text(a.given, "save").as_ref(), &pages, &a.extra()?, a.given["test"] == true).map_err(broken)
}

/// 刷る前の下見
fn preview(a: &Asked<'_>, local: &Store) -> Done<J> {
    let (found, page) = (a.find(local)?, a.given["page"].as_i64().unwrap_or(1));
    let numbers: Vec<i64> = found.pages.iter().map(|s| s.page).collect();
    let Some(s) = found.pages.iter().find(|s| s.page == page) else {
        let have: Vec<String> = numbers.iter().map(|n| format!("{n}ページ")).collect();
        let message = if have.is_empty() { json!({"missing": found.why}) } else { json!(format!("ページ{page} は保存されていません(この直にあるのは {})", have.join("・"))) };
        return Ok(json!({"found": false, "pages": numbers, "message": message}));
    };
    let mut details: Vec<_> = s.details.iter().filter(|d| !d.get("lot").is_empty()).collect();
    details.sort_by_key(|d| d.row_no);
    let rows: Vec<J> = details.iter().map(|d| json!({"row_no": d.row_no, "lot": d.get("lot"), "zai": d.get("zai"), "siz": d.get("siz"), "mai": d.get("mai"), "wei": d.get("wei")})).collect();
    Ok(json!({"found": true, "from_backup": found.from == "backup", "from_shared": found.from == "shared", "pages": numbers, "worker": if s.worker.is_empty() { "(未入力)" } else { &s.worker },
              "count": s.count, "weight_kg": s.weight_kg, "rows": rows, "message": ""}))
}

/// 直ごとにまとめる。来た順
fn by_shift(pages: Vec<Saved>) -> Vec<Vec<Saved>> {
    let (mut at, mut all): (HashMap<String, usize>, Vec<Vec<Saved>>) = Default::default();
    for p in pages {
        let i = *at.entry(format!("{}\t{}", p.report_date, p.shift)).or_insert_with(|| {
            all.push(Vec::new());
            all.len() - 1
        });
        all[i].push(p);
    }
    all
}

/// ページの番号(小さい順)・いちばん新しい保存・全部のページが共有へ済んだか
fn gathered(pages: &[Saved]) -> (BTreeSet<i64>, &str, bool) {
    (pages.iter().map(|p| p.page).collect(), pages.iter().map(|p| p.saved_at.as_str()).max().unwrap_or(""), pages.iter().all(|p| !p.dirty))
}

/// 保存した時刻を「月-日 時:分」に
fn short(c: &[char]) -> String {
    format!("{} {}", c[5..10].iter().collect::<String>(), c[11..16].iter().collect::<String>())
}

/// 控えにある直(新しい順)。控えが無い・開けないときの文は、日報が出す
fn shelf(a: &Asked<'_>, local: &Store) -> Done<J> {
    let path = first_file(&a.given["backup"]);
    if !path.is_file() {
        return Ok(J::Null);
    }
    let mut out: Vec<(String, String, J)> = Vec::new();
    for pages in by_shift(Store::look(path)?.saved_pages(a.line, Which::All)?) {
        let (date, shift) = (&pages[0].report_date, &pages[0].shift);
        let (numbers, saved, synced) = gathered(&pages);
        let mut workers: Vec<&str> = Vec::new();
        for name in pages.iter().flat_map(|p| p.worker.split(is_space)).filter(|n| !n.is_empty()) {
            if !workers.contains(&name) {
                workers.push(name);
            }
        }
        let day = Date::parse(date).map_or_else(String::new, |d| d.iso());
        let c: Vec<char> = saved.chars().collect();
        let view = json!({"report_date": date, "line": a.line, "shift": shift, "pages": numbers, "saved_at_raw": saved, "synced": synced, "workers": workers, "test": pages.iter().any(|p| p.test),
                          "saved_at": if c.len() >= 16 { short(&c) } else { saved.into() }, "day": day});
        out.push((day, saved.into(), view));
    }
    out.sort_by(|a, b| (&b.0, &b.1).cmp(&(&a.0, &a.1)));
    out.truncate(a.given["most"].as_u64().unwrap_or(60) as usize);
    out.into_iter().map(|(.., mut one)| {
        one["in_local"] = json!(local.has_shift(text(&one, "report_date"), a.line, text(&one, "shift"))?);
        Ok(one)
    }).collect()
}

/// 手元に保存した直。**まだ送っていない直は全部**、そのあとに、済んだ直を新しい順に `most` まで
fn recent(a: &Asked<'_>, local: &Store) -> Done<J> {
    let most = a.given["most"].as_u64().unwrap_or(20) as usize;
    let mut pages = local.saved_pages(a.line, Which::Unsent)?;
    pages.sort_by(|a, b| b.saved_at.cmp(&a.saved_at));
    pages.extend(local.saved_pages(a.line, Which::Newest)?);
    let (mut seen, mut sent): (HashSet<(String, String)>, usize) = Default::default();
    pages.retain(|p| {
        let key = (p.report_date.clone(), p.shift.clone());
        if !seen.contains(&key) {
            if !p.dirty && sent >= most {
                return false;
            }
            sent += usize::from(!p.dirty);
            seen.insert(key);
        }
        true
    });
    let mut out: Vec<(bool, String, J)> = by_shift(pages).iter().map(|pages| {
        let (numbers, saved, synced) = gathered(pages);
        let c: Vec<char> = saved.chars().collect();
        let when = if c.len() >= 16 && c[4] == '-' && matches!(c[10], 'T' | ' ') { short(&c) } else { saved.into() };
        (synced, saved.into(), json!({"report_date": pages[0].report_date, "line": a.line, "shift": pages[0].shift, "pages": numbers, "saved_at": when, "saved_at_raw": saved, "synced": synced}))
    }).collect();
    out.sort_by(|a, b| (a.0, &b.1).cmp(&(b.0, &a.1)));
    Ok(out.into_iter().map(|o| o.2).collect())
}

pub fn answer(given: &J) -> Done<J> {
    let (asked, local) = (Asked::of(given), Store::open(first_file(&given["places"]))?);
    let view = match text(given, "act") {
        "report" => report(&asked, &local)?,
        "keep" => keep(&asked, &local)?,
        "preview" => preview(&asked, &local)?,
        "recent" => recent(&asked, &local)?,
        "shelf" => shelf(&asked, &local)?,
        other => return Err(format!("知らない仕事です: {other}")),
    };
    Ok(json!({"view": view}))
}
