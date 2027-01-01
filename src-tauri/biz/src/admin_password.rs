//! 管理者パスワード(土5。元: 日報 `admin_password.py`。撹拌の形は入口・カレンダー・点検表も同じ)。
//!
//! 既定の値は**ここに書かない**(呼ぶ側が渡す。Python の無い所では、撹拌した値 [`FIRST`])

use base64::{engine::general_purpose::STANDARD, Engine};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::inspection::out::random_below;
use crate::log;
use crate::pystr::head;
use crate::user_settings::{is_set, Settings};

const NAME: &str = "nippou.admin_password";
pub const KEY: &str = "admin_password";
const SCHEME: &str = "pbkdf2";
pub const ITERATIONS: u32 = 200_000;
pub const SALT_BYTES: usize = 16;
pub const MIN_LENGTH: usize = 4;
/// 変えていないときのパスワードを撹拌した値(値そのものは、どこにも書かない)
pub const FIRST: &str = "pbkdf2$200000$B8kmD2rZWvajB8jhP14vZw==$F0OTvoFxxkkuxhkwhLBiqYCX0QGiycPN+Kb7IgJS2GY=";

/// [`FIRST`] を、看板の形(`塩$値`。どちらも16進)で
pub fn first_hex() -> String {
    let hex = |text: &str| STANDARD.decode(text).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect::<String>();
    FIRST.rsplitn(3, '$').take(2).map(hex).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("$")
}

/// 毎回ちがう16バイト
pub fn salt() -> [u8; SALT_BYTES] {
    std::array::from_fn(|_| random_below(256) as u8)
}

/// `pbkdf2$<繰り返し>$<塩>$<結果>`
pub fn encode(password: &str, salt: &[u8], iterations: u32) -> String {
    let digest = pbkdf2::pbkdf2_hmac_array::<Sha256, 32>(password.as_bytes(), salt, iterations);
    format!("{SCHEME}${iterations}${}${}", STANDARD.encode(salt), STANDARD.encode(digest))
}

/// 長さ・中身の違いで時間が変わらない比べ方
fn same(a: &str, b: &str) -> bool {
    let tag = |t: &str| Hmac::<Sha256>::new_from_slice(b"compare").expect("鍵の長さは自由").chain_update(t.as_bytes());
    tag(a).verify_slice(&tag(b).finalize().into_bytes()).is_ok()
}

/// 撹拌した値と合うか。壊れた値は合わない
pub fn matches(password: &str, stored: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    let [SCHEME, iterations, salt, _] = parts[..] else {
        return false;
    };
    match (iterations.parse::<u32>(), STANDARD.decode(salt)) {
        (Ok(n), Ok(salt)) if n > 0 => same(&encode(password, &salt, n), stored),
        _ => false,
    }
}

/// 残してある撹拌した値と、残していないときの既定
pub fn verify(password: &str, stored: Option<&str>, default: &str) -> bool {
    match stored {
        Some(s) => matches(password, s),
        None if default == FIRST => matches(password, FIRST),
        None => same(password, default),
    }
}

/// 断った理由の種類(画面が見分ける)と文
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub reason: &'static str,
    pub message: String,
}

fn refuse<T>(reason: &'static str, message: impl Into<String>) -> Result<T, Refused> {
    Err(Refused { reason, message: message.into() })
}

/// 新しいパスワードの直すところ
pub fn new_password_problem(new: &str, confirm: &str) -> Result<(), Refused> {
    if head(new, MIN_LENGTH - 1).len() == new.len() {
        return refuse("too_short", format!("新しいパスワードは{MIN_LENGTH}文字以上にしてください。"));
    }
    if new != confirm {
        return refuse("mismatch", "確認用と一致しません。");
    }
    Ok(())
}

fn stored(settings: &Settings, shared: Option<&str>) -> Result<Option<String>, Refused> {
    let data = settings.load_checked().or_else(|e| {
        log::warn(NAME, &format!("管理者パスワードを変えませんでした(設定ファイルを読めない): {e}"));
        refuse("settings_unreadable", format!("この端末の設定ファイルを読めなかったので、管理者パスワードを確かめられませんでした。\
                                               少し待ってからもう一度押してください({e})。"))
    })?;
    let mine = data.get(KEY).filter(|v| is_set(Some(v)));
    Ok(mine.map_or_else(|| shared.map(Into::into), |v| v.as_str().map(Into::into)))
}

fn put(settings: &Settings, value: String) -> Result<(), Refused> {
    settings.save(KEY, value.into()).or_else(|e| {
        log::warn(NAME, &format!("管理者パスワードを変えませんでした(設定ファイルに書けない): {e}"));
        refuse("write_failed", format!("設定ファイルに書けなかったので、管理者パスワードは変えていません({e})。"))
    })
}

/// 変える。`shared` = 配布設定の(撹拌した)値、`salt` = 毎回ちがう乱数
pub fn change(settings: &Settings, shared: Option<&str>, default: &str, current: &str, new: &str, confirm: &str,
              salt: &[u8; SALT_BYTES]) -> Result<&'static str, Refused> {
    let stored = stored(settings, shared)?;
    if !verify(current, stored.as_deref(), default) {
        log::warn(NAME, "管理者パスワードの変更に失敗しました(いまの値が違う)");
        return refuse("wrong_password", "いまのパスワードが違います。");
    }
    new_password_problem(new, confirm)?;
    if verify(new, stored.as_deref(), default) {
        return refuse("same", "いまと同じパスワードです。");
    }
    put(settings, encode(new, salt, ITERATIONS))?;
    log::info(NAME, "管理者パスワードを変更しました");
    Ok("管理者パスワードを変えました。")
}

/// 既定(配布設定があればその値)へ戻す
pub fn reset(settings: &Settings, shared: Option<&str>, default: &str, current: &str) -> Result<&'static str, Refused> {
    if !verify(current, stored(settings, shared)?.as_deref(), default) {
        return refuse("wrong_password", "いまのパスワードが違います。");
    }
    put(settings, String::new())?;
    log::info(NAME, "管理者パスワードを既定に戻しました");
    Ok(if shared.is_some() { "配布設定のパスワードに戻しました。" } else { "既定のパスワードに戻しました。" })
}
