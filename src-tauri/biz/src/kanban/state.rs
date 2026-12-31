//! 状態の列と「動いている看板か」の決まり(元: `kanban/domain/state.py`)

use serde_json::{json, Value as J};

use super::lines::*;
use crate::pynum::{strip, Value};

pub const STATE_COLUMNS: [&str; 7] = [COL_WANT, COL_UNWANT, COL_ORDERED_AT, COL_SHIPPED, COL_CONFIRMED_AT, COL_HOLD, COL_HOLD_AT];

/// 新しい看板の、その列の値(まだ発注していない)
pub fn initial(column: &str) -> &'static str {
    if column == COL_UNWANT { MARK_ON } else { MARK_OFF }
}

/// 動いている看板の印(列・呼び名・色)
pub const ACTIVE_MARKS: [(&str, &str, &str); 3] = [(COL_WANT, "発注中", "赤"), (COL_SHIPPED, "発送済み", "緑"), (COL_HOLD, "注文中", "黄")];

/// その看板が動いている理由。動いていなければ空。`get` は列の値を返す
pub fn active_labels(get: impl Fn(&str) -> Value, with_color: bool) -> Vec<String> {
    ACTIVE_MARKS.iter().filter(|(col, ..)| strip(&get(col).text_or_empty()) == MARK_ON)
        .map(|(_, name, color)| if with_color { format!("{name}({color})") } else { (*name).into() }).collect()
}

pub fn is_active(get: impl Fn(&str) -> Value) -> bool {
    !active_labels(get, false).is_empty()
}

/// 画面へ渡す形
pub fn for_screen() -> J {
    let active: Vec<J> = ACTIVE_MARKS.iter().map(|(col, name, _)| json!({"column": col, "label": name})).collect();
    json!({"mark_on": MARK_ON, "active": active})
}
