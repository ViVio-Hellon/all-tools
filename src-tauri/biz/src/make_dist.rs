//! 日報複合ツール一式の配布用フォルダを作る(`日報複合ツール.exe --make-dist`。`scripts\make_dist.bat` と、
//! 看板の設定画面の「配布用フォルダを作る」が使う)
//!
//! 手でフォルダをコピーすると、その端末のログや手元のデータまで紛れる。**配るものだけ**を新しいフォルダへ写す。
//!
//! ```text
//! <一式の隣>\日報複合_VERx.y.z\日報複合ツール\              作る物(版なし。ランチャーは決まった場所の名前で起こす)
//! <一式の隣>\日報複合_VERx.y.z\日報複合ツール_VERx.y.z.zip   --zip のとき(中の最上位は 日報複合ツール\)
//! ```

use std::io::{self, Seek, Write};
use std::path::{Path, PathBuf};

use chrono::{Datelike, NaiveDateTime, Timelike};
use serde_json::Value as J;

use crate::pyos::{abspath, error_text, file_name};

pub const EXE: &str = "日報複合ツール.exe";
const SETTINGS: &str = "配布設定";
const WHOLE: &str = "日報複合ツール.json";
/// 直下で配るもの。`tools` は `config\tools.json` にあるツールだけ
const INCLUDE: [&str; 9] = ["README.md", "Start.vbs", "start.bat", "stop.bat", "launcher_check.bat", "launcher_stop.bat", "config", "portal", "docs"];
/// 直下の `scripts` で配るもの(ほかは開発の道具)
const SCRIPTS: [&str; 2] = ["make_dist.bat", "make_shortcuts.vbs"];
/// 中にあっても配らないもの(名前そのもの・始まり・終わり・途中)。フォルダならその下ごと
const NAMES: [&str; 10] = [".git", ".gitignore", ".gitattributes", ".DS_Store", "Thumbs.db", "tests", "logs", "__pycache__", "app.local.json", "site.json"];
const STARTS: [&str; 1] = ["~$"];
const ENDS: [&str; 7] = [".log", ".tmp", ".sqlite3", ".accdb", ".laccdb", ".db", ".pyc"];
const PARTS: [&str; 2] = [".bak-", ".sqlite3-"];

pub struct Want {
    /// 作る場所。無ければ一式の隣
    pub out: Option<PathBuf>,
    /// 前に作ったものと重ねないよう、親のフォルダーに日時も付ける
    pub stamped: bool,
    pub settings: bool,
    /// 作る場所に中身があれば消して作り直す
    pub force: bool,
    pub zip: bool,
    pub exe: PathBuf,
}

/// 作らなかったわけ
#[derive(Debug)]
pub enum Refused {
    /// 断った
    No(String),
    /// 読み書きの失敗
    Io(String),
}

fn failed(path: &Path) -> impl Fn(io::Error) -> Refused + '_ {
    move |e| Refused::Io(error_text(&e, path))
}

fn excluded(name: &str) -> bool {
    let fold = |t: &str| if cfg!(windows) { t.to_lowercase() } else { t.to_string() };
    let name = fold(name);
    NAMES.iter().any(|n| fold(n) == name) || STARTS.iter().any(|s| name.starts_with(s)) || ENDS.iter().any(|e| name.ends_with(e)) || PARTS.iter().any(|p| name.contains(p))
}

fn sorted(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let mut all = std::fs::read_dir(dir).and_then(|d| d.map(|e| e.map(|e| e.path())).collect::<io::Result<Vec<_>>>()).map_err(failed(dir))?;
    all.sort();
    Ok(all)
}

fn copy(from: &Path, to: &Path) -> Result<(), Refused> {
    if from.is_dir() {
        std::fs::create_dir_all(to).map_err(failed(to))?;
        for path in sorted(from)? {
            let name = file_name(&path);
            if !excluded(&name) && name != SETTINGS {
                copy(&path, &to.join(name))?;
            }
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

fn read_json(path: &Path) -> Option<J> {
    serde_json::from_str(std::fs::read_to_string(path).ok()?.trim_start_matches('\u{feff}')).ok()
}

fn config(root: &Path, key: &str, usual: &str) -> String {
    read_json(&root.join("config").join("app.json")).and_then(|c| c[key].as_str().map(String::from)).unwrap_or_else(|| usual.into())
}

/// 配布設定を写して、入れた項目の名前を1行にする(値は出さない。パスワードがあるので)
fn settings(from: &Path, to: &Path, title: &str) -> Result<Option<String>, Refused> {
    let source = from.join(SETTINGS);
    if !source.is_dir() {
        return Ok(None);
    }
    copy(&source, &to.join(SETTINGS))?;
    let file = [WHOLE, "統合ツール.json", "設定.json"].iter().map(|n| source.join(n)).find(|p| p.is_file());
    let said = match file.as_deref().map(read_json) {
        Some(Some(data)) => {
            let keys = |v: &J| v.as_object().into_iter().flatten().map(|(k, _)| k.clone()).collect::<Vec<_>>();
            let mut names = keys(&data["settings"]);
            let tools = keys(&data["tools"]);
            if !tools.is_empty() {
                names.push(format!("まとめて書き出した分({})", tools.join("・")));
            }
            if names.is_empty() { "(中身がありません)".into() } else { names.join("・") }
        }
        _ => "(読めません)".to_string(),
    };
    Ok(Some(format!("{title}の{SETTINGS}を入れました(配った先が起動時に読み込みます): {said}")))
}

fn files(dir: &Path) -> Result<Vec<PathBuf>, Refused> {
    let mut out = Vec::new();
    for path in sorted(dir)? {
        if path.is_dir() { out.extend(files(&path)?) } else { out.push(path) }
    }
    Ok(out)
}

/// 作る。(できたフォルダ, 画面に出す行)
pub fn build(root: &Path, want: &Want, now: NaiveDateTime) -> Result<(PathBuf, Vec<String>), Refused> {
    let root = &abspath(root);
    let (name, version) = (config(root, "display_name", "日報複合ツール"), config(root, "version", "0.0.0"));
    let stamp = if want.stamped { now.format("_%Y%m%d_%H%M%S").to_string() } else { String::new() };
    let out = want.out.as_deref().map(abspath).unwrap_or_else(|| root.parent().unwrap_or(root).join(format!("日報複合_VER{version}{stamp}")).join(&name));
    if out.starts_with(root) {
        return Err(Refused::No(format!("日報複合ツールのフォルダの中には作れません: {}\n(次に作るとき、前に作ったものまで写してしまいます)", out.display())));
    }
    if !want.exe.is_file() {
        return Err(Refused::No(format!("{EXE} がありません({})", want.exe.display())));
    }
    let catalog = read_json(&root.join("config").join("tools.json")).unwrap_or(J::Null);
    let tools: Vec<(String, String)> = catalog["tools"].as_array().into_iter().flatten().filter_map(|t| Some((t["dir"].as_str()?.to_string(), t["title"].as_str()?.to_string()))).collect();
    let scripts = SCRIPTS.iter().map(|n| format!("scripts/{n}"));
    let wanted: Vec<String> = INCLUDE.iter().map(|n| n.to_string()).chain(scripts).chain(tools.iter().map(|t| t.0.clone())).collect();
    let missing: Vec<&str> = wanted.iter().filter(|n| !root.join(n).exists()).map(String::as_str).collect();
    if !missing.is_empty() || tools.is_empty() {
        return Err(Refused::No(format!("配るはずのファイルがありません: {}", if tools.is_empty() { "config/tools.json".into() } else { missing.join(", ") })));
    }
    if out.exists() && !sorted(&out)?.is_empty() {
        if !want.force {
            return Err(Refused::No(format!("{} はもうあって、中身があります。\n別の場所を --out で指定するか、--force で作り直してください。", out.display())));
        }
        std::fs::remove_dir_all(&out).map_err(failed(&out))?;
    }
    for item in &wanted {
        let to = out.join(item);
        std::fs::create_dir_all(to.parent().unwrap_or(&out)).map_err(failed(&out))?;
        copy(&root.join(item), &to)?;
    }
    copy(&want.exe, &out.join(EXE))?;

    let mut lines = vec![format!("配布用フォルダを作りました: {}", out.display()), format!("版: {name} VER{version}")];
    let mut put = |from: &Path, to: &Path, title: &str| -> Result<(), Refused> {
        let said = if want.settings { settings(from, to, title)? } else { None };
        lines.push(said.unwrap_or_else(|| format!("{title}の{SETTINGS}は入れていません")));
        Ok(())
    };
    put(root, &out, "大設定")?;
    for (dir, title) in &tools {
        put(&root.join(dir), &out.join(dir), title)?;
    }
    lines.push(format!("ファイル数: {}", files(&out)?.len() + 1));
    let note = out.join("配布メモ.txt");
    std::fs::write(&note, format!("\u{feff}{}", memo(&name, &lines, now).replace('\n', "\r\n"))).map_err(failed(&note))?;
    if want.zip {
        let archive = out.parent().unwrap_or(&out).join(format!("{name}_VER{version}.zip"));
        pack(&out, &name, &archive, now)?;
        lines.push(format!("zip も作りました: {}(中の最上位は {name}\\)", archive.display()));
    }
    Ok((out, lines))
}

/// `dir` の中身を、最上位が `top` の zip にする
fn pack(dir: &Path, top: &str, archive: &Path, now: NaiveDateTime) -> Result<(), Refused> {
    let time = (now.hour() << 11 | now.minute() << 5 | now.second() / 2) as u16;
    let date = ((now.year().clamp(1980, 2107) - 1980) as u32 * 512 + now.month() * 32 + now.day()) as u16;
    let bad = failed(archive);
    let mut out = io::BufWriter::new(std::fs::File::create(archive).map_err(&bad)?);
    let (mut index, mut count) = (Vec::new(), 0u16);
    for path in files(dir)? {
        let name = format!("{top}/{}", path.strip_prefix(dir).unwrap_or(&path).components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/"));
        let raw = std::fs::read(&path).map_err(failed(&path))?;
        let mut crc = flate2::Crc::new();
        crc.update(&raw);
        let mut packer = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        let body = packer.write_all(&raw).and_then(|()| packer.finish()).map_err(&bad)?;
        // 版20・名前は UTF-8(0x0800)・deflate(8)
        let mut head = [20u16, 0x0800, 8, time, date].iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<u8>>();
        head.extend([crc.sum(), body.len() as u32, raw.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
        head.extend((name.len() as u16).to_le_bytes());
        head.extend([0, 0]);
        let at = out.stream_position().map_err(&bad)? as u32;
        out.write_all(&[b"PK\x03\x04", head.as_slice(), name.as_bytes(), &body].concat()).map_err(&bad)?;
        index.extend([b"PK\x01\x02".as_slice(), &20u16.to_le_bytes(), &head, &[0; 10], &at.to_le_bytes(), name.as_bytes()].concat());
        count += 1;
    }
    let at = out.stream_position().map_err(&bad)? as u32;
    let end = [b"PK\x05\x06".as_slice(), &[0; 4], &count.to_le_bytes(), &count.to_le_bytes(), &(index.len() as u32).to_le_bytes(), &at.to_le_bytes(), &[0; 2]].concat();
    out.write_all(&index).and_then(|()| out.write_all(&end)).and_then(|()| out.flush()).map_err(&bad)
}

fn memo(name: &str, lines: &[String], now: NaiveDateTime) -> String {
    format!(
        "{name} 配布メモ({})\n\n{}\n\n配った先ですること\n\
         \x20 1. 共有の決まった場所の {name}\\ に中身ごと上書きする\n\
         \x20    (フォルダー名を変えない・版の付いた名前で置かない。業務ツール統合ランチャーは\n\
         \x20    決まった場所の {name}\\ を起動するため。上書きする前に、\n\
         \x20    全部の PC で日報複合ツールを終わらせておく。前の版へ戻すときもフォルダーごと置き換える。\n\
         \x20    exe だけ・bat だけを別の版と混ぜると、起動や停止ができなくなる。\n\
         \x20    各ツールの 配布設定 フォルダを残すかどうかを先に決める)\n\
         \x20 2. {EXE} で起動する(窓で開く。ポートを使いません。Python は要りません)。\n\
         \x20    窓が使えない PC では Start.vbs(ブラウザ版)で起動できます(これも同じ exe を使います)。\n\
         \x20    ブラウザ版とデスクトップ版は同時には動きません(後から開いたほうが止まります)\n\
         \x20    ショートカットは scripts\\make_shortcuts.vbs をダブルクリックすると、このフォルダに\n\
         \x20    (ブラウザ版)・(デスクトップ版) の2つができます(フォルダを移したら、もう一度押す)\n\
         \x20 3. 大設定のタブで、この端末の ログインID・PC名 と出ているタブを確かめる\n\
         \x20    (タブ表示権限は共有の DB の表。登録は大設定から管理者パスワードで行います)\n\
         \x20 4. 各ツールのタブの設定画面で、この端末のライン・モードを選ぶ(端末ごとに違います)\n\n\
         入れていないもの: 端末ごとの設定や手元の DB・ログ\n",
        now.format("%Y-%m-%d %H:%M"),
        lines.join("\n")
    )
}
