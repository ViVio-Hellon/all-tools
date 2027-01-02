//! 日報複合ツールの業務の処理の土台(Rust 版)。
//!
//! `docs/Rust移行台帳.md` の 土1〜土7 と、切り替えた機能。
//! 同じかどうかは、Python の答えを固めた見本(`tests/golden/`。`scripts/rust_golden.py` が作る)と全件比べて確かめる。
//!
//! 名前(欄・関数)は、読み比べやすいように Python の元と同じにしてある。

// 土1 丸め・文字
pub mod awake_clock;
pub mod calculations;
mod fold_table;
mod nd_table;
pub mod numeric;
pub mod pynum;
pub mod pystr;
pub mod pytime;
// 土2 共有の読み方
pub mod calendar_source_db;
pub mod source_db;
// 土3 手元DB
pub mod connection;
pub mod process;
pub mod pyjson;
pub mod pyjson_read;
pub mod pyos;
pub mod sqlite_toolkit;
// 土4 ログ
pub mod log;
mod action_labels;
pub mod event_log;
pub mod log_names;
pub mod templates;
pub mod text_log;
// 土5 設定・配布設定・管理者パスワードの照合・アクセス権限
pub mod access_rights;
pub mod app_conf;
pub mod boot_page;
pub mod admin_password;
pub mod distribution;
mod distribution_items;
pub mod line_names;
pub mod user_settings;
pub mod pypath;
// 点検表(点1・点2)
pub mod home;
pub mod http;
pub mod inspection;
pub mod native;
// カレンダー(暦1)
pub mod calendar;
// 看板(看1)
pub mod kanban;
// 日報(日2)
pub mod nippou;
// 入口(入1〜入3)
pub mod portal;
// 土6 Access(直接読む・cscript と ADODB で読み書きする)
pub mod access_bridge;
pub mod accdb;
// 土8 管理者以外停止(5つのツールで同じ)
pub mod remote_stop;
// 土7 画面の覚え・フォルダーへ直接書く
pub mod make_dist;
pub mod save_out;
pub mod trial;
pub mod ui_memory;
