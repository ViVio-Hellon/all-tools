//! 過去の日報の取り込み・3直へ戻す・ライン名のコンバート・Access から写す の道。元: `app/routes/settings.py`

use std::path::PathBuf;

use serde_json::{json, Value as J};

use super::doors::{refuse, say, Out, Req, Way};
use super::entry_doors::button;
use super::front::{held, Nippou};
use super::master_doors::word;
use super::progress::Step;
use super::reshift;
use super::take::{load, losers, Given};
use super::work_doors::clock_shift;
use crate::http::Answer;
use crate::line_names::LINE_NAMES;
use crate::log;
use crate::pyjson::{text_or_empty, truthy};
use crate::pynum::strip;
use crate::pyos;

const NAME: &str = "nippou.app.routes.settings";

pub(super) const WAYS: &[Way] = &[
    ("GET", "/api/settings/line-rename", |me, req| Ok(me.editor_only("コンバート").unwrap_or_else(|| say(200, &me.desk.rename_survey(req.now))))),
    ("POST", "/api/settings/line-rename", |me, req| {
        if let Some(no) = me.editor_only("コンバート") {
            return Ok(no);
        }
        button("line_rename", "", "");
        let _busy = me.desk.running.begin("コンバート");
        let (status, body) = me.desk.rename_run(req.now)?;
        Ok(say(status, &body))
    }),
    ("GET", "/api/settings/accdb-copy", |me, req| Ok(me.editor_only(ACCDB).unwrap_or_else(|| say(200, &me.desk.accdb_survey(req.arg("source"), req.now))))),
    ("POST", "/api/settings/accdb-copy", |me, req| {
        if let Some(no) = me.editor_only(ACCDB) {
            return Ok(no);
        }
        button("accdb_copy", "", "");
        let _busy = me.desk.running.begin("日報データ.accdb から写す");
        let (status, body) = me.desk.accdb_run(&req.body().get("source").map_or_else(String::new, text_or_empty), req.now);
        Ok(say(status, &body))
    }),
    ("POST", "/api/settings/import/upload", Nippou::import_upload),
    ("POST", "/api/settings/import/preview", Nippou::import_preview),
    ("POST", "/api/settings/import/apply", Nippou::import_apply),
    ("POST", "/api/settings/import/reshift", Nippou::import_reshift),
    ("POST", "/api/settings/import/template", |me, _| {
        if let Some(no) = me.admin_only("見本の書き出しは管理者モードでのみ可能です") {
            return Ok(no);
        }
        Ok(match me.desk.put_sample() {
            Ok(path) => say(200, &json!({"path": path.display().to_string(), "message": format!("見本を出しました: {}", path.display())})),
            Err((path, why)) => {
                log::error(NAME, &format!("見本を書けませんでした: {}\n{why}", path.display()));
                refuse(500, "write_failed", &format!("書けませんでした: {why}"))
            }
        })
    }),
];
const ACCDB: &str = "「日報データ.accdb から写す」";
const ONLY_ADMIN: &str = "過去データの取り込みは管理者モードでのみ可能です";

/// 渡したときのファイルの大きさ。数が合わなければ、見ない
fn sizes(text: &str, count: usize) -> Vec<Option<u64>> {
    let given: Vec<J> = serde_json::from_str(text).unwrap_or_default();
    if given.len() == count { given.iter().map(J::as_u64).collect() } else { vec![None; count] }
}

fn summed(results: &[J], dry_run: bool) -> String {
    let good: Vec<&J> = results.iter().filter(|r| r["ok"] == true).collect();
    let add = |key: &str| good.iter().filter_map(|r| r["result"][key].as_u64()).sum::<u64>();
    let head = format!("{}/{}本", good.len(), results.len());
    let mut text = if dry_run {
        format!("{head} 読めました({}ページぶん)", good.iter().filter_map(|r| r["preview"]["targets"].as_array()).map(Vec::len).sum::<usize>())
    } else {
        format!("{head} 取り込みました({}ページ / 集計CSV {}日ぶん)", add("pages"), add("csv_days"))
    };
    let bad: Vec<&str> = results.iter().filter(|r| r["ok"] != true).filter_map(|r| r["name"].as_str()).take(5).collect();
    if !bad.is_empty() {
        text += &format!(" ── 読めなかった: {}", bad.join(" / "));
    }
    text
}

impl Nippou {
    fn editor_only(&self, what: &str) -> Option<Answer> {
        (!self.editor()).then(|| refuse(403, "not_admin", &format!("{what}は管理者モード(または Administrator)でのみ使えます")))
    }

    fn import_upload(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only(ONLY_ADMIN) {
            return Ok(no);
        }
        let form = req.ask.form();
        let files: Vec<_> = form.iter().filter(|p| p.name == "files" && !p.filename.is_empty()).collect();
        if files.is_empty() {
            return Ok(refuse(400, "no_file", "ファイルを渡してください"));
        }
        let field = |name: &str| form.iter().find(|p| p.name == name && p.filename.is_empty()).map(|p| String::from_utf8_lossy(p.content).into_owned());
        let yes = |name: &str, plain: &str| ["1", "true"].contains(&strip(&field(name).unwrap_or_else(|| plain.into())));
        let (line, dry_run, synced) = (field("line").unwrap_or_default(), yes("dry_run", ""), yes("mark_synced", "1"));
        let (line, sizes) = (strip(&line), sizes(&field("sizes").unwrap_or_default(), files.len()));
        // ディスクには置かない。画面に出す道の形だけを、前と合わせる
        let folder = std::env::temp_dir().join(format!("nippou-import-{}", &pyos::unique()[..8]));
        let _watching = self.desk.jobs.watch_files("import", files.len());
        let names: Vec<String> = files.iter().map(|f| Some(pyos::file_name(&PathBuf::from(&f.filename))).filter(|n| !n.is_empty()).unwrap_or_else(|| "取り込み".into())).collect();
        let (mut placed, mut short) = (Vec::new(), Vec::new());
        for ((file, name), size) in files.iter().zip(&names).zip(sizes) {
            let got = file.content.len() as u64;
            short.push(size.filter(|s| *s != got).map(|s| {
                log::warn(NAME, &format!("取り込むファイルが欠けて届きました: {name} ({got} / {s} バイト)"));
                let n = |v: u64| super::dashboard::commas(&v.to_string());
                format!("欠けて届きました({} / {} バイト)。もう一度渡すか、道を打って渡してください", n(got), n(s))
            }));
            // 同じ名前が2つあれば、後から届いたほうの中身になる
            let last = names.iter().rposition(|n| n == name).unwrap_or_default();
            placed.push(Given { source: folder.join(name).display().to_string(), name: name.clone(), raw: files[last].content });
        }
        let weak = losers(placed.iter().zip(&short).filter(|p| p.1.is_none()).map(|p| p.0), line);
        let mut results = Vec::new();
        for ((no, given), short) in (1..).zip(&placed).zip(short) {
            self.desk.jobs.step(Step { file_no: Some(no), file_name: Some(&given.name), ..Step::default() });
            let why = short.or_else(|| weak.get(&given.name).cloned());
            let plain = |why: &str| json!({"name": given.name, "ok": false, "preview": null, "result": null, "error": why});
            if let Some(why) = why {
                results.push(plain(&why));
                continue;
            }
            let done = if dry_run {
                self.desk.preview(given, line).map(|p| json!({"name": given.name, "ok": p.ok(), "preview": p.json(), "result": null}))
            } else {
                self.desk.take_in(given, line, synced).map(|(p, r)| json!({"name": given.name, "ok": p.ok(), "preview": p.json(), "result": r.json()}))
            };
            results.push(done.unwrap_or_else(|e| {
                log::error(NAME, &format!("取り込めませんでした: {}\n{e}", given.name));
                plain(&format!("読めませんでした: {e}"))
            }));
        }
        button("import_upload", "", &format!("{}本 / {}", files.len(), if dry_run { "下見" } else { "取り込み" }));
        let message = summed(&results, dry_run);
        Ok(say(200, &json!({"files": results, "lines": LINE_NAMES, "dry_run": dry_run, "message": message})))
    }

    /// 道で指したファイル
    fn import_path(&self, req: &Req) -> Result<PathBuf, Answer> {
        if let Some(no) = self.admin_only(ONLY_ADMIN) {
            return Err(no);
        }
        let text = word(&req.body(), "path");
        let text = strip(&text);
        if text.is_empty() {
            return Err(refuse(400, "no_path", "読み込むファイル(CSV・xlsx)かフォルダを指定してください"));
        }
        let path = self.conf.expand(text);
        if path.is_file() { Ok(path) } else { Err(refuse(404, "not_found", &format!("ファイルが見つかりません: {}", path.display()))) }
    }

    fn import_preview(&self, req: &Req) -> Out {
        let path = match self.import_path(req) {
            Ok(path) => path,
            Err(no) => return Ok(no),
        };
        let source = path.display().to_string();
        let found = load(&path).and_then(|(name, raw)| self.desk.preview(&Given { source: source.clone(), name, raw: &raw }, strip(&word(&req.body(), "line"))));
        Ok(match found {
            Ok(found) => {
                let mut body = found.json();
                body["lines"] = json!(LINE_NAMES);
                say(200, &body)
            }
            Err(e) => {
                log::error(NAME, &format!("取り込みの下見に失敗しました: {source}\n{e}"));
                refuse(500, "read_failed", &format!("読めませんでした: {e}"))
            }
        })
    }

    fn import_apply(&self, req: &Req) -> Out {
        let path = match self.import_path(req) {
            Ok(path) => path,
            Err(no) => return Ok(no),
        };
        let (body, source) = (req.body(), path.display().to_string());
        let line = word(&body, "line");
        let line = strip(&line);
        button("import_nippou", "", &format!("{source} → {}", if line.is_empty() { "(ファイルの通り)" } else { line }));
        let _watching = self.desk.jobs.watch_files("import", 1);
        self.desk.jobs.step(Step { file_no: Some(1), file_name: Some(&pyos::file_name(&path)), ..Step::default() });
        let synced = body.get("mark_synced").is_none_or(truthy);
        let done = load(&path).and_then(|(name, raw)| self.desk.take_in(&Given { source: source.clone(), name, raw: &raw }, line, synced));
        Ok(match done {
            Ok((found, _)) if !found.ok() => {
                let mut body = found.json();
                body["code"] = json!("not_importable");
                say(422, &body)
            }
            Ok((found, taken)) => {
                let mut body = taken.json();
                body["preview"] = found.json();
                say(200, &body)
            }
            Err(e) => {
                log::error(NAME, &format!("取り込みに失敗しました: {source}\n{e}"));
                refuse(500, "import_failed", &format!("取り込めませんでした: {e}"))
            }
        })
    }

    fn import_reshift(&self, req: &Req) -> Out {
        if let Some(no) = self.admin_only("取り込み済みの日報を直すのは管理者モードでのみ可能です") {
            return Ok(no);
        }
        let work = held(&self.work).clone();
        let (today, _) = clock_shift(&work, req.store()?, req.now)?;
        if req.body().get("apply").is_some_and(truthy) {
            button("import_reshift", "", "");
            return Ok(say(200, &self.desk.reshift(&today)?));
        }
        let fixes = reshift::plan(req.store()?, &today)?;
        let rows: usize = fixes.iter().map(|f| f.rows.len()).sum();
        let message = if fixes.is_empty() { "戻すものはありません(2直に3直の行は入っていません)".into() } else { format!("{}日ぶん {rows}行を3直へ戻します", fixes.len()) };
        Ok(say(200, &json!({"fixes": fixes.iter().map(reshift::Fix::json).collect::<Vec<_>>(), "days": fixes.len(), "rows": rows, "message": message})))
    }
}
