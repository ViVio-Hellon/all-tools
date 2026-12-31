//! 日報複合ツール デスクトップ版の外枠(`日報複合ツール.exe` / `AllTools.exe`)
//!
//! 日報管理ツール・資材発注看板システム・ライン管理カレンダー・点検表 選択・印刷を、
//! **1つの窓に大きなタブで並べる。中は分けたまま**(ツールごとに別の Python)。
//!
//! 【役割の分け方】(各言語が得意なことをする。docs/統合_事前確認.md)
//!
//! - **Rust(ここ)**: 1つの窓・各ツールの Python の起動と監視(開いたタブだけ起こす・
//!   落ちたらそのタブだけ理由の画面)・宛先ごとの振り分け・画面の部品を直接返す・
//!   台本の差し込み・別窓・保存/選択の標準ダイアログ・既定のブラウザ・
//!   多重起動とブラウザ版との同時起動の防止・まとめた終了の確認
//! - **Python**: 入口(`bridge.py` → `portal/`: 大きなタブ・大設定・タブ表示権限)と
//!   各ツールの業務(`tools/<名前>/bridge.py` 以下。今までどおり)
//! - **JS**: 画面の操作(大きなタブの画面は `portal/static/js/shell.js`)
//!
//! 【ポートを使わない】
//! 画面(WebView)は独自の宛先(`portal://localhost/`・`nippou://localhost/` …、
//! Windows では `http://portal.localhost/` …)を読む。その要求をここで受けて、
//! 部品は自分で返し、それ以外はその宛先のツールの Python の標準入力へ渡す(`relay.rs`)。
//! 127.0.0.1 で待ち受けないので、ポートの取り合い・プロキシ・セキュリティ製品に左右されない。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod closing;
mod drops;
mod services;

use std::sync::{Arc, OnceLock};
use std::thread;

use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_opener::OpenerExt;

use alltools_core::cli::{self, DesktopStart};
use alltools_core::shell::{js_string, Hands};
use alltools_core::{catalog, config, control, process, relay, stopping};

static APP: OnceLock<tauri::AppHandle> = OnceLock::new();

/// 窓を動かしている本体(窓を出す前は無い)
pub fn app() -> Option<&'static tauri::AppHandle> {
    APP.get()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(cli::run(&args, Some(run_window)));
}

/// 試しの写しと Windows の窓の試験のため、WebView2 の決まった環境変数を窓に伝える(ふだんは立っていない)。
///
/// - `WEBVIEW2_USER_DATA_FOLDER`: 画面の置き場所。**試しの窓がふだんの窓と同じ所を使うと、前の版が
///   そこに残した書きかけを試しのほうが引き取ってしまう**
/// - `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`: 窓の試験の道具(msedgedriver)の検査口
fn with_webview2_env<'a, M: Manager<tauri::Wry>>(
    builder: WebviewWindowBuilder<'a, tauri::Wry, M>,
) -> WebviewWindowBuilder<'a, tauri::Wry, M> {
    let text = |name: &str| std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
    let mut builder = builder;
    if let Some(dir) = text("WEBVIEW2_USER_DATA_FOLDER") {
        builder = builder.data_directory(std::path::PathBuf::from(dir));
    }
    #[cfg(windows)]
    if let Some(extra) = text("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS") {
        // wry の既定(小さなメニュー・SmartScreen を出さない)も残す
        builder = builder.additional_browser_args(&format!(
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection {extra}"
        ));
    }
    builder
}

/// 窓を出して、閉じるまで動かす。終了コードを返す
fn run_window(start: DesktopStart) -> i32 {
    let DesktopStart { shell, second } = start;
    let dropped = Arc::new(drops::Dropped::default());

    let mut builder = tauri::Builder::default();
    // 2つ目を開こうとしたら、開いている窓を前に出すだけ。
    // 試し・試験の写しでは使わない(ふだんの窓と名前が同じなので、そちらが前に出てしまう)
    if !config::separate_place() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.unminimize();
                let _ = window.show();
                let _ = window.set_focus();
            }
        }));
    }
    let mut builder = builder
        // **dialog より先に。** 画面の confirm をブラウザのもの(答えを待つ)に固定する
        // (dialog は答えを待たない版に置き換え、`if (!confirm(..))` が訊かずに進む)
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("native-dialogs")
                .js_init_script_on_all_frames(include_str!("native_dialogs.js"))
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .manage(shell.clone())
        .manage(dropped.clone());

    // 宛先ごとに受ける(入口と各ツール)。要求ごとに別のスレッドで答える
    // (各ツールの画面は見張り・心拍・操作を同時に出す。重い要求が軽い要求を待たせない)
    for tool in shell.catalog.all().cloned().collect::<Vec<_>>() {
        let shell = shell.clone();
        let scheme = tool.scheme.clone();
        builder = builder.register_asynchronous_uri_scheme_protocol(scheme, move |_ctx, request, responder| {
            let shell = shell.clone();
            let tool = tool.clone();
            thread::spawn(move || responder.respond(relay::handle(&shell, &tool, request)));
        });
    }

    let for_close = shell.clone();
    let for_drop = shell.clone();
    let for_setup = shell.clone();
    let for_exit = shell.clone();
    let app = builder
        .invoke_handler(tauri::generate_handler![
            services::tool_invoke,
            services::tool_invoke_raw,
            services::shell_status,
            services::shell_close,
            services::shell_prepared,
            services::shell_kept,
            services::shell_opened,
            services::shell_restart_tool,
            services::shell_bring_front,
            drops::shell_dropped_file
        ])
        .on_window_event(move |window, event| match event {
            WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                // **画面の「終了」と同じ確認を通る**(全ツールに訊いて、まとめて1つの確認)
                api.prevent_close();
                closing::request_close(for_close.clone(), window.app_handle().clone(), None);
            }
            // ファイルの落下は OS の仕組みで受け、落ちた場所のツールの画面へ渡す(drops.rs)
            WindowEvent::DragDrop(drag) if window.label() == "main" => {
                drops::on_drag(&for_drop, &dropped, drag);
            }
            _ => {}
        })
        .setup(move |app| {
            let shell = for_setup;
            if second {
                // 前に出すのは single-instance の仕事(ふつうはここまで来ない)。使えない環境でも2つ目は開かない
                app.handle().exit(0);
                return Ok(());
            }
            let _ = APP.set(app.handle().clone());
            let handle = app.handle().clone();
            control::set_exit_hook(move |code| handle.exit(code));
            let (for_js, for_windows) = (app.handle().clone(), app.handle().clone());
            shell.set_hands(Hands {
                tell_shell: Box::new(move |js| {
                    if let Some(window) = for_js.get_webview_window("main") {
                        let _ = window.eval(js);
                    }
                }),
                close_windows_of: Box::new(move |tool| {
                    let prefix = format!("report-{tool}-");
                    for (label, window) in for_windows.webview_windows() {
                        if label.starts_with(&prefix) {
                            let _ = window.destroy();
                        }
                    }
                }),
            });

            // 各ツールの「終了してよい」→ アプリを閉じる道(ほかのツールにも訊く)。
            // 落ちた → **画面は読み直さない**(画面の打ちかけを消さない)。そのタブに知らせを
            // 重ね、読み直すのは本人が「もう一度開く」を押したときだけ。入口が落ちたら、
            // 大きなタブの画面ごと読み直さずに(全タブが消える)、入口の Python だけ起こし直す
            for (tool, bridge) in shell.all_bridges() {
                let id = tool.id.clone();
                let quit_shell = shell.clone();
                let quit_app = app.handle().clone();
                let quit_id = id.clone();
                bridge.set_on_quit(move || {
                    closing::request_close(quit_shell.clone(), quit_app.clone(), Some(quit_id.clone()));
                });
                if tool.is_portal() {
                    // 管理者以外停止: 入口が「確認なしで全部を閉じて」と言ってきた
                    let stop_shell = shell.clone();
                    bridge.set_on_remote_stop(move || stopping::force_close(stop_shell.clone()));
                }
                let lost_shell = shell.clone();
                let portal = tool.is_portal();
                bridge.set_on_lost(move || {
                    if portal {
                        lost_shell.portal_lost();
                    } else {
                        lost_shell.tell_shell(&format!("window.__shell && window.__shell.toolLost({})", js_string(&id)));
                    }
                });
            }
            // 入口と、最初に開くタブの Python を起こす(ほかのツールはタブが開かれたときに起こす)
            cli::prepare(shell.clone());

            let portal_origin = shell.catalog.portal.origin();
            let url: tauri::Url = format!("{portal_origin}/").parse()?;
            let opener = app.handle().clone();
            let for_new = shell.clone();
            let for_download = shell.clone();
            let for_nav = shell.clone();
            with_webview2_env(WebviewWindowBuilder::new(app, "main", WebviewUrl::External(url)))
                .title(format!("{} VER{}", shell.catalog.name, shell.catalog.version))
                .inner_size(1440.0, 920.0)
                .min_inner_size(1024.0, 680.0)
                .center()
                // ドラッグ&ドロップ(看板の中身の入れ替え・日報の取り込み)は **Tauri で受ける**。
                // WebView2 に任せると、大きなタブの枠(iframe)の中の画面へ落としても届かなかった
                // (現場の Windows で「効かない」)。受けたものは drops.rs が画面へ渡す
                .on_navigation(move |url| {
                    if url.as_str().starts_with(&portal_origin) {
                        return true;
                    }
                    // Linux(WebKitGTK)では、大きなタブの枠(iframe)の中の移動もここへ来る
                    // (Windows の WebView2 は窓そのものの移動だけ)。各ツールの宛先は通す。
                    // Windows で窓そのものがツールの宛先へ移ると大きなタブが消えるので、通さない
                    if !cfg!(windows) && for_nav.catalog.by_url(url).is_some() {
                        return true;
                    }
                    // アプリの外のページは窓の中で開かない(既定のブラウザへ)
                    if matches!(url.scheme(), "http" | "https") && catalog::scheme_of(url).is_none() {
                        let _ = opener.opener().open_url(url.as_str(), None::<&str>);
                    }
                    false
                })
                .on_new_window(move |url, _features| {
                    services::route_new_window(&for_new, &url, None);
                    tauri::webview::NewWindowResponse::Deny
                })
                .on_download(move |webview, event| services::route_download(&for_download, webview, event))
                .on_document_title_changed(|window, title| {
                    let _ = window.set_title(&title);
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!());
    let app = match app {
        Ok(app) => app,
        Err(e) => {
            let why = format!("窓を作れませんでした: {e}");
            control::emit_error("desktop", "internal", &why);
            process::notice(&why);
            control::finish();
            return 1;
        }
    };
    app.run_return(move |_app, event| {
        if let RunEvent::Exit = event {
            // 標準入力を閉じて、全ツールの Python に終わってもらう(並べて待つ。
            // 最後の書き戻し・Excel を閉じるのを待つ上限はツールごと)。終わらなければ止める
            if !second {
                for_exit.shutdown_all();
            }
        }
    });
    control::finish();
    control::exit_code()
}
