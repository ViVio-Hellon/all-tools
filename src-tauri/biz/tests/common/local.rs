//! 手元DB・控え・共有の中身と、記録の比べ方(日報の流れと画面の試験で使う)

use std::path::Path;
use std::sync::LazyLock;

use alltools_biz::nippou::store::raw;
use regex::Regex;
use rusqlite::Connection;
use serde_json::{json, Map, Value as J};

use super::*;

/// DB の表ぜんぶ(見本の `hand_rows` と同じ形)
pub fn dump(path: &Path) -> J {
    if !path.exists() || std::fs::read(path).unwrap().starts_with(b"broken") {
        return json!({});
    }
    let conn = Connection::open(path).unwrap();
    let tables: Vec<(String, String)> = conn.prepare("SELECT name, sql FROM sqlite_master WHERE type='table' AND name<>'sqlite_sequence'").unwrap().query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect();
    tables.into_iter().map(|(name, _)| {
        let mut st = conn.prepare(&format!("SELECT * FROM \"{name}\" ORDER BY rowid")).unwrap();
        let width = st.column_count();
        let mut rows: Vec<Vec<J>> = st.query_map([], |r| (0..width).map(|i| Ok(enc(&raw(r.get_ref(i)?)))).collect()).unwrap().map(Result::unwrap).collect();
        if name == "backup_pending" {
            rows.iter_mut().for_each(|r| r[4] = json!(s(&r[4]).split('#').next()));
        }
        if name == "T_共有保存履歴" || name == "push_history" {
            rows.iter_mut().for_each(|r| r[0] = json!("番号"));
        }
        (name, json!(rows))
    }).collect::<Map<_, _>>().into()
}

/// OS が断った文は、Windows と Linux で番号と言葉が違う
pub fn calm(v: &J) -> J {
    static WHY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[(Errno|WinError) \d+\] [^:]*:").unwrap());
    serde_json::from_str(&WHY.replace_all(&v.to_string(), "[断り]:")).unwrap()
}

/// 見本の断りの文に出る場所を、Windows の Python が言う場所にする。ファイルで塞がれた所の下にフォルダを作るとき、
/// Linux はいちばん下の名前で断られ、Windows は上へさかのぼって、塞いでいるファイルの名前で断られる
pub fn climbed(python: &J) -> J {
    static UNDER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\[断り\]: (?:'|&#x27;)<場所>/(?:出力\d|ふさがり))/[^'&]*('|&#x27;)").unwrap());
    if cfg!(windows) { serde_json::from_str(&UNDER.replace_all(&calm(python).to_string(), "$1$2")).unwrap() } else { python.clone() }
}

/// 同じ記録が続いたら1つにする。1枚だけの束が送れなかったとき、Python は同じ1枚をもう一度送って同じ記録を2つ残す(exe は1度で断る)
pub fn once(logs: &J) -> J {
    let mut out: Vec<J> = list(logs).to_vec();
    out.dedup();
    json!(out)
}
