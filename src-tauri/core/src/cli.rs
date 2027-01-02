//! 入口。引数を読み、窓 / ブラウザ版 / 状態 / 停止 / 診断へ振り分ける(連携契約 v1)。
//!
//! ```text
//! (なし)              デスクトップ版(窓)。ポートは開かない
//! --browser           ブラウザ版。127.0.0.1 の、OS が選んだポートで待ち受ける
//!   --launcher-protocol 1   ランチャー管理下。標準出力に通知(JSON Lines)を書き、ブラウザも
//!                           エラーの窓も自分で出さない
//!   --console               経過を呼び出し元のコンソールに書く(start.bat)
//!   --no-browser            ブラウザを開かない(検証用)
//! --demo              看板を模擬モードで動かす
//! --status [--text]   状態。0 = 使える / 2 = 準備中 / 1 = 動いていない
//! --stop [--force]    停止。0 = 止めた / 3 = 処理中・未保存なので止めない / 1 = 止められない
//! --check             実行環境の確認だけして終わる(start.bat --check)
//! --make-dist         配布用フォルダを作る(scripts\\make_dist.bat。`--out 場所 --zip --no-settings --force --exe 入れるexe`)
//! --trial             試しに起動.bat。設定とデータの写しだけで動かす(`--prepare` は写すだけ。ほかは続きの引数どおり)
//! --can-ask           人が答えられる窓から呼ばれたか(0 = はい。stop.bat が質問の前に使う)
//! ```

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use alltools_biz::make_dist;
use alltools_biz::trial::{Trial, PREFIXES};

use crate::bridge::Phase;
use crate::catalog::Catalog;
use crate::instance::{self, sys::Held, Claim, BROWSER, DESKTOP};
use crate::shell::{Shell, View};
use crate::{browser, config, control, logs, old_version, places, process, stopping, web};

/// 同じものを2つ起こしたとき、動いている方の準備を待つ上限(ランチャーは最大300秒まで待つ)
const REUSE_WAIT: Duration = Duration::from_secs(280);
/// 開くべきツールの準備を待つ上限。過ぎたら、待機画面が出たままのタブで使い始めてもらう
const TOOL_READY_WAIT: Duration = Duration::from_secs(240);
/// 大きなタブの画面が出たあと、最初のタブの中身が出るのを待つ上限
const FIRST_SCREEN_WAIT: Duration = Duration::from_secs(30);
/// 前の起動が終わるのを待つ上限
const GONE_WAIT: Duration = Duration::from_secs(45);

const KNOWN: [&str; 12] = [
    "--browser", "--launcher-protocol", "--console", "--no-browser", "--demo", "--status", "--text", "--stop", "--force",
    "--check", "--can-ask",
    // stop.bat の印(exe は読み飛ばす)
    "/nopause",
];

/// 窓の動かし方(Tauri の側が持つ)
pub type Desktop = fn(DesktopStart) -> i32;

pub struct DesktopStart {
    pub shell: Arc<Shell>,
    /// もう窓が動いている。新しく開かず、前に出してもらって終わる
    pub second: bool,
}

/// 知らない引数。黙って窓を開くと、書き間違えた `--stop` で新しく起動してしまう
fn unknown(args: &[String]) -> Option<String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--launcher-protocol" {
            match rest.next().map(String::as_str) {
                Some("1") => {}
                other => return Some(format!("--launcher-protocol {}(この版が話せるのは 1 だけです)", other.unwrap_or("(番号なし)"))),
            }
        } else if !KNOWN.contains(&arg.as_str()) {
            return Some(arg.clone());
        }
    }
    None
}

pub fn run(args: &[String], desktop: Option<Desktop>) -> i32 {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let mode = if has("--browser") { BROWSER } else { DESKTOP };
    process::keep_std_handles_private();
    if has("--can-ask") {
        return i32::from(!process::can_ask());
    }
    if args.first().is_some_and(|a| a == "--make-dist") {
        process::attach_console();
        return make_dist(&args[1..]);
    }
    if args.first().is_some_and(|a| a == "--trial") {
        process::attach_console();
        return trial(&args[1..], desktop);
    }
    let root = places::app_root();
    let catalog = Catalog::load(&root);
    config::init(&root, catalog.as_ref().ok());
    let bad = unknown(args);
    control::set_launcher(has("--launcher-protocol"));
    if bad.is_some() || ["--status", "--stop", "--check", "--console"].iter().any(|f| has(f)) {
        process::attach_console();
    }
    control::set_console(has("--console"));
    if let Some(bad) = bad {
        let why = format!("知らない引数です: {bad}");
        control::emit_error(mode, "config_error", &why);
        if !control::launcher() {
            control::out_line(&why);
        }
        return 1;
    }
    if has("--status") {
        let (line, code) = control::status(has("--text"));
        control::out_line(&line);
        return code;
    }
    if has("--stop") {
        let (line, code) = stop(has("--force"));
        control::out_line(&line);
        return code;
    }
    if has("--check") {
        return check();
    }
    let catalog = match catalog {
        Ok(catalog) => catalog,
        Err(reason) => {
            let why = format!(
                "日報複合ツールの一式を読めません。\n\n{reason}\n\n日報複合ツール.exe は、一式のフォルダ(config\\tools.json と portal がある所)の直下に置いてください。\n(ショートカットを作るのは大丈夫です)"
            );
            control::emit_error(mode, "config_error", &why);
            process::notice(&why);
            return 1;
        }
    };
    if mode == BROWSER {
        return run_browser(catalog, has("--demo"), !has("--no-browser"));
    }
    match desktop {
        Some(window) => run_desktop(catalog, has("--demo"), window),
        None => {
            control::emit_error(DESKTOP, "internal", "この実行ファイルは窓を持っていません");
            1
        }
    }
}

fn make_dist(args: &[String]) -> i32 {
    let root = places::app_root();
    let mut want = make_dist::Want { out: None, stamped: false, settings: true, force: false, zip: false, exe: std::env::current_exe().unwrap_or_default() };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--zip" => want.zip = true,
            "--force" => want.force = true,
            "--no-settings" => want.settings = false,
            "--out" | "--exe" => match rest.next() {
                Some(path) if arg == "--out" => want.out = Some(path.into()),
                Some(path) => want.exe = path.into(),
                None => {
                    control::out_line(&format!("{arg} のあとに場所がありません"));
                    return 1;
                }
            },
            other => {
                control::out_line(&format!("知らない引数です: {other}"));
                return 1;
            }
        }
    }
    match make_dist::build(&root, &want, chrono::Local::now().naive_local()) {
        Ok((_, lines)) => {
            control::out_line(&lines.join("\n"));
            0
        }
        Err(make_dist::Refused::No(why) | make_dist::Refused::Io(why)) => {
            control::out_line(&format!("[エラー] {why}"));
            1
        }
    }
}

/// 試しに起動。**環境を写しへ向けてから**、ふだんと同じ起動・確認・停止をする
fn trial(args: &[String], desktop: Option<Desktop>) -> i32 {
    let root = places::app_root();
    // ふだんの一式で流すと、ふだんの錠と止め合う。試しの一式(make_trial)だけで動く
    if !Catalog::load(&root).is_ok_and(|c| c.app_id.ends_with(".trial")) {
        control::out_line("[エラー] これは試しの一式ではありません。zip を全部展開してから「試しに起動.bat」を押してください。");
        return 1;
    }
    let trial = Trial::new(&root, &control::out_line);
    let asking = args.iter().any(|a| a == "--status" || a == "--stop");
    if !asking {
        if let Err(why) = trial.prepare() {
            control::out_line(&format!("[エラー] {why}"));
            return 1;
        }
        if args.iter().any(|a| a == "--prepare") {
            return 0;
        }
    }
    let env = trial.env();
    for (name, _) in std::env::vars_os() {
        if PREFIXES.iter().any(|p| name.to_string_lossy().starts_with(p)) {
            std::env::remove_var(name);
        }
    }
    for (name, value) in env {
        std::env::set_var(name, value);
    }
    if asking {
        return run(args, desktop);
    }
    let null = std::process::Stdio::null;
    match std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(args).current_dir(trial.data()).stdin(null()).stdout(null()).stderr(null()).spawn()) {
        Ok(_) => {
            control::out_line("起動しました。この窓は閉じます。");
            0
        }
        Err(why) => {
            control::out_line(&format!("[エラー] 起動できません: {why}"));
            1
        }
    }
}

// ------------------------------------------------------------------
// 始めてよいか(1台で1つだけ)
// ------------------------------------------------------------------
enum Entry {
    /// 始めてよい。錠は終わるまで握る
    Go(Vec<Held>),
    /// 始めない(終了コード)
    Done(i32),
    /// 窓がもう動いている(単独で起こされた窓だけ。前に出してもらう)
    Second,
}

fn enter(mode: &'static str, open: bool) -> Entry {
    let mut tried = false;
    let began = Instant::now();
    let mut end = began + GONE_WAIT;
    let mut said = Instant::now();
    loop {
        let running = match instance::claim(mode, &config::app_id(), &config::local_root()) {
            Ok(Claim::Claimed(held)) => return Entry::Go(held),
            Ok(Claim::Running(kind)) => kind,
            Err(e) => {
                // 錠そのものが作れない(めったに無い)。止めずに続ける
                logs::info(&format!("同時起動の錠を作れませんでした: {e}"));
                return Entry::Go(Vec::new());
            }
        };
        let s = control::seen();
        if s.pid.is_none() && began.elapsed() > Duration::from_secs(4) {
            // 状態を書かない 1.5.139 以前が動いている
            if let Some(entry) = old_version(mode, running, open, &mut tried) {
                return entry;
            }
        }
        if s.pid.is_none() || s.stopping {
            // 起動した直後か、終わるところ。どちらかに決まるまで少し待つ
            if Instant::now() > end {
                let why = "日報複合ツールがもう動いています(または終わるところです)。少し待ってからもう一度起動してください。";
                control::emit_error(mode, "internal", why);
                process::notice(why);
                return Entry::Done(1);
            }
            if said.elapsed() > Duration::from_secs(5) {
                said = Instant::now();
                control::emit_progress(mode, "前に動いていたものが終わるのを待っています");
            }
            thread::sleep(Duration::from_millis(200));
            continue;
        }
        if s.mode != mode {
            return other_mode(mode, &s.mode);
        }
        // 違う版・起動できなかった理由の画面のままなら、終わらせて立て直す。
        // **処理中か未保存なら止めずに、動いている方を使う**(停止の判定は --stop と同じ)
        let old = !s.versions.is_empty() && s.versions != config::version_set();
        if !tried && (!s.failed.is_empty() || (old && s.state == "ready")) {
            tried = true;
            control::emit_progress(mode, "前の版を終わらせています");
            let (why, code) = control::stop(false);
            logs::info(&format!("動いていたもの({})を立て直します: {code} {why}", s.versions));
            if code == 0 {
                end = Instant::now() + GONE_WAIT;
                continue;
            }
        }
        return reuse(mode, open);
    }
}

fn other_mode(mode: &'static str, running: &str) -> Entry {
    let why = if running == BROWSER {
        "ブラウザ版の日報複合ツールが動いています。ブラウザの画面を使うか、「終了」を押してから開いてください。"
    } else {
        "デスクトップ版の日報複合ツールが動いています。その窓を使うか、窓を閉じてから開いてください。"
    };
    control::emit_error(mode, "already_running_other_mode", why);
    process::notice(why);
    Entry::Done(1)
}

/// 1.5.139 以前が動いている。ふつうに止め(`old_version.rs`)、処理中などで止まらなければ、動いている方を使う
fn old_version(mode: &'static str, running: &'static str, open: bool, tried: &mut bool) -> Option<Entry> {
    if running != mode {
        return Some(other_mode(mode, running));
    }
    if mode == DESKTOP {
        if !control::launcher() {
            return Some(Entry::Second);
        }
        let why = "前の版の窓が開いています。その窓を閉じてから、もう一度開いてください。";
        control::emit_error(mode, "internal", why);
        return Some(Entry::Done(1));
    }
    let (port, pid) = old_version::find()?;
    if !*tried {
        *tried = true;
        control::emit_progress(mode, "前の版を終わらせています");
        let answer = old_version::stop(false);
        logs::info(&format!("前の版(Python が待ち受けるブラウザ版)を終わらせます: {answer:?}"));
        if matches!(answer, Some((_, 0))) {
            return None;
        }
    }
    let url = format!("http://127.0.0.1:{port}/");
    if control::launcher() {
        control::emit_ready(mode, pid, &url, true);
    } else if open {
        open_browser(&url);
    }
    Some(Entry::Done(0))
}

/// 同じモードでもう動いている。動いている方を使う(契約 §3)
fn reuse(mode: &'static str, open: bool) -> Entry {
    if !control::launcher() {
        if mode == DESKTOP {
            return Entry::Second;
        }
        // 準備中でも開く(待機画面が出る)
        let url = control::seen().url;
        control::console_line(&format!("もう動いています: {url}"));
        if open {
            open_browser(&url);
        }
        return Entry::Done(0);
    }
    let end = Instant::now() + REUSE_WAIT;
    let mut said = Instant::now();
    loop {
        let s = control::seen();
        match (s.state.as_str(), s.pid) {
            ("ready" | "busy", Some(pid)) => {
                control::emit_ready(mode, pid, &s.url, true);
                return Entry::Done(0);
            }
            ("starting", _) if s.failed.is_empty() && !s.stopping && Instant::now() < end => {
                if said.elapsed() > Duration::from_secs(5) {
                    said = Instant::now();
                    control::emit_progress(mode, &format!("動いている方の準備を待っています: {}", s.stage));
                }
                thread::sleep(Duration::from_millis(200));
            }
            _ => {
                let why = if s.failed.is_empty() { "動いている方の準備が終わりません".into() } else { s.failed };
                control::emit_error(mode, "internal", &why);
                return Entry::Done(1);
            }
        }
    }
}

fn open_browser(url: &str) {
    if url.is_empty() {
        return;
    }
    if let Err(e) = open::that_detached(url) {
        process::notice(&format!("ブラウザを開けませんでした({e})。ブラウザで {url} を開いてください。"));
    }
}

// ------------------------------------------------------------------
// 起動
// ------------------------------------------------------------------
fn begin(catalog: Catalog, demo: bool, view: View) -> Arc<Shell> {
    let mode = view.mode();
    logs::info(&format!(
        "起動: {mode} {}{} 本体 {}",
        config::version(),
        if control::launcher() { "(ランチャー管理下)" } else { "" },
        config::app_root().display()
    ));
    let shell = Shell::new(config::app_root(), catalog, demo, view);
    let (judge, left) = (shell.clone(), shell.clone());
    control::begin(mode, move |force| stopping::on_request(&judge, force), move || stopping::left_now(&left));
    shell
}

/// 入口に訊く(管理者以外停止の途中か・最初の画面を待つ時間・最初に開くタブ)
fn ask_portal(shell: &Shell) -> Option<Value> {
    match shell.portal_bridge().call_json("GET", "/api/control", &json!({}), Duration::from_secs(30)) {
        Ok((200, v)) => {
            control::set_admin_stop(v["admin_stop"].as_bool().unwrap_or(false));
            if let Some(min) = v["first_contact_min"].as_u64() {
                shell.set_first_contact_min(min);
            }
            Some(v)
        }
        _ => None,
    }
}

/// 入口と、最初に開くタブのツールを起こし、使えるようになったら知らせる。
///
/// **ほかのツールは待たない**(画面が順に裏で起こす)。最初のツールが起動できなくても入口は
/// 使えるので知らせる(理由はそのタブに出る)。入口が起動できなければ、使えない。
pub fn prepare(shell: Arc<Shell>) {
    thread::spawn(move || {
        let mode = shell.view.mode();
        let portal = shell.portal_bridge().clone();
        control::set_stage("入口を準備しています");
        portal.ensure_started();
        loop {
            while !portal.wait_started(Duration::from_secs(1)) && portal.phase() == Phase::Starting {}
            if portal.phase() == Phase::Started {
                break;
            }
            if control::exiting() || shell.is_exiting() {
                return;
            }
            let f = portal.failure();
            let text = f.as_ref().map(|f| format!("{}\n{}", f.message, f.hint)).unwrap_or_else(|| "入口の処理が起動の途中で終わりました".into());
            control::console_line(&format!("起動できませんでした: {}", text.trim()));
            if control::launcher() {
                let code = f.map(|f| f.code).filter(|c| !c.is_empty()).unwrap_or_else(|| "internal".into());
                control::emit_error(mode, &code, &text);
                control::request_exit(1);
                return;
            }
            // 理由の画面を出したまま残る。画面の「もう一度開く」で起き直したら続ける
            control::set_failed(&text);
            while portal.phase() == Phase::Ended && !control::exiting() {
                thread::sleep(Duration::from_millis(300));
            }
            control::set_failed("");
        }
        let first = ask_portal(&shell).and_then(|v| v["first"].as_str().map(str::to_string)).unwrap_or_default();
        if let (Some(tool), Some(bridge)) = (shell.catalog.by_id(&first).filter(|t| !t.is_portal()), shell.bridge(&first)) {
            let mut deadline = crate::waiting::Deadline::after(TOOL_READY_WAIT);
            control::set_stage(&format!("{}を準備しています", tool.title));
            bridge.ensure_started();
            loop {
                if control::exiting() || shell.is_exiting() {
                    return;
                }
                if deadline.passed() {
                    logs::info(&format!("{}の準備が終わらないまま、入口を使い始めます", tool.title));
                    break;
                }
                if !bridge.wait_started(Duration::from_secs(1)) {
                    if bridge.phase() == Phase::Ended {
                        logs::info(&format!("{}を起動できませんでした(理由はそのタブに出ます)", tool.title));
                        break;
                    }
                    continue;
                }
                if let Ok((200, v)) = bridge.call_json("GET", "/api/health", &json!({}), Duration::from_secs(20)) {
                    // 準備の段を持たないツール(看板)は、答えたら使える
                    if v.get("ready").and_then(Value::as_bool).unwrap_or(true) {
                        break;
                    }
                    if v["startup_error"].as_str().is_some_and(|e| !e.is_empty()) {
                        logs::info(&format!("{}の準備に失敗しました(理由はそのタブに出ます)", tool.title));
                        break;
                    }
                    if let Some(stage) = v["stage"].as_str().filter(|s| !s.is_empty()) {
                        control::set_stage(&format!("{}を準備しています: {stage}", tool.title));
                    }
                }
                thread::sleep(Duration::from_millis(300));
            }
        }
        if mode == DESKTOP && !wait_window(&shell, &first) {
            return;
        }
        control::console_line("使えるようになりました");
        control::set_ready();
        // 管理者以外停止の途中か・待つ時間の設定を、ときどき訊いて覚えておく
        while !control::exiting() {
            thread::sleep(Duration::from_secs(10));
            if portal.phase() == Phase::Started && !shell.is_exiting() {
                let _ = ask_portal(&shell);
            }
        }
    });
}

/// 窓に画面が出るまで待つ。**出ないうちは「使えます」と知らせない**(ツールの準備ができても、
/// WebView の用意が遅い PC では窓がまだ白い)。終わり始めたら偽
fn wait_window(shell: &Shell, first: &str) -> bool {
    control::set_stage("画面を開いています");
    let mut since = None;
    let mut slow = Some(crate::waiting::Deadline::after(TOOL_READY_WAIT));
    loop {
        if slow.as_mut().is_some_and(|limit| limit.passed()) {
            slow = None;
            logs::info("窓に画面がまだ出ません。出るまで「準備中」のまま待ちます");
        }
        if control::exiting() || shell.is_exiting() {
            return false;
        }
        if shell.is_opened(None) {
            let end = since.get_or_insert_with(|| crate::waiting::Deadline::after(FIRST_SCREEN_WAIT));
            // 大設定が最初の端末(first がツールでない)は、大きなタブの画面が出れば使える
            if shell.catalog.by_id(first).is_none() || shell.is_opened(Some(first)) {
                return true;
            }
            if end.passed() {
                logs::info("最初のタブの中身が出ないまま、使い始めます(大きなタブは使えます)");
                return true;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn run_browser(catalog: Catalog, demo: bool, open: bool) -> i32 {
    let _held = match enter(BROWSER, open) {
        Entry::Go(held) => held,
        Entry::Done(code) => return code,
        Entry::Second => return 0,
    };
    // **ツールを起こす前に**、入口と全ツールの分を開けておく(番号をツールへ知らせるため)
    let start = || -> std::io::Result<_> {
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let mut listeners = Vec::new();
        for tool in catalog.all() {
            listeners.push((tool.clone(), rt.block_on(web::bind())?));
        }
        Ok((rt, listeners))
    };
    let (rt, listeners) = match start() {
        Ok(v) => v,
        Err(e) => {
            let why = format!("127.0.0.1 で待ち受けを始められませんでした: {e}");
            control::emit_error(BROWSER, "bind_failed", &why);
            process::notice(&why);
            return 1;
        }
    };
    let ports: HashMap<String, u16> = listeners.iter().map(|(t, (_, port))| (t.id.clone(), *port)).collect();
    let url = format!("http://127.0.0.1:{}/", ports[crate::catalog::PORTAL]);
    let shell = begin(catalog, demo, View::Browser(ports));
    control::set_url(&url);
    logs::info(&format!("待ち受けを始めました: {url}"));

    let (tell_stop, stop) = tokio::sync::watch::channel(false);
    control::set_exit_hook(move |_| {
        let _ = tell_stop.send(true);
    });
    for (tool, bridge) in shell.all_bridges() {
        let (portal, for_quit, own, for_stop) = (tool.is_portal(), shell.clone(), bridge.clone(), shell.clone());
        bridge.set_on_quit(move || {
            if portal {
                // 入口が自分で「終了してよい」と言うのは、管理者以外停止の頼み直しだけ
                stopping::force_close(for_quit.clone());
            } else if !for_quit.is_exiting() && !for_quit.closing.load(std::sync::atomic::Ordering::SeqCst) {
                // そのツールの画面の「終了」。そのツールだけ終わる(タブに知らせが出る)
                let own = own.clone();
                thread::spawn(move || own.shutdown(own.exit_grace()));
            }
        });
        bridge.set_on_remote_stop(move || stopping::force_close(for_stop.clone()));
    }
    prepare(shell.clone());
    browser::watch(shell.clone());

    if !control::launcher() {
        control::console_line(&format!("画面を開きます: {url}"));
        if open {
            open_browser(&url);
        }
    }
    let serving: Vec<_> = listeners
        .into_iter()
        .map(|(tool, (listener, _))| rt.spawn(web::serve(listener, web::router(shell.clone(), tool), stop.clone())))
        .collect();
    for one in serving {
        if let Ok(Err(e)) = rt.block_on(one) {
            logs::info(&format!("待ち受けが止まりました: {e}"));
        }
    }
    rt.shutdown_timeout(Duration::from_millis(500));
    shell.shutdown_all();
    control::finish();
    control::exit_code()
}

fn run_desktop(catalog: Catalog, demo: bool, window: Desktop) -> i32 {
    let (_held, second) = match enter(DESKTOP, false) {
        Entry::Go(held) => (held, false),
        Entry::Done(code) => return code,
        Entry::Second => (Vec::new(), true),
    };
    let shell = if second {
        Shell::new(config::app_root(), catalog, demo, View::Window)
    } else {
        begin(catalog, demo, View::Window)
    };
    window(DesktopStart { shell, second })
}

// ------------------------------------------------------------------
// 停止・診断
// ------------------------------------------------------------------
fn stop(force: bool) -> (String, i32) {
    let s = control::seen();
    if s.pid.is_none() && s.state != "stopped" {
        thread::sleep(Duration::from_secs(1)); // 起動した直後の exe なら、すぐ状態を書く
        if control::seen().pid.is_none() {
            // 入れ替える前の版(1.5.139 まで)が動いている
            if let Some(answer) = old_version::stop(force) {
                return answer;
            }
        }
    }
    control::stop(force)
}

fn check() -> i32 {
    control::out_line(&format!("外枠: {} {}", config::display_name(), config::version()));
    control::out_line(&format!("本体: {}", config::app_root().display()));
    let wrong = problems(&config::app_root(), &config::local_root());
    if wrong.is_empty() {
        control::out_line("問題はありません");
        return 0;
    }
    for line in &wrong {
        control::out_line(&format!("[エラー] {line}"));
    }
    1
}

/// 起動できない理由(一式の欠け・手元の領域に書けない)
fn problems(root: &Path, local: &Path) -> Vec<String> {
    let mut out = Vec::new();
    match Catalog::load(root) {
        Ok(catalog) => out.extend(catalog.all().filter(|t| !t.static_dir().is_dir()).map(|t| format!("{}の画面の部品がありません: {}", t.title, t.static_dir().display()))),
        Err(why) => out.push(why),
    }
    let (dir, probe) = (local.join("runtime"), local.join("runtime").join(".write-test"));
    if let Err(e) = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(&probe, "ok")).and_then(|()| std::fs::remove_file(&probe)) {
        out.push(format!("作業用フォルダに書き込めません({}): {e}。書き込みの権限があるか、ディスクの空きがあるか確認してください。", dir.display()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 知らない引数は断る() {
        let look = |text: &str| unknown(&text.split_whitespace().map(str::to_string).collect::<Vec<_>>());
        assert_eq!(look("--browser --launcher-protocol 1"), None);
        assert_eq!(look("--stop --force"), None);
        assert_eq!(look("--stpo").as_deref(), Some("--stpo"));
        assert!(look("--launcher-protocol 2").is_some());
        assert!(look("--launcher-protocol").is_some());
    }

    #[test]
    fn 環境の確認は欠けと書けない場所を言う() {
        let base = std::env::temp_dir().join(format!("alltools_check_{}", std::process::id()));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
        assert_eq!(problems(root, &base.join("local")), Vec::<String>::new());
        std::fs::write(base.join("塞"), "").unwrap();
        let wrong = problems(&base, &base.join("塞"));
        assert!(wrong.len() == 2 && wrong[0].contains("tools.json") && wrong[1].contains("書き込めません"), "{wrong:?}");
        std::fs::remove_dir_all(&base).unwrap();
    }
}
