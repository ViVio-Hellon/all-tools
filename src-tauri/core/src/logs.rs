//! 外枠の記録。置き場所と書き方は `places::shell_log`(`logs\desktop_shell.log`)。
//! **URL の「?」以降と合言葉は書かない。** 書けなくても止まらない。

pub fn info(text: &str) {
    crate::places::shell_log(&crate::config::app_root(), &text.replace('\n', " / "));
}
