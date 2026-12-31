//! 印刷の受付・進み具合・中止・記録。元: `print_service.py` `models/jobs.py`。
//!
//! 範囲・用紙・余白などは点検表の側を正とし、こちらでは変えない。中止は、いまの1件が終わったところで止まる

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use serde_json::{json, Value as J};

use super::conf::truthy;
use super::office::{Office, Printed, Step};
use super::out::{current_ref, fresh_ref, random_below, with_request, Out, Refusal};
use super::preview::label;
use super::scan::{seconds, Inventory};
use super::worker::Failure;
use super::words::{app_label, kind_of, message_for};
use crate::log::Level;
use crate::pyjson::py_str;
use crate::pynum::{py_float, strip};

const NAME: &str = "app.print";
const NO_PRINTER: &str = "(既定のプリンターを取得できず)";

/// 部数。数でなければ None、範囲の外は端(VBA の CInt と同じ丸め)
pub fn parse_copies(raw: &J, most: u32) -> Option<u32> {
    if raw.is_boolean() {
        return None;
    }
    let n = py_float(strip(&py_str(raw))).filter(|n| n.is_finite())?;
    Some(n.round_ties_even().min(most.into()).max(1.0) as u32)
}

#[derive(Debug, Clone, Default)]
struct Row {
    id: String,
    name: String,
    label: String,
    path: String,
    status: &'static str,
    done: Printed,
}

#[derive(Debug, Clone, Default)]
struct Job {
    id: String,
    copies: u32,
    rows: Vec<Row>,
    state: &'static str,
    current: usize,
    started: f64,
    finished: Option<f64>,
    cancel: bool,
    message: String,
    fatal: String,
    printer: String,
    screen: String,
    reference: String,
    app: &'static str,
    /// 結果を記録し終えるまで真(終わった直後に止める側が、記録より先に進まない)
    recording: bool,
}

impl Job {
    fn active(&self) -> bool {
        matches!(self.state, "waiting" | "running")
    }

    fn count(&self, status: &str) -> usize {
        self.rows.iter().filter(|r| r.status == status).count()
    }

    fn to_dict(&self) -> J {
        let now = self.current.checked_sub(1).and_then(|i| self.rows.get(i));
        json!({
            "job_id": self.id, "state": self.state, "active": self.active(), "copies": self.copies, "total": self.rows.len(),
            "current_index": self.current, "current_name": now.map_or("", |r| &r.name), "current_label": now.map_or("", |r| &r.label),
            "succeeded": self.count("ok"), "failed": self.count("error"), "cancel_requested": self.cancel, "message": self.message,
            "fatal_code": self.fatal, "printer": self.printer, "screen_id": self.screen, "ref": self.reference, "app": self.app,
            "started_at": self.started, "finished_at": self.finished,
            "items": self.rows.iter().enumerate().map(|(i, r)| json!({
                "index": i + 1, "id": r.id, "name": r.name, "label": r.label, "status": r.status, "code": r.done.code,
                "message": r.done.message, "detail": r.done.detail, "sheet": r.done.sheet, "notice": r.done.notice,
            })).collect::<J>(),
        })
    }
}

pub struct Printing {
    most: u32,
    office: Arc<Office>,
    printer: fn() -> String,
    out: Arc<Out>,
    job: Mutex<Option<Job>>,
    /// 進みが変わったことを知らせる
    changed: Box<dyn Fn() + Send + Sync>,
}

fn now() -> f64 {
    seconds(SystemTime::now())
}

impl Printing {
    pub fn new(most: u32, office: Arc<Office>, printer: fn() -> String, out: Arc<Out>, changed: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { most, office, printer, out, job: Mutex::new(None), changed: Box::new(changed) })
    }

    fn job(&self) -> MutexGuard<'_, Option<Job>> {
        self.job.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 印刷中の Job を直して、知らせる
    fn edit<T>(&self, change: impl FnOnce(&mut Job) -> T) -> T {
        let done = change(self.job().as_mut().expect("印刷中"));
        (self.changed)();
        done
    }

    pub fn start(self: &Arc<Self>, ids: &[J], copies: &J, inventory: Option<&Inventory>, screen: &str) -> Result<J, Refusal> {
        let copies = parse_copies(copies, self.most)
            .ok_or_else(|| Refusal::new(400, "INVALID_COPIES", "印刷部数は1～100の数値で入力してください。"))?;
        let ids: Vec<String> = ids.iter().filter(|i| truthy(Some(i))).map(py_str).collect();
        if ids.is_empty() {
            return Err(Refusal::new(422, "NO_SELECTION", "印刷する点検表を選択してください。"));
        }
        let rows: Vec<Row> = ids.iter().filter_map(|id| inventory?.find(id)).map(|item| Row {
            id: item.id.clone(), name: item.name.clone(), label: label(item), path: item.path.clone(), status: "pending", done: Printed::default(),
        }).collect();
        if rows.len() < ids.len() {
            return Err(Refusal::new(409, "ITEM_NOT_FOUND",
                format!("一覧に見つからない点検表が {} 件あります。「再読込」してから選び直してください。", ids.len() - rows.len())));
        }
        let reference = Some(current_ref()).filter(|r| !r.is_empty()).unwrap_or_else(fresh_ref);
        let job = Job {
            id: (0..12).map(|_| char::from_digit(random_below(16) as u32, 16).unwrap()).collect(),
            copies, state: "waiting", started: now(), printer: (self.printer)(), screen: screen.into(), reference,
            app: app_label(rows.iter().map(|r| kind_of(&r.path))), recording: true, rows, ..Job::default()
        };
        {
            let mut held = self.job();
            if let Some(running) = held.as_ref().filter(|j| j.active()) {
                let place = if !running.screen.is_empty() && running.screen != screen { "ほかの画面で" } else { "" };
                let doing = if running.current > 0 {
                    format!("印刷中です({}/{} 件目)", running.current, running.rows.len())
                } else {
                    format!("印刷の準備中です(全 {} 件)", running.rows.len())
                };
                return Err(Refusal::new(409, "PRINT_RUNNING", format!("{place}{doing}。終わってから印刷してください。")));
            }
            *held = Some(job.clone());
        }
        (self.changed)();
        self.out.info(NAME, format!("印刷開始 job={} 件数={} 部数={copies} プリンター={}", job.id, job.rows.len(), job.printer));
        for (i, r) in job.rows.iter().enumerate() {
            self.out.info(NAME, format!("  {}. {} ({})", i + 1, r.label, r.path));
        }
        with_request(&job.reference, screen, || self.out.event("print.start", "info", json!({
            "job": job.id, "total": job.rows.len(), "copies": copies, "printer": printer_or(&job.printer, NO_PRINTER),
            "targets": job.rows.iter().map(|r| &r.label).collect::<Vec<_>>()})));
        let me = self.clone();
        thread::spawn(move || {
            me.run(&job);
            me.edit(|j| j.recording = false);
        });
        Ok(self.status())
    }

    fn run(&self, job: &Job) {
        let files: Vec<String> = job.rows.iter().map(|r| r.path.clone()).collect();
        let done = catch_unwind(AssertUnwindSafe(|| -> Result<Vec<Printed>, Failure> {
            let _turn = self.office.acquire("print", Duration::from_secs(600), None)?;
            self.edit(|j| {
                j.state = "running";
                j.message = format!("{}を起動しています...", j.app);
            });
            self.office.print(&files, job.copies, &mut |step| self.edit(|j| match step {
                Step::Begin(i) => {
                    j.current = i;
                    j.rows[i - 1].status = "printing";
                    j.message = format!("{}を印刷しています", j.rows[i - 1].name);
                }
                Step::End(i, ok) => j.rows[i - 1].status = if ok { "ok" } else { "error" },
            }), &|| !self.job().as_ref().is_some_and(|j| j.cancel))
        }));
        match done {
            Ok(Ok(outcomes)) => self.finished(outcomes),
            Ok(Err(f)) => {
                self.edit(|j| {
                    (j.state, j.fatal, j.message) = ("failed", f.code.clone(), f.message.clone());
                    for r in j.rows.iter_mut().filter(|r| matches!(r.status, "pending" | "printing")) {
                        r.status = "error";
                        (r.done.code, r.done.message, r.done.detail) = (f.code.clone(), f.message.clone(), f.detail.clone());
                    }
                    j.finished = Some(now());
                });
                self.out.log(NAME, Level::Error, format!("印刷失敗 job={} [{}] {} {}", job.id, f.code, f.message, f.detail));
                self.record_end(&f.code, &f.message, &f.detail);
            }
            Err(panic) => {
                let why = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                self.out.log(NAME, Level::Error, format!("印刷処理で予期しないエラー job={} [ref={}] {why}", job.id, job.reference));
                let message = message_for("PRINT_FAILED", None);
                self.edit(|j| (j.state, j.fatal, j.message, j.finished) = ("failed", "INTERNAL_ERROR".into(), message.into(), Some(now())));
                self.record_end("INTERNAL_ERROR", message, &why);
            }
        }
    }

    fn finished(&self, outcomes: Vec<Printed>) {
        let job = self.edit(|j| {
            for (r, got) in j.rows.iter_mut().zip(outcomes) {
                r.done = got;
                r.status = match (r.done.ok, r.done.code.as_str()) {
                    (true, _) => "ok",
                    (false, "STOPPED") => "skipped",
                    _ => "error",
                };
                if r.done.ok {
                    (r.done.code, r.done.message) = Default::default();
                }
            }
            j.finished = Some(now());
            (j.state, j.message) = if j.cancel && j.count("skipped") > 0 {
                ("cancelled", "印刷を中止しました".into())
            } else {
                ("done", if j.count("error") == 0 { "印刷完了" } else { "一部の点検表を印刷できませんでした" }.into())
            };
            j.clone()
        });
        self.out.info(NAME, format!("印刷終了 job={} 成功={} 失敗={} 状態={} {:.1}秒", job.id, job.count("ok"), job.count("error"), job.state,
                                    job.finished.unwrap_or(0.0) - job.started));
        for (i, r) in job.rows.iter().enumerate().filter(|(_, r)| r.status == "error") {
            self.out.warn(NAME, format!("  印刷エラー {}. {} [{}] {}", i + 1, r.label, r.done.code, r.done.detail));
        }
        self.record_end("", "", "");
    }

    /// 1件ずつの結果と、印刷全体の結果を残す
    fn record_end(&self, code: &str, message: &str, detail: &str) {
        let Some(job) = self.job().clone() else { return };
        with_request(&job.reference, &job.screen, || {
            for (i, r) in job.rows.iter().enumerate().filter(|(_, r)| r.status != "pending") {
                let result = match r.status {
                    "ok" => "ok",
                    "skipped" => "info",
                    _ => "ng",
                };
                let said = |t: &str| if result == "ok" { String::new() } else { t.to_string() };
                self.out.event("print.item", result, json!({
                    "job": job.id, "index": i + 1, "target": r.label, "file": r.path, "sheet": r.done.sheet, "copies": job.copies,
                    "app": app_label([kind_of(&r.path)]), "notice": r.done.notice, "printer": printer_or(&job.printer, NO_PRINTER),
                    "code": said(&r.done.code), "message": said(&r.done.message), "detail": said(&r.done.detail)}));
            }
            let ok = job.state == "done" && job.count("error") == 0;
            let result = if ok { "ok" } else if job.state == "cancelled" { "info" } else { "ng" };
            self.out.event("print.end", result, json!({
                "job": job.id, "state": job.state, "succeeded": job.count("ok"), "failed": job.count("error"), "total": job.rows.len(),
                "elapsed_ms": ((job.finished.unwrap_or_else(now) - job.started) * 1000.0) as i64, "printer": job.printer,
                "code": printer_or(code, &job.fatal), "message": if message.is_empty() && !ok { &job.message } else { message }, "detail": detail}));
        });
    }

    pub fn cancel(&self) -> Result<J, Refusal> {
        let id = {
            let mut held = self.job();
            let job = held.as_mut().filter(|j| j.active()).ok_or_else(|| Refusal::new(409, "NOT_RUNNING", "実行中の印刷はありません。"))?;
            job.cancel = true;
            job.message = "中止しています（現在の1件が終わると止まります）...".into();
            job.id.clone()
        };
        (self.changed)();
        self.out.info(NAME, format!("印刷の中止要求 job={id}"));
        Ok(self.status())
    }

    pub fn status(&self) -> J {
        self.job().as_ref().map_or_else(|| json!({"state": "idle", "active": false}), Job::to_dict)
    }

    /// 印刷中か。終わっても、結果を記録し終えるまでは「処理中」
    pub fn is_busy(&self) -> bool {
        self.job().as_ref().is_some_and(|j| j.active() || j.recording)
    }

    pub fn wait_idle(&self, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while self.is_busy() {
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(100));
        }
        true
    }
}

/// 空なら代わりの字
fn printer_or<'a>(text: &'a str, other: &'a str) -> &'a str {
    if text.is_empty() { other } else { text }
}
