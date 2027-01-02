//! 入1〜入3 入口の画面の道: 要求を順に送り、答え・DB・書いたファイル・記録を、Python の見本と比べる

mod common;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use alltools_biz::http::Ask;
use alltools_biz::log;
use alltools_biz::native::{Inside, Said, Setup};
use alltools_biz::portal::{Exported, Portal, World};
use alltools_biz::pyjson::ascii_only;
use alltools_biz::remote_stop::Clock;
use common::{golden, list, placed, repo, s, value, Diff, Temp};
use serde_json::{json, Map, Value as J};

const TOKEN: &str = "e59088e8a880e89189";

struct Scene {
    root: PathBuf,
    env: Arc<Mutex<HashMap<String, String>>>,
    at: Arc<Mutex<(f64, f64)>>,
    exports: Arc<Mutex<J>>,
    logs: Arc<Mutex<Vec<J>>>,
    quits: Arc<Mutex<u64>>,
    view: String,
    portal: Option<Arc<Portal>>,
    seen: Map<String, J>,
    before: BTreeMap<String, J>,
    /// 見本のファイルの、いまの中身
    wanted: Map<String, J>,
}

/// 見本の `<場所>` を、本当の場所に
fn here(v: &J, root: &Path) -> J {
    match v {
        J::String(t) => J::String(t.replace("<場所>", &root.display().to_string())),
        J::Array(a) => a.iter().map(|x| here(x, root)).collect(),
        J::Object(o) => J::Object(o.iter().map(|(k, x)| (k.clone(), here(x, root))).collect()),
        v => v.clone(),
    }
}

/// JSON の本文の中では、Windows の区切りが2つずつになる
fn body_here(text: &str, root: &Path) -> String {
    text.replace("<場所>", &root.display().to_string().replace('\\', "\\\\"))
}

impl Scene {
    fn new(temp: &Temp, one: &J) -> Self {
        let root = temp.0.clone();
        let bundle = root.join("一式");
        for name in ["家", "共有", "共有2", "一式/config", "一式/portal/templates"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        for f in std::fs::read_dir(repo().join("portal/templates")).unwrap().flatten() {
            std::fs::copy(f.path(), bundle.join("portal/templates").join(f.file_name())).unwrap();
        }
        // 見本は「処理の切り替え」の欄がある画面から取った。欄を外す前のひな形で比べる(外しただけなのは `tests/test_parts.py` が確かめる)
        std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/before/portal_settings.html"), bundle.join("portal/templates/settings.html")).unwrap();
        std::fs::copy(repo().join("config/tools.json"), bundle.join("config/tools.json")).unwrap();
        let write = |path: PathBuf, v: J| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, v.to_string()).unwrap();
        };
        write(bundle.join("config/app.json"), json!({"app_id": "nlm.all-tools", "display_name": "日報複合ツール", "version": "9.8.7", "local_dir_name": "AllTools"}));
        for (i, name) in ["nippou", "kanban", "calendar", "inspection"].iter().enumerate() {
            write(bundle.join("tools").join(name).join("config/app.json"), json!({"version": format!("{}.2.3", i + 1), "app_id": format!("t.{name}")}));
        }
        let env = [("ALLTOOLS_LOCAL_DIR", root.join("家").join("AllTools")), ("XDG_DATA_HOME", root.join("家")), ("ALLTOOLS_SHARED_DB_DIR", root.join("共有"))];
        let mut env: HashMap<String, String> = env.into_iter().map(|(k, v)| (k.to_string(), v.display().to_string())).collect();
        for (k, v) in [("LOGNAME", "user0"), ("ALLTOOLS_LOGIN_ID", "user1"), ("ALLTOOLS_PC_NAME", "PC-1"), ("ALLTOOLS_TOOL_URLS", s(&one["urls"]))] {
            env.insert(k.into(), v.into());
        }
        Self { root, env: Arc::new(Mutex::new(env)), at: Arc::new(Mutex::new((one["at"].as_f64().unwrap(), 1000.0))), exports: Arc::default(), logs: Arc::default(),
               quits: Arc::default(), view: s(&one["view"]).into(), portal: None, seen: Map::new(), before: BTreeMap::new(), wanted: Map::new() }
    }

    fn portal(&self) -> Arc<Portal> {
        let bundle = self.root.join("一式");
        let local = self.root.join("家").join("AllTools");
        let quits = self.quits.clone();
        let setup = Setup {
            dir: bundle.clone(), bundle: bundle.clone(), token: TOKEN.into(), view: self.view.clone(), demo: false, alltools_settings: local.join("data").join("user_settings.json"), alltools_local: local,
            default_shared: String::new(), exe: String::new(), claim: Arc::new(|_, _| Ok(Box::new(()))), tell: Arc::new(move |said| if said == Said::Quit { *quits.lock().unwrap() += 1 }),
        };
        let (env, wall, awake, exports, tools) = (self.env.clone(), self.at.clone(), self.at.clone(), self.exports.clone(), bundle.join("tools"));
        let (salts, ids) = (Mutex::new(0u8), Mutex::new(0u64));
        let next = move || { let mut n = ids.lock().unwrap(); *n += 1; format!("{:032x}", *n) };
        Portal::with(setup, World {
            env: Arc::new(move |name| env.lock().unwrap().get(name).cloned()),
            clock: Clock { wall: Arc::new(move || wall.lock().unwrap().0), awake: Arc::new(move || awake.lock().unwrap().1) },
            later: Arc::new(|_, work| work()),
            salt: Arc::new(move || { let mut n = salts.lock().unwrap(); *n += 1; [*n; 16] }),
            fresh: Arc::new(next),
            settle: 0.0,
            first: "試験-はじめ".into(),
            export: Arc::new(move |tool| {
                let all = exports.lock().unwrap();
                let Some(one) = all.get(&tool.id) else { return Exported { ok: false, message: "既定のまま".into(), reason: "nothing".into(), ..Exported::default() } };
                if let Some(text) = one[5].as_str() {
                    let dir = tools.join(&tool.id).join("配布設定");
                    std::fs::create_dir_all(&dir).unwrap();
                    std::fs::write(dir.join("設定.json"), text).unwrap();
                }
                let texts = |v: &J| list(v).iter().map(|t| s(t).to_string()).collect();
                Exported { ok: one[0] == true, message: s(&one[1]).into(), reason: s(&one[2]).into(), applied: texts(&one[3]), kept: texts(&one[4]) }
            }),
        })
    }

    fn logged<T>(&self, work: impl FnOnce() -> T) -> T {
        let logs = self.logs.clone();
        log::with(Arc::new(move |name, level, text| logs.lock().unwrap().push(json!([name, level.name(), text]))), work)
    }

    fn told(&self) -> J {
        J::Array(std::mem::take(&mut *self.logs.lock().unwrap()).iter().map(|l| placed(l, &self.root)).collect())
    }

    /// 前に見たときから変わったファイル
    fn changed(&mut self) -> J {
        let mut now = BTreeMap::new();
        let own = format!("portal_{}.log", chrono::Local::now().format("%Y%m%d")); // いま動かしている入口の記録(見本では取らない)
        for top in ["家", "共有", "共有2", "一式/配布設定"] {
            let mut dirs = vec![self.root.join(top)];
            while let Some(dir) = dirs.pop() {
                for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                    let path = e.path();
                    let name = path.strip_prefix(&self.root).unwrap().to_string_lossy().replace('\\', "/");
                    if path.is_dir() {
                        dirs.push(path);
                    } else if !["-wal", "-shm", "-journal", &own].iter().any(|end| name.ends_with(end)) {
                        let v = if name.ends_with(".sqlite3") || name.ends_with(".あと") { dump(&path) } else { json!(String::from_utf8_lossy(&std::fs::read(&path).unwrap())) };
                        now.insert(name, file(&v, &self.root));
                    }
                }
            }
        }
        let cache = "家/AllTools/data/tab_rights_cache.json";
        if let Some(v) = now.get_mut(cache) {
            let mut data: J = v.as_str().map_or_else(|| v.clone(), |t| serde_json::from_str(t).unwrap());
            data["stamp"] = json!(data["stamp"].as_array().map_or(0, Vec::len));
            *v = if cfg!(windows) { data } else { json!(alltools_biz::pyjson::dumps(&data)) };
        }
        let mut out: Map<String, J> = now.iter().filter(|(k, v)| self.before.get(*k) != Some(v)).map(|(k, v)| (k.clone(), v.clone())).collect();
        out.extend(self.before.keys().filter(|k| !now.contains_key(*k)).map(|k| (k.clone(), J::Null)));
        self.before = now;
        J::Object(out)
    }

    /// 前に出した同じ欄の値と同じなら `=`(見本と同じ書き方)
    fn short(&mut self, mime: &str, body: &[u8]) -> J {
        let text = String::from_utf8_lossy(body).into_owned();
        if mime != "application/json" {
            let text = s(&placed(&json!(text), &self.root)).to_string();
            let text = if cfg!(windows) { regex::Regex::new(r"http://([a-z]+)\.localhost").unwrap().replace_all(&text, "$1://localhost").into_owned() } else { text };
            return if text.chars().count() < 1500 || std::env::var_os("GOLDEN_FULL").is_some() { json!(text) } else {
                let mark = <sha1::Sha1 as sha1::Digest>::digest(text.as_bytes());
                json!({"長さ": text.chars().count(), "印": common::hex(&mark)})
            };
        }
        let J::Object(mut v) = placed(&serde_json::from_str(&text).unwrap(), &self.root) else { panic!("辞書ではありません: {text}") };
        if v.contains_key("pid") {
            v["pid"] = json!(0);
        }
        v.into_iter().map(|(k, v)| {
            let same = self.seen.get(&k) == Some(&v) && ascii_only(&alltools_biz::pyjson::dumps(&v)).len() > 40;
            self.seen.insert(k.clone(), v.clone());
            (k, if same { json!("=") } else { v })
        }).collect::<Map<_, _>>().into()
    }

    /// 見本の「変わったファイル」。Windows は JSON を値で比べるので、書き方だけが変わって値が前と同じものは、変わっていないと数える
    fn files(&mut self, step: &J) -> Map<String, J> {
        let mut out: Map<String, J> = step["files"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), file(v, &self.root))).collect();
        out.retain(|k, v| self.wanted.insert(k.clone(), v.clone()).as_ref() != Some(v) || !cfg!(windows));
        out
    }

    fn ask(&mut self, step: &J) -> J {
        let root = self.root.clone();
        let (query, body) = (&step["ask"][2], body_here(s(&step["ask"][4]), &root));
        let mut heads: Vec<(String, String)> = vec![("Host".into(), "app.localhost".into()), ("X-Tool-Token".into(), TOKEN.into())];
        for (k, v) in step["ask"][3].as_object().unwrap() {
            heads.retain(|(n, _)| n != k);
            heads.extend(v.as_str().map(|v| (k.clone(), v.to_string())));
        }
        let mut ask = Ask::new(s(&step["ask"][0]), "", "", heads, body.as_bytes());
        ask.path = s(&step["ask"][1]).into();
        ask.query = query.as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(v).to_string())).collect();
        let portal = self.portal.clone().unwrap();
        let got = self.logged(|| portal.answer(&ask));
        let head = |name: &str| got.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        let usual = [("Content-Type", "application/json"), ("X-Content-Type-Options", "nosniff"), ("Content-Security-Policy", "frame-ancestors 'self'"),
                     ("Referrer-Policy", "no-referrer"), ("Cache-Control", "no-store")];
        let other: Map<String, J> = usual.iter().filter(|(k, v)| head(k) != Some(v)).map(|(k, _)| (k.to_string(), json!(head(k))))
            .chain(got.headers.iter().filter(|(k, _)| usual.iter().all(|(u, _)| u != k)).map(|(k, v)| (k.clone(), json!(v)))).collect();
        let mime = head("Content-Type").unwrap_or("").split(';').next().unwrap().to_string();
        let mut out = json!({"ask": step["ask"], "status": got.status, "answer": self.short(&mime, &got.body)});
        let (logs, files, quits) = (self.told(), self.changed(), std::mem::take(&mut *self.quits.lock().unwrap()));
        for (key, v, empty) in [("head", json!(other), other.is_empty()), ("logs", logs.clone(), logs == json!([])), ("quit", json!(quits), quits == 0), ("files", files.clone(), files == json!({}))] {
            if !empty {
                out[key] = v;
            }
        }
        out
    }
}

/// ファイルの中身。Windows では道の区切りが違うので、JSON は値で比べる
fn file(v: &J, root: &Path) -> J {
    let v = v.as_str().map_or_else(|| v.clone(), |text| json!(text.replace('\r', "")));
    match v.as_str().filter(|_| cfg!(windows)).and_then(|t| serde_json::from_str::<J>(t).ok()).filter(J::is_object) {
        Some(data) => placed(&data, root),
        None => placed(&v, root),
    }
}

/// 試験の共有フォルダは Windows ではドライブ文字の下なので、書き出しの答えに「ドライブ文字で書かれています」の注意が付く。見本(Linux)には無い
fn driveless(v: J) -> J {
    let note = " 注意: 共有の DB のフォルダがドライブ文字(Z:\\ など)で書かれています。PC ごとに割り当てが違うことがあるので、\\\\サーバ名\\共有 の形をおすすめします。";
    match v {
        J::String(t) if cfg!(windows) => t.replace(note, "").into(),
        J::Array(a) => a.into_iter().map(driveless).collect(),
        J::Object(o) => J::Object(o.into_iter().map(|(k, x)| (k, driveless(x))).collect()),
        v => v,
    }
}

fn dump(path: &Path) -> J {
    let read = || -> rusqlite::Result<J> {
        let conn = rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let mut find = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")?;
        let names = find.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Map::new();
        for (name, text) in names {
            let mut all = conn.prepare(&format!("SELECT * FROM \"{name}\""))?;
            let n = all.column_count();
            let rows = all.query_map([], |r| (0..n).map(|i| Ok(match r.get_ref(i)? {
                rusqlite::types::ValueRef::Null => J::Null,
                rusqlite::types::ValueRef::Integer(v) => json!(v),
                rusqlite::types::ValueRef::Real(v) => json!(v),
                rusqlite::types::ValueRef::Text(v) | rusqlite::types::ValueRef::Blob(v) => json!(String::from_utf8_lossy(v)),
            })).collect::<rusqlite::Result<Vec<J>>>())?.collect::<rusqlite::Result<Vec<_>>>()?;
            out.insert(name, json!([text, rows]));
        }
        Ok(J::Object(out))
    };
    read().unwrap_or_else(|_| json!("読めない"))
}

fn run(at: usize, one: &J, diff: &mut Diff) {
    let temp = Temp::new("portal");
    let mut sc = Scene::new(&temp, one);
    let root = temp.0.clone();
    for (n, step) in list(&one["steps"]).iter().enumerate() {
        let path = |v: &J| root.join(s(v));
        if step.get("ask").is_some() {
            let got = sc.ask(step);
            let mut want = step.clone();
            let files = sc.files(step);
            let o = want.as_object_mut().unwrap();
            if files.is_empty() { o.shift_remove("files"); } else { o.insert("files".into(), files.into()); }
            diff.same(|| format!("場面{at} {n} {}", step["ask"]), &want, &driveless(got));
        } else if let Some(logs) = step.get("logs") {
            let portal = sc.portal();
            let blocked = sc.logged(|| { let b = portal.prepare().unwrap(); portal.first_sync(); b });
            sc.portal = Some(portal);
            let files = sc.files(step);
            diff.same(|| format!("場面{at} 起動"), &json!([step["begin"], logs, files]), &json!([placed(&json!(blocked), &root), sc.told(), sc.changed()]));
        } else if let Some(v) = step.get("sql") {
            let mut conn = rusqlite::Connection::open(path(&v[0])).unwrap();
            let tx = conn.transaction().unwrap();
            for line in list(&v[1]) {
                tx.execute(s(&line[0]), rusqlite::params_from_iter(list(&line[1]).iter().map(value))).unwrap();
            }
            tx.commit().unwrap();
        } else if let Some(v) = step.get("file") {
            let path = path(&v[0]);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            match v[1].as_str() {
                Some(text) => std::fs::write(path, body_here(text, &root)).unwrap(),
                None => drop(std::fs::remove_file(path)),
            }
        } else if let Some(v) = step.get("move") {
            std::fs::rename(path(&v[0]), path(&v[1])).unwrap();
        } else if let Some(v) = step.get("wait") {
            let mut at = sc.at.lock().unwrap();
            *at = (at.0 + v[0].as_f64().unwrap(), at.1 + v[1].as_f64().unwrap());
        } else if let Some(v) = step.get("who") {
            sc.env.lock().unwrap().extend([("ALLTOOLS_LOGIN_ID".into(), s(&v[0]).into()), ("ALLTOOLS_PC_NAME".into(), s(&v[1]).into())]);
        } else if let Some(v) = step.get("exports") {
            *sc.exports.lock().unwrap() = here(v, &root);
        } else {
            panic!("知らない手順: {step}");
        }
    }
}

#[test]
fn 入口の画面の道が前の処理と同じ() {
    let mut diff = Diff::default();
    let all = golden("入_入口.json");
    for (at, one) in list(&all["場面"]).iter().enumerate() {
        if std::env::var("ONLY").ok().is_none_or(|n| n == at.to_string()) {
            run(at, one, &mut diff);
        }
    }
    diff.end("入口");
}
