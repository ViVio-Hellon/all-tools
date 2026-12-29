/* 外枠(日報複合ツール --browser)がブラウザ版の全部の画面に差し込む台本。
   この画面がまだ開いているかを外枠に知らせる。最後の画面が閉じたら、外枠は自分で終わる。
   業務の中身には触らない。 */
(function () {
  if (window.__alltoolsAlive) return;
  window.__alltoolsAlive = true;
  var URL_ = "/__alltools__/alive";
  var page = Date.now().toString(36) + Math.random().toString(36).slice(2);
  function send(leaving) {
    var body = JSON.stringify({ page: page, hidden: document.visibilityState === "hidden", leaving: !!leaving });
    try {
      if (navigator.sendBeacon && navigator.sendBeacon(URL_, new Blob([body], { type: "application/json" }))) return;
    } catch (e) { /* 下で送る */ }
    try { fetch(URL_, { method: "POST", body: body, keepalive: true }).catch(function () {}); } catch (e) { /* 次で */ }
  }
  function beat() { send(false); }
  beat();
  setInterval(beat, 20000);
  document.addEventListener("visibilitychange", beat);
  document.addEventListener("freeze", beat);
  document.addEventListener("resume", beat);
  // 閉じる前の頼みに自分で答えない画面(起動の途中・理由の画面など)の代わりに「置くものは無い」と答える。
  // 答えないと、裏のタブでは待つ側のタイマーが間引かれて、止める頼みに間に合わない
  window.addEventListener("message", function (e) {
    var d = e.data;
    if (window.__alltoolsHandlesClose || e.source !== window.parent || window.parent === window) return;
    if (!d || d.type !== "alltools:before-close") return;
    ["ack", "done"].forEach(function (k) {
      try { window.parent.postMessage({ type: "alltools:before-close-" + k, seq: d.seq, ok: true }, e.origin); } catch (x) { /* 親が居ない */ }
    });
  });
  window.addEventListener("pageshow", function (e) { if (e.persisted) beat(); });
  // 「戻る」で戻れるように残された画面(persisted)も、いったん居ないものとする(戻れば pageshow で知らせる)
  window.addEventListener("pagehide", function () { send(true); });
})();
