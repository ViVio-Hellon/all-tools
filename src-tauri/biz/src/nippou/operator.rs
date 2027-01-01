//! 班員名簿のオペレーターの区分(元: `logic/operator.py`)

use crate::pynum::strip;
use crate::pystr::nfkc;

pub const KINDS: [&str; 3] = ["AOP", "ABOP", "BOP"];
pub const MEANINGS: [&str; 3] = ["検査できる人", "どっちもできる人", "検査できない人"];
pub const NO_KIND: &str = "区分なし";

/// 名簿の字 → 区分。読めなければ `None`
pub fn read(value: &str) -> Option<&'static str> {
    let value = strip(&nfkc(value)).to_uppercase();
    KINDS.into_iter().find(|k| *k == value)
}

/// 読めない値の説明。空か読めるなら `None`
pub fn problem(value: &str) -> Option<String> {
    let raw = strip(value);
    (!raw.is_empty() && read(raw).is_none()).then(|| format!("「{raw}」は読みません({} のどれかで入れてください)", KINDS.join(" / ")))
}

/// 区分ごとの人数(AOP・ABOP・BOP・区分なし)と、その見せ方
pub fn composition<'a>(kinds: impl Iterator<Item = Option<&'a str>>) -> (String, [usize; 4]) {
    let mut counts = [0; 4];
    for kind in kinds {
        counts[kind.and_then(|k| KINDS.iter().position(|x| *x == k)).unwrap_or(3)] += 1;
    }
    let names = [KINDS[0], KINDS[1], KINDS[2], NO_KIND];
    let parts: Vec<String> = names.iter().zip(counts).filter(|(_, n)| *n > 0).map(|(k, n)| format!("{k}{n}")).collect();
    (if parts.is_empty() { "作業者なし".into() } else { parts.join("・") }, counts)
}

/// 並べる順: 人数の少ない順 → AOP・ABOP・BOP の多い順
pub type Order = (usize, [std::cmp::Reverse<usize>; 3], usize);

pub fn order([a, b, c, none]: [usize; 4]) -> Order {
    use std::cmp::Reverse;
    (a + b + c + none, [Reverse(a), Reverse(b), Reverse(c)], none)
}

pub fn legend() -> String {
    KINDS.iter().zip(MEANINGS).map(|(k, m)| format!("{k} {m}")).collect::<Vec<_>>().join(" / ")
}

/// 班員名簿(名前・班・オペレーター)
#[derive(Default)]
pub struct Staff {
    /// 名前 → 班
    pub teams: std::collections::HashMap<String, String>,
    kinds: std::collections::HashMap<String, &'static str>,
    findings: Vec<String>,
}

impl Staff {
    /// `[[名前, 班, オペレーター], …]`
    pub fn of(rows: &serde_json::Value) -> Self {
        let mut out = Self::default();
        for row in rows.as_array().into_iter().flatten() {
            let at = |i: usize| row[i].as_str().unwrap_or("").to_string();
            let (name, team, value) = (at(0), at(1), at(2));
            if let Some(why) = problem(&value) {
                out.findings.push(format!("{name}: {why}"));
            }
            if let Some(kind) = read(&value) {
                out.kinds.insert(name.clone(), kind);
            }
            if !team.is_empty() {
                out.teams.insert(name, team);
            }
        }
        out
    }

    /// 読めない値(`名前: わけ`)
    pub fn findings(&self) -> &[String] {
        &self.findings
    }

    pub fn kind(&self, name: &str) -> Option<&'static str> {
        self.kinds.get(name).copied()
    }

    /// 読めない値があるときの知らせ
    pub fn warning(&self) -> String {
        if self.findings.is_empty() {
            return String::new();
        }
        let shown = self.findings.iter().take(5).cloned().collect::<Vec<_>>().join("、");
        let more = if self.findings.len() > 5 { format!(" ほか{}人", self.findings.len() - 5) } else { String::new() };
        format!("班員名簿のオペレーターに読めない値があります({shown}{more})。{NO_KIND}として数えています ── マスタ管理の班員名簿で直せます。")
    }
}
