//! 長い仕事(取り込み・共有へ保存・マスタに書く)の進み具合(元: `job_progress.py` `logic/progress.py`)

use std::sync::{Mutex, MutexGuard};

use serde_json::{json, Value as J};

/// 段階と、画面に出す字・数える単位
const PHASES: [(&str, &str, &str); 12] = [
    ("read", "ファイルを読んでいます", ""), ("write", "日報を入れています", "ページ"), ("summary", "集計を作り直しています", ""), ("csv", "集計CSVを書いています", ""), ("done", "終わりました", ""),
    ("check", "送る前に確かめています", "直"), ("send", "共有へ送っています", "ページ"), ("send_summary", "直ごとの集計を共有へ送っています", "直"), ("after", "集計CSV・履歴・標準作業時間を写しています", ""),
    ("month", "月替わりを確かめています", ""), ("master_write", "元のファイルに書いています", ""), ("reload", "書いた内容を読み直しています", ""),
];
/// 仕事の名前・見出し・段階の順
const JOBS: [(&str, &str, &[&str]); 3] = [
    ("import", "取り込んでいます", &["read", "write", "summary", "csv"]),
    ("push", "共有へ保存しています", &["check", "send", "send_summary", "after", "month"]),
    ("master", "マスタに書いています", &["master_write", "reload"]),
];

#[derive(Clone, Default)]
struct Progress {
    running: bool,
    job: &'static str,
    phase: &'static str,
    done: usize,
    total: usize,
    label: String,
    file_no: usize,
    file_count: usize,
    file_name: String,
    stopping: bool,
}

impl Progress {
    fn can_stop(&self) -> bool {
        self.running && ["send", "send_summary"].contains(&self.phase)
    }
    fn json(&self) -> J {
        let job = JOBS.iter().find(|j| j.0 == self.job).unwrap_or(&JOBS[0]);
        let phase = PHASES.iter().find(|p| p.0 == self.phase);
        let step_no = job.2.iter().position(|p| *p == self.phase).map_or(0, |i| i + 1);
        let percent = if self.total == 0 { 0 } else { (self.done * 100 / self.total).min(100) };
        let mut headline = String::new();
        if self.running {
            if step_no > 0 {
                headline = format!("[{step_no}/{}] ", job.2.len());
            }
            headline += phase.map_or(job.1, |p| p.1);
            if self.total > 0 {
                headline += &format!(" {}/{}{} ({percent}%)", self.done, self.total, phase.map_or("", |p| p.2));
            }
        }
        let name = if self.file_name.is_empty() { String::new() } else { format!("「{}」", self.file_name) };
        let files = if self.file_count > 1 && self.file_no > 0 { format!("{}/{}本目{name}", self.file_no, self.file_count) } else { name };
        let stopping = if self.stopping { "中止しています(いまの束を送り終えたら止まります)" } else { "" };
        let note: Vec<&str> = [files.as_str(), &self.label, stopping].into_iter().filter(|t| !t.is_empty()).collect();
        json!({"running": self.running, "job": job.0, "title": job.1, "step_no": step_no, "steps": job.2.len(), "phase": self.phase, "done": self.done, "total": self.total, "percent": percent, "label": self.label,
            "headline": headline, "note": note.join("  "), "file_no": self.file_no, "file_count": self.file_count, "file_name": self.file_name, "can_stop": self.can_stop() && !self.stopping, "stopping": self.stopping})
    }
}

/// 変えるところだけ
#[derive(Default)]
pub struct Step<'a> {
    pub phase: &'static str,
    pub done: Option<usize>,
    pub total: Option<usize>,
    pub label: Option<&'a str>,
    pub file_no: Option<usize>,
    pub file_name: Option<&'a str>,
}

#[derive(Default)]
pub struct Jobs(Mutex<Progress>);

/// 持っているあいだ、その仕事の進み具合を出す
pub struct Watching<'a>(&'a Jobs);

impl Jobs {
    fn now(&self) -> MutexGuard<'_, Progress> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn watch(&self, job: &'static str) -> Watching<'_> {
        self.watch_files(job, 1)
    }
    pub fn watch_files(&self, job: &'static str, files: usize) -> Watching<'_> {
        *self.now() = Progress { running: true, job, file_count: files.max(1), ..Progress::default() };
        Watching(self)
    }
    pub fn step(&self, step: Step) {
        let mut now = self.now();
        if !now.running {
            return;
        }
        if !step.phase.is_empty() && step.phase != now.phase {
            (now.phase, now.done, now.total) = (step.phase, 0, 0);
            now.label.clear();
        }
        now.done = step.done.unwrap_or(now.done);
        now.total = step.total.unwrap_or(now.total);
        now.file_no = step.file_no.unwrap_or(now.file_no);
        if let Some(label) = step.label {
            now.label = label.into();
        }
        if let Some(name) = step.file_name {
            now.file_name = name.into();
        }
    }
    /// 中止を頼む。止められる段階なら true
    pub fn request_stop(&self) -> bool {
        let mut now = self.now();
        now.stopping |= now.can_stop();
        now.can_stop()
    }
    pub fn stop_requested(&self) -> bool {
        self.now().stopping
    }
    pub fn json(&self) -> J {
        self.now().json()
    }
}

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        *self.0.now() = Progress::default();
    }
}
