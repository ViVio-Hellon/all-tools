//! プレビュー: 順番待ち・控え・答えの形。元: `preview_service.py`。
//!
//! 同じ画面から次のプレビューが来たら、前の要求は順番待ちをやめる(もう誰も見ない絵を作らせない)。
//! 待てるのは [`MAX_WAITING`] 件まで

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{json, Map, Value as J};

use super::cache::{make_key, Cache, PDF};
use super::conf::Office as Settings;
use super::office::{Image, Office};
use super::out::{Out, Refusal};
use super::scan::{seconds, Item};
use super::worker::Failure;
use super::words::{app_label, kind_of, Kind};
use crate::pynum::repr;
use crate::pyos::{error_text, strerror};

const NAME: &str = "app.preview";
/// Excel の順番を待てる要求の数(作っている1件は数えない)
const MAX_WAITING: usize = 4;
const MAX_SCREENS: usize = 64;

#[derive(Default)]
struct Line {
    seq: u64,
    /// 画面の番号 → その画面の最新の要求
    latest: HashMap<String, u64>,
    /// 順番待ちの要求と、その画面
    waiting: HashMap<u64, String>,
}

impl Line {
    fn gone(&self, ticket: u64, screen: &str) -> bool {
        self.latest.get(screen).is_some_and(|t| *t != ticket)
    }
}

pub struct Preview {
    pub conf: Settings,
    pub office: Arc<Office>,
    pub cache: Cache,
    pub out: Arc<Out>,
    line: Mutex<Line>,
}

/// 印刷・プレビューの記録に残す、対象の点検表
fn context(item: &Item) -> J {
    json!({"target": label(item), "file": item.path, "app": app_label([kind_of(&item.path)])})
}

pub fn label(item: &Item) -> String {
    format!("[{} - {}] {}", item.category, item.subcategory, item.name)
}

fn with(mut base: J, more: J) -> J {
    if let (Some(o), J::Object(m)) = (base.as_object_mut(), more) {
        o.extend(m);
    }
    base
}

/// Python の `exc.errno`(Windows の番号は C の番号に直る)
fn errno(e: &io::Error) -> String {
    match e.kind() {
        io::ErrorKind::NotFound => "2".into(),
        io::ErrorKind::PermissionDenied => "13".into(),
        _ => e.raw_os_error().map_or("None".into(), |n| n.to_string()),
    }
}

impl Preview {
    pub fn new(conf: Settings, office: Arc<Office>, cache: Cache, out: Arc<Out>) -> Self {
        Self { conf, office, cache, out, line: Mutex::default() }
    }

    fn line(&self) -> MutexGuard<'_, Line> {
        self.line.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ticket(&self, screen: &str) -> u64 {
        let mut line = self.line();
        line.seq += 1;
        let ticket = line.seq;
        if !screen.is_empty() {
            line.latest.insert(screen.into(), ticket);
            while line.latest.len() > MAX_SCREENS {
                // 閉じた画面の分を溜めない
                let old = line.latest.iter().min_by_key(|(_, t)| **t).map(|(s, _)| s.clone()).expect("空でない");
                line.latest.remove(&old);
            }
        }
        ticket
    }

    /// 控えの名前に入れる、絵の作り方
    pub fn variant(&self, kind: Kind, pdf: bool) -> String {
        let o = &self.conf;
        let mut out = format!("{}|{}|{}|{}|{}|{}", self.office.backend(), if o.printer_look { "printer" } else { "screen" },
                              repr(o.scale), o.max_pixels, o.max_rows, o.max_cols);
        if kind == Kind::Word {
            out += &if pdf && o.word_pdf { format!("|pdf{}", o.word_max_pages) } else { "|image".into() };
        }
        out
    }

    fn cached(&self, key: &str, item: &Item) -> Option<J> {
        let meta = self.cache.meta(key)?;
        self.out.event("preview", "ok", with(json!({"cached": true}), context(item)));
        Some(reply(key, &meta, true))
    }

    /// 順番を待って作る。待っている間にほかの要求が作っていれば、それを返す
    fn make(&self, ticket: u64, screen: &str, key: &str, item: &Item, force: bool, pdf: bool) -> Result<Result<Image, J>, Refused> {
        let gone = || self.line().gone(ticket, screen);
        {
            let mut line = self.line();
            // 取りやめた要求は数えない(すぐ抜けるので、最新の要求を断らない)
            if line.waiting.iter().filter(|(t, s)| !line.gone(**t, s)).count() >= MAX_WAITING {
                return Err(Refused::Full);
            }
            line.waiting.insert(ticket, screen.into());
        }
        let turn = self.office.acquire("preview", Duration::from_secs(self.conf.preview_timeout_sec), Some(&gone));
        self.line().waiting.remove(&ticket);
        let _turn = turn.map_err(Refused::Office)?;
        if gone() {
            return Err(Refused::Office(Failure::new("SUPERSEDED", "", None)));
        }
        if !force {
            if let Some(found) = self.cached(key, item) {
                return Ok(Err(found));
            }
        }
        self.out.info(NAME, format!("プレビュー生成開始: {}", item.path));
        self.office.preview(&item.path, pdf).map(Ok).map_err(Refused::Office)
    }

    pub fn get(&self, item: Option<&Item>, force: bool, screen: &str, as_image: bool) -> Result<J, Refusal> {
        let ticket = self.ticket(screen);
        let item = item.ok_or_else(|| Refusal::new(409, "ITEM_NOT_FOUND", "点検表が一覧に見つかりません。「再読込」してから選び直してください。"))?;
        let stat = std::fs::metadata(&item.path).and_then(|m| Ok((m.len(), m.modified()?))).map_err(|e| {
            Refusal::new(422, "FILE_NOT_FOUND", "対象の点検表ファイルが見つかりません。").detail(&item.file_name)
                .context(with(context(item), json!({"os_error": format!("{} ({})", strerror(&e), errno(&e))})))
        })?;
        let pdf = !as_image;
        let ns = stat.1.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let key = make_key(&item.path, ns, stat.0, &self.variant(kind_of(&item.path), pdf));
        if !force {
            if let Some(found) = self.cached(&key, item) {
                return Ok(found);
            }
        }
        let started = Instant::now();
        let elapsed = || started.elapsed().as_millis() as u64;
        let image = match self.make(ticket, screen, &key, item, force, pdf) {
            Ok(Ok(image)) => image,
            Ok(Err(found)) => return Ok(found),
            Err(Refused::Full) => {
                return Err(Refusal::new(409, "PREVIEW_QUEUE_FULL", "プレビューの順番待ちが多いため受け付けられませんでした。少し待ってから「もう一度」を押してください。"));
            }
            // 画面はもう次の点検表を見ている。失敗ではない
            Err(Refused::Office(f)) if f.code == "SUPERSEDED" => return Err(Refusal::new(409, &f.code, f.message)),
            Err(Refused::Office(f)) => {
                self.out.warn(NAME, format!("プレビュー失敗: {} [{}] {} {}", item.path, f.code, f.message, f.detail));
                let more = json!({"force": force, "elapsed_ms": elapsed(), "excel_busy_with": self.office.activity().unwrap_or("")});
                return Err(Refusal::new(if f.code == "EXCEL_BUSY" { 409 } else { 422 }, &f.code, f.message).detail(f.detail)
                    .context(with(context(item), more)));
            }
        };
        let elapsed = elapsed();
        let J::Object(meta) = json!({
            "item_id": item.id, "name": item.name, "sheet": image.sheet, "range": image.range, "range_source": image.range_source,
            "method": image.method, "width": image.width, "height": image.height, "elapsed_ms": elapsed,
            "source_mtime": seconds(stat.1), "pages": image.pages, "pdf_pages": image.pdf_pages,
        }) else { unreachable!() };
        let meta = self.cache.put(&key, &image.data, image.mime, meta).map_err(|e| {
            let dir = self.cache.dir.display().to_string();
            let why = error_text(&e, &self.cache.dir);
            self.out.warn(NAME, format!("プレビュー画像を保存できません: {dir} {why}"));
            Refusal::new(500, "CACHE_WRITE_FAILED", "プレビュー画像を保存できませんでした。PCの空き容量を確認してください。").detail(why)
                .context(with(context(item), json!({"cache_dir": dir})))
        })?;
        self.out.info(NAME, format!("プレビュー生成完了: {} sheet={} range={} method={} {elapsed}ms {} バイト",
                                    item.file_name, image.sheet, image.range, image.method, image.data.len()));
        self.out.event("preview", "ok", with(json!({
            "cached": false, "elapsed_ms": elapsed, "sheet": image.sheet, "range": image.range, "range_source": image.range_source,
            "method": image.method, "notice": image.notice}), context(item)));
        let mut out = reply(&key, &meta, false);
        if !image.notice.is_empty() {
            out["notice"] = image.notice.into();
        }
        Ok(out)
    }

    pub fn image(&self, key: &str) -> Result<(Vec<u8>, String), Refusal> {
        let (data, meta) = self.cache.read(key)
            .ok_or_else(|| Refusal::new(404, "PREVIEW_NOT_FOUND", "プレビュー画像が見つかりません。もう一度表示してください。"))?;
        Ok((data, meta.get("mime").and_then(J::as_str).unwrap_or("application/octet-stream").into()))
    }

    /// Word の点検表の PDF と、その名前(画面の PDF 表示の題に出る)
    pub fn pdf(&self, key: &str) -> Result<(Vec<u8>, String), Refusal> {
        let (data, meta) = self.cache.read(key).filter(|(_, m)| m.get("mime").and_then(J::as_str) == Some(PDF))
            .ok_or_else(|| Refusal::new(404, "PREVIEW_NOT_FOUND", "プレビューの PDF が見つかりません。もう一度表示してください。"))?;
        Ok((data, meta.get("name").and_then(J::as_str).filter(|n| !n.is_empty()).unwrap_or("preview").into()))
    }
}

enum Refused {
    Full,
    Office(Failure),
}

fn reply(key: &str, meta: &Map<String, J>, cached: bool) -> J {
    let pdf = meta.get("mime").and_then(J::as_str) == Some(PDF);
    let at = |k: &str, default: J| meta.get(k).cloned().unwrap_or(default);
    json!({
        "ok": true, "key": key, "format": if pdf { "pdf" } else { "image" },
        "pdf_url": if pdf { format!("/api/preview/pdf/{key}") } else { String::new() },
        "pages": at("pages", 0.into()),
        "image_url": if pdf { String::new() } else { format!("/api/preview/image/{key}") },
        "cached": cached, "sheet": at("sheet", "".into()), "range": at("range", "".into()), "method": at("method", "".into()),
        "width": at("width", 0.into()), "height": at("height", 0.into()), "generated_at": at("created", J::Null),
        "elapsed_ms": at("elapsed_ms", 0.into()),
    })
}
