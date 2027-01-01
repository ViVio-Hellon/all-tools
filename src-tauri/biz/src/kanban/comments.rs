//! 看板コメントをいつ書けるか・いつ片付くか(元: `kanban/domain/comments.py`)

use super::events;
use super::models::KanbanItem;

pub const SITE: &str = "現場";
pub const WAREHOUSE: &str = "倉庫";

/// 出来事 → 起こす側と、片付けの印に残す一言
const REASONS: [(&str, &str, &str); 7] = [
    (events::ORDERED, SITE, "現場が赤を付けた"), (events::CANCELLED, SITE, "現場が赤を取り消した"),
    (events::DELIVERED, SITE, "現場が受け取った(赤を消した)"), (events::HOLD, WAREHOUSE, "倉庫が注文中(黄)にした"),
    (events::UNHOLD, WAREHOUSE, "倉庫が注文中(黄)を外した"), (events::SHIPPED, WAREHOUSE, "倉庫が発送(緑)にした"),
    (events::UNSHIPPED, WAREHOUSE, "倉庫が発送(緑)を取り消した")];

/// やり取りを前の回へ畳むか(届いた・取り消した)
pub fn closes_round(kinds: &[&str]) -> bool {
    kinds.iter().any(|k| [events::DELIVERED, events::CANCELLED].contains(k))
}

/// 何をして片付いたか。片付けないなら空
pub fn close_reason(kinds: &[&str]) -> String {
    let mut out: Vec<&str> = Vec::new();
    for (kind, _, why) in kinds.iter().filter_map(|k| REASONS.iter().find(|r| r.0 == *k)) {
        // 発送すると注文中も外れる。いちばん大きいほうだけ言う
        if *kind == events::SHIPPED {
            return (*why).into();
        }
        if !out.contains(why) {
            out.push(why);
        }
    }
    out.join("・")
}

/// その操作をした側。分からなければ空
pub fn actor_of(kinds: &[&str]) -> &'static str {
    kinds.iter().find_map(|k| REASONS.iter().find(|r| r.0 == *k)).map_or("", |r| r.1)
}

/// 書けるか。書けなければ、その理由。`asked` は、いまの回に現場のコメントがあるか
pub fn can_write(item: &KanbanItem, side: &str, asked: bool) -> Result<(), &'static str> {
    let answered = item.is_held() || item.is_shipped();
    if !item.is_ordered() {
        return Err("赤が付いていない看板には書けません。現場が赤を付けたあと(倉庫は黄・緑を付けたあと)に書けます。");
    }
    match (side == SITE, answered) {
        (true, true) => Err("倉庫が注文中(黄)・発送(緑)にしたあとは、現場からは書けません(受け取るだけなので)。倉庫のコメントは読めます。"),
        (false, false) if !asked => Err("倉庫が書けるのは、注文中(黄)か発送(緑)を付けたあとです(現場からコメントがあれば、その返事は書けます)。"),
        _ => Ok(()),
    }
}

/// 書けるときに添える一言
pub fn write_hint(item: &KanbanItem, side: &str) -> &'static str {
    if !item.is_ordered() {
        ""
    } else if side == SITE {
        "赤を付けた理由・数量・急ぎかどうかなど(倉庫が黄・緑を付けると確認済みになります)"
    } else if item.is_shipped() {
        "発送についての一言(現場が受け取ると確認済みになります)"
    } else if item.is_held() {
        "注文中の理由・入る見込みなど(緑を付けるか、現場が受け取ると確認済みになります)"
    } else {
        "現場のコメントへの返事(黄・緑を付けると確認済みになります)"
    }
}
