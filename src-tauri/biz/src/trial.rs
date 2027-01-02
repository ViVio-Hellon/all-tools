//! 「試しに起動.bat」の中身(`日報複合ツール.exe --trial`)。**設定とデータの写しだけ**を使って起動する
//!
//! - この PC の設定・手元のデータと、設定が指している共有のファイルを「試し用データ」フォルダへ**写す**。
//!   元のファイルは読むだけで、何も書かない
//! - 写した設定に入っている道は、**全部「試し用データ」の中へ書き換える**。決めていない欄(既定の共有を
//!   見に行く欄)も埋めるので、試しの操作は共有へ届かない
//! - 共有に届かない PC では、同梱の見本(看板マスタ・空の点検表)を使う
//! - 2回目からは前の写しをそのまま使う

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Map, Value as J};

use crate::home;
use crate::pyos::{file_name, unlink, with_suffix};
use crate::pypath;

const MASTER: &str = "梱包資材マスタ.sqlite3";
/// 手元の領域(場所を決める環境変数, 名前)。順に、入口・日報・看板・カレンダー・点検表
const PLACES: [(&str, &str); 5] = [("ALLTOOLS_LOCAL_DIR", "AllTools"), ("NIPPOU_LOCAL_DIR", "NippouTool"), ("KANBAN_LOCAL_DIR", "KanbanSystem"),
                                   ("CALENDAR_LOCAL_DIR", "LineCalendar"), ("INSPECTION_LOCAL_DIR", "InspectionSheetPrint")];
/// 写さないもの(その端末の記録・動いている印・作り直せるもの)
const SKIP: [&str; 6] = ["logs", "pycache", "__pycache__", "cache", "work", "EBWebView"];
const SKIP_ENDS: [&str; 4] = [".lock", ".log", ".tmp", "-shm"];
/// runtime の中で写すもの(ほかは動いている印)
const RUNTIME_KEEP: &str = "user_config.json";
const DATA: &[&str] = &["sqlite3", "db", "accdb", "csv", "json", "txt"];
const SOUND: &[&str] = &["wav", "mp3", "wma", "m4a"];
const SHEET: &[&str] = &["xlsm", "xlsx", "xls", "doc", "docx", "docm"];
/// 点検表のフォルダーを丸ごと写すときの上限
const MAX_FILES: usize = 3000;
const MAX_BYTES: u64 = 2_000_000_000;
/// 共有に届くかを確かめる上限。届かない共有は、Windows が長く待たせる
const REACH: Duration = Duration::from_secs(20);
/// 外へ漏れないよう、いちど全部消してから決め直す環境変数の頭
pub const PREFIXES: [&str; 5] = ["ALLTOOLS_", "NIPPOU_", "KANBAN_", "CALENDAR_", "INSPECTION_"];

enum Kind {
    /// 中身を写すフォルダー(写す拡張子, 中のどのフォルダーまで。`*` は全部)
    Folder(&'static [&'static str], &'static str),
    /// 1つのファイル
    File,
    /// 書き出し先・ログの保存先・知らない欄。空のフォルダーへ向ける
    Outward,
}

fn kind(tool: &str, key: &str) -> Kind {
    match (tool, key) {
        ("portal", "shared_db_dir") | ("calendar", "保存用DBフォルダ" | "マスタDBフォルダ") => Kind::Folder(DATA, ""),
        ("nippou", "gw_reference_dir" | "wip_master_dir" | "wip_master_dir_2" | "coil_master_dir" | "material_master_dir" | "transmission_master_dir" | "vc_master_dir" | "flash_report_dir") => Kind::Folder(DATA, ""),
        ("nippou", "access_dir" | "local_backup_dir") => Kind::Folder(DATA, "LocalBackup"),
        ("nippou", "sound_dir") => Kind::Folder(SOUND, ""),
        ("inspection", "root_folder") => Kind::Folder(SHEET, "*"),
        ("nippou", "line_target_file" | "stop_reason_file") | ("kanban", "shared_db_path" | "access_db_path" | "history_db_path" | "accdb_path")
        | ("calendar", "Access保存用DBパス" | "Accessマスタ DBパス") => Kind::File,
        _ => Kind::Outward,
    }
}

fn env(name: &str) -> String {
    std::env::var(name).unwrap_or_default().trim().to_string()
}

fn ending(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default()
}

/// 試しの場所
pub struct Trial<'a> {
    /// 一式
    tool: PathBuf,
    top: PathBuf,
    say: &'a dyn Fn(&str),
}

/// 共有のフォルダーと、その写しの対応。同じフォルダーは同じ写しになる
struct Shares<'a> {
    trial: &'a Trial<'a>,
    made: HashMap<String, (PathBuf, bool)>,
}

impl<'a> Trial<'a> {
    pub fn new(tool: &Path, say: &'a dyn Fn(&str)) -> Self {
        let tool = crate::pyos::abspath(tool);
        Self { top: tool.parent().unwrap_or(&tool).to_path_buf(), tool, say }
    }

    pub fn data(&self) -> PathBuf {
        self.top.join("試し用データ")
    }

    fn local(&self) -> PathBuf {
        self.data().join("手元の写し")
    }

    fn shared(&self) -> PathBuf {
        self.data().join("共有の写し")
    }

    /// 写した設定の場所(入口と4ツール)
    fn settings(&self) -> [(&'static str, PathBuf); 5] {
        let local = self.local();
        [("portal", local.join("AllTools/data/user_settings.json")), ("nippou", local.join("NippouTool/runtime/user_config.json")), ("kanban", local.join("Roaming/KanbanSystem/config.json")),
         ("calendar", local.join("LineCalendar/data/settings.json")), ("inspection", local.join("InspectionSheetPrint/data/user_settings.json"))]
    }

    fn copy_file(&self, from: &Path, to: &Path) -> bool {
        // 中身だけを写す(読み取り専用の印は写さない)
        let done = std::fs::create_dir_all(to.parent().unwrap_or(to)).and_then(|()| std::io::copy(&mut std::fs::File::open(from)?, &mut std::fs::File::create(to)?));
        if let Err(e) = &done {
            (self.say)(&format!("  写せませんでした({}): {e}", from.display()));
        }
        done.is_ok()
    }

    fn copy_tree(&self, from: &Path, to: &Path) -> Result<(), String> {
        std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        for path in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?.flatten().map(|e| e.path()) {
            let name = file_name(&path);
            let skip = SKIP.contains(&name.as_str()) || SKIP_ENDS.iter().any(|e| name.ends_with(e)) || file_name(from) == "runtime" && name != RUNTIME_KEEP;
            if skip {
                continue;
            }
            if path.is_dir() { self.copy_tree(&path, &to.join(name))? } else { self.copy_file(&path, &to.join(name)); }
        }
        Ok(())
    }

    /// 手元の領域を写す。ふだんのツールが書いている最中でも、壊れた写しを使わない
    fn copy_local(&self, from: &Path, to: &Path) -> Result<(), String> {
        self.copy_tree(from, to)?;
        for db in walk(to).into_iter().filter(|p| ["sqlite3", "db"].contains(&ending(p).as_str())) {
            let origin = from.join(db.strip_prefix(to).unwrap_or(&db));
            let mut good = sound(&db);
            for _ in 0..4 {
                if good {
                    break;
                }
                std::thread::sleep(Duration::from_millis(500));
                for tail in ["", "-wal"] {
                    if with_suffix(&origin, tail).is_file() {
                        self.copy_file(&with_suffix(&origin, tail), &with_suffix(&db, tail));
                    }
                }
                good = sound(&db);
            }
            if !good {
                (self.say)(&format!("  注意: {} を写せませんでした。この写しは使わず、空から始めます", file_name(&db)));
                for tail in ["", "-wal", "-shm"] {
                    let _ = unlink(&with_suffix(&db, tail));
                }
            }
        }
        (self.say)(&format!("  写しました: {}", from.display()));
        Ok(())
    }

    /// 写す。前に写したものがあれば、そのまま使う
    pub fn prepare(&self) -> Result<(), String> {
        let (data, done) = (self.data(), self.data().join("写しました.txt"));
        if done.is_file() {
            (self.say)(&format!("前に写したものを使います: {}", data.display()));
            return Ok(());
        }
        if data.exists() {
            // 途中でやめた写し(この道具が作るフォルダだけ)
            std::fs::remove_dir_all(&data).map_err(|e| format!("{} を消せません: {e}", data.display()))?;
        }
        (self.say)("この PC の設定と手元のデータを写しています…");
        for (key, name) in PLACES {
            if !env(key).is_empty() || !env("LOCALAPPDATA").is_empty() {
                let from = home::local_root(key, name);
                if from.is_dir() {
                    self.copy_local(&from, &self.local().join(name))?;
                }
            }
        }
        if !env("APPDATA").is_empty() {
            let from = Path::new(&env("APPDATA")).join("KanbanSystem");
            if from.is_dir() {
                self.copy_local(&from, &self.local().join("Roaming").join("KanbanSystem"))?;
            }
        }
        (self.say)("共有のファイルを写しています(届かないときは少し時間がかかります)…");
        let mut all: BTreeMap<&str, Map<String, J>> = self.settings().iter().map(|(tool, path)| (*tool, read(path))).collect();
        self.fill(&mut all);
        let mut shares = Shares { trial: self, made: HashMap::new() };
        // 看板は、共有DBと同じフォルダーのこの2つも見る
        let board = source(text(&all["kanban"], "shared_db_path"));
        for near in [MASTER, "看板履歴.sqlite3"] {
            shares.file(&board.parent().unwrap_or(&board).join(near));
        }
        for (tool, path) in self.settings() {
            let out: Map<String, J> = all[tool].iter().map(|(key, value)| (key.clone(), self.rewrite(tool, key, value, &mut shares))).collect();
            write(&path, &out)?;
        }
        self.samples()?;
        std::fs::write(&done, "\u{feff}このフォルダは「試しに起動.bat」が作った写しです。消すと、次の起動で写し直します。\n").map_err(|e| format!("{}: {e}", done.display()))
    }

    /// 決めていない欄に、この PC がふだん見に行く所を入れる(このあと写しへ書き換える)
    fn fill(&self, all: &mut BTreeMap<&str, Map<String, J>>) {
        let usual = text(&read(&self.tool.join("config/app.json")), "shared_db_default").to_string();
        // 開発機では \ を区切りとして読む
        let fit = |t: String| if cfg!(windows) { t } else { t.replace('\\', "/") };
        let first = |list: &[&str]| list.iter().find(|t| !t.is_empty()).unwrap_or(&"").to_string();
        let home = if cfg!(windows) { env("USERPROFILE") } else { env("HOME") };
        let have = |all: &BTreeMap<&str, Map<String, J>>, tool: &str, key: &str| text(&all[tool], key).to_string();
        let plans: [(&str, &str, String, String); 9] = [
            ("portal", "shared_db_dir", env("ALLTOOLS_SHARED_DB_DIR"), usual.clone()),
            ("nippou", "access_dir", env("NIPPOU_ACCESS_DIR"), format!("{home}/NippouAccess")),
            ("nippou", "gw_reference_dir", env("NIPPOU_GW_REF_DIR"), format!("{home}/NippouGwRef")),
            ("nippou", "sound_dir", env("NIPPOU_SOUND_DIR"), format!("{home}/NippouApp/sounds")),
            ("nippou", "monthly_dir", env("NIPPOU_MONTHLY_DIR"), String::new()),
            ("kanban", "shared_db_path", String::new(), format!("{usual}\\看板マスタ.sqlite3")),
            ("calendar", "保存用DBフォルダ", env("CALENDAR_DATA_DB_DIR"), String::new()),
            ("calendar", "マスタDBフォルダ", env("CALENDAR_MASTER_DB_DIR"), String::new()),
            ("inspection", "root_folder", String::new(), text(&read(&self.tool.join("tools/inspection/config/inspection.json")), "root_folder").into()),
        ];
        for (tool, key, by_env, fallback) in plans {
            let value = first(&[&have(all, tool, key), &by_env, &fallback]);
            if let (Some(data), false) = (all.get_mut(tool), value.is_empty()) {
                data.insert(key.into(), fit(value).into());
            }
        }
        // 手元の DB は、写した手元の領域のもの
        if let Some(kanban) = all.get_mut("kanban") {
            kanban.remove("sqlite_path");
        }
    }

    /// 設定の中の道を、全部「試し用データ」の中へ向ける
    fn rewrite(&self, tool: &str, key: &str, value: &J, shares: &mut Shares) -> J {
        match (value, kind(tool, key)) {
            (J::String(t), Kind::Folder(endings, deep)) if is_path(t) => shares.folder(&source(t), endings, deep).display().to_string().into(),
            (J::String(t), Kind::File) if is_path(t) => shares.file(&source(t)).display().to_string().into(),
            _ => self.outward(tool, key, value),
        }
    }

    fn outward(&self, tool: &str, key: &str, value: &J) -> J {
        match value {
            J::String(t) if is_path(t) => {
                let folder = self.data().join("書き出し").join(format!("{tool}_{}", safe(key)));
                let _ = std::fs::create_dir_all(&folder);
                let from = source(t);
                if from.extension().is_some() { folder.join(file_name(&from)) } else { folder }.display().to_string().into()
            }
            J::Object(all) => all.iter().map(|(k, v)| (k.clone(), self.outward(tool, &format!("{key}_{k}"), v))).collect::<Map<_, _>>().into(),
            J::Array(all) => all.iter().map(|v| self.outward(tool, key, v)).collect(),
            other => other.clone(),
        }
    }

    /// 共有に届かず空のままの所へ、見本を置く(看板と点検表は、何か無いと画面を試せない)
    fn samples(&self) -> Result<(), String> {
        let sample = self.top.join("中身").join("見本データ");
        let now: HashMap<&str, Map<String, J>> = self.settings().iter().map(|(tool, path)| (*tool, read(path))).collect();
        let board = PathBuf::from(text(&now["kanban"], "shared_db_path"));
        if !board.exists() && sample.join("看板マスタ.sqlite3").is_file() {
            self.copy_file(&sample.join("看板マスタ.sqlite3"), &board);
            (self.say)("  見本を使います: 看板マスタ");
        }
        let sheets = PathBuf::from(text(&now["inspection"], "root_folder"));
        if walk(&sheets).is_empty() && sample.join("点検表").is_dir() {
            self.copy_tree(&sample.join("点検表"), &sheets)?;
            (self.say)("  見本を使います: 点検表(名前だけの空のファイル。印刷はできません)");
        }
        Ok(())
    }

    /// 試しの起動に渡す環境変数。[`PREFIXES`] で始まるものは、先に全部消すこと
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let (data, local, shared) = (self.data(), self.local(), self.shared());
        let show = |p: PathBuf| p.display().to_string();
        let mut out: Vec<_> = PLACES.iter().map(|(key, name)| (*key, show(local.join(name)))).collect();
        out.extend([("LOCALAPPDATA", show(local.clone())), ("APPDATA", show(local.join("Roaming"))), ("ALLTOOLS_ROOT", show(self.tool.clone())),
                    ("KANBAN_CONFIG", show(local.join("Roaming/KanbanSystem/config.json"))), ("WEBVIEW2_USER_DATA_FOLDER", show(data.join("窓")))]);
        // 設定を消したときの行き先も、共有ではなく写しの中
        out.extend(["ALLTOOLS_SHARED_DB_DIR", "NIPPOU_ACCESS_DIR", "NIPPOU_GW_REF_DIR", "NIPPOU_SOUND_DIR"].map(|key| (key, show(shared.clone()))));
        out.extend([("ALLTOOLS_DISTRIBUTION_DIR", "大設定"), ("NIPPOU_DIST_DIR", "日報"), ("KANBAN_DISTRIBUTION_DIR", "看板"), ("CALENDAR_DISTRIBUTION_DIR", "カレンダー"), ("INSPECTION_DISTRIBUTION_DIR", "点検表")]
            .map(|(key, name)| (key, show(data.join("配布設定").join(name)))));
        let quiet = env("ALLTOOLS_QUIET");
        out.extend((!quiet.is_empty()).then_some(("ALLTOOLS_QUIET", quiet)));
        out
    }
}

impl Shares<'_> {
    fn place(&mut self, from: &Path) -> (PathBuf, bool) {
        let key = pypath::fold(&from.display().to_string());
        if let Some(known) = self.made.get(&key) {
            return known.clone();
        }
        let name = file_name(from).chars().map(|c| if "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect::<String>();
        let name = match name.trim_matches([' ', '.', '_']) { "" => "共有", name => name }.to_string();
        let to = self.trial.shared().join(format!("{:02}_{name}", self.made.len() + 1));
        let _ = std::fs::create_dir_all(&to);
        let there = reach(from);
        (self.trial.say)(&format!("  共有: {}{}", from.display(), if there { "" } else { " … 届かないので写しません" }));
        self.made.insert(key, (to.clone(), there));
        (to, there)
    }

    fn folder(&mut self, from: &Path, endings: &[&str], deep: &str) -> PathBuf {
        let (to, there) = self.place(from);
        let mut room = (0, 0);
        if there && !self.fill(from, from, &to, endings, deep, &mut room) {
            (self.trial.say)(&format!("  注意: 多すぎるので、{MAX_FILES} 個(2GB)までで写すのを止めました: {}", from.display()));
        }
        to
    }

    /// 上限を超えたら偽
    fn fill(&self, top: &Path, here: &Path, to: &Path, endings: &[&str], deep: &str, room: &mut (usize, u64)) -> bool {
        let mut all: Vec<PathBuf> = std::fs::read_dir(here).into_iter().flatten().flatten().map(|e| e.path()).collect();
        all.sort();
        let (dirs, files): (Vec<_>, Vec<_>) = all.into_iter().partition(|p| p.is_dir());
        for path in files {
            let target = to.join(path.strip_prefix(top).unwrap_or(&path));
            if !endings.contains(&ending(&path).as_str()) || file_name(&path).starts_with("~$") || target.exists() {
                continue;
            }
            let Ok(meta) = path.metadata() else { continue };
            *room = (room.0 + 1, room.1 + meta.len());
            if room.0 > MAX_FILES || room.1 > MAX_BYTES {
                return false;
            }
            self.trial.copy_file(&path, &target);
        }
        dirs.iter().filter(|d| here != top || deep == "*" || file_name(d) == deep).all(|d| self.fill(top, d, to, endings, deep, room))
    }

    fn file(&mut self, from: &Path) -> PathBuf {
        let (to, there) = self.place(from.parent().unwrap_or(from));
        let to = to.join(file_name(from));
        if there && !to.exists() && reach(from) {
            self.trial.copy_file(from, &to);
        }
        to
    }
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).flat_map(|p| if p.is_dir() { walk(&p) } else { vec![p] }).collect()
}

/// 届くか。返事が無ければ、上限で諦める
fn reach(path: &Path) -> bool {
    let (tell, told) = std::sync::mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || tell.send(path.exists()));
    told.recv_timeout(REACH).unwrap_or(false)
}

fn sound(db: &Path) -> bool {
    rusqlite::Connection::open(db).and_then(|c| c.query_row("PRAGMA quick_check(1)", [], |r| r.get::<_, String>(0))).is_ok_and(|said| said == "ok")
}

fn text<'a>(data: &'a Map<String, J>, key: &str) -> &'a str {
    data.get(key).and_then(J::as_str).unwrap_or("")
}

fn read(path: &Path) -> Map<String, J> {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok()).unwrap_or_default()
}

fn write(path: &Path, data: &Map<String, J>) -> Result<(), String> {
    std::fs::create_dir_all(path.parent().unwrap_or(path)).and_then(|()| std::fs::write(path, serde_json::to_string_pretty(data).unwrap_or_default())).map_err(|e| format!("{}: {e}", path.display()))
}

/// 道の形をした値か
fn is_path(value: &str) -> bool {
    let t = value.trim_start();
    let t = t.strip_prefix('"').unwrap_or(t);
    let b = t.as_bytes();
    t.starts_with(['/', '~', '%']) || ["\\\\", "../", "..\\"].iter().any(|h| t.starts_with(h)) || b.len() > 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && [b'/', b'\\'].contains(&b[2])
}

/// 設定の値が指す所(`%名前%` と `~` を読み替える)
fn source(value: &str) -> PathBuf {
    let mut rest = value.trim().trim_matches('"');
    let mut out = String::new();
    while let Some((head, tail)) = rest.split_once('%') {
        out.push_str(head);
        match tail.split_once('%').and_then(|(name, after)| Some((std::env::var(name).ok()?, after))) {
            Some((found, after)) => {
                out.push_str(&found);
                rest = after;
            }
            None => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    match out.strip_prefix('~').filter(|t| t.is_empty() || t.starts_with(['/', '\\'])) {
        Some(tail) => PathBuf::from(env(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) + tail),
        None => out.into(),
    }
}

/// フォルダの名前に使えない字を `_` にする
fn safe(key: &str) -> String {
    let mut out = String::new();
    for c in key.chars() {
        let ok = c.is_ascii_alphanumeric() || c == '_' || matches!(c, 'ぁ'..='ん' | 'ァ'..='ヶ' | '一'..='龠' | 'ー');
        if ok || !out.ends_with('_') {
            out.push(if ok { c } else { '_' });
        }
    }
    out
}
