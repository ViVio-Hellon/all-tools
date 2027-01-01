//! 看板だけを配るフォルダを作る(元: `scripts/make_dist.py`。設定画面の「配布用フォルダを作る」)

use std::io;
use std::path::{Path, PathBuf};

use chrono::NaiveDateTime;

use super::conf::Facts;
use super::site;
use crate::pyos::{abspath, error_text, file_name};

const DISPLAY: &str = "資材発注看板システム";
const SETTINGS: &str = "配布設定";
/// 配るもの
const INCLUDE: [&str; 25] = [
    "README.md", "requirements.txt", "Start.vbs", "start.bat", "stop.bat", "run_kanban.bat", "run_kanban_warehouse.bat", "start_app.py", "server.py", "boot_server.py", "launch_guard.py", "bridge.py",
    "process_manager.py", "main.py", "remote_stop.py", "ui_memory.py", "save_out.py", "export_distribution.py", "app", "config", "docs", "kanban", "dbkit", "tools", "scripts",
];
/// 配らないもの(名前そのもの・始まり・終わり)
const NAMES: [&str; 6] = ["__pycache__", ".pytest_cache", ".coverage", "htmlcov", ".DS_Store", "Thumbs.db"];
const ENDS: [&str; 6] = [".pyc", ".pyo", ".tmp", ".sqlite3", ".accdb", ".laccdb"];
const PARTS: [&str; 2] = [".bak-", ".sqlite3-"];
const FORBIDDEN: [&str; 3] = ["data", "tests", ".git"];
const WHOLE: &str = "デスクトップ版は日報複合ツール(日報複合ツール.exe)の窓の「看板」のタブで使います。この配布は看板だけのブラウザ版です。日報複合ツールごと配るときは、\
                     日報複合ツールのフォルダの scripts\\make_dist.bat を使ってください";

/// 作らなかったわけ
#[derive(Debug)]
pub enum Refused {
    /// 断った
    No(String),
    /// 読み書きの失敗
    Io(String),
}

fn excluded(name: &str) -> bool {
    let fold = |t: &str| if cfg!(windows) { t.to_lowercase() } else { t.to_string() };
    let name = fold(name);
    NAMES.iter().any(|n| fold(n) == name) || ENDS.iter().any(|e| name.ends_with(e)) || PARTS.iter().any(|p| name.contains(p)) || name.starts_with(".coverage.")
}

fn failed<'a>(path: &'a Path) -> impl Fn(io::Error) -> Refused + 'a {
    move |e| Refused::Io(error_text(&e, path))
}

/// 中の名前。配らないものは除く
fn entries(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let mut out = vec![];
    for e in std::fs::read_dir(dir).map_err(failed(dir))? {
        let path = e.map_err(failed(dir))?.path();
        if !excluded(&file_name(&path)) {
            out.push(path);
        }
    }
    Ok(out)
}

fn copy(from: &Path, to: &Path) -> Result<(), Refused> {
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(failed(to))?;
        for path in entries(from)? {
            copy(&path, &to.join(file_name(&path)))?;
        }
        return Ok(());
    }
    std::fs::copy(from, to).map_err(failed(from))?;
    // 更新時刻も写す(置けないだけなら、そのまま)
    if let Ok(at) = std::fs::metadata(from).and_then(|m| m.modified()) {
        let _ = std::fs::File::options().write(true).open(to).and_then(|f| f.set_modified(at));
    }
    Ok(())
}

fn files(dir: &Path) -> usize {
    std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).map(|p| if p.is_dir() { files(&p) } else { 1 }).sum()
}

/// 前に作ったものに重ねない置き場所(アプリの隣)
pub fn place(root: &Path, version: &str, now: NaiveDateTime) -> PathBuf {
    root.parent().unwrap_or(root).join(format!("{DISPLAY}_VER{version}_{}", now.format("%Y%m%d_%H%M%S"))).join(DISPLAY)
}

/// 作る。(できたフォルダ, 画面に出す行)
pub fn build(facts: &Facts, root: &Path, version: &str, with_settings: bool, now: NaiveDateTime) -> Result<(PathBuf, Vec<String>), Refused> {
    let out = abspath(&place(root, version, now));
    let taken = out.exists() && std::fs::read_dir(&out).map_err(failed(&out))?.next().is_some();
    if taken {
        return Err(Refused::No(format!("{} はもうあって、中身があります。\n別の場所を --out で指定するか、--force で作り直してください。", out.display())));
    }
    let missing: Vec<&str> = INCLUDE.into_iter().filter(|n| !root.join(n).exists()).collect();
    if !missing.is_empty() {
        return Err(Refused::No(format!("配るはずのファイルがありません: {}", missing.join(", "))));
    }
    std::fs::create_dir_all(&out).map_err(failed(&out))?;
    for name in INCLUDE {
        copy(&root.join(name), &out.join(name))?;
    }
    let mut lines = vec![format!("配布用フォルダを作りました: {}", out.display()), format!("版: VER{version}"), WHOLE.into()];
    let dist = Path::new(&facts.dist);
    if with_settings && dist.is_dir() {
        copy(dist, &out.join(SETTINGS))?;
        lines.push(format!("{SETTINGS} フォルダを入れました(配った先が起動時に読み込みます):"));
        lines.extend(site::packed(facts, &out.join(SETTINGS)));
    } else {
        lines.push("配布設定は入れていません。配った先で 1 台ずつ設定画面から接続先と管理者パスワードを設定してください。".into());
        if with_settings {
            lines.push("  (設定画面の「配布設定」で書き出すと、次からは一緒に配れます)".into());
        }
    }
    let leaked: Vec<&str> = FORBIDDEN.into_iter().filter(|n| out.join(n).exists()).collect();
    if !leaked.is_empty() {
        let _ = std::fs::remove_dir_all(&out);
        return Err(Refused::No(format!("配ってはいけないものが入ったため、作るのをやめました: {}", leaked.join(", "))));
    }
    lines.push(format!("ファイル数: {}", files(&out)));
    let note = out.join("配布メモ.txt");
    std::fs::write(&note, format!("\u{feff}{}", memo(&lines, now).replace('\n', "\r\n"))).map_err(failed(&note))?;
    Ok((out, lines))
}

fn memo(lines: &[String], now: NaiveDateTime) -> String {
    format!("{DISPLAY} 配布メモ({})\n\n{}\n\n配った先ですること\n  1. 決まった場所の {DISPLAY}\\ に中身ごと上書きする\n     (フォルダー名を変えない・版の付いた名前で置かない。業務ツール統合ランチャーは\n     決まった場所のフォルダーを起動するため)\n  \
             2. Python 3.9 以降と、Flask・waitress が入っているか確かめる\n     (入っていなければ: python -m pip install -r requirements.txt)\n  3. Start.vbs で起動する(ブラウザ版)。配布設定があれば、このとき読み込みます\n  \
             4. 設定画面の「この端末」で担当ラインとモードを選ぶ(端末ごとに違います)\n\n入れていないもの: data(端末ごとの設定)・tests\n", now.format("%Y-%m-%d %H:%M"), lines.join("\n"))
}
