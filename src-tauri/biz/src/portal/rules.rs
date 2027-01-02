//! タブ表示権限の決まり(どの行が当てはまり、どのタブを出すか)。元: `portal/tab_rights.py`

use serde_json::{json, Value as J};

use super::catalog::{fold, Catalog, Me};
use super::shared::{Cells, ROW_KEY};
use crate::pyjson::{py_str, text_or_empty};
use crate::pynum::{is_space, strip};
use crate::pystr::close_match;

pub const TABLE: &str = "タブ表示権限";
const ALL: [&str; 5] = ["すべて", "全部", "全て", "*", "all"];
const TYPO_CUTOFF: f64 = 0.6;

fn clean(v: Option<&J>) -> String {
    v.filter(|v| !v.is_null()).map_or_else(String::new, |v| strip(&py_str(v)).into())
}

/// 「有効」の欄。空は有効
pub fn flag(v: Option<&J>) -> bool {
    !["0", "false", "no", "n", "off", "無効", "いいえ", "×", "x"].contains(&fold(&clean(v)).as_str())
}

fn is_all(word: &str) -> bool {
    ALL.contains(&fold(word).as_str())
}

#[derive(Debug, Clone, Default)]
pub struct Rule {
    key: Option<i64>,
    login: String,
    pc: String,
    pub tabs: String,
    default_tab: String,
    enabled: bool,
    note: String,
}

impl Rule {
    pub fn from_row(row: &Cells) -> Self {
        let key = row.get(ROW_KEY).or_else(|| row.get("管理番号")).map_or_else(String::new, text_or_empty);
        let text = |name: &str| clean(row.get(name));
        Self { key: key.parse().ok(), login: text("ログインID"), pc: text("PC名"), tabs: text("表示タブ"), default_tab: text("既定タブ"),
               enabled: flag(row.get("有効")), note: text("備考") }
    }

    fn has_condition(&self) -> bool {
        !self.login.is_empty() || !self.pc.is_empty()
    }

    fn matches(&self, me: &Me) -> bool {
        let same = |want: &str, mine: &str| want.is_empty() || fold(want) == fold(mine);
        self.enabled && self.has_condition() && same(&self.login, &me.login) && same(&self.pc, &me.pc)
    }

    /// 細かい行ほど大きい(既定タブは、細かい行のものを使う)
    fn specificity(&self) -> i32 {
        if self.pc.is_empty() { 0 } else { 1 + i32::from(!self.login.is_empty()) }
    }

    fn words(&self) -> impl Iterator<Item = &str> {
        self.tabs.split(|c: char| is_space(c) || ",、，;；|｜/／・".contains(c)).filter(|w| !w.is_empty())
    }

    /// (出すタブ(並びは一覧の順), 分からない字)
    fn tab_ids(&self, catalog: &Catalog) -> (Vec<String>, Vec<&str>) {
        let (mut ids, mut unknown) = (vec![], vec![]);
        for word in self.words() {
            match catalog.find(word) {
                _ if is_all(word) => ids.extend(catalog.ids()),
                Some(tool) => ids.push(tool.id.clone()),
                None => unknown.push(word),
            }
        }
        (catalog.ids().into_iter().filter(|id| ids.contains(id)).collect(), unknown)
    }

    fn condition(&self) -> String {
        let parts: Vec<String> = [("ID", &self.login), ("PC", &self.pc)].iter().filter(|(_, v)| !v.is_empty()).map(|(k, v)| format!("{k} {v}")).collect();
        if parts.is_empty() { "(条件なし)".into() } else { parts.join(" かつ ") }
    }

    pub fn to_json(&self, catalog: &Catalog) -> J {
        let (ids, unknown) = self.tab_ids(catalog);
        json!({"key": self.key, "login_id": self.login, "pc_name": self.pc, "tabs": self.tabs, "default_tab": self.default_tab, "enabled": self.enabled,
               "note": self.note, "condition": self.condition(), "tab_ids": ids, "unknown": unknown})
    }
}

/// この端末に出すタブ
#[derive(Debug, Clone)]
pub struct Decision {
    pub tabs: Vec<String>,
    pub default_tab: String,
    source: &'static str,
    reason: String,
    matched: Vec<Rule>,
}

impl Decision {
    pub fn to_json(&self, catalog: &Catalog) -> J {
        json!({"tabs": self.tabs, "default_tab": self.default_tab, "source": self.source, "reason": self.reason,
               "matched": self.matched.iter().map(|r| r.to_json(catalog)).collect::<J>()})
    }
}

/// 表の様子
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table {
    Ok,
    Missing,
    Unreadable,
}

pub fn decide(rules: &[Rule], me: &Me, catalog: &Catalog, table: Table) -> Decision {
    let all = |source, reason: &str| Decision { tabs: catalog.ids(), default_tab: String::new(), source, reason: reason.into(), matched: vec![] };
    match table {
        Table::Unreadable => return all("unreadable", "共有のタブ表示権限を読めず、手元の写しもありません。すべてのタブを出しています(ラインを止めないため)。"),
        Table::Missing => return all("unconfigured", "共有の DB にタブ表示権限の表がまだありません。すべてのタブを出しています。大設定の「表を作る」で作れます。"),
        Table::Ok => {}
    }
    if !rules.iter().any(|r| r.enabled && r.has_condition()) {
        return all("unconfigured", "タブ表示権限にまだ1行も登録がありません。すべてのタブを出しています。");
    }
    let matched: Vec<Rule> = rules.iter().filter(|r| r.matches(me)).cloned().collect();
    if matched.is_empty() {
        let or = |t: &str| if t.is_empty() { "(不明)".to_string() } else { t.into() };
        let reason = format!("この端末(ログインID={} / PC名={})はタブ表示権限に登録がありません。大設定で登録すると、ツールのタブが出ます。", or(&me.login), or(&me.pc));
        return Decision { tabs: vec![], default_tab: String::new(), source: "unregistered", reason, matched };
    }
    let chosen: Vec<String> = matched.iter().flat_map(|r| r.tab_ids(catalog).0).collect();
    let tabs: Vec<String> = catalog.ids().into_iter().filter(|id| chosen.contains(id)).collect();
    let mut order: Vec<&Rule> = matched.iter().collect();
    order.sort_by_key(|r| -r.specificity());
    let default_tab = order.iter().filter_map(|r| catalog.find(&r.default_tab)).map(|t| t.id.clone()).find(|id| tabs.contains(id)).unwrap_or_default();
    let labels = matched.iter().map(Rule::condition).collect::<Vec<_>>().join("、");
    let reason = if tabs.is_empty() {
        format!("タブ表示権限の当てはまる行({labels})に、出すタブが書かれていません。")
    } else {
        format!("タブ表示権限の {} 行({labels})で決めました。", matched.len())
    };
    Decision { tabs, default_tab, source: "rows", reason, matched }
}

/// 効かない行・読めない字
pub fn problems(rules: &[Rule], catalog: &Catalog) -> Vec<String> {
    let mut found = vec![];
    let known: Vec<String> = catalog.tools.iter().flat_map(|t| t.words()).collect();
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    for rule in rules {
        let place = rule.key.map_or_else(|| rule.condition(), |k| format!("管理番号 {k}"));
        if rule.enabled && !rule.has_condition() {
            found.push(format!("{place}: ログインIDもPC名も空なので効きません(全員に効いてしまうため)。"));
        }
        for word in rule.tab_ids(catalog).1 {
            let near = close_match(&fold(word), &known, TYPO_CUTOFF).and_then(|w| catalog.find(w));
            let hint = near.map_or_else(String::new, |t| format!("(「{}」のことですか?)", t.title));
            found.push(format!("{place}: 表示タブの「{word}」が分かりません{hint}。"));
        }
        if !rule.default_tab.is_empty() && catalog.find(&rule.default_tab).is_none() {
            found.push(format!("{place}: 既定タブの「{}」が分かりません。", rule.default_tab));
        }
    }
    found
}

/// 選んだタブを、表に書く字に
pub fn canonical(ids: &[String], catalog: &Catalog, all_word: bool) -> String {
    let chosen: Vec<&str> = catalog.tools.iter().filter(|t| ids.contains(&t.id)).map(|t| t.title.as_str()).collect();
    if all_word && !chosen.is_empty() && chosen.len() == catalog.tools.len() { "すべて".into() } else { chosen.join(", ") }
}

/// 直したあとの字。選び方が同じなら前の書き方のまま、分からない字も消さない
pub fn edited(previous: &str, ids: &[String], catalog: &Catalog) -> String {
    let before = Rule { tabs: strip(previous).into(), ..Rule::default() };
    let (old, unknown) = before.tab_ids(catalog);
    if catalog.ids().into_iter().filter(|id| ids.contains(id)).eq(old) {
        return before.tabs;
    }
    let text = canonical(ids, catalog, before.words().any(is_all));
    std::iter::once(text.as_str()).chain(unknown).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ")
}
