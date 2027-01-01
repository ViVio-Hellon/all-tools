//! 看板1枚の状態と、ボタンを押したときの変わり方(元: `kanban/domain/models.py`)

use chrono::{Datelike, NaiveDateTime, Timelike};

use super::lines::{MARK_NON_PERMANENT, MARK_OFF, MARK_ON};
use crate::pynum::strip;
use crate::pytime::strptime;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KanbanItem {
    pub line: String,
    pub mgmt_no: String,
    pub material: String,
    pub size: String,
    /// 欲(発注中なら 〇)
    pub want: String,
    /// 不(発注していないなら 〇)
    pub unwant: String,
    /// 更新日(現場が発注した日時)
    pub ordered_at: String,
    /// 発送(倉庫が発送済みにしたら 〇)
    pub shipped: String,
    pub confirmed_at: String,
    /// × なら非常設品
    pub permanent: String,
    /// 注文中なら 〇
    pub hold: String,
    pub hold_at: String,
    pub row_order: i64,
    pub rev: i64,
    pub updated_at: String,
    pub updated_by: String,
}

/// 変える欄と値。空なら何も変えない
pub type Changes = Vec<(&'static str, String)>;

/// 業務の決まりでできない操作
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// 赤なし・緑あり の看板を、現場が確かめないまま動かそうとした
    CancelledWhileShipping,
    /// 発注が無いのに発送・注文中にしようとした
    OrderMissing(&'static str),
}

pub const CANCELLED_WHILE_SHIPPING: &str = "発送処理中に注文が取り消されました";

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::CancelledWhileShipping => write!(f, "{CANCELLED_WHILE_SHIPPING}。倉庫はすでに発送しています。資材を確かめてから「確認した」を押してください。"),
            Self::OrderMissing(why) => f.write_str(why),
        }
    }
}

fn on(mark: &str) -> bool {
    strip(mark) == MARK_ON
}

fn set(pairs: &[(&'static str, &str)]) -> Changes {
    pairs.iter().map(|(k, v)| (*k, (*v).into())).collect()
}

impl KanbanItem {
    /// 発注中(赤)
    pub fn is_ordered(&self) -> bool {
        on(&self.want)
    }
    /// 発送済み(緑)
    pub fn is_shipped(&self) -> bool {
        on(&self.shipped)
    }
    pub fn is_non_permanent(&self) -> bool {
        strip(&self.permanent) == MARK_NON_PERMANENT
    }
    /// 注文中(黄)
    pub fn is_held(&self) -> bool {
        on(&self.hold)
    }
    /// 倉庫の一括発送の対象
    pub fn needs_shipping(&self) -> bool {
        self.is_ordered() && !self.is_shipped()
    }
    /// 発送処理中に注文が取り消された(赤なし・緑あり)。現場が確かめるまで出し直せない
    pub fn is_cancelled_while_shipping(&self) -> bool {
        !self.is_ordered() && self.is_shipped()
    }
    /// 現場の一括リセットの対象
    pub fn is_delivered_candidate(&self) -> bool {
        self.is_ordered() && self.is_shipped()
    }

    /// 論理名の欄
    pub fn field(&mut self, name: &str) -> &mut String {
        match name {
            "mgmt_no" => &mut self.mgmt_no,
            "material" => &mut self.material,
            "size" => &mut self.size,
            "permanent" => &mut self.permanent,
            "want" => &mut self.want,
            "unwant" => &mut self.unwant,
            "ordered_at" => &mut self.ordered_at,
            "shipped" => &mut self.shipped,
            "confirmed_at" => &mut self.confirmed_at,
            "hold" => &mut self.hold,
            "hold_at" => &mut self.hold_at,
            other => unreachable!("看板の欄ではありません: {other}"),
        }
    }
    pub fn get(&self, name: &str) -> &str {
        match name {
            "mgmt_no" => &self.mgmt_no,
            "material" => &self.material,
            "size" => &self.size,
            "permanent" => &self.permanent,
            "want" => &self.want,
            "unwant" => &self.unwant,
            "ordered_at" => &self.ordered_at,
            "shipped" => &self.shipped,
            "confirmed_at" => &self.confirmed_at,
            "hold" => &self.hold,
            "hold_at" => &self.hold_at,
            other => unreachable!("看板の欄ではありません: {other}"),
        }
    }

    pub fn with_changes(&self, changes: &Changes) -> Self {
        let mut out = self.clone();
        for (name, value) in changes {
            out.field(name).clone_from(value);
        }
        out
    }
}

/// 共有DB へ書く日時
pub fn now_string(now: NaiveDateTime) -> String {
    now.format("%Y/%m/%d %H:%M:%S").to_string()
}

/// 日時を読む。前の Excel 版が書いた形(0 で埋めない)も通す
pub fn parse_datetime(text: &str) -> Option<NaiveDateTime> {
    let value = strip(text);
    ["%Y/%m/%d %H:%M:%S", "%Y/%m/%d %H:%M", "%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M", "%Y/%m/%d", "%Y-%m-%d"].iter().find_map(|form| strptime(value, form))
}

/// 看板の時刻 `7/14 9:05`。読めない文字はそのまま
pub fn format_display_time(value: &str) -> String {
    parse_datetime(value).map_or_else(|| strip(value).into(), |t| format!("{}/{} {}:{:02}", t.month(), t.day(), t.hour(), t.minute()))
}

/// サイズのボタン(現場)。注文中の赤は動かさない。届いたかの確認が要るときは `treat_as_delivered` が真のときだけ消す
pub fn order_button_changes(item: &KanbanItem, treat_as_delivered: bool, now: NaiveDateTime) -> Result<Changes, Refused> {
    if item.is_cancelled_while_shipping() {
        return Err(Refused::CancelledWhileShipping);
    }
    Ok(match (item.is_ordered(), item.is_shipped()) {
        (true, _) if item.is_held() => Vec::new(),
        (true, true) if !treat_as_delivered => Vec::new(),
        (true, true) => set(&[("want", MARK_OFF), ("unwant", MARK_ON), ("ordered_at", ""), ("shipped", MARK_OFF)]),
        // 発送の欄は返さない。手元がまだ取り込んでいない「発送済み」を、空で上書きしないため
        (true, false) => set(&[("want", MARK_OFF), ("unwant", MARK_ON), ("ordered_at", "")]),
        _ => set(&[("want", MARK_ON), ("unwant", MARK_OFF), ("ordered_at", &now_string(now)), ("shipped", MARK_OFF)]),
    })
}

/// 発送のボタン(倉庫)。発送すれば注文中は終わる
pub fn ship_button_changes(item: &KanbanItem, now: NaiveDateTime) -> Result<Changes, Refused> {
    if item.is_shipped() {
        return Ok(set(&[("shipped", MARK_OFF), ("confirmed_at", "")]));
    }
    if !item.is_ordered() {
        return Err(Refused::OrderMissing("注文がありません。先にサイズボタンで発注してください。"));
    }
    Ok(batch_ship_changes(item, now))
}

/// 注文中のボタン(倉庫)。外すほうは、発注が無くてもできる
pub fn hold_button_changes(item: &KanbanItem, now: NaiveDateTime) -> Result<Changes, Refused> {
    if item.is_held() {
        return Ok(set(&[("hold", MARK_OFF), ("hold_at", "")]));
    }
    if !item.is_ordered() {
        return Err(Refused::OrderMissing("注文がありません。現場が発注してから注文中にしてください。"));
    }
    Ok(set(&[("hold", MARK_ON), ("hold_at", &now_string(now)), ("shipped", MARK_OFF)]))
}

/// 「発送処理中に注文が取り消されました」を現場が確かめた
pub fn acknowledge_cancelled_shipping_changes(item: &KanbanItem) -> Changes {
    if item.is_cancelled_while_shipping() { set(&[("shipped", MARK_OFF), ("confirmed_at", "")]) } else { Vec::new() }
}

/// 現場の一括リセット
pub fn batch_reset_changes() -> Changes {
    set(&[("want", MARK_OFF), ("unwant", MARK_ON), ("shipped", MARK_OFF), ("ordered_at", ""), ("confirmed_at", "")])
}

/// 倉庫の一括発送
pub fn batch_ship_changes(item: &KanbanItem, now: NaiveDateTime) -> Changes {
    let mut out = set(&[("shipped", MARK_ON), ("confirmed_at", &now_string(now))]);
    if item.is_held() {
        out.extend(set(&[("hold", MARK_OFF), ("hold_at", "")]));
    }
    out
}
