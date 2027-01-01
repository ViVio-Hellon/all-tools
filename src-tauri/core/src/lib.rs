//! 日報複合ツールの外枠のうち、**窓(Tauri)と関係の無い部分**。
//!
//! ```text
//! 日報複合ツール.exe            窓 ───────独自の宛先──────▶ relay ─┐
//! 日報複合ツール.exe --browser  ブラウザ ──127.0.0.1:番号──▶ web ──▶ relay ─┤
//!                                                                 └─▶ bridge ─▶ 各ツールの Python
//! 日報複合ツール.exe --status / --stop ── control(状態と停止の受け渡し)
//! ```

pub mod bridge;
pub mod browser;
pub mod calendar;
pub mod catalog;
pub mod cli;
pub mod config;
pub mod control;
pub mod csv_check;
pub mod csv_day;
pub mod inner;
pub mod inspection;
pub mod instance;
pub mod kanban;
pub mod logs;
pub mod nippou;
pub mod pages;
pub mod places;
pub mod process;
pub mod relay;
pub mod screens;
pub mod shell;
pub mod statics;
pub mod stopping;
pub mod waiting;
pub mod web;
