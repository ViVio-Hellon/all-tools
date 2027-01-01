//! 手元の領域の場所。**Microsoft Store 版の Python が使ってきた場所も見て、前の続きから使う**
//!
//! Store 版の Python が `%LOCALAPPDATA%\<名前>` に書いた物は、Windows が
//! `%LOCALAPPDATA%\Packages\PythonSoftwareFoundation.Python…\LocalCache\Local\<名前>` へ振り替えている。
//! exe からは振り替わらないので、いちばん新しい設定・手元DB(`data`)が在るほうを使う

use std::path::{Path, PathBuf};
use std::time::SystemTime;

const STORE: &str = "PythonSoftwareFoundation.Python.";

fn named(env: &str) -> Option<PathBuf> {
    std::env::var(env).ok().filter(|t| !t.trim().is_empty()).map(|t| t.trim().into())
}

/// `data` の中でいちばん新しい日時(無ければ `None`)
fn newest(root: &Path) -> Option<SystemTime> {
    std::fs::read_dir(root.join("data")).ok()?.flatten().filter_map(|f| f.metadata().ok().filter(|m| m.is_file())?.modified().ok()).max()
}

/// `base` の下で、Store 版の Python の `name` が置かれる場所(まだ無いものも)
fn stores(base: &Path, name: &str) -> Vec<PathBuf> {
    std::fs::read_dir(base.join("Packages")).into_iter().flatten().flatten()
        .filter(|f| f.file_name().to_string_lossy().starts_with(STORE)).map(|f| f.path().join("LocalCache"))
        .filter(|cache| cache.is_dir()).map(|cache| cache.join("Local").join(name)).collect()
}

/// いま使う場所 `local` と、どれかの Python が同じツールを動かすときに使う場所ぜんぶ(錠を掛ける所)
pub fn all_roots(env: &str, name: &str, local: &Path) -> Vec<PathBuf> {
    let mut roots = vec![local.to_path_buf()];
    if let (None, Some(base)) = (named(env), named("LOCALAPPDATA")) {
        roots.push(base.join(name));
        roots.extend(stores(&base, name));
    }
    let mut seen = std::collections::HashSet::new();
    roots.retain(|root| seen.insert(root.clone()));
    roots
}

/// `base` の下の `name`。Store 版の Python の場所のほうが新しければ、そちら
pub fn under(base: &Path, name: &str) -> PathBuf {
    let plain = base.join(name);
    let mut best = (newest(&plain), plain);
    for root in stores(base, name) {
        let at = newest(&root);
        if at > best.0 {
            best = (at, root);
        }
    }
    best.1
}

/// `env` に場所があればそちら。無ければ `%LOCALAPPDATA%`(開発機では `$XDG_DATA_HOME` か `~/.local/share`)の下
pub fn local_root(env: &str, name: &str) -> PathBuf {
    if let Some(dir) = named(env) {
        return dir;
    }
    match named("LOCALAPPDATA") {
        Some(base) => under(&base, name),
        None => named("XDG_DATA_HOME").unwrap_or_else(|| named("HOME").unwrap_or_default().join(".local").join("share")).join(name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 新しいほうの場所を続けて使う() {
        let base = std::env::temp_dir().join(format!("alltools_home_{}", std::process::id()));
        let store = base.join("Packages/PythonSoftwareFoundation.Python.3.12_abc/LocalCache/Local/Tool");
        let put = |root: &Path, sec: u64| {
            std::fs::create_dir_all(root.join("data")).unwrap();
            let f = std::fs::File::create(root.join("data/user_settings.json")).unwrap();
            f.set_modified(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(sec)).unwrap();
        };
        assert_eq!(under(&base, "Tool"), base.join("Tool"), "どちらも無ければ、ふつうの場所");
        std::fs::create_dir_all(base.join("Tool/logs")).unwrap();
        put(&store, 1000);
        assert_eq!(under(&base, "Tool"), store, "設定が在るのは Store 版の場所だけ");
        put(&base.join("Tool"), 2000);
        assert_eq!(under(&base, "Tool"), base.join("Tool"));
        put(&store, 3000);
        assert_eq!(under(&base, "Tool"), store);
        std::fs::remove_dir_all(&base).unwrap();
    }
}
