//! カレンダーの記録(1日1本の `calendar_YYYYMMDD.log`)。元: `calendar_app/logging_utils.py`
//!
//! - 保存先はカレンダーの設定「ログフォルダ」。PC名のフォルダを1段はさむ。書けないときは、この PC の中に残す
//! - エラーの行には記録番号を付ける。画面にも同じ番号を出す([`super::report`] がたどる)

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Local as Clock, NaiveDate, TimeDelta};
use serde_json::{json, Value as J};

use super::local::{Host, DATA_DIR, LINE, LOG_DIR, MASTER_DIR};
use super::sources::{self, text, Values};
use super::{panel, Boot};
use crate::inspection::out::random_below;
use crate::log::{self, Level};
use crate::pyos::{error_text, os_text};

pub const KEEP_DAYS: i64 = 30;
/// 見出しの1行目。後追いがこれを目印に「起動時の様子」を拾う
pub const MARKS: [&str; 2] = ["起動:", "見出し:"];
/// 読み違えにくい字だけ(電話で読み上げてもらうことがある)
const LETTERS: &[u8] = b"ACDEFHJKMNPQRTUVWXY3479";

/// 操作1回ごとの番号
pub fn new_id(length: usize) -> String {
    (0..length).map(|_| LETTERS[random_below(LETTERS.len())] as char).collect()
}

/// 記録番号(`E20261001-142233-K3Q`)
pub fn new_ref(now: DateTime<Clock>) -> String {
    format!("E{}-{}", now.format("%Y%m%d-%H%M%S"), new_id(3))
}

pub(super) fn file_name(day: NaiveDate) -> String {
    format!("calendar_{}.log", day.format("%Y%m%d"))
}

/// `calendar_20260901.log` の日付
pub(super) fn file_day(path: &Path) -> Option<NaiveDate> {
    let name = path.file_name()?.to_str()?;
    let day = name.strip_prefix("calendar_")?.strip_suffix(".log")?;
    (day.len() == 8 && day.bytes().all(|b| b.is_ascii_digit())).then(|| NaiveDate::parse_from_str(day, "%Y%m%d").ok()).flatten()
}

struct Target {
    preferred: PathBuf,
    folder: PathBuf,
    why: String,
    day: NaiveDate,
    file: Option<File>,
}

pub struct Diary {
    boot: Boot,
    settings: PathBuf,
    /// 既定の置き場所
    local: PathBuf,
    target: Mutex<Option<Target>>,
}

fn open(folder: &Path, day: NaiveDate) -> io::Result<File> {
    std::fs::create_dir_all(folder)?;
    File::options().append(true).create(true).open(folder.join(file_name(day)))
}

/// 古いログを消す。消せなくても進む
fn prune(folder: &Path) {
    let limit = Clock::now().date_naive() - TimeDelta::days(KEEP_DAYS);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        if file_day(&entry.path()).is_some_and(|day| day < limit) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn line(now: DateTime<Clock>, level: Level, name: &str, trace: &str, message: &str) -> String {
    let thread = std::thread::current();
    os_text(&format!("{} | {} | calendar_app.{name} | {} | {trace} | {message}\n",
                     now.format("%Y/%m/%d %H:%M:%S%.3f"), level.name(), thread.name().unwrap_or("exe")))
}

impl Diary {
    pub fn new(boot: Boot) -> Arc<Self> {
        let settings = boot.homes.first().map(|h| h.join("settings.json")).unwrap_or_default();
        Arc::new(Self { local: boot.facts.logs.clone().into(), settings, boot, target: Mutex::new(None) })
    }

    fn conf(&self) -> Values {
        sources::load(&self.settings).unwrap_or_default()
    }

    /// `folder` へ書けるようにする。書けなければこの PC の中へ
    fn aim(&self, preferred: PathBuf) -> Target {
        let day = Clock::now().date_naive();
        let mut t = Target { folder: preferred.clone(), preferred, why: String::new(), day, file: None };
        match open(&t.folder, day) {
            Ok(f) => t.file = Some(f),
            Err(e) => self.fall_back(&mut t, &e),
        }
        prune(&t.folder);
        t
    }

    fn fall_back(&self, t: &mut Target, e: &io::Error) {
        t.file = None;
        if t.folder == self.local {
            return;
        }
        t.why = format!("{} に書けません: {}", t.preferred.display(), error_text(e, &t.preferred));
        t.folder = self.local.clone();
        t.file = open(&t.folder, t.day).ok();
        let told = line(Clock::now(), Level::Warning, "log", "-", &format!("ログフォルダに書けないので、ここへ書きます: {}", t.why));
        if let Some(f) = &mut t.file {
            let _ = f.write_all(told.as_bytes());
        }
    }

    fn held(&self) -> MutexGuard<'_, Option<Target>> {
        let mut t = self.target.lock().unwrap_or_else(|e| e.into_inner());
        if t.is_none() {
            let given = self.conf();
            let given = text(&given, LOG_DIR);
            let chosen = (!given.is_empty()).then(|| panel::log_folder(&self.boot, given)).flatten();
            *t = Some(self.aim(chosen.unwrap_or_else(|| self.local.clone())));
        }
        t
    }

    /// 1行書く。エラーに番号が付いていなければ、付ける
    pub fn put(&self, name: &str, level: Level, trace: &str, reference: &str, message: &str) {
        let now = Clock::now();
        let mut held = self.held();
        let Some(t) = held.as_mut() else { return };
        if now.date_naive() != t.day {
            *t = self.aim(t.preferred.clone()); // 日付が変わったら、指定の場所へ戻れるかも試す
        }
        let reference = if reference.is_empty() && level >= Level::Error { new_ref(now) } else { reference.into() };
        let trace = if reference.is_empty() { trace.to_string() } else { format!("{trace} 記録番号={reference}") };
        let text = line(now, level, name, &trace, message);
        if let Some(Err(e)) = t.file.as_mut().map(|f| f.write_all(text.as_bytes())) {
            self.fall_back(t, &e);
            if let Some(f) = &mut t.file {
                let _ = f.write_all(text.as_bytes());
            }
        }
    }

    /// 裏の仕事も含めて、この記録へ書かせるための渡し先
    pub fn sink(self: &Arc<Self>, trace: &str) -> log::Local {
        let (me, trace) = (self.clone(), trace.to_string());
        Arc::new(move |name, level, text| me.record(name, level, &trace, text))
    }

    pub fn status(&self) -> J {
        let setting = text(&self.conf(), LOG_DIR).to_string();
        let held = self.held();
        let shown = |p: &Path| p.display().to_string();
        let t = held.as_ref().filter(|t| t.file.is_some());
        json!({"setting": setting, "default": shown(&self.local), "folder": t.map_or_else(String::new, |t| shown(&t.folder)),
               "file": t.map_or_else(String::new, |t| shown(&t.folder.join(file_name(t.day)))),
               "fallback_reason": t.map_or_else(|| "ログファイルを開けませんでした(コンソールにだけ出しています)".into(), |t| t.why.clone()),
               "keep_days": KEEP_DAYS})
    }

    /// いま書いているフォルダ
    pub fn folder(&self) -> String {
        self.held().as_ref().map_or_else(String::new, |t| t.folder.display().to_string())
    }

    /// 後追いで読むフォルダ
    pub fn folders(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = vec![];
        let held = self.held();
        for p in held.iter().flat_map(|t| [&t.preferred, &t.folder]).chain([&self.local]) {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
        out
    }

    /// 設定に合わせて、書き先を決め直す。変わったら、新しいほうにも見出しを残す
    fn again(&self) {
        let before = self.folder();
        *self.target.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if self.folder() != before {
            self.header(MARKS[1]);
        }
    }

    /// どの版の・どの端末の・どの設定のログか
    pub fn header(&self, mark: &str) {
        let say = |text: &str| self.record("launcher", Level::Info, "-", text);
        let (b, conf, pid) = (&self.boot, self.conf(), std::process::id());
        let or = |key: &str, other: &str| Some(text(&conf, key)).filter(|t| !t.is_empty()).unwrap_or(other).to_string();
        say(&"=".repeat(60));
        if mark == MARKS[0] {
            say(&format!("{mark} pid={pid} {}", b.version));
            say("動かし方: 日報複合ツールの exe の中(Rust)");
            say(&format!("アプリ本体: {}", b.facts.app_root));
            say(&format!("ローカル領域: {}", b.facts.local_root));
        } else {
            say(&format!("{mark} ログの書き先が変わったので、ここにも残します pid={pid} {}", b.version));
        }
        say(&format!("端末: PC名={} ログインID={} ライン={}", b.pc, b.login, or(LINE, "(未設定)")));
        say(&format!("参照パス: 保存用DB={} マスタDB={}", or(DATA_DIR, "(既定)"), or(MASTER_DIR, "(既定)")));
        let now = self.status();
        say(&format!("ログの書き先: {}", now["folder"].as_str().unwrap_or("")));
        let why = now["fallback_reason"].as_str().unwrap_or("");
        if !why.is_empty() {
            self.record("launcher", Level::Warning, "-", &format!("指定のログフォルダに書けません: {why}"));
        }
    }
}

impl Host for Diary {
    fn record(&self, name: &str, level: Level, trace: &str, text: &str) {
        if level > Level::Debug {
            self.put(name, level, trace, "", text);
        }
    }

    fn logs(&self, again: bool) -> Result<J, String> {
        if again {
            self.again();
        }
        Ok(self.status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::Facts;

    #[test]
    fn 指定の場所へ書き_書けなければこの_pc_に残す() {
        let base = std::env::temp_dir().join(format!("alltools_cal_diary_{}", std::process::id()));
        let (data, shared) = (base.join("data"), base.join("共有"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(&shared, "フォルダではない").unwrap();
        let conf = |v: J| std::fs::write(data.join("settings.json"), v.to_string()).unwrap();
        conf(json!({"ログフォルダ": shared}));
        let logs = base.join("logs").display().to_string();
        let d = Diary::new(Boot { homes: vec![data.clone()], pc: "PC:1".into(), facts: Facts { logs: logs.clone(), ..Facts::default() }, ..Boot::default() });
        d.put("x", Level::Error, "r=AAA", "", "だめ");
        assert_eq!((d.folder(), d.status()["fallback_reason"].as_str().unwrap().contains("に書けません")), (logs.clone(), true));
        let wrote = std::fs::read_to_string(Path::new(&logs).join(file_name(Clock::now().date_naive()))).unwrap();
        assert!(wrote.contains("ここへ書きます") && wrote.contains("| ERROR | calendar_app.x |") && wrote.contains("| r=AAA 記録番号=E"), "{wrote}");
        // 直して決め直すと、PC名のフォルダへ。見出しと、古いログの掃除も
        std::fs::remove_file(&shared).unwrap();
        let mine = shared.join("PC_1");
        std::fs::create_dir_all(&mine).unwrap();
        for name in ["calendar_20200101.log", "calendar_x.log"] {
            std::fs::write(mine.join(name), "").unwrap();
        }
        let now = d.logs(true).unwrap();
        assert_eq!((now["folder"].clone(), now["fallback_reason"].clone()), (json!(mine), json!("")));
        assert!(!mine.join("calendar_20200101.log").exists() && mine.join("calendar_x.log").exists());
        assert!(std::fs::read_to_string(now["file"].as_str().unwrap()).unwrap().contains("| 見出し: ログの書き先が変わった"));
        assert_eq!(d.folders(), vec![mine, logs.into()]);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
