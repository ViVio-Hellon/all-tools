//! 暦4: ログから作る不具合の一覧と「なぜなぜ分析の材料」が Python(`log_report.py`)と同じか

mod common;

use alltools_biz::calendar::report::{recent, report};
use common::{golden, s, unhex};
use serde_json::json;

#[test]
fn 不具合の一覧と報告の文が同じ() {
    let root = std::env::temp_dir().join(format!("alltools_report_{}", std::process::id()));
    let data = golden("暦4_記録.json");
    let mut count = 0;
    for (number, scene) in data["場面"].as_array().unwrap().iter().enumerate() {
        let at = root.join(number.to_string());
        for (name, bytes) in scene["files"].as_object().unwrap() {
            let file = at.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, unhex(s(bytes))).unwrap();
        }
        let folders = [at.join("logs"), at.join("共有").join("PC-1")];
        // 置き場所と、Windows の区切り
        let shown = |text: String| text.replace(&at.display().to_string(), "<場所>").replace('\\', "/");
        let plain = |text: &str| text.replace('\\', "/");
        for pair in scene["recent"].as_array().unwrap() {
            let got = json!(recent(&folders, 36000, pair[0].as_u64().unwrap() as usize));
            for (a, b) in pair[1].as_array().unwrap().iter().zip(got.as_array().unwrap()) {
                for key in ["at", "ref", "level", "where", "what", "pc", "file"] {
                    assert_eq!(plain(s(&a[key])), shown(s(&b[key]).into()), "{number} {key}");
                }
            }
            assert_eq!(pair[1].as_array().unwrap().len(), got.as_array().unwrap().len());
        }
        for pair in scene["reports"].as_array().unwrap() {
            let got = report(s(&pair[0]), &folders).map(shown);
            assert_eq!(pair[1].as_str().map(plain), got, "{number} {}", pair[0]);
            count += 1;
        }
    }
    assert!(count > 30);
    std::fs::remove_dir_all(&root).unwrap();
}
