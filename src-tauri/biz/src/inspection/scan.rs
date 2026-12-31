//! 点検表を探して一覧にする。元: `inspection_service.py`(前半)と `models/inspection.py`。
//!
//! 点検表フォルダ → カテゴリー → サブカテゴリー → Excel・Word。読めなかったフォルダの点検表は、
//! 前の一覧から残して出す(共有が一瞬切れただけで、画面から消えないように)

use std::collections::HashMap;
use std::fs::{DirEntry, Metadata};
use std::io;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value as J};
use sha1::{Digest, Sha1};

use crate::pynum::strip;
use crate::pyos::strerror;
use crate::pypath::{confirmed_missing, fold, join, splitext};
use crate::pystr::casefold;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    pub name: String,
    pub file_name: String,
    pub category: String,
    pub subcategory: String,
    pub path: String,
    pub ext: String,
    pub size: u64,
    pub modified: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Unmatched {
    pub file_name: String,
    pub expected_prefix: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sub {
    pub name: String,
    pub items: Vec<Item>,
    pub unmatched: Vec<Unmatched>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Category {
    pub name: String,
    pub subs: Vec<Sub>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Trouble {
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Inventory {
    pub root: String,
    pub root_exists: bool,
    pub scanned_at: f64,
    pub scan_ms: i64,
    pub categories: Vec<Category>,
    pub total_files: i64,
    pub listed_files: i64,
    pub errors: Vec<Trouble>,
    /// 点検表フォルダそのものに届かない(無いと確かめたのではない)
    pub unreadable: bool,
    /// 前の一覧から残して出している数
    pub kept: i64,
    pub notice: String,
}

pub fn seconds(t: SystemTime) -> f64 {
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as f64 + 1e-9 * d.subsec_nanos() as f64,
        Err(e) => -e.duration().as_secs_f64(),
    }
}

pub fn item_id(category: &str, sub: &str, file: &str) -> String {
    let hash = Sha1::digest(casefold(&format!("{category}/{sub}/{file}")).as_bytes());
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

/// 画面に出す名前。`カテゴリ_サブカテゴリ_` で始まらないものは `None`(出さない)
pub fn display_name(category: &str, sub: &str, base: &str, require_prefix: bool) -> Option<String> {
    let name = strip(base);
    let prefix = format!("{category}_{sub}_");
    let n = prefix.chars().count();
    let head: String = name.chars().take(n).collect();
    if head.to_lowercase() == prefix.to_lowercase() {
        return Some(name.chars().skip(n).collect());
    }
    (!require_prefix).then(|| name.to_string())
}

/// 先を見に行くのは、つなぎ(リンク)のときだけ。共有ではそのたびに待つので
fn kind(e: &DirEntry, dir: bool) -> io::Result<bool> {
    let t = e.file_type()?;
    if !t.is_symlink() {
        return Ok(if dir { t.is_dir() } else { t.is_file() });
    }
    match std::fs::metadata(e.path()) {
        Ok(m) => Ok(if dir { m.is_dir() } else { m.is_file() }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn facts(e: &DirEntry) -> io::Result<Metadata> {
    if e.file_type()?.is_symlink() { std::fs::metadata(e.path()) } else { e.metadata() }
}

/// (名前, 道, 中身)。名前の順
fn entries(path: &str, dir: bool, errors: &mut Vec<Trouble>, want: impl Fn(&str) -> bool) -> Vec<(String, String, DirEntry)> {
    let mut found = Vec::new();
    let read = || -> io::Result<Vec<DirEntry>> { std::fs::read_dir(path)?.collect() };
    let list = match read() {
        Ok(l) => l,
        Err(e) => {
            errors.push(Trouble { path: path.into(), message: format!("フォルダを読み取れません: {}", strerror(&e)) });
            return found;
        }
    };
    for e in list {
        let name = e.file_name().to_string_lossy().into_owned();
        if !want(&name) {
            continue;
        }
        let at = join(path, &name);
        match kind(&e, dir) {
            Ok(true) => found.push((name, at, e)),
            Ok(false) => {}
            // 黙って飛ばさない(その点検表が「無い」ように見えてしまう)
            Err(why) => errors.push(Trouble {
                path: at,
                message: format!("{}を読み取れません: {}", if dir { "フォルダ" } else { "ファイル" }, strerror(&why)),
            }),
        }
    }
    found.sort_by_cached_key(|(n, ..)| casefold(n));
    found
}

pub const UNREADABLE_ROOT: &str = "点検表フォルダに届きません(共有フォルダにつながらない・権限など)";

impl Inventory {
    pub fn find(&self, id: &str) -> Option<&Item> {
        self.categories.iter().flat_map(|c| &c.subs).flat_map(|s| &s.items).find(|i| i.id == id)
    }

    /// 見えないとき、無いと確かめられたのか、届かないだけかを分ける
    fn mark_unreadable(&mut self) {
        if self.root.is_empty() || confirmed_missing(Path::new(&self.root)) {
            return;
        }
        self.unreadable = true;
        let root = fold(&self.root);
        if !self.errors.iter().any(|e| fold(&e.path) == root) {
            self.errors.insert(0, Trouble { path: self.root.clone(), message: UNREADABLE_ROOT.into() });
        }
    }

    fn errors_json(&self) -> J {
        self.errors.iter().take(50).map(|e| json!({"path": e.path, "message": e.message})).collect()
    }

    /// 画面に返す形(場所は入れない)
    pub fn to_dict(&self) -> J {
        json!({
            "root": self.root, "root_exists": self.root_exists, "scanned_at": self.scanned_at, "scan_ms": self.scan_ms,
            "total_files": self.total_files, "listed_files": self.listed_files,
            "unmatched_files": self.total_files - self.listed_files, "errors": self.errors_json(),
            "unreadable": self.unreadable, "kept": self.kept, "notice": self.notice,
            "categories": self.categories.iter().map(|c| json!({"name": c.name, "subcategories": c.subs.iter().map(|s| json!({
                "name": s.name,
                "items": s.items.iter().map(|i| json!({"id": i.id, "name": i.name, "file_name": i.file_name, "category": i.category,
                    "subcategory": i.subcategory, "ext": i.ext, "size": i.size, "modified": i.modified})).collect::<J>(),
                "unmatched": unmatched_json(s),
            })).collect::<J>()})).collect::<J>(),
        })
    }

    /// 控え(`inventory_cache.json`)の形。場所も持つ
    pub fn to_cache(&self) -> J {
        json!({
            "version": 1, "root": self.root, "root_exists": self.root_exists, "scanned_at": self.scanned_at, "scan_ms": self.scan_ms,
            "total_files": self.total_files, "listed_files": self.listed_files, "errors": self.errors_json(),
            "categories": self.categories.iter().map(|c| json!({"name": c.name, "subcategories": c.subs.iter().map(|s| json!({
                "name": s.name,
                "items": s.items.iter().map(|i| json!({"id": i.id, "name": i.name, "file_name": i.file_name, "path": i.path,
                    "ext": i.ext, "size": i.size, "modified": i.modified})).collect::<J>(),
                "unmatched": unmatched_json(s),
            })).collect::<J>()})).collect::<J>(),
        })
    }

    pub fn from_cache(data: &J) -> Option<Inventory> {
        if data.get("version")?.as_i64()? != 1 {
            return None;
        }
        let text = |v: &J, k: &str| v.get(k)?.as_str().map(String::from);
        let whole = |k: &str| data.get(k).map_or(Some(0), J::as_i64);
        let errors = data.get("errors").and_then(J::as_array).map_or_else(Vec::new, |a| {
            a.iter().map(|e| Trouble { path: text(e, "path").unwrap_or_default(), message: text(e, "message").unwrap_or_default() }).collect()
        });
        let mut categories = Vec::new();
        for c in data.get("categories")?.as_array()? {
            let mut cat = Category { name: text(c, "name")?, subs: Vec::new() };
            for s in c.get("subcategories")?.as_array()? {
                let mut sub = Sub { name: text(s, "name")?, ..Sub::default() };
                for i in s.get("items")?.as_array()? {
                    sub.items.push(Item {
                        id: text(i, "id")?, name: text(i, "name")?, file_name: text(i, "file_name")?, category: cat.name.clone(),
                        subcategory: sub.name.clone(), path: text(i, "path")?, ext: text(i, "ext")?, size: i.get("size")?.as_u64()?,
                        modified: i.get("modified")?.as_f64()?,
                    });
                }
                for u in s.get("unmatched")?.as_array()? {
                    sub.unmatched.push(Unmatched { file_name: text(u, "file_name")?, expected_prefix: text(u, "expected_prefix")? });
                }
                cat.subs.push(sub);
            }
            categories.push(cat);
        }
        Some(Inventory {
            root: text(data, "root")?, root_exists: data.get("root_exists")?.as_bool()?, scanned_at: data.get("scanned_at")?.as_f64()?,
            scan_ms: whole("scan_ms")?, total_files: whole("total_files")?, listed_files: whole("listed_files")?, errors, categories,
            ..Inventory::default()
        })
    }
}

fn unmatched_json(s: &Sub) -> J {
    s.unmatched.iter().map(|u| json!({"file_name": u.file_name, "expected_prefix": u.expected_prefix})).collect()
}

pub fn scan_folder(root: &str, extensions: &[String], require_prefix: bool, mut progress: impl FnMut(i64, &str)) -> Inventory {
    let started = Instant::now();
    let is_dir = || !root.is_empty() && Path::new(root).is_dir();
    let mut inv = Inventory { root: root.into(), root_exists: is_dir(), scanned_at: seconds(SystemTime::now()), ..Inventory::default() };
    if !inv.root_exists {
        inv.mark_unreadable();
        return inv;
    }
    let exts: Vec<String> = extensions.iter().map(|e| e.to_lowercase().trim_start_matches('.').to_string()).collect();
    let mut errors = Vec::new();
    for (cat_name, cat_path, _) in entries(root, true, &mut errors, |_| true) {
        let mut cat = Category { name: cat_name, subs: Vec::new() };
        for (sub_name, sub_path, _) in entries(&cat_path, true, &mut errors, |_| true) {
            let mut sub = Sub { name: sub_name, ..Sub::default() };
            // `~$` は Excel・Word が作る一時ファイル
            let want = |n: &str| !n.starts_with("~$") && exts.iter().any(|e| splitext(n).1.trim_start_matches('.').to_lowercase() == *e);
            for (file_name, path, entry) in entries(&sub_path, false, &mut errors, want) {
                inv.total_files += 1;
                let (base, ext) = splitext(&file_name);
                let Some(name) = display_name(&cat.name, &sub.name, base, require_prefix) else {
                    sub.unmatched.push(Unmatched { expected_prefix: format!("{}_{}_", cat.name, sub.name), file_name });
                    continue;
                };
                let (size, modified) = facts(&entry).map_or((0, 0.0), |m| (m.len(), m.modified().map_or(0.0, seconds)));
                sub.items.push(Item {
                    id: item_id(&cat.name, &sub.name, &file_name), name, ext: ext.trim_start_matches('.').to_lowercase(),
                    category: cat.name.clone(), subcategory: sub.name.clone(), path, size, modified, file_name,
                });
                inv.listed_files += 1;
            }
            progress(inv.total_files, &format!("{} > {}", cat.name, sub.name));
            // 点検表が1つも無いサブカテゴリーは出さない(VBA版と同じ)
            if !sub.items.is_empty() || !sub.unmatched.is_empty() {
                cat.subs.push(sub);
            }
        }
        if !cat.subs.is_empty() {
            inv.categories.push(cat);
        }
    }
    inv.errors = errors;
    if !inv.errors.is_empty() && !is_dir() {
        // 調べている途中で見えなくなった。途中までの一覧を「見えている一覧」にしない
        inv = Inventory { root: root.into(), scanned_at: inv.scanned_at, errors: inv.errors, ..Inventory::default() };
        inv.mark_unreadable();
    }
    inv.scan_ms = started.elapsed().as_millis() as i64;
    inv
}

/// 読めなかったフォルダの点検表を、前の一覧から残した一覧(元: `keep_unread`)
pub fn keep_unread(scanned: &Inventory, previous: Option<&Inventory>) -> Inventory {
    let Some(old) = previous.filter(|p| p.root_exists && !scanned.errors.is_empty() && fold(&p.root) == fold(&scanned.root)) else {
        return scanned.clone();
    };
    if !scanned.root_exists && !scanned.unreadable {
        return scanned.clone(); // 無いと確かめた
    }
    let bad: std::collections::HashSet<String> = scanned.errors.iter().map(|e| fold(&e.path)).collect();
    let root = &scanned.root;
    if scanned.unreadable || bad.contains(&fold(root)) {
        return Inventory {
            root: root.clone(), scan_ms: scanned.scan_ms, errors: scanned.errors.clone(), unreadable: scanned.unreadable,
            kept: old.listed_files, root_exists: true,
            notice: "点検表フォルダを読めませんでした(共有フォルダにつながらない・権限など)。\
                     前の一覧のまま出しています。少しして「再読込」を押してください".into(),
            ..old.clone()
        };
    }
    let mut out = scanned.clone();
    let at: HashMap<String, usize> = out.categories.iter().enumerate().map(|(i, c)| (c.name.clone(), i)).collect();
    let mut kept = 0;
    for old_cat in &old.categories {
        let cat_path = join(root, &old_cat.name);
        let cat_bad = bad.contains(&fold(&cat_path));
        let mut place = at.get(&old_cat.name).copied();
        for old_sub in &old_cat.subs {
            let whole = cat_bad || bad.contains(&fold(&join(&cat_path, &old_sub.name)));
            let here = place.and_then(|i| out.categories[i].subs.iter().position(|s| s.name == old_sub.name));
            let have: Vec<&str> = here.map_or_else(Vec::new, |s| out.categories[place.unwrap()].subs[s].items.iter().map(|i| i.id.as_str()).collect());
            let take: Vec<Item> = old_sub.items.iter().filter(|i| (whole || bad.contains(&fold(&i.path))) && !have.contains(&i.id.as_str())).cloned().collect();
            let unmatched = if whole && here.is_none() { old_sub.unmatched.clone() } else { Vec::new() };
            if take.is_empty() && unmatched.is_empty() {
                continue;
            }
            kept += take.len() as i64;
            let i = *place.get_or_insert_with(|| {
                out.categories.push(Category { name: old_cat.name.clone(), subs: Vec::new() });
                out.categories.len() - 1
            });
            let subs = &mut out.categories[i].subs;
            match here {
                Some(s) => {
                    subs[s].items.extend(take);
                    subs[s].items.sort_by_cached_key(|i| casefold(&i.file_name));
                }
                None => {
                    subs.push(Sub { name: old_sub.name.clone(), items: take, unmatched });
                    subs.sort_by_cached_key(|s| casefold(&s.name));
                }
            }
        }
    }
    if kept == 0 {
        return scanned.clone();
    }
    out.categories.sort_by_cached_key(|c| casefold(&c.name));
    out.total_files += kept;
    out.listed_files += kept;
    out.kept = kept;
    out.unreadable = false;
    out.notice = format!("読めなかったフォルダがあります({} 件)。そのフォルダの点検表 {kept} 件は前の一覧のまま出しています。\
                          少しして「再読込」を押してください", scanned.errors.len());
    out
}
