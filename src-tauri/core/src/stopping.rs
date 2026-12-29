//! 止め方 ── **全ツールに訊いてから、まとめて終える**
//!
//! | 入口 | 訊き方 | 途中の処理があるとき |
//! |---|---|---|
//! | 窓の ×・「終了」 | 画面が本人に訊く(`closing.rs`) | 1つの確認にまとめて出す |
//! | ブラウザ版の「終了」 | 画面が本人に訊く | 画面が確認を出す(409) |
//! | `--stop` | **だれにも訊かない** | 止めずに 3 と理由を返す |
//! | `--stop --force` | だれにも訊かない | 中断して終える |
//! | 管理者以外停止 | 入口の Python が決めた | 確認なしで閉じる |
//!
//! `--stop` は、打ちかけを**黙って残して**から止める(次に開いたとき「前回の書きかけがあります」と
//! 出る。勝手に登録しない)。残せないもの・残せたか分からないものがあれば止めない。
//! **共有への書き戻しの途中では、ふつうの `--stop` は落とさない**(最後まで済ませてもらう)。

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;
use std::time::{Duration};

use serde_json::{json, Value};

use crate::bridge::{Bridge, Phase};
use crate::control::{self, Answer};
use crate::logs;
use crate::screens::{Kept, WINDOW};
use crate::shell::{Shell, View};

/// 訊くだけの問い合わせの応答を待つ上限
pub const ASK_LIMIT: Duration = Duration::from_secs(10);
/// `--stop`: 画面が打ちかけを残し終えるのを待つ上限
const KEEP_LIMIT: Duration = Duration::from_secs(10);
/// `--stop`: 全ツールが終わるのを待ってから答える上限(いまのランチャーは全部で30秒しか待たない)
const FINISH_LIMIT: Duration = Duration::from_secs(12);
/// `--stop --force`: 1つのツールを待つ上限
const FORCE_GRACE: Duration = Duration::from_secs(12);

/// 答えが無かった・読めなかったときの理由。**「終わってよい」とはみなさない**
/// (処理の途中で返事ができないのかもしれない。黙って止めると、途中の処理が消える)
pub const NO_ANSWER: &str = "返事がありません(処理の途中かもしれません)";

type Said = Result<(u16, Value), String>;

/// 訊いた答え1つを、途中の処理の理由に直す。終わってよいなら None
pub fn reason_of(reply: &Said) -> Option<String> {
    match reply {
        Ok((status, _)) if (200..300).contains(status) => None,
        Ok((409, body)) => Some(busy_reason(body)),
        _ => Some(NO_ANSWER.to_string()),
    }
}

/// 訊いた結果: 途中の処理があったツール(タブの名前, 理由)
pub fn ask_all(shell: &Arc<Shell>, quitting: Option<&str>) -> Vec<(String, String)> {
    ask_with(shell, quitting, ASK_LIMIT)
}

fn ask_with(shell: &Arc<Shell>, quitting: Option<&str>, limit: Duration) -> Vec<(String, String)> {
    let asks: Vec<_> = shell
        .all_bridges()
        .into_iter()
        .filter(|(tool, bridge)| Some(tool.id.as_str()) != quitting && bridge.phase() == Phase::Started)
        .map(|(tool, bridge)| {
            let title = tool.title.clone();
            thread::spawn(move || {
                let reply = bridge.call_json("POST", "/api/shutdown", &json!({"check": true}), limit);
                reason_of(&reply).map(|reason| (title, reason))
            })
        })
        .collect();
    asks.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
}

/// 終えずにやめたとき、そのタブを読み直してよいツール。**止まったと確かめられたものだけ**
/// (`/api/shutdown` が 2xx を返した)。答えが無かった(待ちきれなかった)ツールは、まだ
/// 動いているかもしれない ── 読み直すと画面の打ちかけが消える
pub fn stopped_ids<'a>(targets: impl IntoIterator<Item = (&'a str, &'a Result<(u16, serde_json::Value), String>)>) -> Vec<String> {
    targets
        .into_iter()
        .filter(|(_, reply)| matches!(reply, Ok((status, _)) if (200..300).contains(status)))
        .map(|(id, _)| id.to_string())
        .collect()
}

/// 「途中の処理がある」と断った理由。何をしているか(`running` の一覧・`busy`)を先に使う
/// (`message` は単体の画面向けの「中断して終了しますか?」で、まとめた確認では問いが重なる)
pub fn busy_reason(body: &serde_json::Value) -> String {
    let running = body
        .get("running")
        .and_then(|v| v.as_array())
        .map(|items| items.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("・"))
        .filter(|text| !text.is_empty());
    running
        .or_else(|| body.get("busy").and_then(|v| v.as_str()).map(str::to_string))
        .or_else(|| body.pointer("/error/message").and_then(|v| v.as_str()).map(str::to_string))
        .or_else(|| body.get("message").and_then(|v| v.as_str()).map(str::to_string))
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| "実行中の処理があります".to_string())
}

/// 止まった(「終了してよい」を言った・終わってもらった)ツールの Python を終える。並べて待つ。
/// 「終了してよい」が届くのを少し待ってから(上限 `quit_wait`)、標準入力を閉じる
pub fn end_stopped(bridges: Vec<(Duration, Arc<Bridge>)>) {
    let handles: Vec<_> = bridges
        .into_iter()
        .map(|(quit_wait, bridge)| {
            thread::spawn(move || {
                bridge.wait_quit(quit_wait);
                bridge.shutdown(bridge.exit_grace());
            })
        })
        .collect();
    for handle in handles {
        let _ = handle.join();
    }
}

/// 管理者以外停止(入口の Python の `remote_stop`): **確認を出さずに**全ツールに終わってもらい、終わる。
///
/// 期限・止めてよいかは入口が決めた(各ツールの「残っているもの」を待ち、5分で強制。画面の打ちかけは
/// 入口が大きなタブの画面に頼んで置いてもらった)。ここで訊き直すと、管理者の停止が確認で止まる。
/// 終わり方の途中(確認を出している)でも閉じる。各ツールの「終了してよい」で終わり方が
/// 始まらないよう、先に `closing` を立てる。
pub fn force_close(shell: Arc<Shell>) {
    if shell.is_exiting() || shell.remote_stopping.swap(true, Ordering::SeqCst) {
        return;
    }
    shell.closing.store(true, Ordering::SeqCst);
    thread::spawn(move || {
        logs::info("管理者以外停止: 確認なしで全ツールを閉じます");
        shell.screens.end("管理者の停止(更新)で、日報複合ツールを終了しました。");
        tell_and_wait(&shell, true);
        logs::info("管理者以外停止: 閉じました");
        control::request_exit(0);
    });
}

/// 動いている全ツールに終わってもらい、「終了してよい」を待つ(来なくても上限で進む)
fn tell_and_wait(shell: &Arc<Shell>, force: bool) {
    let handles: Vec<_> = running_tools(shell)
        .into_iter()
        .map(|(wait, bridge)| {
            thread::spawn(move || {
                let _ = bridge.call_json("POST", "/api/shutdown", &json!({"force": force}), ASK_LIMIT);
                bridge.wait_quit(wait);
            })
        })
        .collect();
    for handle in handles {
        let _ = handle.join();
    }
}

fn running_tools(shell: &Arc<Shell>) -> Vec<(Duration, Arc<Bridge>)> {
    shell
        .all_bridges()
        .into_iter()
        .filter(|(tool, bridge)| !tool.is_portal() && bridge.phase() == Phase::Started)
        .map(|(tool, bridge)| (tool.quit_wait, bridge))
        .collect()
}

/// ブラウザ版の「終了」: 本人が決めたあと。窓の × と同じ終わり方
pub fn finish_from_screen(shell: &Arc<Shell>, force: bool) {
    shell.set_leaving(true);
    shell.set_exiting();
    tell_and_wait(shell, force);
    shell.shutdown_all();
}

/// だれにも訊かずに、**どの処理も落とさずに**終える(済むまで待つ)
pub fn finish_quietly(shell: &Arc<Shell>) {
    shell.set_leaving(true);
    let watched = shell.clone();
    while !start_finishing(shell).wait(Duration::from_secs(3600)) {
        logs::info("書き戻しがまだ終わりません。終わるまで待ちます");
        if watched.is_exiting() && control::exiting() {
            return;
        }
    }
}

struct Finishing {
    /// (タブの名前, その終わりを待つもの)
    waits: Vec<(String, thread::JoinHandle<()>)>,
}

impl Finishing {
    /// 全部終わるまで待つ。間に合えば真
    fn wait(&self, limit: Duration) -> bool {
        let mut deadline = crate::waiting::Deadline::after(limit);
        while !self.waits.iter().all(|(_, h)| h.is_finished()) {
            if deadline.passed() {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        true
    }

    fn unfinished(&self) -> Vec<String> {
        self.waits.iter().filter(|(_, h)| !h.is_finished()).map(|(title, _)| title.clone()).collect()
    }
}

/// 全部の Python に、自分で終わってもらい始める(**止めない**)。途中で始まった処理は済むまで待つ
fn start_finishing(shell: &Arc<Shell>) -> Finishing {
    shell.set_exiting();
    let waits = shell
        .all_bridges()
        .into_iter()
        .filter(|(_, b)| b.launched() && b.phase() != Phase::Ended)
        .map(|(tool, bridge)| {
            let portal = tool.is_portal();
            let quit_wait = tool.quit_wait;
            let handle = thread::spawn(move || {
                if !portal && bridge.phase() == Phase::Started {
                    // 訊いたあとで裏の処理が始まっていたら 409。終わるまで頼み直す
                    while matches!(bridge.call_json("POST", "/api/shutdown", &json!({}), ASK_LIMIT), Ok((409, _))) {
                        thread::sleep(Duration::from_millis(500));
                    }
                    bridge.wait_quit(quit_wait);
                }
                while !bridge.close_gently(Duration::from_secs(60)) {}
            });
            (tool.title.clone(), handle)
        })
        .collect();
    Finishing { waits }
}

/// 強制の前に、管理者以外停止の控えを残してもらう。残せないツールの理由を返す
fn keep_before_force(shell: &Arc<Shell>) -> Vec<String> {
    shell
        .all_bridges()
        .into_iter()
        .filter(|(_, b)| b.phase() == Phase::Started)
        .filter_map(|(tool, bridge)| {
            let said = bridge.call_json("POST", "/api/shutdown", &json!({"force": true, "check": true}), ASK_LIMIT);
            match said {
                Ok((409, body)) => Some(format!("{}: {}", tool.title, busy_reason(&body))),
                _ => None,
            }
        })
        .collect()
}

/// 画面に、打ちかけを黙って残してもらう
fn keep_drafts(shell: &Arc<Shell>, limit: Duration) -> Kept {
    let window = shell.view == View::Window;
    shell.screens.keep_drafts(limit, window, |asked| {
        // 大きなタブの画面がまだ出ていなければ、残すものも無い
        shell.tell_shell(&format!(
            "window.__shell && window.__shell.keepDrafts ? window.__shell.keepDrafts({asked}) \
             : window.__TAURI_INTERNALS__.invoke('shell_kept', {{ seq: {asked}, left: [] }})"
        ));
    })
}

/// 窓の大きなタブの画面からの答え
pub fn window_kept(shell: &Shell, asked: u64, left: Vec<String>) {
    shell.screens.answer(WINDOW, asked, left);
}

fn listed(items: &[(String, String)]) -> String {
    items.iter().map(|(title, why)| format!("{title}({})", why.replace('\n', " "))).collect::<Vec<_>>().join("、")
}

/// `--status`: いま残っているもの(処理中)
pub fn left_now(shell: &Arc<Shell>) -> Vec<String> {
    let mut left = ask_with(shell, None, Duration::from_secs(4));
    left.retain(|(_, why)| why != NO_ANSWER);
    left.into_iter().map(|(title, why)| format!("{title}: {why}")).collect()
}

/// `--stop` / `--stop --force`。**0 を返すときは、もう全部の Python が終わっている**
pub fn on_request(shell: &Arc<Shell>, force: bool) -> Answer {
    if shell.is_leaving() || shell.is_exiting() {
        return Answer::new(3, "もう終わるところです。共有への書き戻しが終わりしだい、自分で終わります。");
    }
    if force {
        let _ = keep_drafts(shell, Duration::from_secs(4));
        let failed = keep_before_force(shell);
        if !failed.is_empty() {
            return Answer::new(1, format!("打ちかけの控えを残せないので止めませんでした: {}", failed.join("、")));
        }
        shell.set_leaving(true);
        shell.set_exiting();
        tell_and_wait(shell, true);
        shell.shutdown_all_within(FORCE_GRACE);
        shell.screens.end(crate::browser::ENDED);
        return Answer::new(0, "終了します");
    }
    if control::admin_stop() {
        return Answer::new(3, "管理者以外停止の途中です。保存していない入力の控えを残してから、自分で終わります。");
    }
    if let Some(no) = refuse(&ask_all(shell, None)) {
        return no;
    }
    match keep_drafts(shell, KEEP_LIMIT) {
        Kept::NoAnswer => {
            return Answer::new(3, "画面が答えないので、書きかけを残せたか確かめられません。画面の「終了」で閉じてください。")
        }
        Kept::Done(left) if !left.is_empty() => {
            return Answer::new(3, format!("保存していない入力があります: {}。保存するか消してから止めてください。", left.join("、")))
        }
        Kept::Done(_) => {}
    }
    // ここからは画面の書き込みを受けない(残したあとに打った分が消えないように)。もう一度だけ訊く
    shell.set_leaving(true);
    if let Some(no) = refuse(&ask_all(shell, None)) {
        shell.set_leaving(false);
        return no;
    }
    let finishing = start_finishing(shell);
    if finishing.wait(FINISH_LIMIT) {
        shell.screens.end(crate::browser::ENDED);
        return Answer::new(0, "終了します");
    }
    let names = finishing.unfinished().join("・");
    let shell = shell.clone();
    thread::spawn(move || {
        while !finishing.wait(Duration::from_secs(3600)) {}
        shell.screens.end(crate::browser::ENDED);
        control::request_exit(0);
    });
    Answer::new(3, format!("{names}がまだ終わりません(共有へ書き戻しています)。落とさずに待ち、終わりしだい自分で終わります。"))
}

/// 途中の処理があれば断る(3)。返事が無いだけなら「確かめられない」(1)
fn refuse(busy: &[(String, String)]) -> Option<Answer> {
    let (silent, working): (Vec<_>, Vec<_>) = busy.iter().cloned().partition(|(_, why)| why == NO_ANSWER);
    if !working.is_empty() {
        return Some(Answer::new(3, format!("処理中です: {}。終わってから止めてください。", listed(&working))));
    }
    if !silent.is_empty() {
        let names = silent.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("・");
        return Some(Answer::new(1, format!("{names}の処理が答えないので、止めてよいか確かめられません。少し待ってからもう一度止めてください。")));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 断った理由は何をしているかを先に使う() {
        // 日報・カレンダー・点検表: 一覧と「中断して終了しますか?」
        let body = json!({"reason": "busy", "running": ["取り込み", "印刷"], "message": "中断して終了しますか?"});
        assert_eq!(busy_reason(&body), "取り込み・印刷");
        // 看板: 理由の文
        let body = json!({"busy": "書き戻しの途中です", "error": {"code": "busy", "message": "書き戻しの途中です"}});
        assert_eq!(busy_reason(&body), "書き戻しの途中です");
        assert_eq!(busy_reason(&json!({"error": {"message": "x"}})), "x");
        assert_eq!(busy_reason(&json!({"running": [], "message": "y"})), "y");
        assert_eq!(busy_reason(&json!({})), "実行中の処理があります");
    }

    #[test]
    fn やめたときに読み直すのは止まったと確かめたツールだけ() {
        let ok = Ok((200, json!({"stopped": true})));
        let busy = Ok((409, json!({"busy": "x"})));
        let timeout: Result<(u16, serde_json::Value), String> = Err("timeout".into());
        let broken = Ok((500, json!({})));
        let ids = stopped_ids(vec![("kanban", &ok), ("nippou", &busy), ("calendar", &timeout), ("inspection", &broken)]);
        assert_eq!(ids, vec!["kanban".to_string()]);
    }

    #[test]
    fn やめたときは止まったツールのpythonを終えてから読み直す() {
        // 「終了してよい」を言ったあとも、標準入力が閉じるまで答え続ける Python(看板と同じ)
        let (bridge, dir) = crate::bridge::testing::fake("closing_end", "endtool");
        assert!(bridge.ensure_started());
        assert!(bridge.wait_started(Duration::from_secs(30)), "{:?}", bridge.stderr_tail());
        assert_eq!(bridge.call("POST", "/api/shutdown", "", vec![], b"{}").unwrap().status, 200);
        assert!(bridge.wait_quit(Duration::from_secs(10)));
        assert!(bridge.call("GET", "/", "", vec![], b"").is_ok(), "終えなければ、画面はまだ届いてしまう");

        end_stopped(vec![(Duration::from_secs(5), bridge.clone())]);
        assert!(bridge.ended_by_quit(), "読み直すと「終了しました / もう一度開く」が出る");
        assert!(bridge.call("GET", "/", "", vec![], b"").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn 返事が無いツールを終わってよいとはみなさない() {
        assert_eq!(reason_of(&Ok((200, json!({"can_stop": true})))), None);
        assert_eq!(reason_of(&Ok((409, json!({"running": ["印刷"]})))).as_deref(), Some("印刷"));
        // 待ちきれなかった・つながらない・おかしな答え ── どれも訊く
        assert_eq!(reason_of(&Err("timeout".into())).as_deref(), Some(NO_ANSWER));
        assert_eq!(reason_of(&Ok((500, json!({})))).as_deref(), Some(NO_ANSWER));
        assert_eq!(reason_of(&Ok((404, json!({})))).as_deref(), Some(NO_ANSWER));
    }

    #[test]
    fn 処理中は3_答えないだけなら1_無ければ止めてよい() {
        let item = |t: &str, w: &str| (t.to_string(), w.to_string());
        assert_eq!(refuse(&[]), None);
        let no = refuse(&[item("看板", "書き戻しの途中です"), item("日報", NO_ANSWER)]).unwrap();
        assert_eq!(no.code, 3);
        assert!(no.message.contains("看板(書き戻しの途中です)") && !no.message.contains("日報"), "{}", no.message);
        assert_eq!(refuse(&[item("日報", NO_ANSWER)]).unwrap().code, 1);
    }
}
