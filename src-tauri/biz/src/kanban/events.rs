//! 看板の出来事(元: `kanban/domain/events.py`)。どのボタンかではなく、状態の変わり方から決める

use super::lines::MARK_ON;
use super::models::{Changes, KanbanItem};

pub const ORDERED: &str = "出した";
pub const CANCELLED: &str = "取消";
pub const SHIPPED: &str = "発送";
pub const UNSHIPPED: &str = "発送取消";
pub const DELIVERED: &str = "届いた";
pub const HOLD: &str = "注文中";
pub const UNHOLD: &str = "注文中解除";
/// 倉庫の端末に、出した看板が初めて取り込まれた
pub const SEEN: &str = "倉庫に表示";
pub const ALL_KINDS: [&str; 8] = [ORDERED, CANCELLED, SHIPPED, UNSHIPPED, DELIVERED, HOLD, UNHOLD, SEEN];

pub fn classify(before: &KanbanItem, changes: &Changes) -> Vec<&'static str> {
    // 変わったあとの印は、前後の空白を落とさずに見る(Python と同じ)
    let after = |name: &str, old: &str| changes.iter().find(|(k, _)| *k == name).map_or(old, |(_, v)| v) == MARK_ON;
    let (was_ordered, was_shipped, was_held) = (before.is_ordered(), before.is_shipped(), before.is_held());
    let (ordered, shipped, held) = (after("want", &before.want), after("shipped", &before.shipped), after("hold", &before.hold));
    [(!was_ordered && ordered, ORDERED), (was_ordered && !ordered, if was_shipped { DELIVERED } else { CANCELLED }),
     (ordered && !was_shipped && shipped, SHIPPED), (ordered && was_shipped && !shipped, UNSHIPPED), (!was_held && held, HOLD), (was_held && !held, UNHOLD)]
        .into_iter().filter(|(hit, _)| *hit).map(|(_, kind)| kind).collect()
}
