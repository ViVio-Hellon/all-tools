//! Gコース(GCT・GFS・GSS)の見分けと寸法(元: `tools/nippou/nippou/logic/g_course.py`)

use serde_json::{json, Value as J};

use crate::pynum::strip;
use crate::pystr::nfkc;

const COURSES: [&str; 3] = ["GCT", "GFS", "GSS"];
const MADE: &str = "/製造";
const DESIGN: &str = "/設計";
const FINAL: &str = "BOX最終実績";

pub type Size = [f64; 3];

fn size_text(s: Size) -> String {
    format!("{:.3}×{:.1}×{:.1}", s[0], s[1], s[2])
}

/// 画面に使う寸法と、Gコースの説明(Gコースでなければ無し)
pub fn read(course: &str, made: Size, boxed: Size, source: &str) -> (Size, Option<J>) {
    let text = nfkc(course).to_uppercase();
    let Some(found) = COURSES.into_iter().find(|c| text.contains(c)) else { return (made, None) };
    let (used, source) = (boxed.iter().any(|v| *v != 0.0), if source.is_empty() { FINAL } else { source });
    let (label, finals) = (format!("Gコース({found})"), source == FINAL);
    let message = if used {
        let why = if finals { "" } else { "。1つ目の SIKALOT に BOX最終実績が無いので、2つ目の BOX設計を使いました" };
        format!("{label}のロットです。寸法は {source} {}(製造 {}){why}", size_text(boxed), size_text(made))
    } else {
        format!("{label}のロットです。BOX最終実績の寸法が無いので、製造の寸法 {} のままです", size_text(made))
    };
    let stored = format!("{found}{}", if !used { MADE } else if finals { "" } else { DESIGN });
    let told = json!({"course": found, "label": label, "used_box": used, "box": size_text(boxed), "made": size_text(made), "source": source, "stored": stored, "message": message});
    (if used { boxed } else { made }, Some(told))
}

/// 控えてある字(`GCT/製造` など)から、コースの名前と説明
pub fn mark(stored: &str) -> Option<(String, String)> {
    let text = strip(stored);
    if text.is_empty() {
        return None;
    }
    let (course, detail) = match (text.strip_suffix(MADE), text.strip_suffix(DESIGN)) {
        (Some(c), _) => (c, "BOX最終実績の寸法が無いので、製造の寸法のまま"),
        (_, Some(c)) => (c, "寸法は2つ目の SIKALOT の BOX設計(1つ目に BOX最終実績が無い)"),
        _ => (text, "寸法は BOX最終実績"),
    };
    Some((course.into(), format!("Gコース({course})のロット ── {detail}")))
}
