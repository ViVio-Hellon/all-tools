//! 配布設定(大設定の分と、4ツールの分をまとめたファイル)。元: `portal/distribution.py`

use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{json, Map, Value as J};

use super::catalog::{Catalog, Tool};
use super::guide::local_time;
use super::settings::{self, present, Settings};
use super::{Exported, Kept, Stop};
use crate::admin_password::{self, ITERATIONS};
use crate::log;
use crate::pyjson::{dumps_indent, py_eq, py_str, text_or_empty, truthy};
use crate::pyjson_read::{decode, loads, without_bom};
use crate::pyos;
use crate::pypath::confirmed_missing;
use crate::pystr::head;
use crate::remote_stop::{Clock, Env};

const NAME: &str = "portal.distribution";
const FILE: &str = "日報複合ツール.json";
const OLD_FILE: &str = "統合ツール.json";
const README: &str = "はじめに読む.txt";
const FOLDER: &str = "配布設定";
const TOOL_FILE: &str = "設定.json";
const SOUNDS: &str = "音";
const ITEMS: [(&str, &str); 3] =
    [(settings::SHARED_DIR, "共有の DB のフォルダ"), (settings::SHARED_NAME, "共有の DB のファイル名"), (settings::ADMIN_PASSWORD, "管理者パスワード")];
const FROM_DIST: &str = "distribution_values";
const NOTHING: &str = "書き出せる設定がありません(置き場所も管理者パスワードも既定のままです。配った先も既定で動くので、配布設定は要りません)。";

fn label(key: &str) -> &'static str {
    ITEMS.iter().find(|(k, _)| *k == key).map_or("", |(_, l)| l)
}

/// したことの答え
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub ok: bool,
    pub message: String,
    pub reason: String,
    applied: Vec<String>,
}

fn failed(reason: &str, message: String) -> Outcome {
    Outcome { message, reason: reason.into(), ..Outcome::default() }
}

/// 読めた配布設定
struct Bundle {
    settings: Map<String, J>,
    made: Made,
}

/// いつ・どこで・どの版で作ったか
#[derive(Default)]
struct Made {
    at: String,
    on: String,
    version: String,
}

impl Made {
    fn of(data: &Map<String, J>, version: String) -> Self {
        let text = |key: &str| data.get(key).map_or_else(String::new, py_str);
        Self { at: text("created_at"), on: text("created_on"), version }
    }

    fn to_json(&self) -> Map<String, J> {
        Map::from_iter([("created_at".to_string(), json!(self.at)), ("created_on".into(), json!(self.on)), ("version".into(), json!(self.version))])
    }
}

pub struct Ship {
    pub root: PathBuf,
    pub name: String,
    pub version: String,
    pub settings: Arc<Settings>,
    pub catalog: Arc<Catalog>,
    pub env: Env,
    pub clock: Clock,
    pub salt: Arc<dyn Fn() -> [u8; 16] + Send + Sync>,
    pub export: Arc<dyn Fn(&Tool) -> Exported + Send + Sync>,
}

/// 無いなら `None`。あるのに読めないなら理由(**無いのとは違う**)
fn read_json(path: &Path) -> Result<Option<J>, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound && confirmed_missing(path) => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => return Err(format!("{} に届きません: {}", path.display(), pyos::open_text(&e, path))),
        Err(e) => return Err(format!("{} を読めません: {}", path.display(), pyos::open_text(&e, path))),
    };
    decode(&bytes).and_then(|t| loads(without_bom(t))).map(Some).map_err(|why| format!("{} の中身が壊れています: {why}", path.display()))
}

/// 並べて比べられる時刻の字
fn stamp(text: &str) -> String {
    let digits: String = text.chars().filter(|c| c.is_numeric()).collect();
    if digits.chars().count() < 8 { String::new() } else { format!("{:0<14}", head(&digits, 14)) }
}

fn show(key: &str, v: &J) -> String {
    if key.to_lowercase().contains("password") || key.contains("パスワード") {
        return "(設定済み)".into();
    }
    match v {
        J::Bool(b) => if *b { "する" } else { "しない" }.into(),
        v => py_str(v),
    }
}

fn labels(data: &Map<String, J>) -> impl Fn(&str) -> String + '_ {
    let given = data.get("labels").and_then(J::as_object);
    move |key| given.and_then(|l| l.get(key)).map_or_else(|| key.to_string(), py_str)
}

fn has_settings(data: &J) -> Option<&Map<String, J>> {
    data.as_object().filter(|o| o.get("settings").is_some_and(J::is_object))
}

fn remove_dir(dir: &Path) -> Result<(), String> {
    std::fs::remove_dir_all(dir).map_err(|e| pyos::error_text(&e, dir))
}

impl Ship {
    fn folder(&self) -> PathBuf {
        let own = (self.env)("ALLTOOLS_DISTRIBUTION_DIR").map(|t| crate::pynum::strip(&t).to_string()).filter(|t| !t.is_empty());
        own.map_or_else(|| self.root.join(FOLDER), |t| pyos::plain(&t))
    }

    fn now(&self) -> String {
        local_time((self.clock.wall)()).format("%Y/%m/%d %H:%M:%S").to_string()
    }

    fn pc(&self) -> String {
        super::desk::me(&self.env).pc
    }

    /// 読むファイル(前の名前のものも読む)。届かなければ理由
    fn source(&self) -> Result<Option<PathBuf>, String> {
        for path in [FILE, OLD_FILE].map(|n| self.folder().join(n)) {
            match std::fs::metadata(&path) {
                Ok(_) => return Ok(Some(path)),
                Err(e) if e.kind() == ErrorKind::NotFound && confirmed_missing(&path) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => return Err(format!("{} に届きません(配布設定のフォルダを読めません)", path.display())),
                Err(e) => return Err(format!("{} を読めません: {}", path.display(), pyos::error_text(&e, &path))),
            }
        }
        Ok(None)
    }

    fn read(&self) -> Option<Bundle> {
        let path = match self.source() {
            Ok(path) => path?,
            Err(why) => {
                log::warn(NAME, &format!("配布設定を読めませんでした(次の起動で読み直します): {why}"));
                return None;
            }
        };
        let data = match read_json(&path) {
            Ok(data) => data?,
            Err(why) => {
                log::warn(NAME, &format!("配布設定を読めませんでした: {why}"));
                return None;
            }
        };
        let Some(data) = has_settings(&data).filter(|d| d.get("format").is_some_and(|f| py_eq(f, &json!(1)))) else {
            log::warn(NAME, &format!("配布設定の形が違うため読みません: {}", path.display()));
            return None;
        };
        let given = data["settings"].as_object().into_iter().flatten();
        let settings: Map<String, J> = given.filter(|(k, v)| !label(k).is_empty() && present(Some(v))).map(|(k, v)| (k.clone(), v.clone())).collect();
        let version = data.get("version").map_or_else(String::new, py_str);
        (!settings.is_empty()).then(|| Bundle { settings, made: Made::of(data, version) })
    }

    fn whole(&self) -> Result<Map<String, J>, String> {
        Ok(read_json(&self.folder().join(FILE))?.and_then(|d| d.as_object().cloned()).unwrap_or_default())
    }

    fn existing_tools(&self) -> Result<Map<String, J>, String> {
        Ok(self.whole()?.get("tools").and_then(J::as_object).cloned().unwrap_or_default())
    }

    // --- 4ツールの分の一覧 ---

    fn tool_settings(&self, whole: &Map<String, J>, portal_at: &str) -> Vec<J> {
        let tools = whole.get("tools").and_then(J::as_object);
        self.catalog.tools.iter().map(|tool| {
            let folder = tool.dir.join(FOLDER);
            let found = read_json(&folder.join(TOOL_FILE)).ok().flatten();
            let own = found.as_ref().and_then(has_settings);
            let entry = tools.and_then(|t| has_settings(t.get(&tool.id)?));
            let at = |d: &Map<String, J>| stamp(&d.get("created_at").map_or_else(String::new, text_or_empty));
            let (using, data) = match (own, entry) {
                (Some(o), Some(e)) if at(o) < at(e) => ("integrated", entry),
                (Some(_), _) => ("folder", own),
                (None, Some(_)) => ("integrated", entry),
                (None, None) => ("", None),
            };
            let dir = pyos::file_name(&tool.dir);
            let version = |d: &Map<String, J>| ["version", "app_version"].iter().filter_map(|k| d.get(*k)).find(|v| truthy(v)).map_or_else(String::new, py_str);
            let made_of = |d: &Map<String, J>| Made::of(d, version(d));
            let made = data.map_or_else(Made::default, made_of);
            let (mut contents, mut notes) = (vec![], vec![]);
            if let Some(data) = data {
                let label = labels(data);
                contents = data["settings"].as_object().into_iter().flatten().map(|(k, v)| json!({"key": k, "label": label(k), "value": show(k, v)})).collect();
                if let Some((o, e)) = own.zip(entry).filter(|(o, e)| !py_eq(&o["settings"], &e["settings"])) {
                    let (newer, other) = if using == "folder" { ("ツールのフォルダ", e) } else { ("まとめたファイル", o) };
                    let other = made_of(other).at;
                    notes.push(format!("ツールのフォルダとまとめたファイルの両方にあり、中身が違います。作った時刻が新しい{newer}のほうを使います(もう一方は 作成 {})",
                                       if other.is_empty() { "?" } else { &other }));
                }
                if !portal_at.is_empty() && !stamp(&made.at).is_empty() && stamp(&made.at) < stamp(portal_at) {
                    notes.push(format!("大設定の書き出し({portal_at})より古いものです(配る前に、まとめて書き出し直すか中身を確かめてください)"));
                }
                let now = tool.version();
                if !made.version.is_empty() && !now.is_empty() && made.version != now {
                    notes.push(format!("作った版は VER{}(いまは VER{now})", made.version));
                }
            }
            let sounds = std::fs::read_dir(folder.join(SOUNDS)).into_iter().flatten().flatten().filter(|f| f.path().is_file()).count();
            if sounds > 0 {
                notes.push(format!("音声ファイル {sounds}件は、まとめたファイルには入りません。tools\\{dir}\\{FOLDER}\\{SOUNDS} のまま配ります(scripts\\make_dist.bat が入れます)"));
            }
            let use_label = match using {
                "folder" => format!("ツールのフォルダ(tools\\{dir}\\{FOLDER})"),
                "integrated" => format!("まとめたファイル({FOLDER}\\{FILE})"),
                _ => String::new(),
            };
            json!({"id": tool.id, "title": tool.title, "path": folder.display().to_string(), "exists": data.is_some(), "use": using, "use_label": use_label,
                   "in_folder": own.is_some(), "in_file": entry.is_some(), "created_at": made.at, "created_on": made.on, "version": made.version, "contents": contents, "notes": notes})
        }).collect()
    }

    /// 大設定の「配布設定」に出すもの
    pub fn summary(&self) -> J {
        let bundle = self.read();
        let applied = self.settings.load().get(settings::DISTRIBUTION_APPLIED).and_then(|a| a.get("at").cloned()).unwrap_or_else(|| json!(""));
        let whole = self.whole().unwrap_or_default();
        let at = whole.get("created_at").map_or_else(String::new, py_str);
        let made = bundle.as_ref().map_or_else(|| Made::default().to_json(), |b| b.made.to_json());
        let contents: Vec<J> = bundle.iter().flat_map(|b| &b.settings).map(|(k, v)| json!({"label": label(k), "value": self.shown(k, v)})).collect();
        let mut out = json!({"exists": bundle.is_some(), "path": self.folder().display().to_string(), "applied_at": applied, "contents": contents, "file_exists": !whole.is_empty(),
                             "file_created_at": at, "tools": self.tool_settings(&whole, &at)});
        out.as_object_mut().into_iter().for_each(|o| o.extend(made.clone()));
        out
    }

    fn shown(&self, key: &str, v: &J) -> String {
        if key == settings::ADMIN_PASSWORD { "(設定済み)".into() } else { py_str(v) }
    }

    // --- 書き出す・消す ---

    /// `tools` は、まとめて入れる4ツールの分(無ければ、いま入っている分を残す)
    pub fn export(&self, tools: Option<Map<String, J>>) -> Kept<Outcome> {
        let current = self.settings.checked()?;
        let (have, usual): (Vec<_>, Vec<_>) = ITEMS.into_iter().partition(|(k, _)| present(current.get(*k)));
        let settings: Map<String, J> = have.iter().map(|(k, _)| (k.to_string(), current[*k].clone())).collect();
        let given = tools.is_some();
        let keep = match tools {
            Some(tools) => tools,
            None => match self.existing_tools() {
                Ok(tools) => tools,
                Err(why) => {
                    log::warn(NAME, &format!("配布設定を書き出しません(いまのファイルを読めない): {why}"));
                    return Ok(failed("failed", format!("いまの配布設定を読めないため、書き出しませんでした(書き出すと、まとめて入れた4ツールの分が消えます): {why}")));
                }
            },
        };
        if settings.is_empty() && (!given || keep.is_empty()) {
            return Ok(failed("nothing", NOTHING.into()));
        }
        let target = self.folder();
        let at = self.now();
        let mut meta = json!({"format": 1, "created_at": at, "created_on": self.pc(), "version": self.version, "settings": settings});
        if !keep.is_empty() {
            meta["tools"] = J::Object(keep.clone());
        }
        if let Err(why) = self.place(&target, &meta) {
            return Ok(failed("failed", format!("{} に書けませんでした: {why}", target.display())));
        }
        if settings.is_empty() {
            log::info(NAME, &format!("配布設定に4ツールの分だけ入れました(大設定の分は既定のまま): {}", keep.keys().cloned().collect::<Vec<_>>().join(", ")));
            return Ok(failed("nothing", NOTHING.into()));
        }
        self.settings.update(settings::one(settings::DISTRIBUTION_APPLIED, json!({"at": at})))?;
        let names: Vec<String> = have.iter().map(|(_, l)| l.to_string()).collect();
        let mut message = format!("配布設定を書き出しました({}項目: {})。一式のフォルダの直下の「{}」に入っています。配るときは scripts\\make_dist.bat で配布用フォルダを\
                                   作ってください(このフォルダも入ります)。", names.len(), names.join("・"), pyos::file_name(&target));
        if !usual.is_empty() {
            message += &format!(" 既定のままなので入れていないもの: {}。", usual.iter().map(|(_, l)| *l).collect::<Vec<_>>().join("・"));
        }
        let folder: Vec<char> = settings.get(settings::SHARED_DIR).map_or_else(String::new, py_str).chars().take(2).collect();
        if matches!(folder[..], [drive, ':'] if drive.is_alphabetic()) {
            message += " 注意: 共有の DB のフォルダがドライブ文字(Z:\\ など)で書かれています。PC ごとに割り当てが違うことがあるので、\\\\サーバ名\\共有 の形をおすすめします。";
        }
        log::info(NAME, &format!("配布設定を書き出しました: {}", names.join(", ")));
        Ok(Outcome { ok: true, message, reason: String::new(), applied: names })
    }

    /// 隣に作ってから入れ替える
    fn place(&self, target: &Path, meta: &J) -> Result<(), String> {
        let staging = target.with_file_name(pyos::file_name(target) + ".作成中");
        let _ = std::fs::remove_dir_all(&staging);
        let put = || -> Result<(), String> {
            pyos::make_dirs(&staging)?;
            for (name, text) in [(FILE, pyos::os_text(&dumps_indent(meta, 2)).to_string()), (README, format!("\u{feff}{}", self.readme(meta).replace('\n', "\r\n")))] {
                let path = staging.join(name);
                std::fs::write(&path, text).map_err(|e| pyos::open_text(&e, &path))?;
            }
            if target.exists() {
                remove_dir(target)?;
            }
            std::fs::rename(&staging, target).map_err(|e| pyos::error_text(&e, &staging))
        };
        put().inspect_err(|_| drop(std::fs::remove_dir_all(&staging)))
    }

    fn readme(&self, meta: &J) -> String {
        let text = |v: &J| py_str(v);
        let mut lines = vec![format!("{} 配布設定", self.name), String::new(), format!("作成: {}({} / VER{})", text(&meta["created_at"]), text(&meta["created_on"]), text(&meta["version"])),
                             String::new(), "このフォルダに入っているもの".into()];
        lines.extend(meta["settings"].as_object().into_iter().flatten().map(|(k, v)| format!("  {}: {}", label(k), self.shown(k, v))));
        if let Some(tools) = meta["tools"].as_object().filter(|t| !t.is_empty()) {
            lines.extend([String::new(), "4ツールの配布設定(大設定の「4ツールの分もまとめて書き出す」で入れたもの)".into()]);
            for (id, data) in tools {
                let Some(data) = data.as_object() else { continue };
                let label = labels(data);
                let names: Vec<String> = data.get("settings").and_then(J::as_object).into_iter().flatten().map(|(k, _)| label(k)).collect();
                lines.push(format!("  {id}: {}(作成 {})", names.join("・"), data.get("created_at").map_or_else(|| "?".into(), py_str)));
            }
            lines.extend(["  各ツールは、ツールのフォルダ(tools\\<ツール>\\配布設定)のものと、ここにある分の", "  作った時刻が新しいほうを読みます。日報の音声ファイルはここには入りません",
                          "  (tools\\nippou\\配布設定\\音 のまま配ります)。"].map(String::from));
        }
        lines.extend(["", "配った先で起きること", "  起動したときにこのフォルダを読み込みます。", "  その端末にすでにある設定は、読み込みません(上書きしない)。",
                      "  揃えたいときは、大設定の「配布設定」→「読み込み直す」。", "", "管理者パスワードは撹拌した値が入っています(ここから値は読めません)。",
                      "日報複合ツール.json は手で書き換えず、大設定から書き出し直してください。", ""].map(String::from));
        lines.join("\n")
    }

    /// 4ツールにも書き出させて、1つにまとめる
    pub fn export_all(&self) -> J {
        let mut results: Vec<Row> = self.catalog.tools.iter().map(|t| Row::of(t, (self.export)(t))).collect();
        let (mut tools, mut unread): (Map<String, J>, Vec<(&Tool, String)>) = Default::default();
        for tool in &self.catalog.tools {
            match read_json(&tool.dir.join(FOLDER).join(TOOL_FILE)) {
                Ok(data) => tools.extend(data.filter(|d| has_settings(d).is_some()).map(|d| (tool.id.clone(), d))),
                Err(why) => unread.push((tool, why)),
            }
        }
        let mut refused = None;
        if !unread.is_empty() {
            let before = self.existing_tools().unwrap_or_else(|why| {
                refused = Some(failed("failed", format!("いまの配布設定を読めないため、書き出しませんでした: {why}")));
                Map::new()
            });
            for (tool, why) in &unread {
                log::warn(NAME, &format!("まとめて書き出す: {} の配布設定を読めないので、前の分を残します: {why}", tool.id));
                tools.extend(before.get(&tool.id).map(|old| (tool.id.clone(), old.clone())));
            }
        }
        let titles: Vec<&str> = self.catalog.tools.iter().filter(|t| tools.contains_key(&t.id)).map(|t| t.title.as_str()).collect();
        let titles = titles.join("・");
        let own = refused.unwrap_or_else(|| self.export(Some(tools)).unwrap_or_else(|e| failed("failed", e.text().into())));
        let mut portal = Row::of(&self.catalog.portal, Exported { ok: own.ok, message: own.message, reason: own.reason, applied: own.applied, kept: vec![] });
        for (tool, why) in &unread {
            if let Some(row) = results.iter_mut().find(|r| r.id == tool.id) {
                row.line += &format!("。ツールのフォルダの配布設定を読めなかったので、まとめたファイルには前の分を残しました({why})");
            }
        }
        if !titles.is_empty() {
            portal.line += &format!("。4ツールの分({titles})も {FOLDER}\\{FILE} にまとめました");
        }
        results.insert(0, portal);
        for r in &results {
            log::info(NAME, &format!("まとめて書き出す: {} → {}({})", r.title, r.state, r.done.message));
        }
        let count = |state: &str| results.iter().filter(|r| r.state == state).count();
        let (done, usual, bad) = (count("done"), count("nothing"), count("failed"));
        let mut message = format!("配布設定をまとめて書き出しました(書き出した {done}・既定のままで要らない {usual}・書き出せなかった {bad})。");
        if bad > 0 {
            message += " 書き出せなかったものは、下の結果の理由を見て直し、もう一度押してください。";
        } else if done > 0 {
            message += " 配るときは scripts\\make_dist.bat で配布用フォルダを作ってください(書き出したものが全部入ります)。";
        }
        json!({"ok": bad == 0, "message": message, "results": results.iter().map(Row::to_json).collect::<J>()})
    }

    pub fn remove(&self) -> Outcome {
        let target = self.folder();
        if target.exists() {
            if let Err(why) = remove_dir(&target) {
                return failed("failed", format!("消せませんでした: {why}"));
            }
        }
        log::info(NAME, "配布設定を消しました");
        Outcome { ok: true, message: "配布設定を消しました。この端末の設定はそのままです。".into(), ..Outcome::default() }
    }

    // --- 読み込む ---

    /// この端末に入れる。(入れたもの, すでにあったので入れなかったもの)
    fn apply(&self, bundle: &Bundle, overwrite: bool) -> Kept<(Vec<String>, Vec<String>)> {
        let current = self.settings.checked()?;
        let came = current.get(FROM_DIST).and_then(J::as_object).cloned().unwrap_or_default();
        let (mut values, mut applied, mut kept) = (Map::new(), vec![], vec![]);
        for (key, value) in &bundle.settings {
            let mine = current.get(key);
            let held = present(mine) && !overwrite;
            let mine = mine.unwrap_or(&J::Null);
            if held {
                if !py_eq(mine, value) && !came.get(key).is_some_and(|c| py_eq(c, mine)) {
                    kept.push(label(key).to_string()); // この端末で決めた違う値
                }
                if py_eq(mine, value) || !came.get(key).is_some_and(|c| py_eq(c, mine)) {
                    continue;
                }
            }
            let mut value = value.clone();
            if key == settings::ADMIN_PASSWORD && !py_str(&value).starts_with("pbkdf2$") {
                if held && admin_password::matches(&py_str(&value), &py_str(mine)) {
                    continue;
                }
                value = json!(admin_password::encode(&py_str(&value), &(self.salt)(), ITERATIONS));
            }
            values.insert(key.clone(), value);
            applied.push(label(key).to_string());
        }
        let mut now = came.clone();
        now.retain(|k, v| py_eq(values.get(k).or_else(|| current.get(k)).unwrap_or(&J::Null), v));
        now.extend(values.clone());
        if !values.is_empty() {
            values.insert(settings::DISTRIBUTION_APPLIED.into(), json!({"at": self.now()}));
        }
        if !py_eq(&J::Object(now.clone()), &J::Object(came)) {
            values.insert(FROM_DIST.into(), J::Object(now));
        }
        if !values.is_empty() {
            self.settings.update(values)?;
        }
        Ok((applied, kept))
    }

    /// 起動のとき(失敗しても起動は続ける)
    pub fn apply_on_start(&self) {
        let Some(bundle) = self.read() else { return };
        match self.apply(&bundle, false) {
            Err(e) => log::warn(NAME, &format!("配布設定を読み込めませんでした: {}", e.text())),
            Ok((applied, kept)) if !applied.is_empty() => log::info(NAME, &format!("配布設定を読み込みました: {}(すでにあったので読まなかったもの: {})", applied.join(", "),
                                                                                   if kept.is_empty() { "なし".into() } else { kept.join(", ") })),
            Ok(_) => {}
        }
    }

    pub fn reapply(&self) -> Kept<Outcome> {
        let Some(bundle) = self.read() else {
            let why = self.source().and_then(|p| p.map_or(Ok(None), |p| read_json(&p))).err();
            return Ok(why.map_or_else(|| failed("missing", "配布設定が置かれていません。".into()), |why| failed("failed", format!("配布設定を読めませんでした: {why}"))));
        };
        let (applied, _) = self.apply(&bundle, true)?;
        log::info(NAME, &format!("配布設定を読み込み直しました: {}", applied.join(", ")));
        Ok(Outcome { ok: true, message: format!("配布設定を読み込み直しました({}項目)", applied.len()), reason: String::new(), applied })
    }
}

/// まとめて書き出した結果の1行
struct Row {
    id: String,
    title: String,
    state: &'static str,
    line: String,
    done: Exported,
}

impl Row {
    fn of(tool: &Tool, done: Exported) -> Self {
        let (state, line) = if done.ok {
            let mut line = if done.applied.is_empty() { "書き出しました".to_string() } else { format!("書き出しました({}項目: {})", done.applied.len(), done.applied.join("・")) };
            if !done.kept.is_empty() {
                line += &format!("。{}はそのまま残しました", done.kept.join("・"));
            }
            ("done", line)
        } else if done.reason == "nothing" {
            ("nothing", "既定のままなので要りません(この端末で変えた設定がありません。配った先も既定で動きます)".into())
        } else {
            ("failed", format!("書き出せませんでした: {}", done.message))
        };
        Self { id: tool.id.clone(), title: tool.title.clone(), state, line, done }
    }

    fn to_json(&self) -> J {
        json!({"id": self.id, "title": self.title, "state": self.state, "line": self.line, "message": self.done.message, "reason": self.done.reason, "applied": self.done.applied, "kept": self.done.kept})
    }
}

/// 思わぬ失敗を、断りの文に
impl From<String> for Stop {
    fn from(why: String) -> Self {
        Stop::Broken(why)
    }
}
