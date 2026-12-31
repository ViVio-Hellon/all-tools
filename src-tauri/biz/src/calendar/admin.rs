//! 管理者パスワードと、守っている設定の確かめ(元: `calendar_app/admin_password.py`)。
//! 既定の値は Python から受け取る(ここに書かない)

use serde_json::Value as J;

use super::local::{Broken, Local};
use super::sources::{text, Values};
use crate::admin_password as pw;
use crate::log;
use crate::pynum::strip;

const NAME: &str = "admin_password";
pub const KEY: &str = "管理者パスワード";
pub const SCHEME: &str = "pbkdf2$";
pub const NEED: &str = "need_password";
pub const WRONG: &str = "wrong_password";
const LABELS: [(&str, &str); 7] = [("line", "この端末のライン"), ("data_db_dir", "保存用DBのフォルダ"), ("master_db_dir", "マスタDBのフォルダ"),
    ("terminal_line", "端末のライン予約"), ("distribution", "配布設定"), ("access", "アクセス権限"), ("view", "閲覧権限")];

/// 断った理由(種類, 文)。種類が空なら、思わぬ失敗
pub type No = (&'static str, String);

fn stored(values: &Values) -> Option<&str> {
    Some(text(values, KEY)).filter(|t| !strip(t).is_empty())
}

fn verify(local: &Local, password: &str) -> Result<bool, String> {
    let values = local.conf_checked()?;
    let default = &local.boot.facts.admin;
    Ok(match stored(&values) {
        None if default.starts_with(SCHEME) => pw::matches(password, default),
        mine => pw::verify(password, mine, default),
    })
}

pub fn is_custom(local: &Local) -> bool {
    stored(&local.conf()).is_some()
}

pub fn hashed(password: &str) -> String {
    pw::encode(password, &pw::salt(), pw::ITERATIONS)
}

fn unreadable(why: &str) -> No {
    ("settings_unreadable", format!("この端末の設定ファイルを読めませんでした。少し待ってからもう一度押してください({why})。"))
}

/// 変わる項目があれば、パスワードを確かめる。通ってよければ `None`
pub fn guard(local: &Local, changing: &[&str], password: &str) -> Option<No> {
    if changing.is_empty() {
        return None;
    }
    match verify(local, password) {
        Err(why) => {
            log::warn(NAME, &format!("設定の変更を断りました(設定ファイルを読めない): {why}"));
            return Some(unreadable(&why));
        }
        Ok(true) => {
            log::info(NAME, &format!("設定を変えます(管理者パスワード確認済み): {}", changing.join(" / ")));
            return None;
        }
        Ok(false) => {}
    }
    let what: Vec<&str> = changing.iter().map(|n| LABELS.iter().find(|l| l.0 == *n).map_or(*n, |l| l.1)).collect();
    let what = what.join(" と ");
    Some(if password.is_empty() {
        log::info(NAME, &format!("管理者パスワードを求めました: {what}"));
        (NEED, format!("{what}を変えるには管理者パスワードが要ります。"))
    } else {
        log::warn(NAME, &format!("設定の変更を断りました(管理者パスワードが違う): {what}"));
        (WRONG, format!("管理者パスワードが違います。{}", hint(local)))
    })
}

fn hint(local: &Local) -> String {
    use crate::inspection::conf::truthy;
    if is_custom(local) {
        if truthy(local.conf().get(super::site::APPLIED)) {
            return "\nこの端末では、配布設定のパスワードか、この端末で変えたパスワードです。配布した人(ツールの管理者)に確認してください。".into();
        }
        return format!("\nこの端末では初期値から変更されています。分からなくなったときは、settings.json の「{KEY}」の行を消すと初期値に戻ります。");
    }
    if local.boot.facts.admin_given {
        return "\nこの端末では、起動するときに決めたパスワードです(環境変数)。".into();
    }
    "\nこの端末では初期値のままです。初期値は README「3-4-3 管理者パスワード」に書いてあります。".into()
}

fn put(local: &Local, value: String) -> Result<(), No> {
    local.save(Values::from_iter([(KEY.to_string(), J::from(value))])).map_err(|e| match e {
        Broken::Read(why) => blocked(&why),
        Broken::Write(why) => ("", why),
    })
}
fn blocked(why: &str) -> No {
    log::warn(NAME, &format!("管理者パスワードを変えられませんでした(設定ファイルを読めない): {why}"));
    unreadable(why)
}

pub fn change(local: &Local, current: &str, new: &str, confirm: &str) -> Result<&'static str, No> {
    if !verify(local, current).map_err(|e| blocked(&e))? {
        log::warn(NAME, "管理者パスワードの変更に失敗しました(いまの値が違う)");
        return Err((WRONG, "いまのパスワードが違います。".into()));
    }
    pw::new_password_problem(new, confirm).map_err(|r| (r.reason, r.message))?;
    if verify(local, new).map_err(|e| blocked(&e))? {
        return Err(("same", "いまと同じパスワードです。".into()));
    }
    put(local, hashed(new))?;
    log::info(NAME, "管理者パスワードを変更しました");
    Ok("管理者パスワードを変えました。")
}

pub fn reset(local: &Local, current: &str) -> Result<&'static str, No> {
    if !verify(local, current).map_err(|e| blocked(&e))? {
        return Err((WRONG, "いまのパスワードが違います。".into()));
    }
    put(local, String::new())?;
    log::info(NAME, "管理者パスワードを既定に戻しました");
    Ok("既定のパスワードに戻しました。")
}
