//! Excel・Word の窓口: 順番待ち・プレビュー・印刷。元: `excel_service.py` の `ExcelService` と各 backend。
//!
//! 同時に動かすのは1つだけ。模擬(`dummy`)は、Excel なしで画面や流れを確かめる用途

use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Map, Value as J};

use super::cache::PDF;
use super::conf::Office as Settings;
use super::picture::{emf_to_png, read_clipboard, sequence_number, Picture, Trouble};
use super::worker::{Failure, Machine, Outcome, Session};
use super::words::{app_label, file_of, kind_of, message_for, owner_of, Kind, WORD_GONE_PRINTING};
use crate::pypath::splitext;

const NAME: &str = "app.excel";

#[derive(Debug, Default, Clone)]
pub struct Image {
    pub data: Vec<u8>,
    pub mime: &'static str,
    pub sheet: String,
    pub range: String,
    pub range_source: String,
    pub method: String,
    pub width: u32,
    pub height: u32,
    /// 知らせ(開いたままだったのを閉じた・ほかの人が開いている)
    pub notice: String,
    /// PDF のとき: 文書のページ数と、PDF に入れたページ数
    pub pages: i64,
    pub pdf_pages: i64,
}

/// 印刷1件の結果
#[derive(Debug, Default, Clone)]
pub struct Printed {
    pub ok: bool,
    pub code: String,
    pub message: String,
    pub detail: String,
    pub sheet: String,
    pub notice: String,
    processed: bool,
}

/// 印刷の進み(1始まりの番号)
pub enum Step {
    Begin(usize),
    End(usize, bool),
}

enum Engine {
    Dummy,
    Vbs(Arc<Machine>),
}

pub struct Office {
    engine: Engine,
    /// いま Excel を使っている処理(`print` / `preview` / `prepare`)
    busy: Mutex<Option<&'static str>>,
    freed: Condvar,
    /// 使い始めた・終わったことを知らせる
    changed: Box<dyn Fn() + Send + Sync>,
}

/// Excel の順番。落とすと次へ譲る
pub struct Turn<'a>(&'a Office);

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.busy.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.0.freed.notify_all();
        (self.0.changed)();
    }
}

fn number(text: &str) -> i64 {
    text.trim().parse().unwrap_or(0)
}

/// 画面の「範囲」に出す言い方
pub fn pdf_range(pages: i64, pdf_pages: i64) -> String {
    match (pages, pdf_pages) {
        (p, n) if p != 0 && n != 0 && n < p => format!("1～{n} ページ(全 {p} ページ)"),
        (0, _) => "全ページ".into(),
        (p, _) => format!("全 {p} ページ"),
    }
}

/// 頭が `%PDF-`、終わり近くに `%%EOF`。書きかけ・別のものを画面に出さない
fn looks_like_pdf(data: &[u8]) -> bool {
    data.starts_with(b"%PDF-") && data[data.len().saturating_sub(1024)..].windows(5).any(|w| w == b"%%EOF")
}

/// Python の `base64.b64decode`(字でないものは読み飛ばす)
fn unbase64(text: &str) -> Result<Vec<u8>, String> {
    STANDARD.decode(text).map_err(|e| e.to_string())
}

impl Office {
    /// `machine` が無ければ模擬
    pub fn new(machine: Option<Arc<Machine>>, changed: impl Fn() + Send + Sync + 'static) -> Self {
        Self { engine: machine.map_or(Engine::Dummy, Engine::Vbs), busy: Mutex::new(None), freed: Condvar::new(), changed: Box::new(changed) }
    }

    pub fn backend(&self) -> &'static str {
        if matches!(self.engine, Engine::Dummy) { "dummy" } else { "vbscript" }
    }

    pub fn activity(&self) -> Option<&'static str> {
        *self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Excel の順番を取る。`give_up` が真になったら待つのをやめる(もう要らなくなった要求)
    pub fn acquire(&self, activity: &'static str, limit: Duration, give_up: Option<&dyn Fn() -> bool>) -> Result<Turn<'_>, Failure> {
        let end = Instant::now() + limit;
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if give_up.is_some_and(|f| f()) {
                return Err(Failure::new("SUPERSEDED", "", None));
            }
            let Some(now) = *busy else { break };
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                let doing = match now {
                    "print" => "印刷",
                    "preview" => "プレビュー",
                    _ => "他の処理",
                };
                return Err(Failure { code: "EXCEL_BUSY".into(), message: format!("{doing}の処理中です。完了後に再度お試しください。"), detail: String::new() });
            }
            let slice = if give_up.is_some() { left.min(Duration::from_millis(200)) } else { left };
            busy = self.freed.wait_timeout(busy, slice).unwrap_or_else(|e| e.into_inner()).0;
        }
        *busy = Some(activity);
        drop(busy);
        (self.changed)();
        Ok(Turn(self))
    }

    pub fn preview(&self, path: &str, pdf: bool) -> Result<Image, Failure> {
        if !Path::new(path).is_file() {
            return Err(Failure::new("FILE_NOT_FOUND", path, None));
        }
        match &self.engine {
            Engine::Dummy => dummy_preview(path, pdf),
            Engine::Vbs(m) => preview(m, path, pdf),
        }
    }

    pub fn print(&self, files: &[String], copies: u32, on: &mut dyn FnMut(Step), go_on: &dyn Fn() -> bool) -> Result<Vec<Printed>, Failure> {
        match &self.engine {
            Engine::Dummy => Ok(dummy_print(files, on, go_on)),
            Engine::Vbs(m) => print(m, files, copies, on, go_on),
        }
    }

    /// 裏で Excel を起動しておく。**ほかの処理中なら何もしない**(待たせない)
    pub fn warm_up(self: &Arc<Self>) -> bool {
        if matches!(self.engine, Engine::Dummy) || self.activity().is_some() {
            return false;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let (Engine::Vbs(m), Ok(_turn)) = (&me.engine, me.acquire("prepare", Duration::ZERO, None)) else { return };
            let _ = m.warm_up();
        });
        true
    }

    /// 終わるとき: 使い回している Excel を閉じ、残ったものを片付ける
    pub fn shutdown(&self, reason: &str, limit: Duration) {
        if let Engine::Vbs(m) = &self.engine {
            m.shutdown(reason, limit);
        }
    }
}

/// 開いたままだったのを閉じた / ほかの人が開いている、の知らせ(記録にも残す)
fn notice(m: &Machine, done: &Outcome, index: usize, path: &str, owner: &str, verb: &str) -> String {
    let name = splitext(file_of(path)).0;
    let closed = done.item(index, "closed_open");
    if !closed.is_empty() {
        m.out.info(NAME, format!("この PC の {closed} で開いたままだった点検表を、保存せずに閉じました: {path}"));
        m.out.event(if closed == "Word" { "word.close_open" } else { "excel.close_open" }, "info", json!({"file": path, "app": closed}));
        return format!("開いたままだった「{name}」を閉じてから{verb}しました(この PC の {closed}。保存はしていません)");
    }
    if owner.is_empty() {
        return String::new();
    }
    m.out.info(NAME, format!("ほかの人が開いている点検表(読み取り専用で開きました): {path} 開いている人={owner}"));
    m.out.event("file.in_use", "info", json!({"file": path, "owner": owner, "app": app_label([kind_of(path)])}));
    format!("{owner}さんが「{name}」を開いたままです(印刷はできます)")
}

/// 送られてきたもの(書きかけを含む)
#[derive(Default)]
struct Received {
    picture: Option<Picture>,
    word_page: bool,
    pdf: Option<Vec<u8>>,
    pdf_parts: String,
    emf_parts: String,
    png_parts: String,
    exported: bool,
    copies: u32,
    trouble: String,
    /// ほかのアプリがクリップボードを使っていて、2回写し直しても駄目だった
    taken: bool,
}

fn preview(m: &Arc<Machine>, path: &str, pdf: bool) -> Result<Image, Failure> {
    let o: &Settings = &m.office;
    let kind = kind_of(path);
    let word = kind == Kind::Word;
    let owner = owner_of(path);
    let mut params = json!({
        "count": 1, "file.1": path, "kind.1": kind.key(), "appearance": if o.printer_look { 2 } else { 1 },
        "max_rows": o.max_rows, "max_cols": o.max_cols,
    });
    if word {
        params["word_pdf"] = u8::from(pdf && o.word_pdf).into();
        params["word_pdf_max_pages"] = o.word_max_pages.into();
    }
    let before = sequence_number();
    let mut got = Received::default();
    let mut on = |command: &str, args: &[&str], s: &Session| match command {
        // Word を起こし直して2回目。1回目の書きかけは捨てる
        "RETRY" => got = Received { picture: got.picture.take(), word_page: got.word_page, ..Received::default() },
        "PDFDATA" => got.pdf_parts.push_str(args.first().unwrap_or(&"")),
        "PDFDONE" => {
            let done = unbase64(&std::mem::take(&mut got.pdf_parts)).map_err(|e| format!("base64 を戻せない: {e}"))
                .and_then(|d| if looks_like_pdf(&d) { Ok(d) } else { Err(format!("PDF の形でない({} バイト)", d.len())) });
            match done {
                Ok(data) => {
                    got.pdf = Some(data);
                    s.send("OK");
                }
                Err(why) => {
                    m.out.warn(NAME, format!("Word の PDF を使えないため、1ページ目の絵にします: {why}"));
                    s.send("PAGE");
                }
            }
        }
        "EMFDATA" => got.emf_parts.push_str(args.first().unwrap_or(&"")),
        "EMFDONE" => {
            let done = unbase64(&std::mem::take(&mut got.emf_parts)).and_then(|d| emf_to_png(&d, o.scale, o.max_pixels).map_err(|t| t.text().into()));
            match done {
                Ok(p) => {
                    (got.picture, got.word_page) = (Some(p), true);
                    s.send("OK");
                }
                Err(why) => {
                    m.out.warn(NAME, format!("Word の1ページ目を描けないため、クリップボード経由にします: {why}"));
                    got.trouble = why;
                    s.send("COPY");
                }
            }
        }
        "COPIED" => {
            // 置いたのはこちらの Excel / Word か
            let mine = if word { &s.word } else { &s.excel };
            match read_clipboard(o.scale, o.max_pixels, before, mine.as_ref().map(|i| i.pid)) {
                Ok(p) => {
                    got.picture = Some(p);
                    s.send("OK");
                }
                Err(Trouble::Taken(why)) => {
                    // グラフ経由もクリップボードを使うので、そちらへは逃がさない
                    m.out.warn(NAME, format!("プレビュー: {why}"));
                    if got.copies < 2 {
                        got.copies += 1;
                        s.send("RECOPY");
                    } else {
                        (got.trouble, got.taken) = (why, true);
                        s.send("SKIP");
                    }
                }
                Err(Trouble::Failed(why)) => {
                    m.out.warn(NAME, format!("クリップボードから画像を取得できないため、Excel のグラフ機能で画像を書き出します: {why}"));
                    got.trouble = why;
                    s.send("EXPORT");
                }
            }
        }
        "PNGDATA" => got.png_parts.push_str(args.first().unwrap_or(&"")),
        "EXPORTED" => got.exported = true,
        "EXPORT_FAILED" => got.exported = false,
        _ => {}
    };
    let done = m.run("preview", params, &mut on, o.preview_timeout_sec)?;
    let base = Image {
        sheet: done.item(1, "sheet").into(),
        range: done.item(1, "range").into(),
        range_source: done.item(1, "range_source").into(),
        notice: notice(m, &done, 1, path, &owner, "プレビュー"),
        ..Image::default()
    };
    let fail = |code: &str, detail: String| Err(Failure::new(code, detail, Some(kind)));
    if let Some(data) = got.pdf {
        let (pages, pdf_pages) = (number(done.item(1, "pages")), number(done.item(1, "pdf_pages")));
        return Ok(Image { data, mime: PDF, method: "word-pdf".into(), pages, pdf_pages, range: pdf_range(pages, pdf_pages),
                          range_source: "word_pdf".into(), notice: base.notice, ..Image::default() });
    }
    if let Some(p) = got.picture {
        // 絵を取ったあとで Excel の終了が止まっても、絵は使える
        let method = if got.word_page { "word-page".into() } else { format!("clipboard-{}", p.format) };
        return Ok(Image { data: p.png, mime: "image/png", method, width: p.width, height: p.height, ..base });
    }
    if got.exported && !got.png_parts.is_empty() {
        return match unbase64(&got.png_parts) {
            Ok(data) => Ok(Image { data, mime: "image/png", method: "chart-export".into(), ..base }),
            Err(e) => fail("PREVIEW_FAILED", format!("書き出した画像を読めませんでした: {e}")),
        };
    }
    if done.timed_out {
        return fail("TIMEOUT", done.stuck_detail(done.detail(1)));
    }
    if got.taken {
        return fail("CLIPBOARD_BUSY", got.trouble);
    }
    if done.get("fatal.code") == "JOB_READ_FAILED" {
        // 指示が届いていなければ、ほかの断りは結果にすぎない
        return fail("JOB_READ_FAILED", done.summary());
    }
    let code = [done.item(1, "code"), done.get("fatal.code"), if done.finish.is_none() { "WORKER_FAILED" } else { "PREVIEW_FAILED" }]
        .into_iter().find(|c| !c.is_empty()).unwrap();
    let detail = [done.detail(1), got.trouble, done.summary()].into_iter().find(|d| !d.is_empty()).unwrap_or_default();
    fail(code, detail)
}

fn print(m: &Arc<Machine>, files: &[String], copies: u32, on: &mut dyn FnMut(Step), go_on: &dyn Fn() -> bool) -> Result<Vec<Printed>, Failure> {
    let mut params = Map::from_iter([("count".to_string(), J::from(files.len())), ("copies".to_string(), copies.into())]);
    for (i, path) in files.iter().enumerate() {
        params.insert(format!("file.{}", i + 1), path.as_str().into());
        params.insert(format!("kind.{}", i + 1), kind_of(path).key().into());
    }
    let owners: Vec<String> = files.iter().map(|p| owner_of(p)).collect();
    let mut all = vec![Printed::default(); files.len()];
    let (mut current, mut stopped) = (0, false);
    let mut handler = |command: &str, args: &[&str], s: &Session| {
        let index = args.first().and_then(|t| t.parse::<usize>().ok()).unwrap_or(0);
        match command {
            "NEXT" => {
                let go = go_on();
                stopped |= !go;
                s.send(if go { "GO" } else { "STOP" });
            }
            "BEGIN" if (1..=files.len()).contains(&index) => {
                current = index;
                on(Step::Begin(index));
            }
            "END" if (1..=files.len()).contains(&index) => {
                let ok = args.get(1).is_some_and(|t| t.eq_ignore_ascii_case("OK"));
                (all[index - 1].processed, all[index - 1].ok) = (true, ok);
                on(Step::End(index, ok));
            }
            _ => {}
        }
    };
    let done = m.run("print", J::Object(params), &mut handler, m.office.print_item_timeout_sec)?;
    let mut any = all.iter().any(|p| p.processed);
    for (i, item) in all.iter_mut().enumerate() {
        let index = i + 1;
        item.sheet = done.item(index, "sheet").into();
        if item.processed || !done.item(index, "closed_open").is_empty() {
            item.notice = notice(m, &done, index, &files[i], &owners[i], "印刷");
        }
        if item.ok {
            continue;
        }
        let fatal = done.get("fatal.code");
        if item.processed {
            let code = done.item(index, "code");
            item.code = if code.is_empty() { "PRINT_FAILED" } else { code }.into();
            item.detail = done.detail(index);
        } else {
            item.code = if done.timed_out && index == current {
                "TIMEOUT"
            } else if !fatal.is_empty() && !any {
                fatal
            } else if stopped || done.timed_out {
                "STOPPED" // **中止と言えるのは、こちらが止めたときだけ**
            } else {
                "WORKER_FAILED"
            }.into();
            item.detail = done.detail(index);
            if item.detail.is_empty() && item.code != "STOPPED" {
                item.detail = done.summary();
            }
            if item.code == "TIMEOUT" {
                item.detail = done.stuck_detail(std::mem::take(&mut item.detail));
            }
        }
        any |= item.processed;
        item.message = if item.code == "WORD_GONE" && done.item(index, "step") == "word.print" {
            WORD_GONE_PRINTING.into()
        } else {
            message_for(&item.code, Some(kind_of(&files[i]))).into()
        };
    }
    Ok(all)
}

// ---- 模擬 ------------------------------------------------------------------

fn dummy_preview(path: &str, pdf: bool) -> Result<Image, Failure> {
    std::thread::sleep(Duration::from_millis(600));
    if pdf && kind_of(path) == Kind::Word {
        return Ok(Image { data: dummy_pdf(), mime: PDF, method: "dummy-pdf".into(), pages: 1, pdf_pages: 1, range: pdf_range(1, 1),
                          range_source: "dummy".into(), ..Image::default() });
    }
    Ok(Image { data: dummy_svg(splitext(file_of(path)).0).into_bytes(), mime: "image/svg+xml", sheet: "Sheet1".into(), range: "A1:P40".into(),
               range_source: "dummy".into(), method: "dummy".into(), width: 794, height: 1123, ..Image::default() })
}

fn dummy_print(files: &[String], on: &mut dyn FnMut(Step), go_on: &dyn Fn() -> bool) -> Vec<Printed> {
    files.iter().enumerate().map(|(i, path)| {
        let mut item = Printed::default();
        if !go_on() {
            (item.code, item.message) = ("STOPPED".into(), message_for("STOPPED", None).into());
            return item;
        }
        on(Step::Begin(i + 1));
        std::thread::sleep(Duration::from_millis(1200));
        let name = file_of(path).to_lowercase();
        if !Path::new(path).is_file() {
            item.code = "FILE_NOT_FOUND".into();
        } else if name.contains("error") || name.contains("エラー") {
            (item.code, item.detail) = ("PRINT_FAILED".into(), "模擬エラー（ファイル名に「エラー」を含むため）".into());
        } else {
            (item.ok, item.sheet) = (true, "Sheet1".into());
        }
        if !item.ok {
            item.message = message_for(&item.code, None).into();
        }
        on(Step::End(i + 1, item.ok));
        item
    }).collect()
}

/// A4 1ページの小さな PDF(文字は ASCII だけ)
pub fn dummy_pdf() -> Vec<u8> {
    let text = "BT /F1 28 Tf 60 760 Td (DEMO PREVIEW - Word is not used) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut table = String::from("0000000000 65535 f \n");
    for (i, body) in objects.iter().enumerate() {
        table += &format!("{:010} 00000 n \n", out.len());
        out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
    }
    let (at, size) = (out.len(), objects.len() + 1);
    out += &format!("xref\n0 {size}\n{table}trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n");
    out.into_bytes()
}

pub fn dummy_svg(title: &str) -> String {
    let title = title.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#x27;");
    let rows: String = (0..22).map(|i| {
        let (y, fill) = (150 + i * 38, if i % 2 == 1 { "#f4f6f8" } else { "#fff" });
        format!("<rect x=\"60\" y=\"{y}\" width=\"674\" height=\"38\" fill=\"{fill}\" stroke=\"#c9ced6\"/>\
                 <text x=\"72\" y=\"{}\" font-size=\"15\" fill=\"#555\">点検項目 {}</text>\
                 <rect x=\"560\" y=\"{}\" width=\"22\" height=\"22\" fill=\"none\" stroke=\"#888\"/>\
                 <rect x=\"620\" y=\"{}\" width=\"22\" height=\"22\" fill=\"none\" stroke=\"#888\"/>", y + 25, i + 1, y + 8, y + 8)
    }).collect();
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"794\" height=\"1123\" viewBox=\"0 0 794 1123\">\
             <rect width=\"794\" height=\"1123\" fill=\"#fff\"/>\
             <text x=\"397\" y=\"80\" text-anchor=\"middle\" font-size=\"30\" font-weight=\"bold\" fill=\"#222\">{title}</text>\
             <text x=\"397\" y=\"115\" text-anchor=\"middle\" font-size=\"15\" fill=\"#c0392b\">模擬プレビュー（Excelを使用していません）</text>\
             {rows}\
             <text x=\"60\" y=\"1060\" font-size=\"14\" fill=\"#555\">点検者：＿＿＿＿＿＿＿＿　　確認者：＿＿＿＿＿＿＿＿</text></svg>")
}
