//! ラインの表と、共有DB の列の名前(元: `kanban/config.py`)

pub const COL_KEY: &str = "管理番号";
pub const COL_MATERIAL: &str = "資材";
pub const COL_SIZE: &str = "サイズ";
pub const COL_WANT: &str = "欲";
pub const COL_UNWANT: &str = "不";
pub const COL_ORDERED_AT: &str = "更新日";
pub const COL_SHIPPED: &str = "発送";
pub const COL_CONFIRMED_AT: &str = "倉庫確認日時";
pub const COL_PERMANENT: &str = "常設品";
pub const COL_HOLD: &str = "保留";
pub const COL_HOLD_AT: &str = "注文中日時";

pub const MARK_ON: &str = "〇";
pub const MARK_OFF: &str = "";
pub const MARK_NON_PERMANENT: &str = "×";

#[derive(Debug, PartialEq)]
pub struct LineInfo {
    pub code: &'static str,
    pub display_name: &'static str,
    /// 倉庫の画面に出すか
    pub warehouse_target: bool,
    /// 現場で発送ボタンを押させないか
    pub shipping_disabled: bool,
}

const fn line(code: &'static str, display_name: &'static str, warehouse_target: bool) -> LineInfo {
    LineInfo { code, display_name, warehouse_target, shipping_disabled: true }
}

/// ラインの足し引きは、ここに1行足すだけ
pub static LINE_MASTER: [LineInfo; 8] = [line("LVC", "LVC", true), line("HVC", "HVC", true), line("LS", "機側", true), line("L1", "L-1", true),
    line("AIM", "AIM", true), line("NS1", "NS1", false), line("コイル", "コイル", true), line("大板小板", "大板小板", true)];

pub fn line_info(code: &str) -> Option<&'static LineInfo> {
    LINE_MASTER.iter().find(|l| l.code == code)
}
/// 並び順。知らないラインは最後
pub fn line_order(code: &str) -> usize {
    LINE_MASTER.iter().position(|l| l.code == code).unwrap_or(LINE_MASTER.len())
}
pub fn display_name(code: &str) -> &str {
    line_info(code).map_or(code, |l| l.display_name)
}
/// 倉庫の画面に出すライン
pub fn warehouse_codes() -> impl Iterator<Item = &'static str> {
    LINE_MASTER.iter().filter(|l| l.warehouse_target).map(|l| l.code)
}
pub const TABLE_PREFIX: &str = "看板_";
pub fn table_name_for(code: &str) -> String {
    format!("{TABLE_PREFIX}{code}")
}
pub fn is_kanban_table(name: &str) -> bool {
    name.starts_with(TABLE_PREFIX)
}
