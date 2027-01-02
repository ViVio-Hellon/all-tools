//! 4ツールの配布設定の書き出し(大設定の「まとめて書き出す」)。元: 各ツールの `export_distribution.py`

use std::path::Path;
use std::sync::Arc;

use super::Exported;
use crate::calendar::desk::Calendar;
use crate::inspection::desk::Inspection;
use crate::kanban::front::Kanban;
use crate::log;
use crate::native::Setup;
use crate::nippou::front::Nippou;

fn no(reason: &str, message: String) -> Exported {
    Exported { message, reason: reason.into(), ..Exported::default() }
}

fn texts<T: ToString>(all: &[T]) -> Vec<String> {
    all.iter().map(ToString::to_string).collect()
}

/// ツール `id`(フォルダは `dir`)の、はじめから選んである項目を書き出す。`setup` は入口のもの
pub fn export(setup: &Setup, id: &str, dir: &Path) -> Exported {
    let setup = Setup { dir: dir.components().collect(), ..setup.clone() };
    // ツールの記録は、ツールのログにだけ書くもの。ここでは残さない
    log::with(Arc::new(|_, _, _| {}), || match id {
        "nippou" => Nippou::export_usual(&setup).map_or_else(|(reason, message)| no(reason, message), |w| Exported { ok: true, message: w.message, applied: w.applied, kept: w.carried, ..Exported::default() }),
        "calendar" => Calendar::export_usual(&setup).map_or_else(|(reason, message)| match reason {
            "" => no("failed", format!("配布設定を書き出せませんでした: {message}")),
            reason => no(reason, message),
        }, |w| Exported { ok: true, message: w.message, applied: texts(&w.applied), kept: w.carried, ..Exported::default() }),
        "inspection" => Inspection::export_usual(&setup).map_or_else(|r| no(&r.code, r.message), |d| Exported { ok: true, message: d.message, applied: texts(&d.applied), ..Exported::default() }),
        "kanban" => {
            let o = Kanban::export_usual(&setup);
            Exported { ok: o.ok, message: o.message, reason: o.reason.into(), applied: texts(&o.applied), kept: o.carried }
        }
        id => no("failed", format!("配布設定を書き出す入口({id})がありません。")),
    })
}
