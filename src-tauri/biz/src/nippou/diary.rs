//! 日報の記録を書く(元: `logging_setup.py`・`services/event_log.py` の書く側・`app/event_capture.py` の場面)
//!
//! - 起動の記録: 名前が `nippou.launch` で始まるもの
//! - 動作記録: それ以外の全部。「ログの出力パス」に書けなければ、この端末の中へ
//! - 出来事: 警告以上と、画面の要求。裏の糸が書く(共有フォルダが遅くても、画面を待たせない)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use chrono::{Local as Clock, NaiveDateTime};
use serde_json::{json, Value as J};

use super::conf::Conf;
use crate::event_log::{self, Ids, Record};
use crate::inspection::out::random_below;
use crate::log::{self, Level};
use crate::text_log::{line, RotatingLog, BACKUPS, MAX_BYTES};
use crate::{log_names, pyos};

pub const LAUNCH: &str = "nippou.launch.launcher";
/// 同じ警告を、続けて書かない間
const REPEAT: Duration = Duration::from_secs(60);
const LAUNCH_BYTES: u64 = 1024 * 1024;
const LAUNCH_BACKUPS: u32 = 3;

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// この端末の名前
pub fn terminal() -> String {
    let named = std::env::var("COMPUTERNAME").ok().filter(|t| !t.is_empty()).unwrap_or_else(pyos::host_name);
    if named.is_empty() { "この端末".into() } else { named }
}

/// 警告の文の形。名前や数だけ違う文は、同じ警告とみなす(Python は、差し込む前の文で見分けていた)
fn shape(text: &str) -> String {
    static SHAPES: LazyLock<Vec<&str>> = LazyLock::new(|| include_str!("log_shapes.txt").lines().filter(|l| !l.starts_with('#')).collect());
    let text = text.split('\n').next().unwrap_or(text);
    let same = |form: &&&str| {
        let Some((front, last)) = form.rsplit_once("%s") else { return *form == &text };
        let mut parts = front.split("%s");
        let Some(mut left) = text.strip_prefix(parts.next().unwrap_or("")) else { return false };
        for part in parts {
            match left.split_once(part) {
                Some((_, after)) => left = after,
                None => return false,
            }
        }
        left.ends_with(last)
    };
    match SHAPES.iter().filter(same).max_by_key(|form| form.replace("%s", "").len()) {
        Some(form) => form.to_string(),
        None => text.chars().map(|c| if c.is_ascii_digit() { '#' } else { c }).collect(),
    }
}

fn usable(dir: &Path, mark: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(mark);
    std::fs::write(&probe, "").and_then(|()| std::fs::remove_file(&probe))
}

#[derive(Default)]
struct Files {
    main: Option<(PathBuf, Arc<RotatingLog>)>,
    /// 「ログの出力パス」に書けないわけ
    problem: String,
    launch: Option<Arc<RotatingLog>>,
}

type Scene = Box<dyn Fn() -> Option<Record> + Send + Sync>;
/// 同じ警告(重さ・名前・文の形)の、書いた時刻と、書かずに数えた数
type Repeats = HashMap<(Level, String, String), (Instant, usize)>;

pub struct Diary {
    conf: Arc<Conf>,
    version: String,
    pub terminal: String,
    files: Mutex<Files>,
    events: Mutex<Option<(PathBuf, Arc<event_log::Store>)>>,
    writer: OnceLock<Sender<Box<dyn FnOnce() + Send>>>,
    ids: Ids,
    /// いまの作業(ライン・管理者・開いている直)。聞けないとき(ほかが使っている最中)は、前に聞いたもの
    scene: OnceLock<Scene>,
    last_scene: Mutex<Record>,
    repeats: Mutex<Repeats>,
}

impl Diary {
    pub fn new(conf: Arc<Conf>, version: &str) -> Arc<Self> {
        Arc::new(Self {
            conf, version: version.into(), terminal: terminal(), files: Mutex::default(), events: Mutex::default(), writer: OnceLock::new(), ids: Ids::default(), scene: OnceLock::new(),
            last_scene: Mutex::default(), repeats: Mutex::default(),
        })
    }
    pub fn set_scene(&self, scene: impl Fn() -> Option<Record> + Send + Sync + 'static) {
        let _ = self.scene.set(Box::new(scene));
    }

    // ---------------------------------------------------------------- 置き場所
    /// 起動の記録を開く。書けるはじめの所へ
    pub fn open_launch(&self) {
        let (terminal, mark) = (&self.terminal, format!(".nippou_launch_check_{}", log_names::safe(&self.terminal)));
        let dir = [self.conf.log_dir(), self.conf.default_log_dir()].iter().map(|d| log_names::tool_dir(d)).find(|d| usable(d, &mark).is_ok());
        held(&self.files).launch = dir.map(|d| Arc::new(RotatingLog::new(&d.join(log_names::launch_log_name("launcher.log", terminal)), LAUNCH_BYTES, LAUNCH_BACKUPS)));
    }

    /// 動作記録を開く(設定が変わったら、もう一度呼ぶ)
    pub fn open(&self) {
        let wanted = log_names::tool_dir(&self.conf.log_dir());
        let (dir, problem) = match usable(&wanted, ".nippou_write_check") {
            Ok(()) => (wanted, String::new()),
            Err(e) => {
                let other = log_names::tool_dir(&self.conf.default_log_dir());
                let _ = std::fs::create_dir_all(&other);
                (other, format!("{} に書けません({})", wanted.display(), pyos::open_text(&e, &wanted)))
            }
        };
        let path = dir.join(log_names::text_log_name(&self.terminal));
        {
            let mut f = held(&self.files);
            f.main = Some((path.clone(), Arc::new(RotatingLog::new(&path, MAX_BYTES, BACKUPS))));
            f.problem = problem.clone();
        }
        self.events().purge(Clock::now().date_naive());
        if !problem.is_empty() {
            self.put("nippou", Level::Warning, &Record::new(), &format!("ログの出力パスに書けないので、この端末へ書きます: {problem}"));
        }
    }
    /// 「ログの出力パス」が変わったので、書き先を移す
    pub fn move_to(&self) {
        let before = self.path();
        self.open();
        self.flush(Duration::from_secs(2));
        held(&self.events).take();
        let after = self.path();
        if before != after {
            let told = format!("ログの書き先を移しました: {} → {after}", if before.is_empty() { "None" } else { &before });
            log::info("nippou.logging", &told);
            self.note(&told, json!({"label": "ログの出力パスを変えた"}), &Record::new());
        }
    }
    pub fn path(&self) -> String {
        held(&self.files).main.as_ref().map_or_else(String::new, |m| m.0.display().to_string())
    }
    /// 待機画面で案内するフォルダ
    pub fn folder(&self) -> String {
        log_names::tool_dir(&self.conf.log_dir()).display().to_string()
    }

    /// 出来事の置き場所。設定が変わっていれば、開き直す
    pub fn events(&self) -> Arc<event_log::Store> {
        let want = self.conf.log_dir();
        let mut slot = held(&self.events);
        match slot.as_ref().filter(|(at, _)| *at == want) {
            Some((_, store)) => store.clone(),
            None => {
                let store = Arc::new(event_log::Store::new(&want, &self.conf.default_log_dir(), &self.terminal));
                *slot = Some((want, store.clone()));
                store
            }
        }
    }
    /// ログの画面に出す、書き先の様子
    pub fn status(&self) -> J {
        let (want, own, problem) = (self.conf.log_dir(), self.conf.default_log_dir(), self.events().problem());
        let shown = |d: &Path| log_names::tool_dir(d).display().to_string();
        let f = held(&self.files);
        json!({"dir": shown(&want), "default_dir": shown(&own), "is_default": want == own, "writing_to": shown(if problem.is_empty() { &want } else { &own }), "fallback": problem,
            "keep_days": event_log::KEEP_DAYS, "terminal": self.terminal, "text_log": f.main.as_ref().map_or_else(String::new, |m| m.0.display().to_string()), "text_problem": f.problem})
    }

    // ---------------------------------------------------------------- 書く
    fn later(&self, work: impl FnOnce() + Send + 'static) {
        let writer = self.writer.get_or_init(|| {
            let (tell, told) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
            std::thread::spawn(move || told.into_iter().for_each(|work| work()));
            tell
        });
        let _ = writer.send(Box::new(work));
    }
    /// 書き終わるのを待つ
    pub fn flush(&self, limit: Duration) {
        if self.writer.get().is_some() {
            let (tell, told) = mpsc::channel();
            self.later(move || { let _ = tell.send(()); });
            let _ = told.recv_timeout(limit);
        }
    }

    pub fn new_id(&self, kind: &str, now: NaiveDateTime) -> String {
        self.ids.new_id(kind, now, random_below)
    }

    fn scene_now(&self) -> Record {
        match self.scene.get().and_then(|f| f()) {
            Some(now) => {
                held(&self.last_scene).clone_from(&now);
                now
            }
            None => held(&self.last_scene).clone(),
        }
    }

    /// 出来事を1件残す。`asked` は、いま受けている要求(無ければ空)
    pub fn record(&self, kind: &str, id: &str, now: NaiveDateTime, fields: J, asked: &Record) -> String {
        let mut all = self.scene_now();
        all.insert("terminal".into(), self.terminal.clone().into());
        all.insert("version".into(), self.version.clone().into());
        all.extend(asked.clone());
        if let J::Object(more) = fields {
            all.extend(more);
        }
        let id = if id.is_empty() { self.new_id(kind, now) } else { id.into() };
        let (rec, store) = (event_log::make(kind, now, id.clone(), &all), self.events());
        self.later(move || { let _ = store.record(&rec, now); });
        id
    }
    /// 知らせを1件残す
    pub fn note(&self, message: &str, fields: J, asked: &Record) {
        let mut all = json!({"message": message});
        if let (Some(all), J::Object(more)) = (all.as_object_mut(), fields) {
            all.extend(more);
        }
        self.record("info", "", Clock::now().naive_local(), all, asked);
    }

    /// 動作記録(起動の記録)に1行だけ書く
    pub fn plain(&self, name: &str, level: Level, text: &str) {
        let (file, text) = {
            let f = held(&self.files);
            (if name.starts_with("nippou.launch") { f.launch.clone() } else { f.main.as_ref().map(|m| m.1.clone()) }, line(Clock::now().naive_local(), level, name, text))
        };
        match file {
            Some(file) => drop(file.write(&text)),
            None => eprintln!("{text}"),
        }
    }

    fn put(&self, name: &str, level: Level, asked: &Record, text: &str) {
        self.plain(name, level, text);
        if level < Level::Warning || name.starts_with("nippou.launch") {
            return;
        }
        let shape = shape(text);
        let skipped = {
            let (mut all, now) = (held(&self.repeats), Instant::now());
            let key = (level, name.to_string(), shape);
            let skipped = match all.get_mut(&key) {
                Some((at, n)) if now.duration_since(*at) < REPEAT => {
                    *n += 1;
                    return;
                }
                Some((_, n)) => *n,
                None => 0,
            };
            all.insert(key, (now, 0));
            if all.len() > 500 {
                all.clear();
            }
            skipped
        };
        let (message, cause) = text.split_once('\n').unwrap_or((text, ""));
        let mut fields = json!({"logger": name, "message": message, "cause": cause, "where": name});
        if skipped > 0 {
            fields["count"] = format!("前の1分に同じものがほか {skipped} 件").into();
        }
        self.record(if level == Level::Error { "error" } else { "warn" }, "", Clock::now().naive_local(), fields, asked);
    }

    /// この仕事のあいだの記録の書き先
    pub fn sink(self: &Arc<Self>, asked: Record) -> log::Local {
        let me = self.clone();
        Arc::new(move |name, level, text| me.put(name, level, &asked, text))
    }
}

#[cfg(test)]
mod tests {
    use super::shape;

    #[test]
    fn 差し込んだ所だけ違う警告は同じ形() {
        assert_eq!(shape("別オリジンからの要求を拒否: cross-site /a"), shape("別オリジンからの要求を拒否: same-site /report/gw"));
        assert_eq!(shape("sqlite3 の取り込みに失敗しました table=甲: 無い"), shape("sqlite3 の取り込みに失敗しました table=乙: 読めない\nわけ"));
        assert_ne!(shape("sqlite3 の取り込みに失敗しました table=甲: 無い"), shape("sqlite3 への反映に失敗しました keys=甲: 無い"));
        assert_ne!(shape("ほかのこと 甲"), shape("ほかのこと 乙"));
    }
}
