//! アクセス権限の書き方の早見表(大設定の「書き方の表」)。元: `portal/access_guide.py`

use serde_json::{json, Value as J};

const NOT_READ: &str = "読まない";

/// (値, 説明, 日報・看板・カレンダー・点検表 での効き目)
const ROWS: [(&str, &str, [&str; 4]); 5] = [
    ("Administrator", "管理者", [
        "どのラインの日報も「記録を見る」で見て直せる。集計管理・集計グラフでラインを選べる(1 ラインずつ・混ぜない)。左のタブを 1〜8 全部出す",
        "現場モード・倉庫モードのどちらも使える(切り替えられる)",
        NOT_READ,
        NOT_READ,
    ]),
    ("mode:fullaccess", "日報の左のタブを全部", [
        "左のタブを 1〜8 全部出す(無い PC は 1・2・3・5・8 だけ)",
        NOT_READ,
        NOT_READ,
        NOT_READ,
    ]),
    ("mode:field", "現場モード", [
        NOT_READ,
        "現場モードを使える",
        NOT_READ,
        NOT_READ,
    ]),
    ("mode:material", "資材(倉庫)モード", [
        NOT_READ,
        "倉庫モードを使える(python-web-tools では資材モード)",
        NOT_READ,
        NOT_READ,
    ]),
    ("ライン名(例: L-1・HVC・機側)", "下の「ライン名の一覧」", [
        "この端末のラインにする(1 つだけのとき。中板は 中板3 のようにラインNOを続ける)",
        "担当ラインにする(1 つだけのとき)",
        "使えるラインにする(1 つなら固定・複数ならその中で選ぶ。切り替えは管理者パスワード)",
        NOT_READ,
    ]),
];

pub fn view() -> J {
    json!({
        "tools": [{"id": "nippou", "title": "日報"}, {"id": "kanban", "title": "看板"}, {"id": "calendar", "title": "カレンダー"}, {"id": "inspection", "title": "点検表"}],
        "rows": ROWS.iter().map(|(value, note, cells)| json!({"value": value, "note": note, "cells": cells})).collect::<J>(),
        "no_row": ["ラインは設定・管理者で選ぶ。左のタブは 1・2・3・5・8 だけ(表を読めないときは全部)", "現場モードだけ", "管理者パスワードで、どのラインにも切り替えられる", NOT_READ],
        "lines": [
            {"title": "日報", "names": ["L-1", "LVC", "HVC", "トット", "バランサー", "AIM", "機側", "NS1", "中板"]},
            {"title": "看板", "names": ["L-1", "LVC", "HVC", "機側", "AIM", "コイル", "トット", "バランサー", "NS1"]},
            {"title": "カレンダー", "names": ["コイル", "LVC", "HVC", "機側", "L-1", "AIM", "NS1", "大板小板", "作業長"]},
        ],
        "rules": [
            "1 行 = 1 つの許可。ログインID と PC名 が当てはまる行の権限を全部使う(和)",
            "空欄は「問わない」。ログインID も PC名 も空の行は、誰にも効かない(全員への許可になるため)",
            "「有効」が 0・false・off・no・×・無効 の行は読まない(大文字小文字は問わない。空欄は有効)",
            "ログインID・PC名 の大文字小文字は問わない",
            "このツールの知らない値(ほかのツールの権限)は、消さずにそのまま置いておく",
            "日報・看板: 1 つの欄に、で並べて書いてもよい(例: L-1、mode:field)。Administrator の大文字小文字・全角半角は問わない",
            "カレンダー: 1 行にライン名を 1 つだけ。並べて書いた欄や、字の違う書き方(ｺｲﾙ など)は読まない",
        ],
        "not_read": NOT_READ,
    })
}
