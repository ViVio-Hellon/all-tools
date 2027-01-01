//! GW計算・VC計算・マスタ編集の鍵・テストモードの道。元: `app/routes/gw.py` `vc.py` `master.py` `removal.py`

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value as J};

use super::agg_doors::safe_name;
use super::doors::{refuse, refuse_at, say, Out, Req, Way};
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::store::Done;
use super::test_mode::{who_text, Note, BAND};
use super::vc::TONES;
use super::{gw, text, vc};
use crate::admin_password::{self, FIRST};
use crate::http::Answer;
use crate::log;
use crate::pyjson::{text_or_empty, truthy};
use crate::pyos::file_name;
use crate::user_settings::is_set;
use crate::distribution;

const GW: &str = "nippou.app.routes.gw";
const VC: &str = "nippou.app.routes.vc";
const MASTER: &str = "nippou.app.routes.master";
const REMOVAL: &str = "nippou.app.routes.removal";
const FOLDER: &str = "GW計算記録";
const QUICK: &str = "quick";

const SIZES: [(&str, &str, &str); 3] = [("thickness_mm", "板厚", "mm"), ("width_mm", "板幅", "mm"), ("length_mm", "板丈", "mm")];
const PACKS: [(&str, &str, &str); 5] = [("count", "梱包締枚数", "枚"), ("vertical_bands", "縦バンド本数", "本(2本まで)"), ("horizontal_bands", "横バンド本数", "本"), ("pack_height_mm", "梱包高さ(パレット含)", "mm"), ("pallet_weight_kg", "パレット+蓋の重量", "kg")];
const MATERIALS: [(&str, &str); 7] = [("dunplate", "ダンプレート"), ("outer_paper", "外装紙"), ("interleaf", "合紙"), ("band", "バンド"), ("poly_sheet", "ポリシート"), ("angle", "縦バンドアングル"), ("hardboard", "ハードボード")];
pub(super) const FORMATS: [(&str, &str); 3] = [("csv", "CSV(Excel で開ける)"), ("jsonl", "JSON Lines(ほかの仕組みで読むとき)"), ("both", "両方")];
/// (鍵, 名前, 説明)
const TABS: [(&str, &str, &str); 4] = [
    ("calc", "計算", "肉厚から VC長さと、定尺ごとの枚数を出す"), (QUICK, "早見表", "肉厚 → 長さの表(計算と同じ式)。印刷できる"), ("coil", "コイル・平板", "コイル・平板の重量・長さ(3D・グラフ・計算書)"),
    ("settings", "設定", "マスタの置き場所・早見表のマスをまとめて作る(管理者)"),
];
const NAME_NOTES: [&str; 2] = ["このツールの名前。あれば、こちらを使います", "vc-calculator が作る名前。上が無いときに使います"];

pub(super) const WAYS: &[Way] = &[
    ("GET", "/gw", Nippou::gw_page),
    ("GET", "/gw/records", Nippou::gw_records),
    ("GET", "/report/gw", |me, req| {
        let asked: Map<String, J> = req.ask.query.iter().rev().map(|(k, v)| (k.clone(), v.as_str().into())).collect();
        Ok(Answer::html(text(&me.gw(req, "print", J::Object(asked))?["body"], "html").to_string()))
    }),
    ("GET", "/api/gw/master", |me, req| me.gw(req, "stamp", json!({})).map(|got| passed(&got))),
    ("POST", "/api/gw/calculate", |me, req| me.gw(req, "calculate", J::Object(req.body())).map(|got| passed(&got))),
    ("POST", "/api/gw/lot", |me, req| me.gw(req, "lot", J::Object(req.body())).map(|got| passed(&got))),
    ("POST", "/api/gw/order", |me, req| me.gw(req, "order", J::Object(req.body())).map(|got| passed(&got))),
    ("GET", "/vc", Nippou::vc_page),
    ("GET", "/api/vc/state", |me, req| me.vc(req, "state", json!({})).map(|got| passed(&got))),
    ("POST", "/api/vc/select", |me, req| me.vc_fields(req, "select")),
    ("POST", "/api/vc/inside", |me, req| me.vc_fields(req, "inside")),
    ("POST", "/api/vc/run", |me, req| me.vc_fields(req, "run")),
    ("GET", "/api/vc/quick", |me, req| Ok(say(200, &me.vc_quick(req)?))),
    ("GET", "/api/vc/settings", |me, req| {
        let got = me.vc_quick(req)?;
        Ok(say(200, &json!({"place": me.vc_place(), "grid": got["grid"], "master": got["master"]})))
    }),
    ("POST", "/api/vc/quick-grid", |me, req| me.vc_write(req, "quick-grid", "早見表のマスを足す")),
    ("POST", "/api/vc/quick-block", |me, req| me.vc_write(req, "quick-block", "早見表に品種を足す")),
    ("POST", "/api/vc/quick-block/delete", |me, req| me.vc_write(req, "quick-block/delete", "早見表の枠を消す")),
    ("POST", "/api/vc/quick-block/source", |me, req| me.vc_write(req, "quick-block/source", "長さの出し方を変える")),
    ("POST", "/api/vc/quick-cells/delete", |me, req| me.vc_write(req, "quick-cells/delete", "早見表のマスを消す")),
    ("POST", "/api/vc/product/delete", |me, req| me.vc_write(req, "product/delete", "VC品種を消す")),
    ("POST", "/api/master/unlock", Nippou::master_unlock),
    ("GET", "/api/test-mode", |me, _| Ok(say(200, &held(&me.test).json()))),
    ("POST", "/api/test-mode", Nippou::test_switch),
];

/// 部品の答えを、そのまま返す
fn passed(got: &J) -> Answer {
    say(got["status"].as_u64().unwrap_or(200) as u16, &got["body"])
}
fn shown(all: Vec<PathBuf>) -> Vec<String> {
    all.iter().map(|p| p.display().to_string()).collect()
}
/// ファイル名に使える PC の名前
fn plain_pc(name: &str) -> String {
    let (mut out, mut gap) = (String::new(), false);
    for c in name.chars() {
        let bad = r#"\/:*?"<>|"#.contains(c) || c.is_whitespace();
        if !bad || !gap {
            out.push(if bad { '_' } else { c });
        }
        gap = bad;
    }
    let out = out.trim_matches('_');
    if out.is_empty() { "PC".into() } else { out.into() }
}

impl Nippou {
    // ---------------------------------------------------------------- 鍵
    /// 管理者パスワードと合うか。設定を読めなければ、そのわけ
    pub(super) fn key_fits(&self, password: &str) -> Result<bool, String> {
        let mine = self.conf.user.load_checked()?.get(admin_password::KEY).cloned();
        let set = if is_set(mine.as_ref()) { mine } else { distribution::value(&self.conf.dist, admin_password::KEY) };
        let set = set.as_ref().and_then(J::as_str).filter(|t| !t.trim().is_empty());
        Ok(admin_password::verify(password, set, FIRST))
    }
    /// 鍵を確かめる。開かなければ、断りの答え
    pub(super) fn key_asked(&self, req: &Req, from: &str, what: &str, failed: &str) -> Option<Answer> {
        match self.key_fits(&req.body().get("password").map_or_else(String::new, crate::pyjson::py_str)) {
            Ok(true) => None,
            Ok(false) => {
                log::warn(from, &format!("{failed}の認証に失敗しました"));
                Some(refuse_at(403, "bad_password", "パスワードが違います", "password"))
            }
            Err(why) => Some(key_unread(from, what, &why)),
        }
    }
    pub(super) fn unlocked(&self) -> bool {
        let work = held(&self.work);
        work.master_edit || work.admin
    }

    fn master_unlock(&self, req: &Req) -> Out {
        if !req.body().get("enable").is_some_and(truthy) {
            held(&self.work).master_edit = false;
            return Ok(say(200, &json!({"unlocked": false, "message": "編集を閉じました"})));
        }
        if let Some(no) = self.key_asked(req, MASTER, "マスタ編集", "マスタ編集") {
            return Ok(no);
        }
        held(&self.work).master_edit = true;
        button("master_edit_on", "", "");
        Ok(say(200, &json!({"unlocked": true, "message": "編集を許可しました。直したら共有に届きます。"})))
    }

    // ---------------------------------------------------------------- テストモード
    fn test_switch(&self, req: &Req) -> Out {
        let on = req.body().get("enable").is_some_and(truthy);
        if on {
            if let Some(no) = self.key_asked(req, REMOVAL, "テストモード", "テストモード") {
                return Ok(no);
            }
        }
        let (pc, login) = (&self.me.pc, &self.me.login);
        let (note, mut body) = {
            let mut state = held(&self.test);
            let note = if on { state.enter(pc, login, req.now) } else { state.leave("抜ける釦") };
            (note, state.json())
        };
        if let Some(Note { message, action, since }) = note {
            let who = who_text(pc, login);
            self.diary.note(&format!("{message}({who})"), json!({"where": who, "action": action, "since": since}), req.asked());
        }
        button(if on { "test_mode_on" } else { "test_mode_off" }, "", "");
        body["message"] = if on { format!("{BAND} に入りました") } else { "テストモードを抜けました(これから作る直は普通の直です)".into() }.into();
        Ok(say(200, &body))
    }

    // ---------------------------------------------------------------- GW計算
    /// 仕掛・資材マスタの置き場所
    pub(super) fn stock_places(&self) -> J {
        let c = &self.conf;
        json!({"copies": c.local.join("cache").join("source").display().to_string(), "lots": shown(c.lot_paths()), "allocations": shown(c.hiki_paths()), "orders": shown(c.order_paths()), "table": "仕掛",
            "material": c.material().display().to_string()})
    }
    /// 記録を共有にも置く所。出力先を決めていなければ、置かない
    fn gw_shared(&self, line: &str) -> String {
        if self.conf.text("report_output_dir").is_empty() { String::new() } else { self.conf.report_dir().join(safe_name(line, "ライン未設定", usize::MAX)).join(FOLDER).display().to_string() }
    }
    fn gw_local(&self) -> PathBuf {
        self.conf.local.join("data").join(FOLDER)
    }
    pub(super) fn gw_format(&self) -> (&'static str, &'static str) {
        let set = self.conf.text("gw_record_format").to_lowercase();
        *FORMATS.iter().find(|f| f.0 == set).unwrap_or(&FORMATS[0])
    }

    /// 部品に1つ頼む。答えは `{status, body}`
    fn gw(&self, req: &Req, act: &str, body: J) -> Done<J> {
        let (mut given, line) = (self.stock_places(), self.own_line());
        let rules: J = serde_json::from_str(&std::fs::read_to_string(self.setup.dir.join("config").join("gw_rules.json")).map_err(|e| format!("gw_rules.json を読めません: {e}"))?).map_err(|e| format!("gw_rules.json を読めません: {e}"))?;
        let mut versions = json!({"nippou": self.app.version()});
        let whole = crate::app_conf::whole_version(&self.setup.bundle);
        if !whole.is_empty() {
            versions["app"] = whole.into();
        }
        versions["stamp"] = self.doors.stamp.as_str().into();
        for (k, v) in [
            ("act", json!(act)), ("body", body), ("material_table", json!("資材重量")), ("vc_table", json!("VC重量")), ("rules", rules["export_rules"].clone()), ("pet_customers", rules["pet_customers"].clone()), ("pet_specs", rules["pet_pack_specs"].clone()),
            ("record", json!({"local": [self.gw_local().display().to_string()], "shared": self.gw_shared(&line), "pc": plain_pc(&self.me.pc), "line": line, "user": self.me.login, "versions": versions, "format": self.gw_format().0})),
        ] {
            given[k] = v;
        }
        let got = gw::answer(&given, req.now)?;
        if got["problems"].is_object() {
            *held(&self.gw_problems) = ["local", "shared"].map(|k| text(&got["problems"], k).into());
        }
        Ok(got)
    }

    fn gw_page(&self, req: &Req) -> Out {
        let names = self.gw(req, "names", json!({})).unwrap_or_else(|why| {
            log::error(GW, &format!("VC重量マスタの品名一覧を読めませんでした\n{why}"));
            json!({"body": []})
        });
        let mut rows: Vec<J> = MATERIALS.iter().map(|m| json!([m.1, m.1, false])).collect();
        rows.extend([json!(["VCフィルム", "VCフィルム", false]), json!(["material_total", "梱包資材重量", true]), json!(["tare_weight", "風袋総重量", true]), json!(["gross_weight", "GW", true])]);
        self.page(req, "gw.html", "gw", self.ribbon(req)?, json!({
            "size_fields": SIZES, "pack_fields": PACKS, "spin_fields": {"count": [1, null], "vertical_bands": [0, 2], "horizontal_bands": [0, null]},
            "product_fields": [["material", "材質"], ["temper", "調質"], ["usage_code", "用途コード"], ["pack_spec_no", "包装仕様"], ["unit_weight_kg", "単重(kg)"], ["course", "コース"], ["customer", "得意先"], ["delivery", "納入先"], ["sender", "送り先"]],
            "material_flags": MATERIALS, "band_kinds": gw::BANDS, "stack_patterns": [1, 2, 3], "result_rows": rows, "vc_names": names["body"]}))
    }

    fn gw_records(&self, req: &Req) -> Out {
        let rows = self.gw(req, "records", json!({}))?["body"].take();
        let [local, shared] = held(&self.gw_problems).clone();
        self.page(req, "gw_records.html", "gw", self.ribbon(req)?, json!({
            "rows": rows, "where": {"local": self.gw_local().display().to_string(), "localProblem": local, "shared": self.gw_shared(&self.own_line()), "sharedProblem": shared, "format": self.gw_format().1}}))
    }

    // ---------------------------------------------------------------- VC計算
    fn vc(&self, req: &Req, act: &str, body: J) -> Done<J> {
        vc::answer(&json!({"act": act, "body": body, "path": self.conf.vc_master().display().to_string(), "copies": self.conf.local.join("cache").join("source").display().to_string(),
            "caches": [self.conf.app_home().join("cache").join("vc_master_snapshot.json").display().to_string()], "who": [self.me.pc, self.me.login], "edits": self.vc_edits.load(std::sync::atomic::Ordering::SeqCst)}), req.now)
    }

    fn vc_page(&self, req: &Req) -> Out {
        let bare = req.arg("window") == QUICK;
        self.page(req, "vc.html", "vc", self.ribbon(req)?, json!({
            "tabs": TABS.map(|(key, label, note)| json!({"key": key, "label": label, "note": note})), "default_tab": if bare { QUICK } else { TABS[0].0 }, "place": self.vc_place(),
            "tones": TONES.map(|(value, label)| json!({"value": value, "label": label})), "bare": bare}))
    }
    fn vc_fields(&self, req: &Req, act: &str) -> Out {
        let body = req.body();
        if body.get("fields").is_some_and(|f| !f.is_null() && !f.is_object()) {
            return Ok(refuse(400, "bad_request", "fields の形が違います。"));
        }
        self.vc(req, act, J::Object(body)).map(|got| passed(&got))
    }
    fn vc_opened(&self, mut got: J) -> J {
        if got["grid"].is_object() {
            got["grid"]["can_edit"] = self.unlocked().into();
        }
        got
    }
    fn vc_quick(&self, req: &Req) -> Done<J> {
        Ok(self.vc_opened(self.vc(req, QUICK, json!({}))?["body"].take()))
    }

    fn vc_write(&self, req: &Req, act: &str, what: &str) -> Out {
        let mut body = req.body();
        let password = body.remove("password");
        if !self.unlocked() {
            match self.key_fits(&password.as_ref().map_or_else(String::new, crate::pyjson::py_str)) {
                Ok(true) => {}
                Ok(false) => return Ok(refuse(403, "need_password", &format!("{what}には管理者パスワードが要ります(設定・管理者の「鍵を開ける」でも開けられます)。"))),
                Err(why) => return Ok(key_unread(VC, what, &why)),
            }
        }
        let mut got = self.vc(req, act, J::Object(body))?;
        got["body"] = self.vc_opened(got["body"].take());
        Ok(passed(&got))
    }

    /// VC計算マスタの置き場所と、いま読んでいるファイル
    pub(super) fn vc_place(&self) -> J {
        let c = &self.conf;
        let (folder, used) = (c.vc_dir(), c.vc_master());
        let set = text_or_empty(c.user.load_all().get("vc_master_dir").filter(|v| v.is_string()).unwrap_or(&J::Null)).trim().to_string();
        let there = folder.is_dir();
        let names: Vec<(PathBuf, bool)> = c.vc_candidates().into_iter().map(|p| { let found = p.is_file(); (p, found) }).collect();
        let name = |p: &Path| file_name(p);
        let found: Vec<&PathBuf> = names.iter().filter(|n| n.1).map(|n| &n.0).collect();
        let (status, level) = if !there {
            (format!("このフォルダがありません({})。マスタを作れないので、最後に読めた中身か VBA の初期値で計算しています", folder.display()), "error")
        } else if found.is_empty() {
            (format!("まだどちらもありません。VC長さ計算を開いたときに {} を VBA の初期値で作ります", name(&names[0].0)), "info")
        } else if let Some(other) = found.iter().find(|p| ***p != used) {
            (format!("{} を読んでいます。{} もありますが、読んでいません ── vc-calculator がそちらを直しても、こちらには効きません。どちらか1つに寄せてください", name(&used), name(other)), "warn")
        } else {
            (format!("{} を読んでいます", name(&used)), "ok")
        };
        let names: Vec<J> = names.iter().enumerate().map(|(i, (p, found))| json!({"rank": i + 1, "name": name(p), "path": p.display().to_string(), "exists": found, "used": *found && *p == used, "note": NAME_NOTES[i]})).collect();
        json!({"key": "vc_master_dir", "label": "VC計算マスタの置き場所", "value": set, "is_default": set.is_empty(), "dir": folder.display().to_string(), "reference_dir": c.reference_dir().display().to_string(), "dir_exists": there,
            "names": names, "used": used.display().to_string(), "used_name": name(&used), "status": status, "level": level, "settings_url": "/settings?tab=paths"})
    }
}

/// 設定を読めず、鍵を確かめられない
pub(super) fn key_unread(from: &str, what: &str, why: &str) -> Answer {
    log::warn(from, &format!("{what}を断りました(設定ファイルを読めない): {why}"));
    refuse(503, "settings_unreadable", &unread_text(why))
}
pub(super) fn unread_text(why: &str) -> String {
    format!("この端末の設定ファイルを読めなかったので、管理者パスワードを確かめられませんでした。少し待ってからもう一度押してください({why})。")
}
