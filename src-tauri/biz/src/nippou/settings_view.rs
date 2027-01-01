//! 設定の画面の値(元: `presenters/settings.py`)

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use super::conf::{playable, sound_files, AUTO_MINUTES, WARN_MINUTES};
use super::files::{self, FileView};
use super::front::{held, Nippou};
use super::masters::{goal_text, csv_targets, Problem, Targets, TARGET_TABLE};
use super::sounds::{SOUNDS, SOUND_OFF};
use super::storage::{self, each, TEXTS};
use super::text;
use crate::access_bridge::is_sqlite;
use crate::admin_password;
use crate::connection::file_state;
use crate::distribution;
use crate::line_names::{self, DEFINITIONS, LINE_NAMES, NUMBERS};
use crate::log;
use crate::pyjson::{py_str, truthy};
use crate::pynum::strip;
use crate::pyos::file_name;
use crate::pypath::{normcase, parent_text, path_text};
use crate::user_settings::{is_set, Values};

pub(super) const NAME: &str = "nippou.presenters.settings";
const MARU: &str = "中板";

/// 場所の設定の1つ(画面に出す形)
pub(super) fn fields() -> impl Iterator<Item = &'static J> {
    each(&TEXTS, "fields")
}
pub(super) fn field_label(key: &str) -> &'static str {
    fields().find(|f| f["key"] == key).map_or("", |f| text(f, "label"))
}
fn on(field: &J, name: &str) -> bool {
    field[name] == true
}
fn setting_label(key: &str) -> String {
    TEXTS["labels"][key].as_str().unwrap_or(key).into()
}
fn stored_text(stored: &Values, key: &str) -> String {
    stored.get(key).and_then(J::as_str).map_or_else(String::new, |t| strip(t).into())
}
fn problem_rows(all: &[Problem]) -> Vec<J> {
    all.iter().filter(|p| p.line_no > 0).map(|p| json!({"line_no": p.line_no, "text": p.text, "reason": p.reason})).collect()
}
fn plain(value: Option<f64>) -> String {
    value.map_or_else(String::new, goal_text)
}

/// 「出していない」ときの説明
fn off_text(field: &J) -> &'static str {
    if on(field, "second") { "(使っていません ── 2つ目の置き場所を決めると使います)" } else { "(使っていません ── 1つ目だけに出します)" }
}

/// ドライブ文字で書いてあれば、その文字
fn drive(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let letter = chars.next().filter(char::is_ascii_alphabetic)?;
    (chars.next() == Some(':') && matches!(chars.next(), Some('/' | '\\'))).then(|| letter.to_ascii_uppercase())
}
fn bare_name(text: &str) -> bool {
    let value = strip(text).trim_matches('"');
    !value.is_empty() && !value.contains(['/', '\\']) && drive(&format!("{value}\\")).is_none()
}

/// (面, 文)
type Trouble = (String, String);

impl Nippou {
    /// 場所の設定ぜんぶ
    fn path_views(&self, now: chrono::NaiveDateTime) -> Vec<J> {
        let (conf, stored) = (&self.conf, self.conf.user.load_all());
        fields().map(|f| {
            let key = text(f, "key");
            let (mut value, place, fixed) = (stored_text(&stored, key), conf.place_of(key), !text(f, "fixed").is_empty());
            let (is_file, reads) = (on(f, "file") && !fixed, on(f, "read"));
            if fixed && !value.is_empty() {
                value = parent_text(&path_text(&value));
            }
            let looking = if fixed || reads { "ファイル" } else if is_file { "置き場所のフォルダ" } else { "フォルダ" };
            let empty = f["empty"].as_str();
            let mut v = json!({"key": key, "label": f["label"], "note": f["note"], "value": value, "resolved": off_text(f), "is_default": true, "from_site": false, "is_relative": false, "exists": false, "protected": true, "is_file": false,
                "tab": f["tab"], "looking_for": "フォルダ", "found_text": "", "missing_text": "", "off": true, "empty_text": "", "unreadable": false, "error": "", "checked_at": ""});
            let mut set = |more: J| if let (Some(v), J::Object(more)) = (v.as_object_mut(), more) { v.extend(more) };
            if on(f, "second") && conf.wip_dir2().is_none() {
                set(json!({"is_file": true, "empty_text": empty.unwrap_or("")}));
                return v;
            }
            if on(f, "off") && value.is_empty() {
                set(json!({"empty_text": "空なら出しません"}));
                return v;
            }
            let looked = if is_file && !reads { PathBuf::from(parent_text(&place.to_string_lossy())) } else { place.clone() };
            let (exists, error) = match file_state(&looked) {
                Ok(there) => (there, String::new()),
                Err(e) => {
                    log::warn(NAME, &format!("参照パス {} を確かめられませんでした(数秒後に確かめ直します): {e}", text(f, "label")));
                    (false, e.to_string())
                }
            };
            set(json!({
                "resolved": place.display().to_string(), "is_default": value.is_empty(), "from_site": conf.origin(key) == "site", "is_relative": !is_file && conf.is_relative(&value), "exists": exists, "is_file": is_file,
                "looking_for": looking, "found_text": format!("この{looking}はあります"), "missing_text": format!("この{looking}がありません"), "off": false, "empty_text": empty.unwrap_or("既定を使います"),
                "unreadable": !error.is_empty(), "error": error, "checked_at": now.format("%H:%M:%S").to_string()}));
            v
        }).collect()
    }

    /// 困りごと
    fn troubles(paths: &[J], files: &[FileView]) -> Vec<Trouble> {
        let optional = |v: &J| fields().any(|f| f["key"] == v["key"] && on(f, "optional"));
        let mut out: Vec<Trouble> = paths.iter().filter(|v| !optional(v) && v["off"] == false && v["exists"] == false)
            .map(|v| (text(v, "tab").into(), format!("{}: {}({})", text(v, "label"), text(v, "missing_text"), text(v, "resolved")))).collect();
        for v in files {
            let (label, made_later) = (text(&v.about, "label"), v.is_write_target() && v.writable || TEXTS["created_on_use"].as_array().is_some_and(|all| all.iter().any(|k| k == v.key())));
            let told = if v.unreadable {
                format!("{label} をいま確かめられません: {}", v.error)
            } else if !v.exists && made_later {
                continue;
            } else if !v.exists {
                format!("{label} がありません: {}", v.shown())
            } else if !v.readable {
                format!("{label} を読めません: {}", v.error)
            } else {
                continue;
            };
            out.push((text(&TEXTS["file_tab"], v.key()).into(), told));
        }
        out
    }

    // ---------------------------------------------------------------- 音
    fn sound_views(&self, files: &[String]) -> Vec<J> {
        let (conf, ready) = (&self.conf, playable(&self.conf));
        SOUNDS.iter().map(|s| {
            let (now, path, mut names) = (conf.sound_file(s.key), conf.sound_path(s.key), files.to_vec());
            for more in [s.default_file, &now] {
                if !more.is_empty() && !names.iter().any(|n| n == more) {
                    names.push(more.into());
                }
            }
            let mut options = vec![json!({"value": SOUND_OFF, "label": "鳴らさない", "selected": now.is_empty()})];
            options.extend(names.iter().map(|n| {
                let notes: Vec<&str> = [(n == s.default_file, "既定"), (!files.contains(n), "フォルダにありません")].into_iter().filter(|(yes, _)| *yes).map(|(_, t)| t).collect();
                json!({"value": n, "label": if notes.is_empty() { n.clone() } else { format!("{n}({})", notes.join("・")) }, "selected": *n == now})
            }));
            let (label, when) = s.texts(WARN_MINUTES, AUTO_MINUTES);
            json!({"key": s.key, "label": label, "message": s.message, "when": when, "setting_key": format!("sound_file_{}", s.key), "file": now, "off": now.is_empty(), "default_file": s.default_file, "is_default": now == s.default_file,
                "path": path.map_or_else(String::new, |p| p.display().to_string()), "exists": ready.contains(&s.key), "options": options})
        }).collect()
    }

    // ---------------------------------------------------------------- この端末のライン・権限
    fn line_view(&self) -> J {
        let (line, sub) = { let w = held(&self.work); (w.terminal_line.clone(), w.terminal_sub.clone()) };
        let remembered = self.conf.get("terminal_line").is_some_and(|v| truthy(&v));
        let applied = line_names::upgrade_key(&self.conf.text_as_is("access_rights_line"));
        let origin = if !remembered { "" } else if applied == (if sub.is_empty() { line.clone() } else { format!("{line}:{sub}") }) { "access" } else { "manual" };
        json!({"current": line, "current_official": line_names::label(&line, &sub), "choices": DEFINITIONS.iter().map(|d| json!({"code": d.official, "official": d.official})).collect::<Vec<_>>(), "maru_sub": sub, "maru_choices": NUMBERS,
            "maru_official": MARU, "is_maru": line == MARU, "remembered": remembered, "origin": origin, "access": self.access_view()})
    }
    pub(super) fn access_view(&self) -> J {
        let mut v = self.rights.current(&self.me).json();
        v["last_applied"] = self.conf.text_as_is("access_rights_line").into();
        v["line_names"] = DEFINITIONS.iter().map(|d| json!({"official": if d.numbered { format!("{0}1〜{0}7(ラインNO を続けて)", d.official) } else { d.official.into() }, "old": d.old})).collect();
        v
    }

    // ---------------------------------------------------------------- 目標・停止内訳
    pub(super) fn target_view(&self) -> J {
        let (csv, master) = (csv_targets(&self.conf.line_target()), self.desk.masters.master_targets(&self.conf, &self.copier));
        let all = master.clone().under(csv.clone());
        let known: Vec<(&str, Option<f64>)> = LINE_NAMES.iter().map(|n| (*n, all.of(n))).collect();
        let rows: Vec<J> = known.iter().map(|(name, value)| json!({"line": name, "target": value, "text": plain(*value), "origin": if value.is_some() { all.origin_of(name) } else { "" }, "master_text": plain(master.of(name)), "csv_text": plain(csv.of(name))})).collect();
        let unknown: Vec<J> = all.values.iter().zip(&all.origins).filter(|((n, _), _)| !LINE_NAMES.contains(&n.as_str()))
            .map(|((n, v), (_, from))| json!({"line": n, "target": v, "text": plain(Some(*v).filter(|v| *v != 0.0)), "origin": from})).collect();
        let exists = !csv.source.is_empty() && Path::new(&csv.source).is_file();
        let whole = |t: &Targets| t.problems.iter().find(|p| p.line_no == 0).map_or_else(String::new, |p| p.reason.clone());
        let from = |name: &str| rows.iter().filter(|r| r["origin"] == name).count();
        json!({"source": csv.source, "setting_key": "line_target_file", "exists": exists, "count": known.iter().filter(|k| k.1.is_some()).count(), "csv_count": from("CSV"), "master_count": from("マスタ"), "rows": rows, "unknown": unknown,
            "error": if exists { whole(&csv) } else { String::new() }, "master_error": whole(&master), "problems": problem_rows(&csv.problems), "master_problems": problem_rows(&master.problems),
            "master": self.conf.material().display().to_string(), "master_table": TARGET_TABLE})
    }

    pub(super) fn stop_view(&self) -> J {
        let src = self.desk.masters.stops(&self.conf, &self.copier, true);
        let groups: Vec<J> = each(&TEXTS, "stop_groups").enumerate().map(|(i, about)| {
            let mut one = about.clone();
            let reasons: Vec<J> = src.reasons[i].iter().filter(|r| !r.code.is_empty()).map(|r| json!({"code": r.code, "label": r.label, "shown": if r.label.is_empty() { "(名前なし)" } else { &r.label }})).collect();
            let error = src.master_errors.iter().find(|(n, _)| *n == text(about, "category")).map_or("", |e| e.1.as_str());
            one["origin"] = src.origins[i].into();
            one["reasons"] = reasons.into();
            one["csv_count"] = src.csv_rows[i].into();
            one["master_count"] = src.master[i].iter().filter(|r| !r.code.is_empty()).count().into();
            one["master_error"] = error.into();
            one
        }).collect();
        let of = |skipped: bool| csv_problems(&src.problems, skipped);
        json!({"source": src.csv_path, "setting_key": "stop_reason_file", "exists": src.csv_exists, "error": src.csv_error, "count": groups.iter().map(|g| g["reasons"].as_array().map_or(0, Vec::len)).sum::<usize>(),
            "csv_count": groups.iter().filter(|g| g["origin"] == "CSV").count(), "groups": groups, "problems": of(true), "warnings": of(false), "master": self.conf.transmission().display().to_string()})
    }

    // ---------------------------------------------------------------- 配布設定
    /// 配ると困ること
    fn dist_warnings(&self, values: &Values) -> Vec<J> {
        let (mut out, set) = (Vec::new(), |k: &str| is_set(values.get(k)));
        let mut add = |level: &str, text: String| out.push(json!({"level": level, "text": text}));
        if !set("access_dir") {
            add("alert", "「共有の日報管理のパス」が決まっていません ── このまま配ると、共有へ保存が各端末の中(利用者フォルダの下)へ書かれ、共有には何も届きません。".into());
        }
        if !set("gw_reference_dir") {
            add("alert", "「参照用マスタの参照パス」が決まっていません ── 各端末でGW計算・停止理由・作業者・直の時刻が読めません。".into());
        }
        let home = normcase(&path_text(&self.conf.home().to_string_lossy()));
        for f in fields() {
            let key = text(f, "key");
            let Some(given) = values.get(key).filter(|v| is_set(Some(v))).and_then(J::as_str) else { continue };
            if on(f, "name_only") && bare_name(given) {
                continue;
            }
            let Some(place) = self.conf.resolve(given) else { continue };
            let (label, at) = (setting_label(key), normcase(&place.to_string_lossy()));
            if Path::new(&at).starts_with(&home) {
                add("warn", format!("「{label}」がこの端末の利用者フォルダの下({})を指しています ── 配る先では、その端末の中の別のフォルダになります(ログイン名が同じでも、中身は端末ごとに別で共有されません)。", place.display()));
            } else if let Some(letter) = drive(strip(given).trim_matches('"')).filter(|c| *c != 'C') {
                add("warn", format!("「{label}」はドライブ文字 {letter}: で書いてあります ── 配る先の端末でも同じ文字で割り当てられている必要があります(\\\\サーバ\\共有 の形なら端末に依りません)。"));
            }
        }
        if !set("report_output_dir") {
            add("info", "集計CSV・印刷用HTMLは各端末の中へ出ます(出力パスが既定のまま)。".into());
        }
        if !set(admin_password::KEY) {
            add("info", "管理者パスワードは既定(VBA版と同じ)のままです。".into());
        }
        out
    }

    fn dist_view(&self) -> J {
        let stored = self.conf.user.load_all();
        let mut v = distribution::summary(&self.conf.dist, &stored);
        for row in v["items"].as_array_mut().into_iter().flatten() {
            let keys = distribution::setting_keys(text(row, "key"));
            let values: Vec<String> = keys.iter().filter_map(|k| stored.get(*k)).filter(|x| is_set(Some(x))).map(py_str).collect();
            row["value"] = if !values.is_empty() && row["key"] == admin_password::KEY { "(設定済み)".into() } else { values.join("・").into() };
        }
        let given = v.as_object_mut().and_then(|o| o.shift_remove("settings"));
        let looked = match given {
            Some(J::Object(mut inside)) if v["exists"] == true => {
                if v["has_password"] == true {
                    inside.insert(admin_password::KEY.into(), "(設定済み)".into());
                }
                inside
            }
            _ => stored.into_iter().filter(|(k, _)| distribution::known(k)).collect(),
        };
        v["warnings"] = self.dist_warnings(&looked).into();
        v
    }

    // ---------------------------------------------------------------- 全部
    pub(super) fn settings_state(&self, now: chrono::NaiveDateTime) -> J {
        let (paths, files) = (self.path_views(now), files::views(&self.conf, &self.copier, now));
        let (names, problem) = sound_files(&self.conf);
        let troubles = Self::troubles(&paths, &files);
        let (mut badges, mut by_tab): (Map<String, J>, Map<String, J>) = Default::default();
        for (tab, told) in troubles.iter().filter(|t| !t.0.is_empty()) {
            if let J::Array(all) = by_tab.entry(tab).or_insert_with(|| json!([])) {
                all.push(told.as_str().into());
            }
        }
        for (tab, all) in &by_tab {
            badges.insert(tab.clone(), json!({"level": "ng", "text": format!("{}件", all.as_array().map_or(0, Vec::len))}));
        }
        let (dest, copies) = (self.conf.access_db(), self.conf.copies());
        let _ = std::fs::create_dir_all(&copies);
        let stem = Path::new(&self.conf.access_db_name()).file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
        let renamed = |want: bool| DEFINITIONS.iter().filter(move |d| (d.old != d.official) == want);
        json!({
            "path_map": paths.iter().map(|p| (text(p, "key").to_string(), p.clone())).collect::<Map<_, _>>(), "paths": paths, "files": files.iter().map(FileView::json).collect::<Vec<_>>(),
            "sound_folder": {"dir": self.conf.sound_dir().display().to_string(), "files": names, "error": problem}, "sounds": self.sound_views(&names),
            "admin_custom": self.conf.get(admin_password::KEY).is_some_and(|v| is_set(Some(&v))), "admin_origin": self.conf.origin(admin_password::KEY), "admin_min_length": admin_password::MIN_LENGTH,
            "distribution": self.dist_view(), "cache_dir": copies.display().to_string(), "line_targets": self.target_view(), "stop_reasons": self.stop_view(), "storage": storage::view(&self.conf), "line": self.line_view(),
            "line_rename": {"renamed": renamed(true).map(|d| json!({"old": d.old, "official": d.official})).collect::<Vec<_>>(), "same_name": renamed(false).map(|d| d.official).collect::<Vec<_>>(), "kinds": TEXTS["rename_kinds"],
                "path": dest.display().to_string(), "path_label": field_label("access_dir")},
            "accdb_copy": {"source": dest.with_file_name(format!("{stem}.accdb")).display().to_string(), "dest": dest.display().to_string(), "dest_sqlite": is_sqlite(&dest), "kinds": TEXTS["copy_kinds"], "path_label": field_label("access_dir")},
            "problems": troubles.iter().map(|t| &t.1).collect::<Vec<_>>(), "tabs": TEXTS["tabs"], "default_tab": TEXTS["default_tab"], "tab_badges": badges, "tab_problems": by_tab})
    }

    /// この端末にある音(配布設定へ写す分)と、無かった名前
    pub(super) fn own_sounds(&self) -> (Vec<PathBuf>, Vec<String>) {
        let (mut seen, mut found, mut missing) = (Vec::new(), Vec::new(), Vec::new());
        for path in SOUNDS.iter().filter_map(|s| self.conf.sound_path(s.key)) {
            let name = file_name(&path);
            if seen.contains(&name) {
                continue;
            }
            if path.is_file() { found.push(path) } else { missing.push(name.clone()) }
            seen.push(name);
        }
        (found, missing)
    }
}

pub(super) fn csv_problems(all: &[nippou_core::stops::CsvProblem], skipped: bool) -> Vec<J> {
    all.iter().filter(|p| p.skipped == skipped).map(|p| json!({"line_no": p.line, "text": p.text, "reason": p.reason, "level": if skipped { "skip" } else { "warn" }})).collect()
}
