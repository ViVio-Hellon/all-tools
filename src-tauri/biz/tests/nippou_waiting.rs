//! 日報の外枠: 待機画面 → 開いたあとの守り・道の断り方。元: `app/__init__.py` `boot_server.py` `boot_screen.py`
mod common;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use alltools_biz::http::Ask;
use alltools_biz::native::{Inside, Said, Setup};
use alltools_biz::nippou::front::Nippou;
use common::Temp;
use serde_json::{json, Value as J};

#[test]
fn 待機画面から_開くまでと_断り方() {
    let place = Temp::new("nippou_waiting");
    // この試験のファイルは、試験がこの1つだけ(ほかの糸と環境変数を取り合わない)
    for (name, sub) in [("NIPPOU_LOCAL_DIR", "手元"), ("NIPPOU_ACCESS_DIR", "共有"), ("NIPPOU_DIST_DIR", "配布設定"), ("ALLTOOLS_DISTRIBUTION_DIR", "まとめ")] {
        unsafe { std::env::set_var(name, place.0.join(sub)) };
    }
    let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let said: Arc<Mutex<usize>> = Arc::default();
    let heard = said.clone();
    let nippou = Nippou::new(Setup {
        dir: bundle.join("tools/nippou"), bundle, token: "合言葉".into(), view: "browser".into(), demo: false, alltools_local: place.0.join("all"), alltools_settings: place.0.join("all/設定.json"),
        default_shared: "無い所".into(), exe: String::new(), claim: Arc::new(|_, _| Ok(Box::new(()))), tell: Arc::new(move |s| if matches!(s, Said::Quit) { *heard.lock().unwrap() += 1 }),
    });
    let ask = |method: &str, path: &str, token: bool, body: J| {
        let mut heads = vec![("Host".to_string(), "127.0.0.1:8000".to_string()), ("Content-Type".into(), "application/json".into()), ("X-Tab".into(), "たぶ".into())];
        heads.extend(token.then(|| ("X-Tool-Token".to_string(), "合言葉".to_string())));
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        let got = nippou.answer(&Ask::new(method, path, query, heads, body.to_string().as_bytes()));
        (got.status, String::from_utf8(got.body.clone()).unwrap(), got)
    };
    let (status, page, _) = ask("GET", "/gw", false, J::Null);
    assert_eq!((status, page.contains("日報管理ツール を起動しています"), page.contains("\"homeUrl\": \"/gw\""), page.contains('\u{7b}')), (200, true, true, true), "{page}");
    assert_eq!(ask("POST", "/api/ui-memory", true, J::Null).0, 503, "ほかの道は、まだ開かない");
    let health = |v: &str| serde_json::from_str::<J>(v).unwrap();
    assert_eq!(health(&ask("GET", "/api/health", false, J::Null).1)["ready"], false);

    nippou.clone().start().map_err(|f| f.message).unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(30);
    let last = loop {
        let now = health(&ask("GET", "/api/health", false, J::Null).1);
        if now["ready"] == true || now["startup_error"] != "" || std::time::Instant::now() > end {
            break now;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!((&last["ready"], &last["stage"], &last["startup_error"], &last["home_url"], &last["job"], &last["screens"]), (&json!(true), &json!("起動完了"), &json!(""), &json!("/"), &J::Null, &J::Null));
    assert!(place.0.join("手元/data").read_dir().unwrap().flatten().any(|f| f.file_name().to_string_lossy().ends_with(".sqlite3")), "手元DB ができる");

    for (method, path, token, body, want, code) in [
        ("GET", "/api/log/events", false, J::Null, 401, "bad_token"),
        ("GET", "/api/無い", true, J::Null, 404, "not_found"),
        ("GET", "/無い", false, J::Null, 404, "not_found"),
    ] {
        let (status, text, _) = ask(method, path, token, body);
        assert_eq!((status, health(&text)["error"]["code"].as_str().unwrap_or("").to_string()), (want, code.to_string()), "{path} {text}");
    }
    let bad = Ask::new("GET", "/", "", vec![("Host".into(), "evil.example:80".into())], b"");
    assert_eq!(nippou.answer(&bad).status, 400);

    // タブ: はじめの1枚だけが打てる
    let claimed = health(&ask("POST", "/api/tab/claim", true, json!({})).1);
    assert_eq!((&claimed["role"], &claimed["others"]), (&json!("editor"), &json!(0)));
    let (_, _, sound) = ask("GET", "/api/sound/cues", true, J::Null);
    assert_eq!(sound.headers.iter().find(|(k, _)| k == "Cache-Control").map(|(_, v)| v.as_str()), Some("no-store"));

    assert_eq!(health(&ask("POST", "/api/shutdown", true, json!({"check": true})).1), json!({"stopped": false, "can_stop": true}));
    assert_eq!(health(&ask("POST", "/api/shutdown", true, json!({})).1), json!({"stopped": true, "message": "終了します"}));
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(*said.lock().unwrap(), 1);
    nippou.close();
    let logs = std::fs::read_dir(place.0.join("手元/logs/nippou")).unwrap().flatten().map(|f| f.file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
    for kind in ["動作記録", "起動", "出来事"] {
        assert!(logs.iter().any(|n| n.contains(kind)), "{kind} が無い {logs:?}");
    }
}
