//! 起動中の画面(元: 各ツールの `boot_screen.py`。型紙は `loading.html`)

use std::path::Path;

use serde_json::json;

use crate::pyjson::dumps;
use crate::templates::html_escape;

const BARE: &str = "<!doctype html><title>{{DISPLAY_NAME}}</title><p>起動しています...</p><script>{{BOOT_OPTIONS}}</script>";

pub struct BootPage<'a> {
    pub display_name: &'a str,
    pub version_label: &'a str,
    pub token: &'a str,
    pub app_id: &'a str,
    pub poll_ms: i64,
    pub home: &'a str,
    pub log_dir: &'a str,
    /// (名前, 出す字)
    pub steps: &'a [(&'a str, &'a str)],
}

impl BootPage<'_> {
    pub fn render(&self, dir: &Path) -> String {
        let steps: String = self.steps.iter()
            .map(|(key, label)| format!("<li data-step=\"{key}\" data-state=\"wait\"><span class=\"tick\"></span><span>{label}</span></li>")).collect();
        let options = dumps(&json!({"pollMs": self.poll_ms, "appId": self.app_id, "token": self.token, "home": self.home})).replace('<', "\\u003c");
        let tokens = crate::pyos::read_text(&dir.join("app/static/css/tokens.css")).unwrap_or_default();
        let mut page = crate::pyos::read_text(&dir.join("loading.html")).unwrap_or_else(|_| BARE.into());
        for (mark, value) in [
            ("{{TOKENS_CSS}}", tokens), ("{{DISPLAY_NAME}}", html_escape(self.display_name)), ("{{VERSION_LABEL}}", html_escape(self.version_label)),
            ("{{STEPS}}", steps), ("{{HOME}}", html_escape(self.home)), ("{{LOG_DIR}}", html_escape(self.log_dir)), ("{{BOOT_OPTIONS}}", options),
            ("{{ORDER}}", dumps(&json!(self.steps.iter().map(|s| s.0).collect::<Vec<_>>()))),
        ] {
            page = page.replace(mark, &value);
        }
        page
    }
}
