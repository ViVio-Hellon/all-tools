//! お願いそのもの: 読む・出す・解除する・起動してよいか・各 PC の様子

use std::path::PathBuf;

use serde_json::{json, Map, Value as J};
use sha1::{Digest, Sha1};

use super::{clock_text, fold, json_files, number, same_pc, span, Desk, State, FOLDER, MEMORY_KEEP_SEC, MEMORY_NAME, REQUEST_NAME, SPARED_NAME};
use crate::log;
use crate::pyjson::{dumps_sorted, py_eq, py_str, text_or_empty, truthy};
use crate::pyjson_read::loads;
use crate::pynum::strip;
use crate::pyos;
use crate::pystr::head;

const GRACE_MAX_SEC: f64 = 24.0 * 3600.0;

/// 断り。`reason` は画面が見分ける字
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub reason: &'static str,
    pub message: String,
}

fn no<T>(reason: &'static str, message: impl Into<String>) -> Result<T, Refused> {
    Err(Refused { reason, message: message.into() })
}

/// 出ている印か(手で書いたファイルも読む)
fn is_active(v: Option<&J>) -> bool {
    match v {
        Some(J::Bool(b)) => *b,
        Some(J::Number(n)) => n.as_f64() == Some(1.0),
        v => matches!(fold(v.unwrap_or(&J::Null)).as_str(), "true" | "1" | "yes" | "はい"),
    }
}

fn normalize(data: Map<String, J>, usual: f64) -> Map<String, J> {
    let mut out = data.clone();
    let given = out.get("id").map_or_else(String::new, text_or_empty);
    let id = if strip(&given).is_empty() {
        let hash = Sha1::digest(dumps_sorted(&J::Object(data)).as_bytes());
        format!("manual-{}", hash[..8].iter().map(|b| format!("{b:02x}")).collect::<String>())
    } else {
        given
    };
    out.insert("id".into(), json!(id));
    let grace = number(out.get("grace_sec"), usual);
    out.insert("grace_sec".into(), json!(if grace > 0.0 && grace <= GRACE_MAX_SEC { grace } else { usual }));
    out.insert("created_at".into(), json!(number(out.get("created_at"), 0.0)));
    for key in ["by_pc", "by_login", "reason", "by_app"] {
        let text = out.get(key).filter(|v| !v.is_null()).map_or_else(String::new, py_str);
        out.insert(key.into(), json!(text));
    }
    out
}

pub(super) fn who(req: &J) -> String {
    let or = |key: &str| Some(text_or_empty(&req[key])).filter(|t| !t.is_empty()).unwrap_or_else(|| "?".into());
    format!("{}({})", or("by_pc"), or("by_login"))
}

pub(super) fn why(req: &J) -> String {
    Some(text_or_empty(&req["reason"])).filter(|t| !t.is_empty()).unwrap_or_else(|| "更新のため".into())
}

pub(super) fn describe(req: &J) -> String {
    let when = clock_text(number(req.get("created_at"), 0.0), "%m/%d %H:%M").unwrap_or_else(|| "?".into());
    format!("{} が {when} に出しました: {}", who(req), why(req))
}

/// 各 PC の様子(入口の画面に出す)
#[derive(Debug, Default)]
pub struct Overview {
    pub available: bool,
    pub why: String,
    pub request: Option<J>,
    pub request_text: String,
    pub unreadable: String,
    pub pcs: Vec<J>,
    pub me_pc: String,
    pub folder: String,
    pub grace: f64,
}

impl Overview {
    pub fn to_json(&self) -> J {
        json!({"available": self.available, "why": self.why, "request": self.request, "request_text": self.request_text,
               "unreadable": self.unreadable, "pcs": self.pcs, "me_pc": self.me_pc, "folder": self.folder, "grace_sec": self.grace})
    }
}

impl Desk {
    /// 出ていなければ `None`。読めなければ理由
    pub fn read_request(&self, retry: bool) -> Result<Option<J>, String> {
        let data = self.read_json(&self.request_path()?, retry)?;
        Ok(data.filter(|d| is_active(d.get("active"))).map(|d| J::Object(normalize(d, self.times.grace))))
    }

    // --- この PC が止めないと決めたお願い ---

    fn spared_path(&self) -> PathBuf {
        self.alltools_local_root().join("runtime").join(SPARED_NAME)
    }

    fn spared(&self) -> Vec<String> {
        match pyos::read_text(&self.spared_path()).map_err(|_| ()).and_then(|t| loads(&t).map_err(|_| ())) {
            Ok(J::Object(o)) => super::texts(o.get("ids")),
            _ => vec![],
        }
    }

    pub fn spare(&self, id: &str) {
        let mut ids = self.spared();
        if !id.is_empty() && !ids.iter().any(|x| x == id) {
            ids.push(id.into());
            ids.drain(..ids.len().saturating_sub(20));
        }
        self.write_json(&self.spared_path(), &json!({"ids": ids, "saved_at": self.wall()}), true);
    }

    /// お願いを出した PC は止めない
    pub(super) fn exempt(&self, pc: &str, req: &J) -> bool {
        same_pc(&json!(pc), &req["by_pc"]) || (truthy(&req["id"]) && self.spared().contains(&py_str(&req["id"])))
    }

    // --- 最後に見たお願い(共有を読めないときの頼り) ---

    fn memory_path(&self) -> Option<PathBuf> {
        self.setup.local_root.as_ref().map(|b| b.join("runtime").join(MEMORY_NAME))
    }

    pub(super) fn remember(&self, req: Option<&J>) {
        let Some(path) = self.memory_path() else { return };
        match req {
            Some(req) => drop(self.write_json(&path, &json!({"request": req, "seen_at": self.wall()}), false)),
            None => if let Err(e) = pyos::unlink(&path) {
                log::debug(self.setup.log, &format!("最後に見たお願いを消せませんでした: {}", pyos::error_text(&e, &path)));
            },
        }
    }

    fn remembered(&self) -> Option<J> {
        let data = loads(&pyos::read_text(&self.memory_path()?).ok()?).ok()?;
        let seen = number(data.get("seen_at"), f64::NAN);
        let J::Object(req) = data.get("request")?.clone() else { return None };
        if seen.is_nan() || (self.wall() - seen).abs() > MEMORY_KEEP_SEC {
            return None;
        }
        Some(J::Object(normalize(req, self.times.grace)))
    }

    // --- 出す・解除する ---

    pub fn can_issue(&self, password_ok: bool, administrator: bool) -> Result<(), Refused> {
        if !password_ok {
            return no("wrong_password", "管理者パスワードが違います。");
        }
        if !administrator {
            let (pc, login) = self.identity();
            return no("not_administrator", format!("この端末({pc} / {login})のアクセス権限に Administrator がありません。\
                                                   管理者以外停止モードは Administrator の端末からだけ使えます。"));
        }
        match self.shared_root() {
            Err(why) => no("no_folder", format!("お願いを置く共有のフォルダを決められません: {why}")),
            Ok(root) if !root.is_dir() => no("no_folder", format!("共有DBの置き場所のフォルダに届きません: {}(お願いはそのフォルダに置きます)", root.display())),
            Ok(_) => Ok(()),
        }
    }

    pub fn issue(&self, password_ok: bool, administrator: bool, reason: &str) -> Result<String, Refused> {
        self.can_issue(password_ok, administrator)?;
        match self.read_request(true) {
            Err(why) => return no("unreadable", format!("いまのお願いを読めないので出しません(上書きしないため): {why}")),
            Ok(Some(now)) => return no("already_active", format!("もうお願いが出ています。{}", describe(&now))),
            Ok(None) => {}
        }
        let (pc, login) = self.identity();
        let reason = Some(head(strip(reason), 200)).filter(|t| !t.is_empty()).unwrap_or("更新のため");
        let data = json!({"active": true, "id": (self.fresh)(), "by_pc": pc, "by_login": login, "by_app": self.setup.app, "reason": reason,
                          "created_at": self.wall(), "grace_sec": self.times.grace, "version": self.setup.version});
        let path = self.request_path().unwrap_or_default();
        if !self.write_json(&path, &data, true) {
            return no("write_failed", format!("お願いを書けませんでした: {}", path.display()));
        }
        // ほかの管理者と同時に出したかもしれない。少し待って読み直す
        std::thread::sleep(std::time::Duration::from_secs_f64(self.times.settle.max(0.0)));
        if let Some(now) = self.read_request(true).unwrap_or(Some(data.clone())).filter(|r| r["id"] != data["id"]) {
            self.spare(&text_or_empty(&now["id"]));
            self.warn(&format!("管理者以外停止: ほかの管理者のお願いが先に出ていました(この PC は止めません): {}", describe(&now)));
            return no("already_active", format!("ほかの管理者のお願いが先に出ています(この PC は止めません)。{}", describe(&now)));
        }
        self.warn(&format!("管理者以外停止のお願いを出しました: {}", describe(&data)));
        self.forget_old_answers();
        Ok(format!("お願いを出しました。ほかの PC は保存していない入力・実行中の処理が無ければまもなく止まり、\
                    残っていても {}で強制で止まります。", span(self.times.grace)))
    }

    pub fn clear(&self, password_ok: bool, administrator: bool) -> Result<String, Refused> {
        self.can_issue(password_ok, administrator)?;
        let now = match self.read_request(true) {
            Err(why) => return no("unreadable", format!("いまのお願いを読めないので解除しません: {why}")),
            Ok(None) => return no("not_active", "お願いは出ていません。"),
            Ok(Some(now)) => now,
        };
        let (pc, login) = self.identity();
        let mut done = now.as_object().cloned().unwrap_or_default();
        done.extend([("active".into(), json!(false)), ("cleared_at".into(), json!(self.wall())), ("cleared_by_pc".into(), json!(pc)), ("cleared_by_login".into(), json!(login))]);
        let path = self.request_path().unwrap_or_default();
        if !self.write_json(&path, &J::Object(done), true) {
            return no("write_failed", format!("解除を書けませんでした: {}", path.display()));
        }
        self.warn(&format!("管理者以外停止を解除しました({pc} / {login})。ほかの PC も起動できます"));
        self.forget_old_answers();
        Ok("解除しました。ほかの PC も起動できます。".into())
    }

    /// 前のお願いへの答えと、古い知らせを片付ける
    fn forget_old_answers(&self) {
        let Ok(dir) = self.presence_dir() else { return };
        for path in json_files(&dir, "") {
            let Ok(Some(data)) = self.read_json(&path, false) else { continue };
            let old = self.wall() - number(data.get("beat_at"), 0.0) > self.times.stale * 10.0;
            if old || data.get("state").and_then(J::as_str).is_some_and(|s| s == "stopped" || s == "forced") {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    // --- 起動してよいか ---

    fn escape_hint(&self) -> String {
        let place = self.request_path().map_or_else(|_| format!("共有DBの置き場所の {FOLDER}\\{REQUEST_NAME}"), |p| p.display().to_string());
        format!("(管理者へ: お願いを出した PC で解除できないときは、{place} を別の名前に変えると解除できます)")
    }

    /// 起動を止める理由(止めないなら `None`)
    pub fn startup_block(&self) -> Option<String> {
        let (pc, _) = self.identity();
        let req = match self.read_request(true) {
            Err(why) => {
                let Some(last) = self.remembered().filter(|r| !self.exempt(&pc, r)) else {
                    self.warn(&format!("管理者以外停止のお願いを確かめられないまま起動します: {why}"));
                    return None;
                };
                self.warn(&format!("管理者以外停止のお願いを確かめられません。最後に見たお願いが出ていたので起動しません: {why}"));
                let memory = self.memory_path().unwrap_or_default();
                return Some(format!("管理者が更新のためツールを止めていました(管理者以外停止モード)。いまは共有のフォルダを読めないため、\
                                     解除されたかを確かめられません。共有に届くようになれば起動できます。\n{}\n読めない理由: {why}\
                                     \n急ぐときは、管理者に解除されたことを確かめてから、この PC の {} を消すと起動できます。", describe(&last), memory.display()));
            }
            Ok(req) => req,
        };
        self.remember(req.as_ref());
        let req = req?;
        let told = describe(&req);
        if self.exempt(&pc, &req) {
            self.info(&format!("管理者以外停止のお願いが出ていますが、お願いを出した PC なので起動します: {told}"));
            return None;
        }
        self.warn(&format!("管理者以外停止モード中のため起動しません: {told}"));
        Some(format!("管理者が更新のためツールを止めています(管理者以外停止モード)。更新が終わるまで起動できません。\n{told}\
                      \nしばらくしてから起動し直してください。\n{}", self.escape_hint()))
    }

    /// 外からの「止める」を断る理由(お願い中は、勝手に止めずに順番どおり止める)
    pub fn stop_refusal(&self) -> Option<String> {
        let req = self.read_request(true).ok()??;
        if self.exempt(&self.identity().0, &req) {
            return None;
        }
        Some(format!("管理者以外停止モード中のため、stop.bat(ランチャーの「全 PC で止める」)では止めません。解除してから使ってください({})", describe(&req)))
    }

    // --- 様子 ---

    pub fn overview(&self, full: bool) -> Overview {
        let (pc, _) = self.identity();
        let mut view = Overview { me_pc: pc.clone(), grace: self.times.grace, ..Overview::default() };
        let root = match self.shared_root() {
            Ok(root) => root,
            Err(why) => {
                view.why = format!("お願いを置く共有のフォルダを決められません: {why}");
                return view;
            }
        };
        view.folder = root.join(FOLDER).display().to_string();
        if !root.is_dir() {
            view.why = format!("共有DBの置き場所のフォルダに届きません: {}", root.display());
            return view;
        }
        view.available = true;
        match self.read_request(false) {
            Ok(req) => view.request = req,
            Err(why) => view.unreadable = format!("お願いのファイルを読めません: {why}"),
        }
        view.request_text = view.request.as_ref().map_or_else(String::new, describe);
        if full {
            let dir = self.presence_dir().unwrap_or_default();
            view.pcs = json_files(&dir, "").iter().filter_map(|path| match self.read_json(path, false) {
                Err(_) => Some(json!({"pc": path.file_stem().unwrap_or_default().to_string_lossy(), "state": "", "label": "読めません", "beat": "", "stale": true})),
                Ok(data) => self.pc_row(&data?, view.request.as_ref(), &pc),
            }).collect();
        }
        view
    }

    fn pc_row(&self, data: &Map<String, J>, req: Option<&J>, me: &str) -> Option<J> {
        let get = |key: &str| data.get(key).cloned().unwrap_or_else(|| json!(""));
        let state = data.get("state").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!("running"));
        let known = state.as_str().and_then(State::of);
        let beat = number(data.get("beat_at"), 0.0);
        let answered = req.is_some_and(|r| data.get("request_id").is_some_and(|d| py_eq(d, &r["id"])));
        let finished = known.is_some_and(State::finished);
        let stale = !finished && self.wall() - beat > self.times.stale;
        if finished && !answered {
            return None;
        }
        let mine = req.is_some_and(|r| same_pc(&get("pc"), &r["by_pc"]));
        let label = if mine {
            if same_pc(&get("pc"), &json!(me)) { "この PC がお願いを出しています(止める対象ではありません)" } else { "お願いを出した PC(止める対象ではありません)" }.into()
        } else if stale {
            "応答なし(知らせが途絶えています)".into()
        } else if req.is_some() && !answered {
            "まだお願いを受けていません".into()
        } else {
            known.map_or_else(|| py_str(&state), |k| k.label().into())
        };
        Some(json!({"pc": get("pc"), "login": get("login"), "app": get("app"), "kind": get("kind"), "version": get("version"), "state": state,
                    "label": label, "detail": get("detail"), "stale": stale, "beat": clock_text(beat, "%H:%M:%S").unwrap_or_default()}))
    }
}
