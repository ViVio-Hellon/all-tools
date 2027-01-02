//! 配布用フォルダを作る(`--make-dist`)
#![allow(non_snake_case)]

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};

use alltools_biz::make_dist::{build, Refused, Want, EXE};
use chrono::NaiveDateTime;

struct Place(PathBuf);

impl Place {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("alltools_dist_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
    fn put(&self, name: &str, text: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }
    fn want(&self) -> Want {
        Want { out: None, stamped: false, settings: true, force: false, zip: false, exe: self.put("作った.exe", "MZ") }
    }
    /// 小さな一式
    fn set(&self) -> PathBuf {
        for name in ["README.md", "Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat", "portal/templates/a.html", "docs/a.md", "scripts/make_dist.bat", "scripts/make_shortcuts.vbs", "tools/k/app/static/a.js"] {
            self.put(&format!("一式/{name}"), name);
        }
        self.put("一式/config/app.json", r#"{"version": "9.8.7", "display_name": "日報複合ツール"}"#);
        self.put("一式/config/tools.json", r#"{"portal": {}, "tools": [{"id": "k", "title": "看板", "dir": "tools/k"}]}"#);
        self.0.join("一式")
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn now() -> NaiveDateTime {
    "2027-01-02T03:04:06".parse().unwrap()
}

fn names(dir: &Path) -> BTreeSet<String> {
    fn walk(dir: &Path, top: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() { walk(&path, top, out) } else { out.insert(path.strip_prefix(top).unwrap().to_string_lossy().replace('\\', "/")); }
        }
    }
    let mut out = BTreeSet::new();
    walk(dir, dir, &mut out);
    out
}

#[test]
fn この一式から作ると_配るものだけが全部入る() {
    let place = Place::new("whole");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
    let out = place.0.join("できた");
    let (made, lines) = build(root, &Want { out: Some(out.clone()), ..place.want() }, now()).unwrap();
    assert_eq!(made, out);
    let have = names(&out);
    for name in [EXE, "配布メモ.txt", "Start.vbs", "config/tools.json", "portal/templates/shell.html", "portal/static/js/shell.js", "scripts/make_dist.bat", "scripts/make_shortcuts.vbs",
                 "tools/nippou/app/templates/base.html", "tools/nippou/config/gw_rules.json", "tools/kanban/app/static/js/app.js", "tools/calendar/config/app.json", "tools/inspection/app/vbscript/excel_worker.vbs"] {
        assert!(have.contains(name), "{name} が入っていない");
    }
    let bad: Vec<_> = have.iter().filter(|n| n.ends_with(".py") || n.starts_with("src-tauri") || n.starts_with("crates") || n.contains("/tests/") || n.contains(".git") || n.ends_with(".log")).collect();
    assert!(bad.is_empty(), "{bad:?}");
    assert!(lines.contains(&format!("ファイル数: {}", have.len())), "{lines:?}");
    let memo = std::fs::read_to_string(out.join("配布メモ.txt")).unwrap();
    assert!(memo.contains("Python は要りません") && memo.contains("フォルダーごと置き換える"));
}

#[test]
fn 手元の物は紛れず_配布設定は言われたとおりに入る() {
    let place = Place::new("settings");
    let root = place.set();
    for name in ["一式/配布設定/日報複合ツール.json", "一式/tools/k/配布設定/設定.json"] {
        place.put(name, r#"{"settings": {"shared_db_dir": "ひみつの場所"}, "tools": {}}"#);
    }
    for name in ["一式/logs/x.txt", "一式/data/x", "一式/tests/x", "一式/portal/x.log", "一式/tools/k/~$a.xlsx", "一式/tools/k/a.sqlite3-wal", "一式/私のメモ.txt"] {
        place.put(name, "x");
    }
    let (out, lines) = build(&root, &place.want(), now()).unwrap();
    assert_eq!(out, place.0.join("日報複合_VER9.8.7").join("日報複合ツール"));
    let have = names(&out);
    assert_eq!(have.len(), 17, "{have:?}");
    assert!(have.contains("配布設定/日報複合ツール.json") && have.contains("tools/k/配布設定/設定.json"));
    assert!(lines.iter().any(|l| l.contains("shared_db_dir")) && !lines.concat().contains("ひみつ"), "{lines:?}");
    let (out, lines) = build(&root, &Want { settings: false, stamped: true, ..place.want() }, now()).unwrap();
    assert_eq!(out, place.0.join("日報複合_VER9.8.7_20270102_030406").join("日報複合ツール"));
    assert!(!names(&out).iter().any(|n| n.contains("配布設定")) && lines.contains(&"看板の配布設定は入れていません".to_string()));
}

#[test]
fn 断るときは前の物を消さない() {
    let place = Place::new("refuse");
    let root = place.set();
    let no = |want: Want| match build(&root, &want, now()) {
        Err(Refused::No(why)) => why,
        other => panic!("断らない: {other:?}"),
    };
    let kept = place.put("前の/a.txt", "前");
    assert!(no(Want { out: Some(place.0.join("前の")), ..place.want() }).contains("中身があります"));
    assert!(no(Want { out: Some(root.join("中")), ..place.want() }).contains("中には作れません"));
    assert!(no(Want { out: Some(place.0.join("前の")), force: true, exe: root.join("無い.exe"), ..place.want() }).contains(EXE));
    std::fs::remove_file(root.join("stop.bat")).unwrap();
    assert!(no(Want { out: Some(place.0.join("前の")), force: true, ..place.want() }).contains("stop.bat"));
    assert!(kept.is_file());
    place.put("一式/stop.bat", "x");
    build(&root, &Want { out: Some(place.0.join("前の")), force: true, ..place.want() }, now()).unwrap();
    assert!(!kept.exists() && place.0.join("前の").join(EXE).is_file());
}

#[test]
fn zipの名前には版が入り_中の最上位は版なし() {
    let place = Place::new("zip");
    let (out, _) = build(&place.set(), &Want { zip: true, ..place.want() }, now()).unwrap();
    let raw = std::fs::read(out.parent().unwrap().join("日報複合ツール_VER9.8.7.zip")).unwrap();
    // 目録(終わりの22バイトが指す所)から、名前と中身を取り出す
    let n16 = |at: usize| u16::from_le_bytes(raw[at..at + 2].try_into().unwrap()) as usize;
    let n32 = |at: usize| u32::from_le_bytes(raw[at..at + 4].try_into().unwrap()) as usize;
    let end = raw.len() - 22;
    let (count, mut at) = (n16(end + 10), n32(end + 16));
    let mut have = BTreeSet::new();
    for _ in 0..count {
        assert_eq!(&raw[at..at + 4], b"PK\x01\x02");
        let (packed, whole, len, local) = (n32(at + 20), n32(at + 24), n16(at + 28), n32(at + 42));
        let name = std::str::from_utf8(&raw[at + 46..at + 46 + len]).unwrap();
        let body = &raw[local + 30 + n16(local + 26) + n16(local + 28)..][..packed];
        let mut text = Vec::new();
        flate2::read::DeflateDecoder::new(body).read_to_end(&mut text).unwrap();
        let name = name.strip_prefix("日報複合ツール/").unwrap();
        assert_eq!((text.len(), &text), (whole, &std::fs::read(out.join(name)).unwrap()), "{name}");
        have.insert(name.to_string());
        at += 46 + len;
    }
    assert_eq!(have, names(&out));
}
