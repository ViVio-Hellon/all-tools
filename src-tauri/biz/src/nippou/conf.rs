//! 置き場所と、この端末の設定(元: `config.py` `app_config.py`)。どれも、使うたびに設定ファイルを読む(ほかの画面で変えたら、すぐ効く)

use std::path::{Path, PathBuf};

use serde_json::Value as J;

use super::sounds::{self, SOUND_OFF};
use crate::distribution::{self, Places};
use crate::pyjson::{py_str, truthy};
use crate::pynum::strip;
use crate::pyos::{abspath, file_name};
use crate::pypath::{normpath, path_text};
use crate::remote_stop::Env;
use crate::source_db::SUFFIXES;
use crate::user_settings::{self, Origin, Settings};

/// 場所の設定の鍵(並びも `config.PATH_KEYS` と同じ)
pub const PATH_KEYS: [&str; 24] = [
    "access_dir", "gw_reference_dir", "wip_master_dir", "coil_master_dir", "coil_master_file", "wip_master_dir_2", "material_master_dir", "transmission_master_dir", "sound_dir", "monthly_dir",
    "report_output_dir", "report_output_dir_2", "standard_time_output_dir", "access_db_filename", "line_target_file", "stop_reason_file", "vc_master_dir", "log_dir", "local_backup_dir",
    "flash_report_dir", "wip_master_2_lot_file", "wip_master_2_hiki_file", "wip_master_2_order_file", "wip_master_2_coil_file",
];
const LOT: &str = "SIKALOT.sqlite3";
const ORDER: &str = "SIKAODR.sqlite3";
const HIKI: &str = "SIKAHIKI.sqlite3";
const COIL: &str = "LS4LOT.sqlite3";
const VC: &str = "VC計算マスタ.sqlite3";
/// 前の名前
const OLDER: [(&str, &str); 5] = [("SIKALOT", "SIKALOTNOW"), ("SIKAODR", "SIKAODRNOW"), ("SIKAHIKI", "SIKAHIKINOW"), ("日報データ", "日報管理"), ("VC計算マスタ", "vc_master")];

pub const BACKUP_FOLDER: &str = "LocalBackup";
pub const BACKUP_FILE: &str = "日報入力データ.sqlite3";
/// 直の残りがこの分を切ったら催促・自動で確定
pub const WARN_MINUTES: i64 = 15;
pub const AUTO_MINUTES: i64 = 5;
pub const GRACE_MINUTES: i64 = 0;
pub const AUTOSAVE_SEC: i64 = 60;

pub struct Conf {
    /// 日報のフォルダ(`tools/nippou`)と、手元の領域
    pub app: PathBuf,
    pub local: PathBuf,
    home: PathBuf,
    env: Env,
    pub user: Settings,
    pub dist: Places,
}

/// `Path(base) / name`
fn slash(base: &Path, name: &str) -> PathBuf {
    path_text(&base.join(name).to_string_lossy()).into()
}
fn stem(name: &str) -> &str {
    Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or(name)
}

fn pick_source(dir: &Path, name: &str) -> PathBuf {
    let stem = stem(name);
    std::iter::once(stem).chain(OLDER.iter().filter(|(k, _)| *k == stem).map(|(_, v)| *v))
        .flat_map(|n| [".sqlite3", ".db"].map(|s| slash(dir, &format!("{n}{s}")))).find(|p| p.exists()).unwrap_or_else(|| slash(dir, name))
}
fn pick_wip(dir: &Path, name: &str) -> PathBuf {
    let picked = pick_source(dir, name);
    let suffix = picked.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy().to_lowercase()));
    if SUFFIXES.contains(&suffix.as_str()) { picked } else { picked.with_extension("sqlite3") }
}

impl Conf {
    /// `app` は日報のフォルダ、`home` はその人のフォルダ
    pub fn new(app: &Path, local: &Path, home: &Path, env: Env) -> Self {
        let named = |k: &str| env(k).map(|t| strip(&t).to_string()).filter(|t| !t.is_empty()).map(PathBuf::from);
        let file = named("NIPPOU_APP_DIR").unwrap_or_else(|| local.join("runtime")).join("user_config.json");
        Self {
            user: Settings::new(&file),
            dist: Places { launch_dir: app.into(), dist_dir: named("NIPPOU_DIST_DIR"), integrated_dir: named("ALLTOOLS_DISTRIBUTION_DIR"), terminal_sound_dir: local.join("data").join("音声") },
            app: app.into(), local: local.into(), home: home.into(), env,
        }
    }

    fn named(&self, key: &str) -> Option<PathBuf> {
        (self.env)(key).map(|t| strip(&t).to_string()).filter(|t| !t.is_empty()).map(|t| path_text(&t).into())
    }
    fn app_dir(&self) -> Option<PathBuf> {
        self.named("NIPPOU_APP_DIR")
    }

    /// 手元のデータのフォルダ
    pub fn app_home(&self) -> PathBuf {
        self.app_dir().unwrap_or_else(|| self.local.join("data"))
    }

    /// この端末の値 → 配布設定の値
    pub fn get(&self, key: &str) -> Option<J> {
        let data = self.user.load_all();
        let shared = if user_settings::is_set(data.get(key)) { None } else { distribution::value(&self.dist, key) };
        user_settings::get(key, &data, shared.as_ref()).cloned()
    }
    /// 字の設定。字でなければ空
    pub fn text(&self, key: &str) -> String {
        self.get(key).as_ref().and_then(J::as_str).map_or_else(String::new, |t| strip(t).into())
    }

    /// その設定がどこから来たか(`site` = 配布設定、`terminal` = この端末、空 = 決めていない)
    pub fn origin(&self, key: &str) -> &'static str {
        let (data, shared) = (self.user.load_all(), distribution::value(&self.dist, key));
        match user_settings::origin(data.get(key), shared.as_ref()) { Origin::None => "", Origin::Terminal => "terminal", Origin::Site => "site" }
    }

    /// 字の設定を、書いてあるとおりに(空白も残す)
    pub fn text_as_is(&self, key: &str) -> String {
        self.get(key).filter(truthy).as_ref().map_or_else(String::new, py_str)
    }
    /// この端末に覚える。覚えられたら true
    pub fn keep(&self, values: &[(&str, J)]) -> bool {
        self.try_keep(values).is_ok()
    }
    /// この端末に覚える。だめなら、そのわけ
    pub fn try_keep(&self, values: &[(&str, J)]) -> Result<(), String> {
        self.user.save_many(values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()).inspect_err(|e| crate::log::warn("nippou.user_settings", e))
    }

    pub fn expand(&self, text: &str) -> PathBuf {
        let home = text.strip_prefix('~').filter(|r| r.is_empty() || r.starts_with(['/', std::path::MAIN_SEPARATOR]));
        path_text(&home.map_or_else(|| text.to_string(), |rest| format!("{}{rest}", self.home.display()))).into()
    }
    /// 書かれた道を、実際に見に行く道にする。空なら None
    pub fn resolve(&self, text: &str) -> Option<PathBuf> {
        let t = Some(strip(text).trim_matches('"')).filter(|t| !t.is_empty())?;
        let path = self.expand(t);
        Some(if path.is_absolute() { path } else { slash(&self.app, &path.to_string_lossy()) })
    }
    pub fn is_relative(&self, text: &str) -> bool {
        let t = strip(text).trim_matches('"');
        !t.is_empty() && !self.expand(t).is_absolute()
    }
    fn set_dir(&self, key: &str) -> Option<PathBuf> {
        self.resolve(&self.text(key))
    }
    fn dir_or(&self, key: &str, env: &str, home: &[&str]) -> PathBuf {
        self.set_dir(key).unwrap_or_else(|| (self.env)(env).map_or_else(|| home.iter().fold(self.home.clone(), |p, n| p.join(n)), |t| path_text(&t).into()))
    }

    pub fn access_dir(&self) -> PathBuf {
        self.dir_or("access_dir", "NIPPOU_ACCESS_DIR", &["NippouAccess"])
    }
    /// 共有の置き場所が決めてあるか
    pub fn access_placed(&self) -> bool {
        !self.text("access_dir").is_empty() || (self.env)("NIPPOU_ACCESS_DIR").is_some_and(|t| !strip(&t).is_empty())
    }
    pub fn reference_dir(&self) -> PathBuf {
        self.dir_or("gw_reference_dir", "NIPPOU_GW_REF_DIR", &["NippouGwRef"])
    }
    fn in_reference(&self, key: &str) -> PathBuf {
        self.set_dir(key).unwrap_or_else(|| self.reference_dir())
    }
    pub fn monthly_dir(&self) -> PathBuf {
        self.set_dir("monthly_dir").or_else(|| self.named("NIPPOU_MONTHLY_DIR")).unwrap_or_else(|| self.access_dir().join("自動集計"))
    }
    pub fn sound_dir(&self) -> PathBuf {
        self.dir_or("sound_dir", "NIPPOU_SOUND_DIR", &["NippouApp", "sounds"])
    }
    /// 鳴らすファイルの名前。鳴らさないなら空
    pub fn sound_file(&self, key: &str) -> String {
        match self.text(&format!("sound_file_{key}")) {
            t if t == SOUND_OFF => String::new(),
            t if t.is_empty() => sounds::spec(key).map_or("", |s| s.default_file).into(),
            t => t,
        }
    }
    pub fn sound_path(&self, key: &str) -> Option<PathBuf> {
        Some(self.sound_file(key)).filter(|n| !n.is_empty()).map(|n| slash(&self.sound_dir(), &n))
    }

    pub fn wip_dir(&self) -> PathBuf {
        self.in_reference("wip_master_dir")
    }
    pub fn wip_dir2(&self) -> Option<PathBuf> {
        self.set_dir("wip_master_dir_2")
    }
    pub fn coil_dir(&self) -> PathBuf {
        self.set_dir("coil_master_dir").unwrap_or_else(|| self.wip_dir())
    }
    pub fn coil_name(&self) -> String {
        Some(self.text("coil_master_file")).filter(|t| !t.is_empty()).unwrap_or_else(|| COIL.into())
    }
    pub fn material_dir(&self) -> PathBuf {
        self.in_reference("material_master_dir")
    }
    /// 第2パスのファイルの名前
    pub fn wip2_name(&self, name: &str) -> String {
        let key = match name {
            LOT => "wip_master_2_lot_file",
            HIKI => "wip_master_2_hiki_file",
            ORDER => "wip_master_2_order_file",
            _ => "wip_master_2_coil_file",
        };
        let text = self.text(key);
        if !text.is_empty() { text } else if name == COIL { self.coil_name() } else { name.into() }
    }
    fn wip2_path(&self, name: &str) -> Option<PathBuf> {
        self.wip_dir2().map(|second| pick_wip(&second, &self.wip2_name(name)))
    }
    fn wip_paths(&self, name: &str) -> Vec<PathBuf> {
        let first = pick_wip(&self.wip_dir(), name);
        let second = self.wip2_path(name).filter(|p| *p != first);
        std::iter::once(first).chain(second).collect()
    }
    pub fn lot_paths(&self) -> Vec<PathBuf> {
        self.wip_paths(LOT)
    }
    pub fn order_paths(&self) -> Vec<PathBuf> {
        self.wip_paths(ORDER)
    }
    pub fn hiki_paths(&self) -> Vec<PathBuf> {
        self.wip_paths(HIKI)
    }
    pub fn coil_paths(&self) -> Vec<PathBuf> {
        let name = self.coil_name();
        let mut paths = vec![pick_wip(&self.coil_dir(), &name)];
        for more in [self.wip2_path(COIL), Some(pick_wip(&self.material_dir(), &name))].into_iter().flatten() {
            if !paths.contains(&more) {
                paths.push(more);
            }
        }
        paths
    }
    pub fn coil_path(&self) -> PathBuf {
        let mut paths = self.coil_paths();
        let at = paths.iter().position(|p| p.exists()).unwrap_or(0);
        paths.swap_remove(at)
    }

    pub fn transmission_dir(&self) -> PathBuf {
        self.in_reference("transmission_master_dir")
    }
    /// 場所の設定が、実際に指している所。使っていなければ `.`
    pub fn place_of(&self, key: &str) -> PathBuf {
        let second = |name: &str| self.wip2_path(name);
        match key {
            "access_dir" => Some(self.access_dir()),
            "gw_reference_dir" => Some(self.reference_dir()),
            "wip_master_dir" => Some(self.wip_dir()),
            "wip_master_dir_2" => self.wip_dir2(),
            "coil_master_dir" => Some(self.coil_dir()),
            "coil_master_file" => self.coil_paths().into_iter().next(),
            "material_master_dir" => Some(self.material_dir()),
            "transmission_master_dir" => Some(self.transmission_dir()),
            "sound_dir" => Some(self.sound_dir()),
            "monthly_dir" => Some(self.monthly_dir()),
            "report_output_dir" => Some(self.report_dir()),
            "report_output_dir_2" => self.report_dir2(),
            "standard_time_output_dir" => Some(self.standard_out_dir()),
            "vc_master_dir" => Some(self.vc_dir()),
            "log_dir" => Some(self.log_dir()),
            "local_backup_dir" => Some(self.backup_root()),
            "flash_report_dir" => self.flash_dir(),
            "access_db_filename" => Some(self.access_db()),
            "line_target_file" => Some(self.line_target()),
            "stop_reason_file" => Some(self.stop_reason_csv()),
            "wip_master_2_lot_file" => second(LOT),
            "wip_master_2_hiki_file" => second(HIKI),
            "wip_master_2_order_file" => second(ORDER),
            _ => second(COIL),
        }.unwrap_or_else(|| ".".into())
    }
    pub fn home(&self) -> &Path {
        &self.home
    }
    /// 参照マスタの写しの置き場所
    pub fn copies(&self) -> PathBuf {
        self.local.join("cache").join("source")
    }
    /// VC計算マスタの控え
    pub fn vc_snapshot(&self) -> PathBuf {
        self.app_home().join("cache").join("vc_master_snapshot.json")
    }
    /// 出力先を決めていないときの、集計CSV・印刷用HTMLの置き場所
    pub fn default_report_dir(&self) -> PathBuf {
        self.app_dir().map_or_else(|| self.local.join("work"), |d| d.join("reports"))
    }
    /// Access とのつなぎ方
    pub fn backend(&self) -> String {
        (self.env)("NIPPOU_ACCESS_BACKEND").unwrap_or_else(|| "vbscript".into())
    }

    /// 「伝送用ファイル」(停止内訳・直の時刻・アクセス権限)
    pub fn transmission(&self) -> PathBuf {
        pick_source(&self.transmission_dir(), "伝送用ファイル.sqlite3")
    }
    pub fn material(&self) -> PathBuf {
        pick_source(&self.material_dir(), "梱包資材マスタ.sqlite3")
    }
    pub fn vc_dir(&self) -> PathBuf {
        self.in_reference("vc_master_dir")
    }
    pub fn vc_master(&self) -> PathBuf {
        pick_source(&self.vc_dir(), VC)
    }
    pub fn vc_candidates(&self) -> Vec<PathBuf> {
        ["VC計算マスタ", "vc_master"].map(|n| self.vc_dir().join(format!("{n}.sqlite3"))).into()
    }

    pub fn sqlite_path(&self) -> PathBuf {
        self.app_home().join("nippou_local.sqlite3")
    }
    pub fn access_db_name(&self) -> String {
        Some(self.text("access_db_filename")).filter(|t| !t.is_empty()).unwrap_or_else(|| "日報データ.sqlite3".into())
    }
    pub fn access_db(&self) -> PathBuf {
        pick_source(&self.access_dir(), &self.access_db_name())
    }
    pub fn standard_db(&self) -> PathBuf {
        self.access_dir().join("標準作業時間.sqlite3")
    }

    fn set_file(&self, key: &str, name: &str) -> PathBuf {
        let text = self.text(key);
        if text.is_empty() {
            return self.reference_dir().join(name);
        }
        let given = self.expand(&text);
        if given.is_absolute() {
            given
        } else if given.components().count() > 1 {
            normpath(&abspath(&self.app.join(given)).to_string_lossy()).into()
        } else {
            slash(&self.reference_dir(), &given.to_string_lossy())
        }
    }
    pub fn line_target(&self) -> PathBuf {
        self.set_file("line_target_file", "ライン毎目標.csv")
    }
    pub fn stop_reason_csv(&self) -> PathBuf {
        self.set_file("stop_reason_file", "停止内訳.csv")
    }

    pub fn default_log_dir(&self) -> PathBuf {
        self.app_dir().unwrap_or_else(|| self.local.clone()).join("logs")
    }
    pub fn log_dir(&self) -> PathBuf {
        self.set_dir("log_dir").unwrap_or_else(|| self.default_log_dir())
    }
    pub fn report_dir(&self) -> PathBuf {
        self.set_dir("report_output_dir").unwrap_or_else(|| self.default_report_dir())
    }
    pub fn report_dir2(&self) -> Option<PathBuf> {
        self.set_dir("report_output_dir_2")
    }
    pub fn standard_out_dir(&self) -> PathBuf {
        self.set_dir("standard_time_output_dir").unwrap_or_else(|| self.report_dir())
    }
    pub fn backup_root(&self) -> PathBuf {
        self.set_dir("local_backup_dir").unwrap_or_else(|| self.access_dir()).join(BACKUP_FOLDER)
    }
    pub fn flash_dir(&self) -> Option<PathBuf> {
        self.set_dir("flash_report_dir")
    }
    /// 集計CSVの置き場所(1つ目・2つ目)
    pub fn summary_dirs(&self) -> Vec<PathBuf> {
        let first = self.report_dir();
        let second = self.report_dir2().filter(|d| *d != first);
        std::iter::once(first).chain(second).collect()
    }
}

/// 音声フォルダの中の音。読めなければ理由
pub fn sound_files(conf: &Conf) -> (Vec<String>, String) {
    let dir = conf.sound_dir();
    match std::fs::read_dir(&dir) {
        Ok(all) => {
            let mut names: Vec<String> = all.flatten().map(|f| f.path()).filter(|p| p.is_file()).map(|p| file_name(&p)).filter(|n| sounds::is_audio(n)).collect();
            names.sort();
            names.sort_by_key(|n| crate::pystr::casefold(n));
            (names, String::new())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (vec![], format!("音声フォルダがありません: {}", dir.display())),
        Err(e) => (vec![], format!("音声フォルダを読めません: {} ({})", dir.display(), crate::pyos::error_text(&e, &dir))),
    }
}
/// 聞いてみる音
pub fn sound_named(conf: &Conf, name: &str) -> Option<PathBuf> {
    sounds::is_audio(name).then(|| conf.sound_dir().join(strip(name))).filter(|p| p.is_file())
}
/// いま鳴らせる音の鍵
pub fn playable(conf: &Conf) -> Vec<&'static str> {
    sounds::SOUNDS.iter().filter(|s| conf.sound_path(s.key).is_some_and(|p| sounds::known_suffix(&file_name(&p)) && p.is_file())).map(|s| s.key).collect()
}
