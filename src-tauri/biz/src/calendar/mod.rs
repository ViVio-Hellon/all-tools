//! カレンダー(`tools/calendar`)の業務の Rust 版。台帳の 暦1(祝日・見せる範囲・印刷の割り付け)。
//!
//! 手元DB・設定・カレンダーマスタは**読むだけ**。書くのは、まだ Python だけ(持ち主を2つにしない)

pub mod holiday;
pub mod print;
pub mod records;
pub mod sources;
pub mod view_rights;

use std::path::PathBuf;
use std::time::Duration;

use chrono::{Days, NaiveDateTime};
use serde_json::Value as J;

use sources::Places;
use view_rights::{Rights, Table};

use crate::connection::connect_readonly;
use crate::sqlite_toolkit::error_text;

/// 始めるときに Python から受け取るもの
#[derive(Debug, Clone, Default)]
pub struct Boot {
    /// 手元の `data` フォルダ。**先にあるほうを使う**(Store 版の Python は、書いたものを別の所へ振り替える)
    pub homes: Vec<PathBuf>,
    pub places: Places,
    pub login: String,
    pub pc: String,
    /// 紙に出す版(`VER4.5.0`)
    pub version: String,
}

impl Boot {
    pub fn read(data: &J) -> Option<Boot> {
        let text = |k: &str| data.get(k)?.as_str().map(String::from);
        Some(Boot {
            homes: data.get("homes")?.as_array()?.iter().map(|h| h.as_str().map(PathBuf::from)).collect::<Option<_>>()?,
            places: Places {
                app_dir: text("app_dir")?.into(),
                home: text("home")?.into(),
                data_dir: text("data_dir")?,
                master_dir: text("master_dir")?,
            },
            login: text("login")?,
            pc: text("pc")?,
            version: text("version")?,
        })
    }
}

pub struct Business {
    boot: Boot,
    table: Table,
}

impl Business {
    pub fn new(boot: Boot) -> Self {
        Self { boot, table: Table::default() }
    }

    fn file(&self, name: &str) -> PathBuf {
        let all = || self.boot.homes.iter().map(|h| h.join(name));
        all().find(|p| p.exists()).or_else(|| all().next()).unwrap_or_default()
    }

    /// 印刷用の1枚。読めなければ理由
    pub fn print(&self, year: i64, month: i64, now: NaiveDateTime) -> Result<String, String> {
        let (year, month) = print::clamp(year, month);
        let values = sources::load(&self.file("settings.json"))?;
        let my_line = sources::text(&values, "PCライン");
        let start = print::grid_start(year, month);
        let conn = connect_readonly(&self.file("calendar.db"), Duration::from_secs(5)).map_err(|e| format!("手元DB を開けません: {e}"))?;
        let records = records::month_records(&conn, start, start + Days::new(print::CELLS - 1))
            .map_err(|e| format!("手元DB を読めません: {}", error_text(&e)))?;
        drop(conn);
        let rights = self.rights(&values, my_line);
        Ok(print::Sheet { year, month, records: &records, my_line, rights: &rights, now, version: &self.boot.version }.html())
    }

    /// この端末の閲覧の決まり(表 → 読めなければプログラムの決まり)
    fn rights(&self, values: &sources::Values, my_line: &str) -> Rights {
        let place = || Some(self.boot.places.master_db(values).ok()??.with_file_name(view_rights::FILE));
        match self.table.rows(place) {
            Some(rows) => view_rights::decide(&rows, my_line, &self.boot.login, &self.boot.pc),
            None => view_rights::fallback(my_line),
        }
    }
}
