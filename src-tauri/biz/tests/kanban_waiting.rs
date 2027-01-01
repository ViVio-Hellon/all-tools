//! 看板の待機画面(本体ができるまで)。元: `boot_server.py` `boot_screen.py`
mod common;

use std::path::Path;
use std::sync::Arc;

use alltools_biz::http::Ask;
use alltools_biz::kanban::front::Kanban;
use alltools_biz::native::{Inside, Setup};
use common::Temp;

#[test]
fn 待機画面は_画面の色を選んでいない端末でも出る() {
    let place = Temp::new("kanban_waiting");
    // この試験のファイルは、試験がこの1つだけ(ほかの糸と環境変数を取り合わない)
    unsafe { std::env::set_var("KANBAN_LOCAL_DIR", &place.0) };
    let bundle = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let kanban = Kanban::new(Setup {
        dir: bundle.join("tools/kanban"), bundle, token: "合言葉".into(), view: "browser".into(), demo: false, alltools_local: place.0.join("all"), alltools_settings: place.0.join("all/設定.json"),
        default_shared: "無い所".into(), exe: String::new(), claim: Arc::new(|_, _| Ok(Box::new(()))), tell: Arc::new(|_| ()),
    });
    let page = || {
        let got = kanban.answer(&Ask::new("GET", "/", "", vec![], b""));
        (got.status, String::from_utf8(got.body).unwrap())
    };
    let (status, plain) = page();
    assert_eq!((status, plain.contains("資材発注看板システム"), plain.contains("\\u5408\\u8a00\\u8449")), (200, true, true), "{plain}");
    let asked = Ask::new("POST", "/api/ui-memory", "", vec![], b"");
    assert_eq!(kanban.answer(&asked).status, 503, "ほかの道は、まだ開かない");
    assert_eq!(kanban.answer(&Ask::new("GET", "/api/health", "", vec![], b"")).status, 200);
}
