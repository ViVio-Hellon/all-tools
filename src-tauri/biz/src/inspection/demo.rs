//! 模擬モードの見本フォルダ(元: `demo_data.py`)

use std::path::Path;

use crate::pyos::error_text;

const TREE: [(&str, &str, &[&str]); 7] = [
    ("梱包", "日常点検", &["フォークリフト始業点検.xlsx", "ラッピングマシン点検.xlsm", "台車点検.xlsx", "コンベア日常点検.xlsx", "結束機点検.xlsm"]),
    ("梱包", "月次点検", &["消火器点検.xlsx", "非常灯点検.xls", "安全帯点検.xlsx", "作業手順の確認.docx"]),
    ("梱包", "週次点検", &["クレーン点検.xlsx", "パレット置場点検.xlsx"]),
    ("押出", "設備点検", &["プレス機始業点検.xlsm", "ビレットヒーター点検.xlsx", "冷却装置点検.xlsx"]),
    ("押出", "金型", &["金型受入点検.xlsx", "金型保管庫点検.xlsx"]),
    ("品質", "検査記録", &["寸法検査記録.xlsx", "外観検査記録.xlsx", "エラー確認用.xlsx"]),
    ("NS1", "巡回", &["巡回点検表.xlsx"]),
];

/// 見本を置く(在る物には触らない)。返すのはその場所
pub fn ensure(base: &Path) -> Result<String, String> {
    let root = base.join("demo_一括管理_点検表");
    let put = |cat: &str, sub: &str, name: &str| {
        let folder = root.join(cat).join(sub);
        let path = folder.join(name);
        let made = std::fs::create_dir_all(&folder).and_then(|_| if path.exists() { Ok(()) } else { std::fs::write(&path, "") });
        made.map_err(|e| error_text(&e, &path))
    };
    for (cat, sub, names) in TREE {
        for name in names {
            put(cat, sub, &format!("{cat}_{sub}_{name}"))?;
        }
    }
    put("品質", "検査記録", "旧様式_検査記録.xlsx")?;
    Ok(root.display().to_string())
}
