(function () {
  "use strict";
  var H = __HEAD__;
  var values = Object.assign(Object.create(null), H.values);
  var waiting = null, running = null, failed = null, retry = 0, listeners = [];
  var channel = null;
  try { channel = new BroadcastChannel("ui-memory"); } catch (e) { /* 無い環境 */ }
  function empty() { return { set: {}, remove: {}, take: {}, done: [] }; }
  function tell(keys) { listeners.forEach(function (fn) { try { fn(keys); } catch (e) { /* 次へ */ } }); }
  function send(job, last) {
    return fetch(H.path, { method: "POST", keepalive: Boolean(last), cache: "no-store",
      headers: { "Content-Type": "application/json", "X-Tool-Token": H.token },
      body: JSON.stringify({ set: job.set, take: job.take, remove: Object.keys(job.remove) }) })
      .then(function (res) { if (!res.ok) throw new Error("HTTP " + res.status); return res.json(); });
  }
  // 1つずつ送る。送っているあいだに変わった値は、次の1回にまとめる
  function pump() {
    if (running || !waiting) return running || Promise.resolve();
    var job = waiting; waiting = null;
    running = send(job).then(function (body) {
      failed = null;
      Object.keys(job.take).forEach(function (k) {
        if (body.values && k in body.values && !(waiting && (k in waiting.set || k in waiting.remove))) {
          values[k] = body.values[k];
        }
      });
      job.done.forEach(function (fn) { try { fn(); } catch (e) { /* 次へ */ } });
    }, function (err) {
      failed = err || new Error("書けません");
      // 書けなかった分を戻す(あとから変わった値が勝つ)
      var next = waiting || empty();
      Object.keys(job.set).forEach(function (k) { if (!(k in next.set) && !(k in next.remove)) next.set[k] = job.set[k]; });
      Object.keys(job.remove).forEach(function (k) { if (!(k in next.set)) next.remove[k] = 1; });
      Object.keys(job.take).forEach(function (k) { if (!(k in next.take)) next.take[k] = job.take[k]; });
      next.done = job.done.concat(next.done);
      waiting = next;
    }).then(function () {
      running = null;
      if (!waiting) return null;
      if (!failed) return pump();
      clearTimeout(retry); retry = setTimeout(pump, 3000);
      return null;
    });
    return running;
  }
  function queue(fill) { if (!waiting) waiting = empty(); fill(waiting); if (!running) pump(); }
  function post(msg) { try { if (channel) channel.postMessage(msg); } catch (e) { /* 使えない */ } }
  var M = window.uiMemory = {
    getItem: function (k) { return k in values ? values[k] : null; },
    setItem: function (k, v) {
      v = String(v);
      if (values[k] === v) return;
      values[k] = v;
      queue(function (w) { delete w.remove[k]; w.set[k] = v; });
      post({ set: k, value: v });
    },
    removeItem: function (k) {
      if (!(k in values)) return;
      delete values[k];
      queue(function (w) { delete w.set[k]; delete w.take[k]; w.remove[k] = 1; });
      post({ remove: k });
    },
    keys: function (head) { return Object.keys(values).filter(function (k) { return k.indexOf(head || "") === 0; }); },
    take: function (map, done) {
      Object.keys(map).forEach(function (k) { if (!(k in values)) values[k] = String(map[k]); });
      queue(function (w) {
        Object.keys(map).forEach(function (k) { w.take[k] = String(map[k]); });
        if (done) w.done.push(done);
      });
    },
    saved: function () { return !failed; },
    settled: function () {
      clearTimeout(retry);
      var turn = function (left) {
        if (!running && !waiting) return Promise.resolve(true);
        if (left <= 0) return Promise.resolve(false);
        return (running || pump()).then(function () { return failed ? turn(Math.min(left - 1, 1)) : turn(left - 1); });
      };
      return turn(20);
    },
    onChange: function (fn) { listeners.push(fn); }
  };
  if (channel) channel.onmessage = function (ev) {
    var d = ev.data || {};
    if (d.set) { values[d.set] = d.value; tell([d.set]); }
    if (d.remove) { delete values[d.remove]; tell([d.remove]); }
  };
  // 送っている途中・待っている分を、画面が無くなる前に出しきる
  window.addEventListener("pagehide", function () {
    if (waiting) { var job = waiting; waiting = null; send(job, true).catch(function () { waiting = waiting || job; }); }
  });
  // 前の版がブラウザに置いた値を、1回だけ引き取る
  try {
    var old = {};
    H.names.forEach(function (k) { var v = localStorage.getItem(k); if (v !== null) old[k] = v; });
    if (Object.keys(old).length) {
      M.take(old, function () {
        Object.keys(old).forEach(function (k) { try { localStorage.removeItem(k); } catch (e) { /* 残ってもよい */ } });
      });
    }
    // 大設定の色の既定。宛先が変わっても最初から正しい色で出す
    if (H.themeKey && H.theme) localStorage.setItem(H.themeKey, H.theme);
  } catch (e) { /* localStorage が無い環境 */ }
})();