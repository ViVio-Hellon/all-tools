//! ブラウザ版の待ち受け(Axum)。**127.0.0.1 だけ・ポートは OS が選ぶ**(契約 §4)。
//! 空きを調べてから開くのではなく、開けたものをそのまま使う(あいだに取られない)。

use std::sync::Arc;
use std::time::Duration;

use axum::body::{to_bytes, Body};
use axum::extract::{Request, State};
use axum::response::Response;
use axum::Router;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::catalog::Tool;
use crate::shell::Shell;
use crate::{browser, relay};

/// 終わるとき、返しかけの応答を待つ上限
const LAST_REPLIES: Duration = Duration::from_secs(3);
/// 要求の本文の上限。Python の側の上限(`bridge.py` の MAX_BODY = 256MB)と同じ
const BODY_LIMIT: usize = 256 * 1024 * 1024;

pub async fn bind() -> std::io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

/// 1つの宛先(入口か、1つのツール)の振り分け
pub fn router(shell: Arc<Shell>, tool: Tool) -> Router {
    Router::new().fallback(answer).with_state((shell, tool))
}

async fn answer(State((shell, tool)): State<(Arc<Shell>, Tool)>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    if tool.is_portal() && parts.method == "GET" && parts.uri.path() == browser::CLOSE_ASK {
        let port = shell.view.port(&tool.id).unwrap_or(0);
        return browser::close_ask(&shell, port, &parts.headers, parts.uri.query().unwrap_or("")).await.map(Body::from);
    }
    let Ok(body) = to_bytes(body, BODY_LIMIT).await else {
        return browser::too_large().map(Body::from);
    };
    let request = axum::http::Request::from_parts(parts, body.to_vec());
    // Python の答えを待つ・ファイルを読むので、待ち受けのスレッドは使わない
    tokio::task::spawn_blocking(move || relay::handle(&shell, &tool, request))
        .await
        .unwrap_or_else(|_| browser::broken())
        .map(Body::from)
}

/// `stop` が真になるまで答える。返しかけの応答は出し切る(上限つき)
pub async fn serve(listener: TcpListener, router: Router, stop: watch::Receiver<bool>) -> std::io::Result<()> {
    let asked = |mut stop: watch::Receiver<bool>| async move {
        let _ = stop.wait_for(|on| *on).await;
    };
    let server = axum::serve(listener, router).with_graceful_shutdown(asked(stop.clone()));
    tokio::select! {
        done = server => done,
        _ = async { asked(stop).await; tokio::time::sleep(LAST_REPLIES).await } => Ok(()),
    }
}
