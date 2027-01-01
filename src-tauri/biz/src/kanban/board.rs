//! 看板の盤の表示と操作(元: `kanban/presenters/board.py`・`app/routes/board.py`・`kanban/domain/service.py`)。
//!
//! 鍵・送り元・画面の錠は、Python が確かめたあと。ここは要求の中身と、返す本文(`status` `body`)を決める

use std::collections::{HashMap, HashSet};

use chrono::NaiveDateTime;
use serde_json::{json, Map, Value as J};
use sha1::{Digest, Sha1};

use super::desk::{Desk, SITE, VIEW, WAREHOUSE};
use super::lines::*;
use super::models::*;
use super::store::{source_key, Fail, Store, DATA_SOURCE, STATES};
use super::sync::{PROBLEM_META, TABLE_MISSING};
use super::{comments, presence};
use crate::log;
use crate::pyjson::py_str;
use crate::pynum::{digit, is_space, py_int, strip};

const NAME: &str = "kanban.app.routes.board";
const COMMENT_MAX_LEN: usize = 200;
/// 取り込みが古いと言うまで(間隔の倍数と、いちばん短い秒)
const STALE_FACTOR: i64 = 4;
const STALE_FLOOR: i64 = 150;

/// `Ok` は(状態の番号・本文)。`Err` は断り(同じ形)か、予想外の失敗
type Reply = (u16, J);
enum Stop {
    Say(Reply),
    Broken(String),
}
impl From<Fail> for Stop {
    fn from(e: Fail) -> Self {
        Self::Broken(e.into())
    }
}
type Page<T = Reply> = Result<T, Stop>;

/// どの盤で、どのボタンを押せるか
#[derive(Clone, Copy)]
struct Policy {
    size: bool,
    ship: bool,
    hold: bool,
}

/// 1回の要求。`mode` `line` `view_site` は、いまの端末の設定
pub struct Ask<'a> {
    desk: &'a Desk,
    store: &'a Store,
    mode: &'a str,
    line: String,
    view_site: bool,
    args: &'a J,
    body: J,
}

pub(super) fn err(code: &str, message: &str, field: &str) -> J {
    let mut body = json!({"code": code, "message": message});
    if !field.is_empty() {
        body["field"] = field.into();
    }
    json!({"error": body})
}
fn say<T>(status: u16, body: J) -> Page<T> {
    Err(Stop::Say((status, body)))
}
fn join(mut a: J, b: J) -> J {
    if let (Some(a), J::Object(b)) = (a.as_object_mut(), b) {
        a.extend(b);
    }
    a
}
pub(super) fn truthy(v: &J) -> bool {
    match v {
        J::Null => false,
        J::Bool(b) => *b,
        J::Number(n) => n.as_f64() != Some(0.0),
        J::String(s) => !s.is_empty(),
        J::Array(a) => !a.is_empty(),
        J::Object(o) => !o.is_empty(),
    }
}
/// 画面が見ていた版。読めなければ `None`(押せない)
fn as_rev(v: &J) -> Option<i64> {
    match v {
        J::Number(n) => n.as_i64(),
        J::String(s) if !strip(s).is_empty() && strip(s).chars().all(|c| digit(c).is_some()) => py_int(strip(s)),
        _ => None,
    }
}
pub fn mode_name(mode: &str) -> &str {
    match mode {
        SITE => "現場モード",
        WAREHOUSE => "倉庫モード",
        VIEW => "倉庫参照モード(操作不可)",
        other => other,
    }
}
fn side(mode: &str) -> &'static str {
    if mode == SITE { comments::SITE } else { comments::WAREHOUSE }
}
fn writes(mode: &str) -> bool {
    mode == SITE || mode == WAREHOUSE
}

/// 資材ごとにまとめる(同じサイズの2枚目は出さない)。2サイズ以上の資材を、数の多い順に先に出す
fn groups(items: Vec<KanbanItem>) -> Vec<(String, Vec<KanbanItem>)> {
    let mut all: Vec<(String, Vec<KanbanItem>)> = Vec::new();
    for item in items {
        let (material, size) = (strip(&item.material).to_string(), strip(&item.size));
        if material.is_empty() || size.is_empty() {
            continue;
        }
        match all.iter_mut().find(|(m, _)| *m == material) {
            Some((_, list)) if list.iter().any(|i| strip(&i.size) == size) => {}
            Some((_, list)) => list.push(item),
            None => all.push((material, vec![item])),
        }
    }
    let (mut many, one): (Vec<_>, Vec<_>) = all.into_iter().partition(|(_, list)| list.len() > 1);
    many.sort_by_cached_key(|(m, list)| std::cmp::Reverse(format!("{:03}|{m}", list.len())));
    many.extend(one);
    many
}

fn time_tip(prefix: &str, value: &str, active: bool) -> String {
    match format_display_time(value) {
        text if active && !text.is_empty() => format!("{prefix}: {text}"),
        _ => String::new(),
    }
}
fn row(i: &KanbanItem, p: Policy, (open, unread): (i64, i64), unsent: i64) -> J {
    let locked = i.is_ordered() && i.is_held();
    let button = |kind: &str, label: &str, on: Option<&str>, enabled: bool, tip: String| json!({"kind": kind, "label": label, "state": on.unwrap_or("neutral"), "enabled": enabled, "tip": tip});
    let size_tip = if i.is_cancelled_while_shipping() && p.size { format!("{CANCELLED_WHILE_SHIPPING}。押すと確認します") } else { time_tip("発注", &i.ordered_at, i.is_ordered()) };
    let ship_tip = if !i.is_shipped() && !i.is_ordered() && p.ship { "発注がありません。現場が発注してから発送できます".into() } else { time_tip("発送", &i.confirmed_at, i.is_shipped()) };
    let hold_tip = match (i.is_held(), time_tip("注文中", &i.hold_at, true)) {
        (true, tip) if tip.is_empty() => "注文中".into(),
        (true, tip) => tip,
        _ if !i.is_ordered() && p.hold => "発注がありません。現場が発注してから注文中にできます".into(),
        _ => String::new(),
    };
    let waiting = unsent.min(open);
    json!({
        "mgmt_no": i.mgmt_no, "rev": i.rev, "non_permanent": i.is_non_permanent(),
        "size": button("size", &i.size, i.is_ordered().then_some("ordered"), p.size && !locked, size_tip),
        "ship": button("ship", "発送", i.is_shipped().then_some("shipped"), p.ship && (i.is_ordered() || i.is_shipped()), ship_tip),
        "hold": button("hold", "注文中", i.is_held().then_some("held"), p.hold && (i.is_ordered() || i.is_held()), hold_tip),
        "locked": locked && p.size, "locked_note": if locked && p.size { "倉庫が対応中です(注文中)。解除されるまで変更できません" } else { "" },
        "alert": if i.is_cancelled_while_shipping() { CANCELLED_WHILE_SHIPPING } else { "" },
        "comments": open - waiting, "comments_unsent": waiting, "unread": unread, "batch_reset": i.is_delivered_candidate(), "batch_ship": i.needs_shipping(),
    })
}

impl<'a> Ask<'a> {
    pub fn new(desk: &'a Desk, given: &'a J) -> Self {
        let (line, view_site) = desk.scene();
        // 本文が無い・空の一覧などは、Python の `or {}` と同じく空の辞書
        let body = if truthy(&given["body"]) { given["body"].clone() } else { json!({}) };
        Self { desk, store: &desk.store, mode: &desk.mode, line, view_site: view_site && desk.mode == VIEW, args: &given["args"], body }
    }

    /// 名前の要求に答える
    pub fn answer(&self, route: &str) -> Result<J, String> {
        if !self.body.is_object() {
            return Err("本文の形が違います".into());
        }
        let done = match route {
            "page" => self.page(),
            "board" => self.board(),
            "status" => self.status(),
            "refresh" => self.refresh(),
            "order" => self.order(),
            "ship" => self.guarded("ship", "ship"),
            "hold" => self.need(self.mode, &[WAREHOUSE]).and_then(|()| self.guarded("hold", "hold")),
            "acknowledge" => self.line_mode().and_then(|m| self.need(&m, &[SITE])).and_then(|()| self.guarded("acknowledge", "size")),
            "comments" => self.comments(),
            "post_comment" => self.post_comment(),
            "batch_reset" => self.line_mode().and_then(|m| self.need(&m, &[SITE])).and_then(|()| self.batch(true)),
            "batch_ship" => self.need(self.mode, &[WAREHOUSE]).and_then(|()| self.batch(false)),
            "clear_dropped" => self.clear_dropped(),
            other => return Err(format!("知らない仕事です: {other}")),
        };
        let (status, body) = match done {
            Ok(reply) | Err(Stop::Say(reply)) => reply,
            Err(Stop::Broken(why)) => return Err(why),
        };
        Ok(json!({"status": status, "body": body}))
    }

    // ---------------------------------------------------------------- どのラインの、どの盤か
    fn site_line(&self) -> &str {
        if self.mode == SITE || self.view_site { &self.line } else { "" }
    }
    fn mode_for(&self, line: &str) -> &str {
        if self.mode == VIEW && !line.is_empty() && line == self.site_line() { SITE } else { self.mode }
    }
    fn visible(&self) -> Page<Vec<String>> {
        let there: HashSet<String> = self.store.imported_lines()?.into_iter().collect();
        let mine = self.site_line().to_string();
        let mut lines: Vec<String> = Vec::new();
        if !mine.is_empty() {
            lines.push(mine.clone());
        }
        if self.mode != SITE {
            lines.extend(warehouse_codes().filter(|c| *c != mine).map(String::from));
        }
        lines.retain(|l| there.contains(l));
        Ok(lines)
    }
    /// 印刷するラインと、その盤のモード。見えないラインを言われたら、`first` なら先頭のライン
    pub fn to_print(&self, asked: &str, first: bool) -> Result<Option<(String, String)>, String> {
        let lines = match self.visible() {
            Ok(lines) => lines,
            Err(Stop::Broken(why)) => return Err(why),
            Err(Stop::Say(_)) => Vec::new(),
        };
        let line = if lines.iter().any(|l| l == asked) { Some(asked.to_string()) } else { lines.into_iter().next().filter(|_| first) };
        Ok(line.map(|l| (l.clone(), self.mode_for(&l).to_string())))
    }
    fn resolve(&self, asked: &J) -> Page<Option<String>> {
        let lines = self.visible()?;
        if !truthy(asked) {
            return Ok(lines.into_iter().next());
        }
        Ok(lines.into_iter().find(|l| asked == l))
    }
    fn arg(&self, name: &str) -> J {
        self.args.get(name).cloned().unwrap_or_else(|| "".into())
    }
    fn given(&self, name: &str) -> J {
        self.body.get(name).cloned().unwrap_or_else(|| "".into())
    }
    /// 本文、無ければ `?名前=` を、文字にして
    fn either(&self, name: &str) -> String {
        py_str(&self.body.get(name).cloned().unwrap_or_else(|| self.arg(name)))
    }
    fn line_mode(&self) -> Page<String> {
        let raw = self.given("line");
        let asked = if truthy(&raw) { py_str(&raw) } else { String::new() };
        Ok(match self.resolve(&asked.into())? {
            Some(line) => self.mode_for(&line).into(),
            None => self.mode.into(),
        })
    }
    fn need(&self, now: &str, allowed: &[&str]) -> Page<()> {
        if allowed.contains(&now) {
            return Ok(());
        }
        let labels: Vec<&str> = allowed.iter().map(|m| mode_name(m)).collect();
        say(403, err("wrong_mode", &format!("この操作は{}でのみ行えます。設定からモードを切り替えてください。", labels.join(" / ")), ""))
    }
    fn target_line(&self, asked: &J) -> Page<String> {
        match self.resolve(asked)? {
            Some(line) => Ok(line),
            None => say(400, err("no_line", "対象のラインがありません", "")),
        }
    }

    // ---------------------------------------------------------------- 盤
    fn missing_tables(&self) -> Page<Vec<String>> {
        Ok(self.store.get_meta("missing_line_tables")?.split(',').map(String::from).collect())
    }
    /// 表に列が無い操作は、押させない
    fn policy(&self, line: &str) -> Page<Policy> {
        let all = match self.mode_for(line) {
            SITE => {
                let off = line_info(line).is_some_and(|l| l.shipping_disabled);
                Policy { size: off, ship: !off, hold: false }
            }
            WAREHOUSE => Policy { size: false, ship: true, hold: true },
            _ => Policy { size: false, ship: false, hold: false },
        };
        let can: Vec<&str> = if self.missing_tables()?.iter().any(|m| m == line) {
            Vec::new()
        } else {
            match self.store.line_source(line)? {
                None => STATES.to_vec(),
                Some(source) => STATES.into_iter().filter(|c| truthy(&source.column_map[c])).collect(),
            }
        };
        Ok(Policy { size: all.size && can.contains(&"want"), ship: all.ship && can.contains(&"shipped"), hold: all.hold && can.contains(&"hold") })
    }

    fn build(&self, line: &str, stamp: i64) -> Page<J> {
        let (mode, policy) = (self.mode_for(line), self.policy(line)?);
        let groups = groups(self.store.items(line)?);
        let side = side(mode);
        let counts = self.store.comment_counts(line, side)?;
        let by_no: HashMap<&str, (i64, i64)> = counts.iter().map(|(no, n, u)| (no.as_str(), (*n, *u))).collect();
        let unsent = self.store.unsent_comment_counts(line)?;
        let shown: Vec<J> = groups.iter().map(|(material, list)| {
            let rows: Vec<J> = list.iter().map(|i| row(i, policy, by_no.get(i.mgmt_no.as_str()).copied().unwrap_or_default(), unsent.get(&i.mgmt_no).copied().unwrap_or(0))).collect();
            json!({"material": material, "rows": rows})
        }).collect();
        let note = if groups.iter().any(|(_, list)| list[0].is_non_permanent()) { "※文字色青は非常設品" } else { "" };
        let missing = if self.missing_tables()?.iter().any(|m| m == line) {
            format!("共有DBに {} がありません(消されたか、名前が変わりました)。いま出ているのは最後に取り込んだ内容です。押しても共有DBへ届かないので、ボタンは止めています。表が戻れば、次の取り込みで元どおりになります。", table_name_for(line))
        } else {
            String::new()
        };
        let items: Vec<KanbanItem> = groups.into_iter().flat_map(|(_, list)| list).collect();
        let count = |f: fn(&KanbanItem) -> bool| items.iter().filter(|i| f(i)).count();
        Ok(json!({
            "line": line, "line_label": display_name(line), "groups": shown, "note": note, "read_only": !(policy.size || policy.ship || policy.hold),
            "ordered_count": count(KanbanItem::is_ordered), "shipped_count": count(KanbanItem::is_shipped), "held_count": count(KanbanItem::is_held),
            "batch_reset_count": count(KanbanItem::is_delivered_candidate), "batch_ship_count": count(KanbanItem::needs_shipping),
            "alerts": self.alerts(line, mode, policy, &items)?, "comment_alerts": self.comment_alerts(line, mode, side, &counts, &items)?,
            "can_comment": writes(mode), "comment_side": side, "missing_table": missing, "mode": mode, "stamp": stamp,
        }))
    }
    fn items_of(&self, code: &str, line: &str, items: &[KanbanItem]) -> Page<Vec<KanbanItem>> {
        Ok(if code == line { items.to_vec() } else { self.store.items(code)? })
    }
    fn alerts(&self, line: &str, mode: &str, policy: Policy, items: &[KanbanItem]) -> Page<Vec<J>> {
        let codes: Vec<&str> = if mode == SITE { vec![line] } else { warehouse_codes().collect() };
        let mut out = Vec::new();
        for code in codes {
            for i in self.items_of(code, line, items)?.iter().filter(|i| i.is_cancelled_while_shipping()) {
                out.push(json!({"line": code, "line_label": display_name(code), "mgmt_no": i.mgmt_no, "rev": i.rev, "material": i.material, "size": i.size,
                                "message": CANCELLED_WHILE_SHIPPING, "shipped_at": format_display_time(&i.confirmed_at), "can_acknowledge": policy.size && code == line}));
            }
        }
        Ok(out)
    }
    fn comment_alerts(&self, line: &str, mode: &str, side: &str, counts: &[(String, i64, i64)], items: &[KanbanItem]) -> Page<Vec<J>> {
        let skip = if mode == VIEW { self.site_line() } else { "" };
        let codes: Vec<&str> = if mode == SITE { vec![line] } else { warehouse_codes().filter(|c| *c != skip).collect() };
        let mut out = Vec::new();
        for code in codes {
            let mine = if code == line { counts.to_vec() } else { self.store.comment_counts(code, side)? };
            if mine.iter().all(|(_, _, u)| *u == 0) {
                continue;
            }
            let there = self.items_of(code, line, items)?;
            for (no, _, unread) in mine.iter().filter(|(_, _, u)| *u > 0) {
                let item = there.iter().find(|i| i.mgmt_no == *no);
                let thread = self.store.comment_thread(code, no, 0)?;
                let last = thread["open"].as_array().and_then(|o| o.iter().rfind(|c| c["kind"] == super::store::COMMENT));
                let of = |k: &str| last.and_then(|c| c[k].as_str()).unwrap_or("");
                out.push(json!({"line": code, "line_label": display_name(code), "mgmt_no": no, "material": item.map_or("", |i| &i.material), "size": item.map_or("", |i| &i.size),
                                "unread": unread, "last_at": format_display_time(of("at")), "last_side": of("side"), "last_body": of("body")}));
            }
        }
        Ok(out)
    }

    /// 盤と、送っていないもの・開いている端末
    fn payload(&self, line: &str) -> Page<J> {
        // 番号は、中身を読む**前に**読む
        let stamp = self.store.state_stamp()?;
        let board = self.build(line, stamp)?;
        Ok(join(json!({"board": board, "pending": self.store.pending_count()?, "failures": self.store.sync_failures()?.len(), "presence": self.presence()?}), self.undelivered()?))
    }
    fn presence(&self) -> Page<Vec<J>> {
        Ok(presence::read(self.store, &presence::registered_line(self.mode, &self.line, self.view_site))?)
    }
    fn undelivered(&self) -> Page<J> {
        let s = self.store;
        let comments = s.unsent_comment_count(false)?;
        let waiting = s.pending_count()? + comments;
        let when = |on: bool, key: &str| if on { s.get_meta(key) } else { Ok(String::new()) };
        let events = if s.get_meta("undelivered_events_since")?.is_empty() { 0 } else { s.unsent_event_count()? };
        Ok(json!({"undelivered": waiting, "undelivered_comments": comments, "undelivered_events": events, "undelivered_since": when(waiting != 0, "undelivered_since")?,
                  "undelivered_why": when(waiting != 0, "undelivered_why")?, "dropped": s.dropped_notices()?, "draft_scope": self.draft_scope()?}))
    }
    /// 書きかけを、接続先ごとに分ける印
    fn draft_scope(&self) -> Page<String> {
        let path = Some(self.store.get_meta(DATA_SOURCE)?).filter(|p| !p.is_empty()).unwrap_or_else(|| self.desk.shared().path.clone());
        let key = source_key(&path);
        Ok(if key.is_empty() { key } else { Sha1::digest(key.as_bytes()).iter().take(6).map(|b| format!("{b:02x}")).collect() })
    }

    fn page(&self) -> Page {
        let lines = self.visible()?;
        let line = self.resolve(&self.arg("line"))?.unwrap_or_default();
        let stamp = self.store.state_stamp()?;
        let state = if line.is_empty() { J::Null } else { self.build(&line, stamp)? };
        let mine = if self.mode == VIEW { self.site_line() } else { "" };
        let tabs: Vec<J> = lines.iter().map(|c| json!({"code": c, "label": format!("{}{}", display_name(c), if c == mine { "(現場)" } else { "" }), "current": *c == line})).collect();
        Ok((200, json!({"lines": tabs, "site_board": self.mode == SITE || !mine.is_empty(), "shown_line": line, "state": state,
                        "empty_reason": if lines.is_empty() { self.empty_reason()? } else { String::new() }, "pending": self.store.pending_count()?})))
    }
    fn empty_reason(&self) -> Page<String> {
        if self.mode != SITE {
            return Ok("倉庫の対象ラインの看板をまだ取り込めていません。接続先(共有DB)に届いているかを確かめてください。".into());
        }
        if self.line.is_empty() {
            return Ok("担当ラインが設定されていません。「設定を開く」→「この端末」で担当ラインを選んでください。".into());
        }
        let label = display_name(&self.line);
        Ok(if self.missing_tables()?.contains(&self.line) {
            format!("共有DBに {} がありません(担当ライン「{label}」の看板の表)。担当ラインが合っているか、接続先(共有DB)が正しいかを確かめてください。", table_name_for(&self.line))
        } else {
            format!("担当ライン「{label}」の看板をまだ取り込めていません。接続先(共有DB)に届いているかを確かめてください。")
        })
    }
    fn board(&self) -> Page {
        match self.resolve(&self.arg("line"))? {
            None => say(404, err("no_line", "表示できるラインがありません", "")),
            Some(line) => Ok((200, self.payload(&line)?)),
        }
    }
    fn status(&self) -> Page {
        let s = self.store;
        let (age, stale, at) = freshness(&s.get_meta("last_import_at")?, self.desk.import_every as i64, s.now());
        let problem = if stale { s.get_meta(PROBLEM_META)? } else { String::new() };
        let head = json!({"pending": s.pending_count()?, "failures": s.sync_failures()?.len(), "token": s.change_token()?, "presence": self.presence()?,
                          "last_import_at": at, "import_age_sec": age, "import_stale": stale, "import_problem": problem});
        Ok((200, join(head, self.undelivered()?)))
    }
    fn refresh(&self) -> Page {
        let line = self.resolve(&self.arg("line"))?;
        let done = self.desk.refresh();
        let failed: Vec<_> = done.failed().collect();
        let missing: Vec<&str> = failed.iter().filter(|r| r.problem == TABLE_MISSING).map(|r| r.table.as_str()).collect();
        let message = if !missing.is_empty() {
            format!("共有DBに {} がありません(消されたか、名前が変わりました)。そのラインは最後に取り込んだ内容を表示しています。", missing.join("、"))
        } else if !failed.is_empty() {
            "共有DBから取り込めないラインがありました。前回取り込めた内容を表示しています。".into()
        } else {
            String::new()
        };
        let board = line.map_or(Ok(json!({})), |l| self.payload(&l))?;
        Ok((200, join(board, json!({"imported": failed.is_empty(), "import_message": message}))))
    }
    fn clear_dropped(&self) -> Page {
        let seen = self.store.dropped_notices()?.len();
        self.store.clear_dropped_notices()?;
        log::info(NAME, &format!("消された看板の知らせを閉じました({seen} 件)"));
        Ok((200, json!({"ok": true, "dropped": []})))
    }

    // ---------------------------------------------------------------- ボタン
    fn order(&self) -> Page {
        self.need(&self.line_mode()?, &[SITE])?;
        self.guarded("order", "size")
    }
    /// `label` は、盤のどのボタンか
    fn guarded(&self, action: &str, label: &str) -> Page {
        let line = self.target_line(&self.given("line"))?;
        let policy = self.policy(&line)?;
        if !match label { "size" => policy.size, "ship" => policy.ship, _ => policy.hold } {
            return say(403, err("not_allowed", "このラインではその操作はできません", ""));
        }
        let no = py_str(&self.given("mgmt_no"));
        let no = strip(&no);
        if no.is_empty() {
            return say(400, err("bad_request", "対象が指定されていません", "mgmt_no"));
        }
        let Some(rev) = as_rev(&self.body["rev"]) else {
            return say(400, join(self.payload(&line)?, err("bad_request", "画面が古いため、どの状態を見て押したのか分かりません。画面を開き直してください。", "rev")));
        };
        self.unread_guard(&line, &[no])?;
        let now = self.store.now();
        let delivered = truthy(&self.body["delivered"]);
        let seen = format!("line={line} no={no}");
        let done = match action {
            "order" => {
                log::debug(super::NAME, &format!("toggle_order: {seen} rev={rev} delivered={}", if delivered { "True" } else { "False" }));
                self.store.apply_transition(&line, no, "order", rev, |i| order_button_changes(i, delivered, now))
            }
            "acknowledge" => {
                log::info(super::NAME, &format!("発送処理中の取り消しを確認: {seen}"));
                self.store.apply_transition(&line, no, "ack_cancelled_shipping", rev, |i| Ok(acknowledge_cancelled_shipping_changes(i)))
            }
            "hold" => {
                log::debug(super::NAME, &format!("toggle_hold: {seen} rev={rev}"));
                self.store.apply_transition(&line, no, "hold", rev, |i| hold_button_changes(i, now))
            }
            _ => {
                log::debug(super::NAME, &format!("toggle_ship: {seen} rev={rev}"));
                self.store.apply_transition(&line, no, "ship", rev, |i| ship_button_changes(i, now))
            }
        };
        let (status, body) = match done {
            Ok(()) => {
                self.desk.changed();
                return Ok((200, self.payload(&line)?));
            }
            Err(Fail::Refused(why @ Refused::OrderMissing(_))) => (422, err("order_missing", &why.to_string(), "")),
            Err(Fail::Refused(why)) => (409, err("cancelled_while_shipping", &why.to_string(), "")),
            Err(Fail::Conflict(why)) => {
                log::info(NAME, &format!("{label}: 競合しました {seen}"));
                let shipped = label == "size" && self.store.item(&line, no)?.is_some_and(|i| i.is_cancelled_while_shipping());
                (409, if shipped { err("cancelled_while_shipping", &Refused::CancelledWhileShipping.to_string(), "") } else { err("conflict", &why, "") })
            }
            Err(e) => return locked(e),
        };
        say(status, join(self.payload(&line)?, body))
    }

    /// 一括確認(現場)・一括発送(倉庫)。画面が見ていた看板だけを動かす
    fn batch(&self, reset: bool) -> Page {
        let line = self.target_line(&self.given("line"))?;
        let Some(raw) = self.body["items"].as_array() else {
            return say(400, join(self.payload(&line)?, err("bad_request", "画面が古いため一括の対象が分かりません。画面を開き直してください。", "items")));
        };
        let expected: HashMap<String, i64> = raw.iter().filter(|e| e.is_object()).filter_map(|e| {
            let no = strip(&e.get("mgmt_no").map_or_else(String::new, py_str)).to_string();
            Some((no, as_rev(&e["rev"])?)).filter(|(no, _)| !no.is_empty())
        }).collect();
        let hit = if reset { KanbanItem::is_delivered_candidate } else { KanbanItem::needs_shipping };
        let items = self.store.items(&line)?;
        let nos: Vec<&str> = items.iter().filter(|i| hit(i) && expected.contains_key(&i.mgmt_no)).map(|i| i.mgmt_no.as_str()).collect();
        self.unread_guard(&line, &nos)?;
        let (operation, name, now) = if reset { ("batch_reset", "一括確認", self.store.now()) } else { ("batch_ship", "一括発送", self.store.now()) };
        log::info(super::NAME, &format!("{operation}: 開始 line={line}"));
        let done = match self.store.apply_batch(&line, operation, &expected, hit, |i| if reset { batch_reset_changes() } else { batch_ship_changes(i, now) }) {
            Ok(done) => done,
            Err(e) => return locked(e),
        };
        log::info(super::NAME, &format!("{operation}: 完了 line={line} 件数={}", done.len()));
        if !done.is_empty() {
            self.desk.changed();
        }
        let mut skipped: Vec<&String> = expected.keys().filter(|no| !done.contains(no)).collect();
        skipped.sort_by_key(|no| (no.chars().count(), *no));
        log::info(NAME, &format!("{name}: line={line} 件数={} 飛ばした={}", done.len(), skipped.len()));
        Ok((200, join(self.payload(&line)?, json!({"done": done.len(), "skipped": skipped}))))
    }

    /// 相手のコメントを読んでから押してもらう
    fn unread_guard(&self, line: &str, nos: &[&str]) -> Page<()> {
        let mode = self.mode_for(line);
        if !writes(mode) || nos.is_empty() {
            return Ok(());
        }
        let counts = self.store.comment_counts(line, side(mode))?;
        let unread: Vec<&str> = nos.iter().copied().filter(|no| counts.iter().any(|(n, _, u)| n == no && *u != 0)).collect();
        if unread.is_empty() {
            return Ok(());
        }
        log::info(NAME, &format!("未読のコメントがあるので押せません: line={line} no={}", unread.join(",")));
        let body = join(err("unread_comments", "相手からのコメントがあります。読んでから押してください。", ""), json!({"unread_nos": unread}));
        say(409, join(self.payload(line)?, body))
    }

    // ---------------------------------------------------------------- コメント
    fn comment_target(&self) -> Page<(String, KanbanItem)> {
        let line = self.target_line(&self.either("line").into())?;
        let raw = self.either("mgmt_no");
        let no = strip(&raw);
        match if no.is_empty() { None } else { self.store.item(&line, no)? } {
            Some(item) => Ok((line, item)),
            None => say(400, err("bad_request", "その看板がありません", "mgmt_no")),
        }
    }
    fn write_rule(&self, line: &str, item: &KanbanItem, thread: &J) -> Result<(), &'static str> {
        let mode = self.mode_for(line);
        if !writes(mode) {
            return Err("倉庫参照は読むだけです。");
        }
        let asked = thread["open"].as_array().is_some_and(|o| o.iter().any(|c| c["kind"] == super::store::COMMENT && c["side"] == comments::SITE));
        comments::can_write(item, side(mode), asked)
    }
    fn thread_reply(&self, line: &str, item: &KanbanItem) -> Page<J> {
        let thread = self.store.comment_thread(line, &item.mgmt_no, super::store::THREAD_HISTORY)?;
        let (rule, side) = (self.write_rule(line, item, &thread), side(self.mode_for(line)));
        Ok(json!({"line": line, "line_label": display_name(line), "mgmt_no": item.mgmt_no, "material": item.material, "size": item.size, "open": thread["open"], "closed": thread["closed"],
                  "side": side, "can_comment": rule.is_ok(), "cannot_reason": rule.err().unwrap_or(""), "hint": if rule.is_ok() { comments::write_hint(item, side) } else { "" },
                  "max_len": COMMENT_MAX_LEN}))
    }
    /// やり取りと、いま画面に出しているラインの盤
    fn thread_and_board(&self, line: &str, item: &KanbanItem) -> Page {
        let view = self.resolve(&self.either("view").into())?.unwrap_or_else(|| line.into());
        Ok((200, join(self.thread_reply(line, item)?, self.payload(&view)?)))
    }
    fn comments(&self) -> Page {
        let (line, item) = self.comment_target()?;
        let mode = self.mode_for(&line);
        if self.store.mark_comments_read(&line, &item.mgmt_no, if writes(mode) { side(mode) } else { "" })? {
            self.desk.changed();
        }
        self.thread_and_board(&line, &item)
    }
    fn post_comment(&self) -> Page {
        self.need(&self.line_mode()?, &[SITE, WAREHOUSE])?;
        let (line, item) = self.comment_target()?;
        let raw = py_str(&self.given("body"));
        let text = raw.split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ");
        let length = text.chars().count();
        if length == 0 {
            return say(400, err("empty", "コメントが空です", "body"));
        }
        if length > COMMENT_MAX_LEN {
            return say(400, err("too_long", &format!("{COMMENT_MAX_LEN} 文字までです(いま {length} 文字)"), "body"));
        }
        let thread = self.store.comment_thread(&line, &item.mgmt_no, super::store::THREAD_HISTORY)?;
        if let Err(why) = self.write_rule(&line, &item, &thread) {
            return say(409, join(err("comment_closed", why, ""), self.thread_reply(&line, &item)?));
        }
        let side = side(self.mode_for(&line));
        self.store.add_comment(&line, &item.mgmt_no, side, &text)?;
        log::info(NAME, &format!("コメント: line={line} no={} side={side}", item.mgmt_no));
        self.desk.changed();
        self.thread_and_board(&line, &item)
    }
}

fn locked(e: Fail) -> Page {
    match e {
        Fail::Locked(_) => say(503, err("locked", "データベースが混み合っています。少し時間をおいてやり直してください。", "")),
        other => Err(other.into()),
    }
}

/// 最後に取り込めてからの秒と、古いか。`every` が 0 なら、自動では取り込まない
fn freshness(at: &str, every: i64, now: NaiveDateTime) -> (Option<f64>, bool, String) {
    if every <= 0 {
        return (None, false, at.into());
    }
    match parse_datetime(at) {
        None => (None, true, at.into()),
        Some(then) => {
            let age = presence::seconds(now - then);
            (Some(presence::tenth(age)), age > (every * STALE_FACTOR).max(STALE_FLOOR) as f64, at.into())
        }
    }
}

/// 帳票に渡す、看板の行
pub fn item_json(i: &KanbanItem) -> J {
    let mut out: Map<String, J> = ["mgmt_no", "material", "size", "want", "unwant", "ordered_at", "shipped", "confirmed_at", "permanent", "hold", "hold_at"]
        .iter().map(|f| ((*f).to_string(), i.get(f).into())).collect();
    out.extend([("line".into(), i.line.as_str().into()), ("row_order".into(), i.row_order.into()), ("rev".into(), i.rev.into()),
                ("updated_at".into(), i.updated_at.as_str().into()), ("updated_by".into(), i.updated_by.as_str().into())]);
    out.into()
}
