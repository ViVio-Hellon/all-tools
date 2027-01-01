//! 設定画面(元: `app/routes/settings.py` `calendar_app/presenters/settings.py`)と、起動したときの設定の仕事。

use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::NaiveDate;
use rusqlite::Connection;
use serde_json::{json, Value as J};

use super::access::{self, ALL_LINES};
use super::entry::{int, refuse, Answer, Body};
use super::importer::{import_members_csv, import_source, Fail};
use super::local::{AUTO_SYNC, DATA_DIR, INTERVAL, LINE, LOG_DIR, MASTER_DIR};
use super::sources::{text, Values};
use super::store::{get_meta, member_count, MEMBERS};
use super::{admin, browse, master, notices, site, terminals, Boot, Business};
use crate::calendar_source_db::{probe, Source};
use crate::inspection::browse::suffix;
use crate::inspection::conf::truthy;
use crate::log;
use crate::pyjson::py_str;
use crate::pynum::strip;
use crate::pyos::{error_text, file_name};
use crate::pypath::path_text;
use crate::sqlite_toolkit::error_text as sql_text;

const NAME: &str = "app.routes.settings";
const THEME: &str = "画面の見た目";
const THEMES: [(&str, &str); 3] = [("auto", "自動(Windows の設定に合わせる)"), ("light", "ライト(明るい背景)"), ("dark", "ダーク(暗い背景)")];
/// 「今すぐ同期」が、動いている同期の終わりを待つ上限
const NOW_WAIT: Duration = Duration::from_secs(60);

fn word(body: &Body, key: &str) -> String {
    body.get(key).map_or_else(String::new, py_str)
}
fn shown(path: &Path) -> String {
    path_text(&path.display().to_string())
}
fn bad(message: impl Into<String>) -> Answer {
    Ok(refuse(400, "bad_request", message))
}
fn no(code: &str, message: impl Into<String>) -> Answer {
    Ok(refuse(422, code, message))
}
/// 断る。種類が空なら、思わぬ失敗
fn stop((code, message): admin::No, status: u16) -> Answer {
    if code.is_empty() { Err(message) } else { Ok(refuse(status, code, message)) }
}
/// 探す。読めないときは理由も返す
fn locate(found: Source<Option<PathBuf>>) -> (Option<PathBuf>, String) {
    found.map_or_else(|e| {
        log::warn("sources", &e.to_string());
        (None, e.to_string())
    }, |p| (p, String::new()))
}

/// 指定のログフォルダの中の、この端末の置き場所
pub(super) fn log_folder(boot: &Boot, given: &str) -> Option<PathBuf> {
    let mut pc = String::new();
    for c in strip(&boot.pc).chars() {
        if !"\\/:*?\"<>|".contains(c) {
            pc.push(c);
        } else if !pc.ends_with('\0') {
            pc.push('\0');
        }
    }
    let pc = pc.replace('\0', "_");
    Some(boot.places.resolve(given)?.join(if pc.is_empty() { "PC" } else { &pc }))
}

/// 画面の見た目の選び。選んでいなければ `None`
pub(super) fn theme(values: &Values) -> Option<&str> {
    values.get(THEME).and_then(J::as_str).filter(|t| THEMES.iter().any(|x| x.0 == *t))
}

/// 設定・マスタ・取り込みの画面が書く口(`/api/` の後ろの道)か
pub(super) fn work(what: &str) -> bool {
    const ALL: [&str; 17] = ["settings/line", "settings/paths", "settings/log-dir", "settings/theme", "settings/admin-password", "settings/auto-sync", "settings/browse",
        "settings/distribution/export", "settings/distribution/remove", "settings/distribution/reapply", "sync/now", "sync/skipped/ack", "import", "import/csv",
        "master/save", "master/add", "master/delete"];
    ALL.contains(&what)
}

impl Business {
    /// 起動したとき: 配布設定 → 予約 → アクセス権限 → 同期を始める
    pub fn begin(&self) {
        if site::on_start(&self.local) {
            self.service.reload();
        }
        if let Some(line) = terminals::apply_reservation(&self.local) {
            log::info("launcher", &format!("予約されていたラインを設定しました: {line}"));
        }
        if let Err(e) = self.open().and_then(|c| access::enforce(&c, &self.local)) {
            log::warn("launcher", &format!("アクセス権限を確かめられませんでした: {e}"));
        }
        self.service.start();
    }

    // -------------------------------------------------------------- 見る
    /// `GET /api/settings` の答え
    pub fn settings_view(&self, conn: &Connection) -> Result<J, String> {
        let (local, facts) = (&self.local, &self.local.boot.facts);
        let status = self.service.status();
        let values = local.conf();
        let setting = |key: &str| text(&values, key).to_string();
        let default = |key: &str, default: &str| Some(setting(key)).filter(|t| !t.is_empty()).unwrap_or_else(|| default.into());
        let members = member_count(conn).map_err(|e| sql_text(&e))?;
        let ((data, data_why), (master, master_why)) = (locate(local.data_db()), locate(local.master_db()));
        let (mut data_seen, mut master_seen) = (probe(data.as_deref()), probe(master.as_deref()));
        for (seen, why) in [(&mut data_seen, &data_why), (&mut master_seen, &master_why)] {
            if !why.is_empty() {
                seen.error = why.clone();
            }
        }
        let ready = master::readiness(local, MEMBERS);
        let (line, grant) = (setting(LINE), access::resolve(conn, &local.boot.login, &local.boot.pc));
        let logs = local.host.logs(false)?;
        let log_word = |k: &str| logs[k].as_str().unwrap_or("").to_string();

        let mut problems = facts.problems.clone();
        if line.is_empty() {
            problems.push("この端末のラインが未設定です。休みとコメントの絞り込みが効きません。".into());
        }
        if grant.managed() && !grant.allows(&line) {
            problems.push(format!("この端末のラインがアクセス権限({})と合っていません。次に起動したときに合わせます(いま合わせるには「1. この端末のライン」で選び直してください)。", grant.lines.join("・")));
        }
        problems.extend(access::problems(conn).iter().map(|t| format!("アクセス権限: {t}")));
        if !log_word("fallback_reason").is_empty() {
            problems.push(format!("ログフォルダに書けないので、この端末の既定の場所へ書いています: {}", log_word("fallback_reason")));
        }
        let (data_text, master_text) = (default(DATA_DIR, &local.boot.places.data_dir), default(MASTER_DIR, &local.boot.places.master_dir));
        if !data_why.is_empty() {
            problems.push(format!("保存用DB(連絡帳): 休み・連絡の登録はこの端末に預かり、読めた時点で送ります。{data_why}"));
        } else if data.is_none() && self.service.configured() {
            problems.push(format!("保存用DB(連絡帳)がいま見えません: {data_text}。休み・連絡の登録はこの端末に預かり、見えた時点で送ります。続くときは共有フォルダとネットワークを確かめてください。"));
        } else if data.is_none() {
            problems.push("保存用DB(連絡帳)が見つかりません。参照パスを設定するまで、休み・連絡の登録はできません。".into());
        } else if !data_seen.ok {
            problems.push(format!("保存用DB を開けません: {}", data_seen.error));
        }
        if !master_why.is_empty() {
            problems.push(format!("マスタDB(班員名簿): 読めるまで班員名簿は前回取り込んだもので動きます。{master_why}"));
        } else if master.is_none() && !(master_text.is_empty() && data_text.is_empty()) {
            problems.push("マスタDB(班員名簿)がいま見えません。見えるまで班員名簿は前回取り込んだもので動きます(取り込みと修正は、見えてから)。".into());
        } else if master.is_none() {
            problems.push("マスタDB(班員名簿)が見つかりません。参照パスを設定するまで、班員名簿の取り込みと修正はできません。".into());
        } else if !master_seen.ok {
            problems.push(format!("マスタDB を開けません: {}", master_seen.error));
        } else if members == 0 {
            problems.push("班員名簿が0件です。休みの作業者を選べません。同期を待っても入らないときは、「3. 取り込む」の[マスタDBだけ] を押すか、マスタDBに班員名簿があるか確かめてください。".into());
        }
        let theme = theme(&values).unwrap_or("light");
        let path_of = |p: &Option<PathBuf>| p.as_deref().map_or_else(String::new, shown);
        let meta = |k: &str| get_meta(conn, k).map_err(|e| sql_text(&e));
        let lines: &[&str] = if grant.managed() { &grant.lines } else { &ALL_LINES };
        Ok(json!({
            "my_line": line, "line_options": lines, "data_db_dir": setting(DATA_DIR), "master_db_dir": setting(MASTER_DIR),
            "data_db_dir_default": local.boot.places.data_dir, "master_db_dir_default": local.boot.places.master_dir,
            "data_db_path": path_of(&data), "master_db_path": path_of(&master), "data_db_note": data_seen.describe(), "master_db_note": master_seen.describe(),
            "master_editable": ready.ok, "master_why": ready.why, "auto_sync": local.auto_sync(), "sync_interval": local.interval().as_secs(),
            "sync_state": status.state.key(), "sync_text": status.describe(), "pending": status.pending,
            "last_received_at": meta("last_received_at")?, "last_sent_at": meta("last_sent_at")?,
            "transport_note": "取り込み元は sqlite3 なので、この端末から直接読み書きできます(Access のドライバは要りません)。",
            "can_auto_sync": self.service.enabled(), "member_count": members,
            "member_note": if members == 0 { "班員名簿がありません。マスタDB か CSV を取り込んでください。" } else { "" },
            "version": local.boot.version, "app_root": facts.app_root, "data_dir": facts.data_home,
            "log_dir": Some(log_word("folder")).filter(|t| !t.is_empty()).unwrap_or_else(|| log_word("default")),
            "admin_custom": admin::is_custom(local), "settings_file": facts.settings_file, "access": grant.to_json(), "distribution": site::summary(local),
            "storage": self.storage(&values, (&data, &data_why), (&master, &master_why), logs["keep_days"].as_i64().unwrap_or(0)),
            "log": logs, "theme": theme, "theme_choices": THEMES.map(|(v, l)| json!({"value": v, "label": l})), "problems": problems,
        }))
    }

    /// 何がどこに入っているか
    fn storage(&self, values: &Values, data: (&Option<PathBuf>, &str), master: (&Option<PathBuf>, &str), days: i64) -> Vec<J> {
        const LOCAL: &str = "この端末だけ(このPC・このWindows利用者で引き継ぐ)";
        const SHARED: &str = "全端末で共有(参照パスの先)";
        const APP: &str = "アプリのフォルダ(配ると一緒に届く)";
        let (local, facts) = (&self.local, &self.local.boot.facts);
        let item = |group: &str, name: &str, path: &str, exists: bool, holds: &str, note: &str, keep: bool| json!({
            "group": group, "name": name, "path": path, "exists": exists, "holds": holds, "note": note, "keep": keep});
        let there = |p: &str| Path::new(p).exists();
        let share = |name: &str, (path, why): (&Option<PathBuf>, &str), holds: &str, note: &str| {
            let place = path.as_deref().map_or_else(|| if why.is_empty() { "(見つかりません)".into() } else { "(読めません)".into() }, shown);
            item(SHARED, name, &place, path.as_ref().is_some_and(|p| p.exists()), holds, note, true)
        };
        let mut out = vec![
            item(LOCAL, "settings.json", &facts.settings_file, local.file("settings.json").exists(),
                 "この端末の設定: ライン・参照パス・自動同期・この端末で変えた管理者パスワード・配布設定を読んだ記録・ログフォルダ・画面の見た目",
                 "消すと、この端末の設定が初めの状態に戻ります(配布設定があれば次の起動で読み込み直します)。", true),
            item(LOCAL, "calendar.db", &facts.sqlite_file, local.file("calendar.db").exists(),
                 "共有の写し(休み管理・削除履歴・班員名簿・アクセス権限)と、まだ送れていない入力(送信待ち)",
                 "消さないでください。送信待ちの入力が他の端末へ届かなくなります(写しは次の同期で作り直されます)。", true),
            item(LOCAL, "backup", &facts.backup, local.backup_dir().is_some_and(|p| p.exists()),
                 "マスタを直す前・変換する前に取った控え", "壊したときに戻すためのもの。古いものは消してかまいません。", false),
            item(LOCAL, "logs", &facts.logs, there(&facts.logs),
                 "動きの記録(ログ)。ログフォルダを指定していなければここへ書きます。指定先に書けないときもここへ書きます",
                 &format!("エラーの後追いに使います({days}日で消えます)。消してもアプリは動きます。"), false),
            item(LOCAL, "runtime / cache / work / pycache", &facts.local_root, there(&facts.local_root),
                 "実行中の情報・一時ファイル", "アプリを止めているときなら消してかまいません。", false),
        ];
        let given = text(values, LOG_DIR);
        if !given.is_empty() {
            let path = log_folder(&self.local.boot, given);
            out.push(item("設定で指定した場所(9. ログ)", "ログフォルダ", &path.as_deref().map_or_else(|| format!("{given}(読めない指定です)"), shown),
                path.is_some_and(|p| p.exists()), "この端末の動きの記録(ログ)。PC名のフォルダに分けて書くので、共有フォルダを指定しても他の端末と混ざりません",
                &format!("{days}日より古いものは、その端末が消します。消してもアプリは動きます。"), false));
        }
        out.extend([
            share("連絡帳.sqlite3", data, "休み管理・削除履歴・端末一覧(どのPCがどのラインか)", "全端末の正式なデータです。ここを直すと全端末に効きます。"),
            share("梱包資材マスタ.sqlite3", master, "班員名簿・アクセス権限(梱包資材総合ツールと共用)", "マスタ管理から直します。全端末(と別ツール)に効きます。"),
            item(APP, "配布設定", &facts.dist.display().to_string(), facts.dist.exists(), "配る前に書き出した設定(参照パス・管理者パスワードなど)",
                 "配った先が起動したときに読み込みます。その端末にすでにある設定は上書きしません。", false),
            item(APP, "config/app.json", &facts.config_file, there(&facts.config_file), "版番号・ポートなど、アプリそのものの値",
                 "新しい版を入れると差し替わります。端末ごとの設定は入っていません。", true),
        ]);
        out
    }

    fn ok(&self, conn: &Connection, message: impl Into<String>) -> Answer {
        let mut out = self.settings_view(conn)?;
        out["message"] = message.into().into();
        Ok((200, out))
    }

    // -------------------------------------------------------------- 変える
    /// 設定・マスタ・取り込みの画面からの頼み(`/api/` の後ろの道)。受け持ちでなければ `None`
    pub fn panel(&self, what: &str, body: &Body, today: NaiveDate) -> Option<Answer> {
        let work: fn(&Self, &Connection, &Body, NaiveDate) -> Answer = match what {
            "settings/line" => Self::set_line,
            "settings/paths" => Self::set_paths,
            "settings/log-dir" => Self::set_log_dir,
            "settings/theme" => Self::set_theme,
            "settings/admin-password" => Self::set_password,
            "settings/distribution/export" | "settings/distribution/remove" | "settings/distribution/reapply" => {
                return Some(self.open().and_then(|c| self.distribution(&c, &what["settings/distribution/".len()..], body)));
            }
            "settings/auto-sync" => Self::set_auto_sync,
            "settings/browse" => |me, _, body, _| Ok((200, browse::list(&word(body, "path"), &me.local.boot.places))),
            "sync/now" => Self::sync_now,
            "sync/skipped/ack" => Self::acknowledge,
            "import" => Self::take_in,
            "import/csv" => Self::take_csv,
            "master/save" | "master/add" | "master/delete" => {
                return Some(self.open().and_then(|c| master::post(&self.local, &c, &what["master/".len()..], body)));
            }
            _ => return None,
        };
        Some(self.open().and_then(|c| work(self, &c, body, today)))
    }

    fn set_line(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let line = strip(&word(body, "line")).to_string();
        if !ALL_LINES.contains(&line.as_str()) {
            return no("not_listed", "そのラインはありません。");
        }
        let grant = access::resolve(conn, &self.local.boot.login, &self.local.boot.pc);
        if grant.managed() && !grant.allows(&line) {
            let how = if grant.fixed() { format!("「{}」に固定されています。", grant.lines[0]) } else { format!("「{}」に限られています。", grant.lines.join("・")) };
            return no("not_granted", format!("この端末({})はアクセス権限で{how}「{line}」にするには、マスタ管理の「アクセス権限」を直してください。", grant.label()));
        }
        let changing: &[&str] = if line == self.local.my_line() { &[] } else { &["line"] };
        if let Some(no) = admin::guard(&self.local, changing, &word(body, "password")) {
            return stop(no, 403);
        }
        self.local.save_line(&line)?;
        terminals::publish(&self.local, conn);
        log::info(NAME, &format!("ライン設定を変更しました: {line}"));
        self.ok(conn, format!("ラインを「{line}」に設定しました"))
    }

    fn set_paths(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let now = self.local.conf();
        let (mut pending, mut changing, mut changed) = (Values::new(), Vec::new(), Vec::new());
        for (field, key, label) in [("data_db_dir", DATA_DIR, "保存用DB"), ("master_db_dir", MASTER_DIR, "マスタDB")] {
            if !body.contains_key(field) {
                continue;
            }
            let raw = strip(&word(body, field)).to_string();
            if !raw.is_empty() {
                let Some(folder) = self.local.boot.places.resolve(&raw) else {
                    return bad(format!("{label}のフォルダの指定が正しくありません。"));
                };
                if !folder.is_dir() {
                    return no("not_found", format!("{label}のフォルダが見つかりません: {}", shown(&folder)));
                }
            }
            if raw != text(&now, key) {
                changing.push(field);
            }
            pending.insert(key.into(), raw.into());
            changed.push(label);
        }
        if changed.is_empty() {
            return bad("変更するフォルダが指定されていません。");
        }
        if let Some(no) = admin::guard(&self.local, &changing, &word(body, "password")) {
            return stop(no, 403);
        }
        self.local.save(pending)?;
        self.service.reload();
        let (found, why) = locate(self.local.data_db());
        let saved = format!("{}のフォルダを保存しました。", changed.join(" と "));
        let message = match &found {
            _ if !why.is_empty() => format!("{saved}ただし、{why}"),
            None => format!("{saved}ただし、そのフォルダに取り込み元(.sqlite3)が見つかりません。"),
            Some(path) => {
                // まだ決めていない端末は、置き場所が決まった時点で自動同期を入れる
                if !self.local.conf().contains_key(AUTO_SYNC) {
                    self.local.save(Values::from_iter([(AUTO_SYNC.to_string(), true.into())]))?;
                }
                self.service.start();
                let name = file_name(path);
                if self.local.auto_sync() {
                    format!("{saved}{name} を使います。入力のたびに送信し、{} 秒ごとに取り込み直します。", self.local.interval().as_secs())
                } else {
                    format!("{saved}{name} を使います。自動同期は切ったままです(入れるときは「自動同期」で「する」を選んで保存してください)。")
                }
            }
        };
        let list = changed.iter().map(|c| format!("'{c}'")).collect::<Vec<_>>().join(", ");
        log::info(NAME, &format!("参照パスを保存しました: [{list}] (保存用DB={} / 自動同期={})", found.as_deref().map_or_else(|| "None".into(), shown),
                                 py_str(&self.service.enabled().into())));
        self.ok(conn, message)
    }

    fn set_log_dir(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        if !body.contains_key("log_dir") {
            return bad("ログフォルダが指定されていません。");
        }
        let raw = strip(&word(body, "log_dir")).to_string();
        let before = self.local.host.logs(false)?;
        let mut after = PathBuf::from(before["default"].as_str().unwrap_or(""));
        if !raw.is_empty() {
            let (Some(base), Some(target)) = (self.local.boot.places.resolve(&raw), log_folder(&self.local.boot, &raw)) else {
                return bad("ログフォルダの指定が正しくありません。");
            };
            if !base.is_dir() {
                return no("not_found", format!("ログフォルダが見つかりません: {}", shown(&base)));
            }
            let mark = target.join(".書けるか確認");
            let tried = std::fs::create_dir_all(&target).map_err(|e| error_text(&e, &target))
                .and_then(|()| std::fs::write(&mark, "ok").and_then(|()| std::fs::remove_file(&mark)).map_err(|e| crate::pyos::open_text(&e, &mark)));
            if let Err(why) = tried {
                return no("not_writable", format!("ログフォルダに書けません: {} ({why})", shown(&target)));
            }
            after = target;
        }
        let was = before["folder"].as_str().unwrap_or("").to_string();
        self.local.save(Values::from_iter([(LOG_DIR.to_string(), raw.as_str().into())]))?;
        log::info(NAME, &format!("ログフォルダを変えます: {was} → {}", shown(&after)));
        let now = self.local.host.logs(true)?;
        log::info(NAME, &format!("ログフォルダを変えました(前の書き先: {was})"));
        let place = now["folder"].as_str().unwrap_or("");
        self.ok(conn, match now["fallback_reason"].as_str().unwrap_or("") {
            "" if raw.is_empty() => format!("ログフォルダを既定に戻しました: {place}"),
            "" => format!("ログをここへ書きます: {place}"),
            why => format!("ログフォルダを保存しましたが、書けないのでこの端末の既定の場所へ書いています: {why}"),
        })
    }

    fn set_theme(&self, _: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let given = word(body, "theme");
        let Some((theme, label)) = THEMES.into_iter().find(|t| t.0 == strip(&given)) else {
            return no("not_listed", "その見た目は選べません。");
        };
        self.local.save(Values::from_iter([(THEME.to_string(), theme.into())]))?;
        log::info(NAME, &format!("画面の見た目を変えました: {label}"));
        Ok((200, json!({"theme": theme, "label": label, "message": format!("画面の見た目を「{label}」にしました。")})))
    }

    fn set_password(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let current = word(body, "current");
        let done = if truthy(body.get("reset")) {
            admin::reset(&self.local, &current)
        } else {
            admin::change(&self.local, &current, &word(body, "new"), &word(body, "confirm"))
        };
        done.map_or_else(|no| stop(no, 400), |message| self.ok(conn, message))
    }

    fn distribution(&self, conn: &Connection, what: &str, body: &Body) -> Answer {
        let password = word(body, "password");
        let done = match what {
            "export" => {
                let items: Option<Vec<String>> = body.get("items").and_then(J::as_array).and_then(|l| l.iter().map(|x| x.as_str().map(Into::into)).collect());
                let Some(items) = items else {
                    return Ok(refuse(400, "bad_input", "入れる項目の形が違います。"));
                };
                site::export(&self.local, &password, &items)
            }
            "remove" => site::remove(&self.local, &password),
            _ => site::reapply(&self.local, &password).inspect(|_| {
                self.service.reload();
                let (found, why) = locate(self.local.data_db());
                if found.is_some() || !why.is_empty() {
                    self.service.start();
                }
                terminals::publish(&self.local, conn);
            }),
        };
        match done {
            Ok(message) => self.ok(conn, message),
            Err(no) => {
                let status = match no.0 {
                    admin::NEED | admin::WRONG => 403,
                    "failed" => 500,
                    _ => 400,
                };
                stop(no, status)
            }
        }
    }

    fn set_auto_sync(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let mut values = Values::new();
        if let Some(on) = body.get("enabled") {
            values.insert(AUTO_SYNC.into(), truthy(Some(on)).into());
        }
        if let Some(given) = body.get("interval") {
            let Some(seconds) = int(given) else {
                return bad("間隔は秒数で指定してください。");
            };
            if !(5..=3600).contains(&seconds) {
                return no("out_of_range", "間隔は 5〜3600 秒で指定してください。");
            }
            values.insert(INTERVAL.into(), seconds.into());
        }
        if !values.is_empty() {
            self.local.save(values)?;
        }
        self.service.reload();
        log::info(NAME, &format!("自動同期の設定を変更しました: 有効={} 間隔={}", py_str(&self.local.auto_sync().into()), self.local.interval().as_secs()));
        self.ok(conn, "同期の設定を変更しました")
    }

    // -------------------------------------------------------------- 同期・取り込み
    fn sync_now(&self, conn: &Connection, _: &Body, today: NaiveDate) -> Answer {
        if !self.service.configured() {
            return no("not_configured", "取り込み元が見つかりません。設定画面の「参照パス」でフォルダを指定してください。");
        }
        if !self.service.run_now(true, NOW_WAIT) && (self.service.reachable() || self.service.is_busy()) {
            return Ok(refuse(409, "busy", "いま同期しています。少し待ってからお試しください。"));
        }
        let status = self.service.to_json(today);
        let message = if status["offline"] == true { format!("送れませんでした: {}", status["message"].as_str().unwrap_or("")) } else { "同期しました".into() };
        let (code, mut out) = self.ok(conn, message)?;
        out["sync"] = status;
        Ok((code, out))
    }

    fn acknowledge(&self, conn: &Connection, _: &Body, today: NaiveDate) -> Answer {
        let count = notices::acknowledge(conn).map_err(|e| sql_text(&e))?;
        log::info(NAME, &format!("送らなかった登録の知らせを確かめました: {count} 件"));
        Ok((200, self.service.to_json(today)))
    }

    fn take_in(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let target = Some(strip(&word(body, "target")).to_string()).filter(|t| !t.is_empty()).unwrap_or_else(|| "all".into());
        if !["all", "data", "master"].contains(&target.as_str()) {
            return bad("取り込む対象の指定が正しくありません。");
        }
        let (mut paths, mut missing) = (Vec::new(), Vec::new());
        type Finder = fn(&super::local::Local) -> Source<Option<PathBuf>>;
        for (kind, find, label) in [("data", super::local::Local::data_db as Finder, "保存用DB(連絡帳)"), ("master", super::local::Local::master_db, "マスタDB(班員名簿)")] {
            if target != "all" && target != kind {
                continue;
            }
            match find(&self.local) {
                Ok(Some(path)) => paths.push(path),
                Ok(None) => missing.push(label),
                Err(e) => {
                    log::warn(NAME, &format!("取り込み元を探せませんでした: {e}"));
                    return no("unreadable", e.to_string());
                }
            }
        }
        let missing = missing.join(" と ");
        if paths.is_empty() {
            return no("no_source", format!("{missing} が見つかりません。\n設定画面の「参照パス」でフォルダを指定してください。"));
        }
        let mut done = Vec::new();
        for path in paths {
            match import_source(conn, &path, truthy(body.get("force"))) {
                Ok(text) => done.push(text),
                Err(Fail::Pending(why)) => {
                    return Ok((409, json!({"error": {"code": "pending_changes", "message": why, "hint": "未反映の変更を破棄して取り込みますか?"}})));
                }
                Err(Fail::Local { text, operational: true }) => {
                    log::warn(NAME, &format!("取り込みを見送りました(手元が使用中): {text}"));
                    return Ok(refuse(409, "busy", "いま別の処理が手元のデータを使っています。少し待ってからもう一度押してください。"));
                }
                Err(Fail::Local { text, .. }) => return Err(text),
                Err(Fail::Source(why) | Fail::Bad(why)) => {
                    log::warn(NAME, &format!("取り込みに失敗しました: {why}"));
                    return no("import_failed", why);
                }
            }
        }
        let mut message = done.join("\n");
        if !missing.is_empty() {
            message += &format!("\n({missing} は見つかりませんでした)");
        }
        log::info(NAME, &format!("参照パスから取り込みました: {}", message.replace('\n', " / ")));
        self.ok(conn, message)
    }

    fn take_csv(&self, conn: &Connection, body: &Body, _: NaiveDate) -> Answer {
        let given = strip(&word(body, "path")).to_string();
        if given.is_empty() {
            return bad("CSV のパスを入力してください。");
        }
        let target = PathBuf::from(shown(&self.local.boot.places.expand(&given)));
        if !target.exists() {
            return no("not_found", format!("ファイルが見つかりません: {}", target.display()));
        }
        if suffix(&file_name(&target)).to_lowercase() != ".csv" {
            return no("bad_suffix", "班員名簿の CSV を指定してください。");
        }
        match import_members_csv(conn, &target) {
            Ok(count) => {
                log::info(NAME, &format!("班員名簿を CSV から取り込みました: {count} 件 ({})", target.display()));
                self.ok(conn, format!("班員名簿を {count} 件取り込みました。"))
            }
            Err(Fail::Bad(why)) => {
                log::warn(NAME, &format!("CSV を取り込めませんでした ({}): {why}", target.display()));
                no("import_failed", why)
            }
            Err(other) => Err(other.to_string()),
        }
    }
}
