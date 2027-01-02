//! 日8 画面の道: 見本と同じ要求を順に送り、答え・手元DB・控え・書いたファイル・記録が Python と同じか
mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use alltools_biz::access_bridge::Done;
use alltools_biz::http::{Answer, Ask};
use alltools_biz::log;
use alltools_biz::native::{Inside, Setup};
use alltools_biz::nippou::desk::Now;
use alltools_biz::nippou::front::Nippou;
use common::local::*;
use common::*;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Value as J};
use sha2::{Digest, Sha256};

const TOKEN: &str = "e59088e8a880e89189";
const TOPS: [&str; 11] = ["出力1", "出力2", "速報", "月", "配布設定", "PC1/runtime", "PC1/data", "PC1/work", "家", "無い", "配った先"];

#[test]
fn 画面の字が見本と同じ() {
    let ours = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/texts/nippou_entry.json")).unwrap();
    assert_eq!(golden("日8_画面_字.json"), serde_json::from_str::<J>(&ours).unwrap(), "src/texts/nippou_entry.json を、見本と同じ中身に置き直してください");
}

#[test]
fn 入力画面の道が全件同じ() {
    run("日8_画面_入力.json");
}

#[test]
fn 表の字が見本と同じ() {
    let ours = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/texts/nippou_master.json")).unwrap();
    assert_eq!(golden("日8_画面_表の字.json"), serde_json::from_str::<J>(&ours).unwrap(), "src/texts/nippou_master.json を、見本と同じ中身に置き直してください");
}

#[test]
fn マスタ管理の道が全件同じ() {
    run("日8_画面_マスタ.json");
}

#[test]
fn ページを消す道が全件同じ() {
    run("日8_画面_削除.json");
}

#[test]
fn 計算の画面の道が全件同じ() {
    run("日8_画面_計算.json");
}

#[test]
fn 集計の画面の道が全件同じ() {
    run("日8_画面_集計.json");
}

#[test]
fn 場所の字が見本と同じ() {
    let ours = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/texts/nippou_settings.json")).unwrap();
    let mut python = golden("日8_画面_場所の字.json");
    python.as_object_mut().unwrap().remove("warned");
    assert_eq!(python, serde_json::from_str::<J>(&ours).unwrap(), "src/texts/nippou_settings.json を、見本と同じ中身に置き直してください(`warned` は除く)");
}

#[test]
fn 設定の場所の道が全件同じ() {
    run("日8_画面_場所.json");
}

#[test]
fn 設定の仕事の道が全件同じ() {
    run("日8_画面_仕事.json");
}

#[test]
fn 設定の取り込みの道が全件同じ() {
    run("日8_画面_取り込み.json");
}

/// ライン名のコンバートと、Access から共有へ写すの。通信が切れる・2回押す・2台が同時に押す
#[test]
fn 共有へ写す仕事が_切れても_重なっても_同じ中身になる() {
    let seen = Mutex::new(Vec::new());
    let name = "日8_画面_取り込み.json";
    run_with(name, golden_kept(name), Some(1), &|i, ask, me, root| {
        let Some((_, cut)) = [(39, "機側"), (59, "中板")].into_iter().find(|c| c.0 == i) else { return };
        let shared = root.join("共有/日報データ.sqlite3");
        let (first, backups) = (std::fs::read(&shared).unwrap(), root.join("共有/backup"));
        let kept = backups.is_dir();
        let open = || Connection::open(&shared).unwrap();
        let rows = || {
            let mut all = dump(&shared);
            for table in all.as_object_mut().unwrap().values_mut() {
                table.as_array_mut().unwrap().iter_mut().filter_map(J::as_array_mut).for_each(|rows| rows.sort_by_key(J::to_string));
            }
            all
        };
        let press = |me: &Nippou| -> (u16, J) {
            let a = log::with(Arc::new(|_, _, _| {}), || me.answer(ask));
            (a.status, serde_json::from_slice(&a.body).unwrap())
        };
        // 2回押しても、中身は1回と同じ
        assert_eq!(press(me).0, 200);
        let done = rows();
        assert_eq!(press(me).0, 200);
        assert!(done == rows(), "2回目で中身が変わった");
        // 書いている途中で切れたら、そのラインは何も残らず、次で写せる
        std::fs::write(&shared, &first).unwrap();
        let (before, tables) = (rows(), ["ヘッダー", "明細"].map(|k| format!("T_日報{k}_{cut}")));
        let count: i64 = open().query_row(&format!("SELECT COUNT(*) FROM \"{}\"", tables[1]), [], |r| r.get(0)).unwrap();
        open().execute_batch(&format!("CREATE TRIGGER 切れる BEFORE INSERT ON \"{0}\" WHEN (SELECT COUNT(*) FROM \"{0}\") > {count} BEGIN SELECT RAISE(ABORT, 'disk I/O error'); END", tables[1])).unwrap();
        let (status, told) = press(me);
        assert!(status == 207 && told["ok"] == false && told["lines"].to_string().contains("disk I/O error"), "{status} {told}");
        let left = rows();
        assert!(tables.iter().all(|t| before[t] == left[t]), "途中までの分が残った");
        assert!(left != before, "ほかのラインも写していない");
        open().execute_batch("DROP TRIGGER 切れる").unwrap();
        assert_eq!(press(me).0, 200);
        assert!(done == rows(), "写し直した中身が違う");
        // 2台が同時に押しても、1台で押したときと同じ
        std::fs::write(&shared, &first).unwrap();
        let others: Vec<Arc<Nippou>> = (2..5).map(|n| {
            let local = root.join(format!("PC{n}"));
            std::fs::create_dir_all(local.join("runtime")).unwrap();
            std::fs::copy(root.join("PC1/runtime/user_config.json"), local.join("runtime/user_config.json")).unwrap();
            std::env::set_var("NIPPOU_LOCAL_DIR", &local);
            let at: chrono::NaiveDateTime = s(&told["at"]).parse().unwrap();
            let other = Nippou::ready_at(setup(root), Box::new(move || Now { at, mono: 1e6, awake: 1e6 }), Box::new(|_, _| Ok(Done::default())));
            other.set_admin(true);
            other
        }).collect();
        std::env::set_var("NIPPOU_LOCAL_DIR", root.join("PC1"));
        std::thread::scope(|scope| others.iter().for_each(|o| {
            scope.spawn(|| assert_eq!(press(o).0, 200));
        }));
        assert!(done == rows(), "同時に押したら中身が変わった");
        // 元に戻して、見本と比べる
        others.iter().for_each(|o| o.settle());
        std::fs::write(&shared, &first).unwrap();
        if !kept {
            std::fs::remove_dir_all(backups).unwrap();
        }
        me.settle();
        drop_own_events(root, &[]);
        seen.lock().unwrap().push(i);
    });
    assert_eq!(*seen.lock().unwrap(), [39, 59]);
}

#[test]
fn 記録を見る一覧の道が全件同じ() {
    run("日8_画面_一覧.json");
}

fn mark(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes)[..8])
}

/// 版が上がるたびに変わるものを伏せる
fn hide(text: &str, me: &Nippou, root: &Path) -> J {
    let (stamp, label, version) = me.names();
    static WHOLE: LazyLock<String> = LazyLock::new(|| s(&serde_json::from_str::<J>(&std::fs::read_to_string(repo().join("config/app.json")).unwrap()).unwrap()["version"]).into());
    static SIZE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"("size": ?)\d+"#).unwrap());
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"pbkdf2\$200000\$[^$]+\$[\w+/=]+").unwrap());
    static WRITTEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b20\d\d[-/]\d\d[-/]\d\d \d\d:\d\d(:\d\d)?\b").unwrap());
    static MARK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\d{16,}-\d+").unwrap());
    let text = text.replace(&stamp, "<印>").replace(&label, "<版>").replace(&version, "<版>").replace(&*WHOLE, "<全体の版>");
    static FAULT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bE\d{4}-\d{4}-[0-9A-Z]{3}\b").unwrap());
    // 動かした時に書いたファイルの日時
    let near = |t: &str| chrono::NaiveDateTime::parse_from_str(&t[..16].replace('/', "-"), "%Y-%m-%d %H:%M").is_ok_and(|at| (at - chrono::Local::now().naive_local()).num_hours().abs() < 48);
    let text = WRITTEN.replace_all(&text, |c: &regex::Captures<'_>| if near(&c[0]) { "<いま>".to_string() } else { c[0].to_string() });
    // 写しの名前の印は、置き場所の道から作る
    static COPIED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(cache[/\\]+source[/\\]+[^/\\"<]*_)[0-9a-f]{8}\b"#).unwrap());
    let text = COPIED.replace_all(&text, "${1}道の印");
    // 渡したファイルを置く所は、毎回ちがう
    // ファイルの大きさ。手元DB は、Python が表の定義に説明の文も残すので少し大きい。設定は、中の道の長さで変わる
    static HANDED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"^[^"<]*nippou-import-[\w.-]+[\\/]+"#).unwrap());
    let text = HANDED.replace(&text, "<渡した所>/");
    static LARGE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+ K?B\b").unwrap());
    let text = LARGE.replace_all(&text, "n B");
    let text = WORD.replace_all(&text, "<撹拌した値>").into_owned();
    // ひな形を入れ替えた写しの場所は、本当の場所の名前に戻す
    let native = |p: PathBuf| p.display().to_string().replace('/', std::path::MAIN_SEPARATOR_STR);
    let (raw, copied, real) = (BEFORE.display().to_string(), native(BEFORE.clone()), native(repo().join("tools/nippou")));
    let text = [raw, copied].iter().fold(text, |t, one| {
        [|p: &str| p.replace('\\', "\\\\"), |p: &str| p.to_string(), |p: &str| p.replace('\\', "/")].iter().fold(t, |t, form| t.replace(&form(one), &form(&real)))
    });
    let ours = repo().display().to_string();
    let back = ours.replace('/', std::path::MAIN_SEPARATOR_STR);
    let text = [back.replace('\\', "\\\\"), back.clone(), back.replace('\\', "/"), ours].iter().fold(text, |t, one| t.replace(one, "<一式>"));
    placed(&json!(FAULT.replace_all(&MARK.replace_all(&SIZE.replace_all(&text, "${1}0"), "<日時の印>"), "<エラー番号>")), root)
}

fn hide_all(v: &J, me: &Nippou, root: &Path) -> J {
    match v {
        J::Object(o) => o.iter().map(|(k, x)| (s(&hide(k, me, root)).to_string(), if k == "size" && x.is_i64() { json!(0) } else { hide_all(x, me, root) })).collect::<serde_json::Map<_, _>>().into(),
        J::Array(a) => a.iter().map(|x| hide_all(x, me, root)).collect(),
        J::String(t) => hide(t, me, root),
        v => v.clone(),
    }
}

/// フォルダを選ぶ窓。PC ごとに違う所(試験の場所より上・ドライブ)は見ない
fn near(ask: &Ask, mut told: J, root: &Path) -> J {
    if ask.path != "/api/fs/list" || told["drives"].is_null() {
        return told;
    }
    if !ask.query.iter().any(|(k, v)| k == "path" && !v.trim().is_empty()) {
        return json!({"path": told["path"], "exists": told["exists"], "error": told["error"]});
    }
    let top = format!("{}{}", root.display(), std::path::MAIN_SEPARATOR);
    told["drives"] = (!list(&told["drives"]).is_empty()).into();
    told["crumbs"].as_array_mut().unwrap().retain(|c| s(&c["path"]).starts_with(&top));
    told
}

/// 設定の全部の中身は長いので、まとまりごとの印にする
fn brief(told: J) -> J {
    if told.get("path_map").is_none() || std::env::var_os("GOLDEN_FULL").is_some() {
        return told;
    }
    fn sorted(v: &J) -> J {
        match v {
            J::Object(o) => o.iter().map(|(k, x)| (k.clone(), sorted(x))).collect::<BTreeMap<_, _>>().into_iter().collect::<serde_json::Map<_, _>>().into(),
            J::Array(a) => a.iter().map(sorted).collect(),
            v => v.clone(),
        }
    }
    static WHY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(Errno|WinError) \d+\] [^:]*:").unwrap());
    told.as_object().unwrap().iter().map(|(k, v)| {
        let text = WHY.replace_all(&sorted(v).to_string(), "[断り]:").into_owned();
        (k.clone(), if text.chars().count() > 200 { json!({"長さ": text.chars().count(), "印": mark(text.as_bytes())}) } else { v.clone() })
    }).collect::<serde_json::Map<_, _>>().into()
}

fn told(ask: &Ask, a: &Answer, me: &Nippou, root: &Path) -> J {
    let kind = a.headers.iter().find(|(k, _)| k == "Content-Type").map_or("", |(_, v)| v.as_str());
    let text = || String::from_utf8(a.body.clone()).unwrap();
    if kind.contains("json") {
        return enc_all(&brief(no_place(&hide_all(&near(ask, serde_json::from_str(&text()).unwrap(), root), me, root), root)));
    }
    if kind.contains("html") {
        let page = json!(s(&hide(&text(), me, root)).replace('\\', "/"));
        // OS が断った文の入ったページは、OS ごとに言葉が違うので、印にせず文のまま比べる
        static WHY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(Errno|WinError) \d+\] ").unwrap());
        return if std::env::var_os("GOLDEN_FULL").is_some() || WHY.is_match(s(&page)) { page } else { json!({"長さ": s(&page).chars().count(), "印": mark(s(&page).as_bytes())}) };
    }
    if kind.starts_with("text/") { placed(&json!(text()), root) } else { json!(hex(&Sha256::digest(&a.body))) }
}

fn put_files(root: &Path, me: &Nippou) -> BTreeMap<String, J> {
    let tops: Vec<&str> = TOPS.into_iter().chain(["控え"]).collect();
    let mut out: BTreeMap<String, J> = files_if(root, &tops, |name| ![".sqlite3", ".lock", "_動作記録_", "_出来事_"].iter().any(|word| name.contains(word)));
    for (name, v) in &mut out {
        if name.contains("GW計算記録") || name.ends_with(".json") || name.ends_with("はじめに読む.txt") {
            let text = String::from_utf8_lossy(&std::fs::read(root.join(name)).unwrap()).into_owned();
            // CSV の `\r\n` は、どの OS でも同じ
            let text = if name.ends_with(".csv") { text } else { lines(&text) };
            let text = if name.ends_with(".json") { text.replace("\\\\", "/") } else { text };
            *v = json!(s(&hide(&text, me, root)).replace('\\', "/"));
        }
    }
    out
}

/// 見るDB。名前 → 場所
fn places(root: &Path, watch: &J) -> BTreeMap<String, PathBuf> {
    let mut out = BTreeMap::from([("PC1".to_string(), root.join("PC1/data/nippou_local.sqlite3"))]);
    out.extend(watch.as_array().into_iter().flatten().map(|n| (s(n).to_string(), root.join(s(n)))).filter(|(_, p)| p.exists()));
    let mut dirs = vec![root.join("控え"), root.join("共有"), root.join("PC1/消した日報")];
    while let Some(dir) = dirs.pop() {
        for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|e| e == "sqlite3") {
                out.insert(p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), p);
            }
        }
    }
    out
}

fn sql(path: &Path, statements: &J) {
    let mut conn = Connection::open(path).unwrap();
    let all = conn.transaction().unwrap();
    for st in list(statements) {
        let values: Vec<rusqlite::types::Value> = list(st)[1..].iter().map(|v| match value(v) {
            alltools_biz::pynum::Value::Null => rusqlite::types::Value::Null,
            alltools_biz::pynum::Value::Bool(b) => i64::from(b).into(),
            alltools_biz::pynum::Value::Int(i) => i.into(),
            alltools_biz::pynum::Value::Float(x) => x.into(),
            alltools_biz::pynum::Value::Text(t) => t.into(),
            alltools_biz::pynum::Value::Blob(b) => b.into(),
        }).collect();
        all.execute(s(&st[0]), rusqlite::params_from_iter(values)).unwrap();
    }
    all.commit().unwrap();
}

/// 置くファイルの中の `<場所>` を、その場所にする
fn here(name: &str, text: &str, root: &Path) -> String {
    let root = root.display().to_string();
    text.replace("<場所>", &if name.ends_with(".json") { root.replace('\\', "\\\\") } else { root })
}

/// ファイルを置く・消す(null)・フォルダにする(true)
fn place_files(root: &Path, files: &J) {
    for (name, text) in files.as_object().into_iter().flatten() {
        let path = root.join(name);
        match text {
            J::Null => drop(if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) }),
            J::Bool(_) => std::fs::create_dir_all(&path).unwrap(),
            J::Object(made) => {
                use base64::{engine::general_purpose::STANDARD, Engine};
                let mut raw = vec![0; made["長さ"].as_u64().unwrap() as usize];
                for part in list(&made["所"]) {
                    let (at, bytes) = (part[0].as_u64().unwrap() as usize, STANDARD.decode(s(&part[1])).unwrap());
                    raw[at..at + bytes.len()].copy_from_slice(&bytes);
                }
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, raw).unwrap();
            }
            text => {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, here(name, s(text), root)).unwrap();
            }
        }
    }
}

/// 記入欄(`[名前, ファイル名か null, 中身]`)を、送る形に
fn form(parts: &J) -> Vec<u8> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    let mut out = Vec::new();
    for p in list(parts) {
        let file = p[1].as_str().map_or_else(String::new, |f| format!("; filename=\"{f}\"\r\nContent-Type: application/octet-stream"));
        out.extend(format!("--区切り\r\nContent-Disposition: form-data; name=\"{}\"{file}\r\n\r\n", s(&p[0])).into_bytes());
        out.extend(STANDARD.decode(s(&p[2])).unwrap());
        out.extend(b"\r\n");
    }
    out.extend("--区切り--\r\n".as_bytes());
    out
}

/// 自分で書いた出来事と動作の記録を消す。そのために出来たフォルダも(ほかの物があれば残る)。
/// `kept` は、「ログの出力パス」を変えたときに作ったフォルダ。Python も作るので、中が空になっても残す
fn drop_own_events(dir: &Path, kept: &[PathBuf]) -> bool {
    let mut mine = false;
    for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
        if p.is_dir() {
            mine |= drop_own_events(&p, kept);
        } else if p.file_name().is_some_and(|n| { let n = n.to_string_lossy(); (n.contains("_出来事_") && n.ends_with("_PC-1.jsonl")) || (n.contains("_動作記録_") && n.ends_with("PC-1.log")) }) {
            std::fs::remove_file(p).unwrap();
            mine = true;
        }
    }
    mine && !kept.iter().any(|k| k.starts_with(dir)) && std::fs::remove_dir(dir).is_ok()
}

fn went_on(l: &J) -> bool {
    s(&l[2]).ends_with("(無いものとして続行)")
}

/// 共有へ書く要求の前に、ほかの出来事を起こす
type Before<'a> = &'a dyn Fn(usize, &Ask, &Nippou, &Path);

fn run(name: &str) {
    run_with(name, golden(name), None, &|_, _, _, _| {});
}

/// 見本は「前の処理に戻す」欄がある画面から取った。欄を外す前のひな形を入れた写しで、字の1つまで比べる
/// (いまのひな形が欄を外しただけなのと、`before` が前の版と同じなのは `tests/test_parts.py` が確かめる)
static BEFORE: LazyLock<PathBuf> = LazyLock::new(|| {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for f in std::fs::read_dir(from).unwrap().flatten() {
            let (from, to) = (f.path(), to.join(f.file_name()));
            if from.is_dir() { copy(&from, &to) } else { std::fs::copy(&from, &to).map(|_| ()).unwrap() }
        }
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("nippou_before");
    let _ = std::fs::remove_dir_all(&dir);
    copy(&repo().join("tools/nippou"), &dir);
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/before/nippou_settings.html"), dir.join("app/templates/settings.html")).unwrap();
    dir
});

fn setup(root: &Path) -> Setup {
    Setup {
        dir: BEFORE.clone(), bundle: repo(), token: TOKEN.into(), view: "desktop".into(), demo: false, alltools_local: root.join("複合"), alltools_settings: root.join("複合/runtime/settings.json"),
        default_shared: String::new(), exe: String::new(), claim: Arc::new(|_, _| Ok(Box::new(()))), tell: Arc::new(|_| {}),
    }
}

fn run_with(name: &str, g: J, only: Option<usize>, first: Before) {
    // 環境変数と、プログラムに1つの覚え(VC計算マスタの中身など)を使うので、1本ずつ
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    let mut d = Diff::default();
    for (n, scene) in list(&g["場面"]).iter().enumerate().filter(|(n, _)| only.is_none_or(|o| o == *n)) {
        let temp = Temp::new("biz_screens");
        let root = &temp.0;
        let home = root.join("家");
        let refs = home.join("NippouGwRef");
        for dir in [&refs, &root.join("控え"), &root.join("共有"), &root.join("PC1/runtime"), &root.join("PC1/data")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (file, statements) in scene["masters"].as_object().unwrap() {
            make_db(&refs.join(file), statements);
        }
        std::fs::write(root.join("PC1/runtime/user_config.json"), scene["conf"].to_string().replace("<場所>", &root.display().to_string().replace('\\', "\\\\"))).unwrap();
        place_files(root, &scene["plant"]);
        for (key, value) in [("HOME", &home), ("USERPROFILE", &home), ("NIPPOU_LOCAL_DIR", &root.join("PC1")), ("NIPPOU_DIST_DIR", &root.join("配布設定")), ("ALLTOOLS_LOCAL_DIR", &root.join("複合"))] {
            std::env::set_var(key, value);
        }
        std::env::set_var("COMPUTERNAME", "PC-1");
        std::env::remove_var("USERNAME");
        std::env::remove_var("ALLTOOLS_DISTRIBUTION_DIR");
        for (key, value) in scene["envs"].as_object().into_iter().flatten() {
            std::env::set_var(key, here(key, s(value), root));
        }
        for (name, at) in scene["times"].as_object().into_iter().flatten() {
            let file = std::fs::OpenOptions::new().write(true).open(root.join(name)).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(at.as_u64().unwrap())).unwrap();
        }
        let now = Arc::new(Mutex::new(Now::default()));
        let (says, scripts) = (Arc::new(Mutex::new(Vec::<J>::new())), Arc::new(Mutex::new(Vec::<String>::new())));
        let (at, (answers, kept)) = (now.clone(), (says.clone(), scripts.clone()));
        let me = Nippou::ready_at(setup(root), Box::new(move || *at.lock().unwrap()), Box::new(move |script, _| {
            let (says, mut scripts) = (answers.lock().unwrap(), kept.lock().unwrap());
            scripts.push(std::fs::read_to_string(script).unwrap().replace("\r\n", "\n"));
            Ok(Done { stdout: s(&says[(scripts.len() - 1) % says.len()]).into(), ..Done::default() })
        }));
        let mut want: BTreeMap<String, J> = BTreeMap::new();
        let mut before = BTreeMap::new();
        // 消した記録の番号は動かすたびに違う。答えに出た順に、見本の番号と対にする
        let mut ids: Vec<(String, String)> = Vec::new();
        let mut kept_dirs: Vec<PathBuf> = Vec::new();
        let mut went: [std::collections::BTreeSet<String>; 2] = Default::default();
        for (i, x) in list(&scene["steps"]).iter().enumerate() {
            match s(&x["act"]) {
                "SQL" => {
                    sql(&x["file"].as_str().map_or_else(|| places(root, &J::Null)["PC1"].clone(), |f| root.join(f)), &x["sql"]);
                    want = places(root, &scene["watch"]).iter().map(|(name, path)| (name.clone(), placed(&dump(path), root))).collect();
                    continue;
                }
                "権限" => {
                    me.read_rights();
                    continue;
                }
                "管理者" => {
                    me.set_admin(x["on"] == true);
                    continue;
                }
                "置く" => {
                    place_files(root, &x["put"]);
                    before = put_files(root, &me);
                    want = places(root, &scene["watch"]).iter().map(|(name, path)| (name.clone(), placed(&dump(path), root))).collect();
                    continue;
                }
                _ => {}
            }
            if before.is_empty() {
                before = put_files(root, &me);
            }
            // 見本は出来事を書かない。エラーの数の札が変わらないように、自分で書いた分は消しておく
            me.settle();
            drop_own_events(root, &kept_dirs);
            let mono = x["mono"].as_f64().unwrap();
            *now.lock().unwrap() = Now { at: s(&x["now"]).parse().unwrap(), mono, awake: mono };
            *says.lock().unwrap() = x["says"].as_array().cloned().unwrap_or_default();
            scripts.lock().unwrap().clear();
            let mut heads: Vec<(String, String)> = [("Host", "127.0.0.1"), ("X-Tool-Token", TOKEN), ("X-Tab", "た1")].map(|(k, v)| (k.into(), v.into())).into();
            heads.extend(x["heads"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), s(v).to_string())));
            if x.get("body").is_some() {
                heads.push(("Content-Type".into(), "application/json".into()));
            } else if x.get("parts").is_some() {
                heads.push(("Content-Type".into(), "multipart/form-data; boundary=区切り".into()));
            }
            let query = x["query"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), here("", &alltools_biz::pyjson::py_str(v), root))).collect();
            let ask = Ask { method: s(&x["act"]).into(), path: s(&x["path"]).into(), query, headers: heads, body: x.get("body").map_or_else(|| x.get("parts").map_or_else(Vec::new, form), |b| ids.iter().fold(here(".json", &b.to_string(), root), |t, (ours, theirs)| t.replace(theirs, ours)).into_bytes()) };
            first(i, &ask, &me, root);
            let heard = Arc::new(Mutex::new(Vec::new()));
            let sink = heard.clone();
            let a = log::with(Arc::new(move |name, level, text| sink.lock().unwrap().push(json!([name, level.name(), text]))), || me.answer(&ask));
            for told in heard.lock().unwrap().iter().filter(|l| l[0] == "nippou.logging") {
                kept_dirs.extend(s(&told[2]).strip_prefix("ログの書き先を移しました: ").and_then(|t| t.split(" → ").last()).and_then(|f| Path::new(f).parent()).map(Path::to_path_buf));
            }
            if ask.path.ends_with("/removal/delete") {
                let got: J = serde_json::from_slice(&a.body).unwrap();
                ids.extend(got["ids"].as_array().into_iter().flatten().map(|v| s(v).to_string()).zip(x["told"]["ids"].as_array().into_iter().flatten().map(|v| s(v).to_string())));
            }
            let same_ids = |v: J| -> J { if ids.is_empty() { v } else { serde_json::from_str(&ids.iter().fold(v.to_string(), |t, (ours, theirs)| t.replace(ours, theirs))).unwrap() } };
            let at = || format!("場面{n} {i} {} {} {}", ask.method, ask.path, x["query"]);
            d.same(|| at() + " 番号", &json!([x["status"], x["kind"]]), &json!([a.status, a.headers.iter().find(|(k, _)| k == "Content-Type").map(|(_, v)| v)]));
            d.same(at, &calm(&climbed(&x["told"])), &calm(&same_ids(told(&ask, &a, &me, root))));
            let quiet = ["nippou.access_bridge.importer", "nippou.services.agg_exclude"];
            let heard: Vec<J> = heard.lock().unwrap().iter().filter(|l| l[1] != "DEBUG" && !quiet.contains(&s(&l[0])) && !s(&l[2]).starts_with("集計から除きました"))
                .map(|l| json!([l[0], l[1], s(&hide(s(&l[2]), &me, root)).split('\n').next()])).collect();
            // 配布設定を読めない知らせは、読むたびに出る(読む回数は答えではない)ので、場面の終わりにまとめて比べる
            let (again, heard): (Vec<J>, Vec<J>) = heard.into_iter().partition(went_on);
            went[1].extend(again.iter().map(J::to_string));
            went[0].extend(list(&x["logs"]).iter().filter(|l| went_on(l)).map(J::to_string));
            // コイルのマスタが読めないわけは、Python は2行、Rust は1行にまとめて残す
            // 思わぬエラーの1行は、Rust では記録のファイルへ直に書く(答えの番号で引ける)
            let coil = |all: &J| -> J { list(all).iter().filter(|l| !(went_on(l) || l[0] == "nippou.app.events" || s(&l[2]).starts_with("コイル縦横") || s(&l[2]).starts_with("コイル割り数を読めません"))).cloned().collect() };
            d.same(|| at() + " 記録", &once(&calm(&climbed(&coil(&x["logs"])))), &once(&calm(&coil(&json!(heard)))));
            d.same(|| at() + " 台本", &x["scripts"], &placed(&json!(*scripts.lock().unwrap()), root));
            for (name, tables) in x["db"].as_object().into_iter().flatten() {
                let one = want.entry(name.clone()).or_insert_with(|| json!({}));
                for (table, rows) in tables.as_object().unwrap() {
                    one[table] = if rows[0].is_string() { rows[2].clone() } else { rows.clone() };
                }
            }
            let found: BTreeMap<String, J> = places(root, &scene["watch"]).iter().map(|(name, path)| (name.clone(), placed(&dump(path), root))).collect();
            d.same(|| at() + " DB", &calm(&climbed(&json!(want))), &calm(&same_ids(json!(found))));
            let after = put_files(root, &me);
            let changed: BTreeMap<&String, J> = after.keys().chain(before.keys()).filter(|k| after.get(*k) != before.get(*k)).map(|k| (k, after.get(k).cloned().unwrap_or(J::Null))).collect();
            d.same(|| at() + " ファイル", &x["files"], &json!(changed));
            before = after;
        }
        d.same(|| format!("場面{n} 読めなかった知らせ"), &json!(went[0]), &json!(went[1]));
    }
    d.end(name);
}
