//! 日報の集計と CSV 出力(共通部品)
//!
//! xlsx を読む → 明細 → 集計 → 停止分類 → CSV。正しい動きは、いまの日報管理ツール
//! (`tools/nippou`)です。`golden/` の正解データと1バイトも違わないことを CI で確かめています。
//!
//! 置き場所・設定・除く人は**すべて引数**で受け取ります。共有のフォルダもマスタも見に行きません。

/// この部品の版。比べた記録に、どの版で比べたかを残すために使う
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

mod breaks;
pub mod csv;
pub mod date;
pub mod day;
pub mod lines;
pub mod sheet;
pub mod stops;
mod text;
pub mod xlsx;

/// README に載せた使い方が、いつもコンパイルできることを確かめる
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;
