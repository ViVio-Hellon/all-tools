//! アクセス権限の表(梱包資材マスタ)。元: `kanban/access_control.py`。
//!
//! ほかのツールと同じ表を使う。ここから触るのは、この表だけ

use super::shared::{is_usable, kanban_tables_in, SharedDb, Soft};
use super::NAME;
use crate::access_rights::TABLE_NAME;
use crate::log;
use crate::pynum::strip;
use crate::pyos;
use crate::pystr::{casefold, close_match};

pub const COL_LOGIN: &str = "ログインID";
pub const COL_PC: &str = "PC名";
pub const COL_PERMISSION: &str = "権限";
pub const COL_ENABLED: &str = "有効";
pub const PERM_FIELD: &str = "mode:field";
pub const PERM_MATERIAL: &str = "mode:material";
pub const KNOWN: [&str; 2] = [PERM_FIELD, PERM_MATERIAL];

const DDL: &str = "CREATE TABLE \"アクセス権限\" (\"管理番号\" INTEGER PRIMARY KEY, \"ログインID\" TEXT DEFAULT '', \"PC名\" TEXT DEFAULT '', \"権限\" TEXT NOT NULL, \"有効\" INTEGER DEFAULT 1, \"備考\" TEXT DEFAULT '')";

/// この PC
#[derive(Clone, Debug, Default)]
pub struct Identity {
    pub login: String,
    pub pc: String,
}

/// このツールでの意味。知らない権限なら `None`
pub fn permission_label(code: &str) -> Option<&'static str> {
    match code {
        PERM_FIELD => Some("現場モード"),
        PERM_MATERIAL => Some("資材モード(このツールでは倉庫モード)"),
        _ => None,
    }
}

/// このツールの権限の打ち間違いらしければ、正しい字
pub fn near_known(code: &str) -> Option<&'static str> {
    let code = strip(code);
    if code.is_empty() || KNOWN.contains(&code) { None } else { close_match(&casefold(code), &KNOWN, 0.8) }
}

/// そこをアクセス権限の置き場所にしてよいか。だめなら、そのわけ
pub fn path_problem(path: &str) -> Option<String> {
    let text = strip(path);
    if text.is_empty() || text == "." {
        return Some("場所が空です。".into());
    }
    let target = &pyos::plain(text);
    let text = target.display();
    match std::fs::metadata(target) {
        Ok(m) if m.is_file() => {}
        Ok(_) => return Some(format!("ファイルではありません: {text}")),
        Err(e) if pyos::is_missing(&e) => return Some(format!("その場所が見つかりません: {text}")),
        Err(e) => return Some(format!("その場所を確かめられません: {text}({})", pyos::error_text(&e, target))),
    }
    if !is_usable(target) {
        return Some(format!("sqlite3 として開けません: {text}"));
    }
    match kanban_tables_in(target) {
        Err(why) => Some(format!("中の表を確かめられません: {text}({why})")),
        Ok((kanban, _)) if kanban.is_empty() => None,
        Ok(_) => Some(format!("看板マスタ(看板_LVC などがあるファイル)です: {text}\nアクセス権限は梱包資材マスタに置きます(ほかのツールと同じ表を使うため)。")),
    }
}

/// 表が無ければ作る。(使えるか, 一言)
pub fn ensure_table(db: &SharedDb) -> Result<(bool, String), String> {
    if let Some(why) = path_problem(&db.path) {
        return Ok((false, why));
    }
    match db.table_names().soft()? {
        Ok(names) if names.iter().any(|n| n == TABLE_NAME) => return Ok((true, String::new())),
        Ok(_) => {}
        Err(why) => return Ok((false, why)),
    }
    if !db.exists() {
        return Ok((false, format!("{} に書けないので {TABLE_NAME} を作れません", db.path)));
    }
    let done = db.execute(&[(DDL.into(), Vec::new())]).map_err(|e| e.to_string())?;
    if !done[0].ok {
        return Ok((false, format!("{TABLE_NAME} を作れませんでした: {}", done[0].error)));
    }
    log::info(NAME, &format!("梱包資材マスタに {TABLE_NAME} を作りました: {}", db.path));
    Ok((true, format!("梱包資材マスタに {TABLE_NAME} の表を作りました")))
}
