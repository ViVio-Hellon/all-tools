"""画面が覚えておく値(見た目の選び・開いていたタブ・書きかけ)を、この端末のファイルに置く

**5か所(入口と4ツール)で同じ中身**(`tests/test_ui_memory.py` が見張る)。直すときは portal/ を直して写す。

【なぜブラウザに置かないか】
ブラウザの localStorage は「宛先(ポート番号まで)」ごとに分かれる。ブラウザ版の番号が起動のたびに
変わると、前に選んだ見た目も、送っていないコメントの書きかけも読めなくなる。そこで値は
`<手元の領域>\\data\\ui_memory.json` に置き、画面を返すときに中へ埋めて渡す。

【画面から見た使い方】
`tag()` が `<head>` の先頭に置く台本が `window.uiMemory` を用意する(localStorage と同じ呼び方)。

    uiMemory.getItem(k) / setItem(k, v) / removeItem(k) / keys(頭)
    uiMemory.settled()   書き終わるのを待つ。全部書けていれば true
    uiMemory.saved()     いま、書けていない値が無いか
    uiMemory.take({k: v}, 済んだら)   ブラウザに残っていた値を引き取る(サーバに無いものだけ)

ブラウザに残っていた値は、最初に開いたときに1回だけ引き取り、書けたらブラウザ側を消す。
標準ライブラリだけで書く。
"""
from __future__ import annotations

import json
import os
import threading
import time
from pathlib import Path
from typing import Any, Callable, Iterable, Optional

PATH = "/api/ui-memory"
FILENAME = "ui_memory.json"
#: 1つの値・1回の要求・置いておく数の上限(壊れた画面が端末を埋めないように)
MAX_VALUE = 60_000
MAX_BODY = 2_000_000
MAX_KEYS = 3_000

_lock = threading.RLock()


class Refused(ValueError):
    """置けない値(知らない名前・大きすぎる)。"""


class Memory:
    def __init__(self, folder: Callable[[], Path], names: Iterable[str], prefixes: Iterable[str] = (),
                 *, theme_key: str = "", log: Any = None) -> None:
        self._folder = folder
        self.names = tuple(names)
        self.prefixes = tuple(prefixes)
        self.theme_key = theme_key
        self.log = log

    # -- ファイル ------------------------------------------------------
    def path(self) -> Path:
        return Path(self._folder()) / FILENAME

    def _known(self, key: object) -> bool:
        return isinstance(key, str) and len(key) <= 300 and (
            key in self.names or any(key.startswith(p) for p in self.prefixes))

    def load(self) -> dict[str, str]:
        """置いてある値。無ければ空。**あるのに読めなければ OSError**(空とみなして上書きしない)。"""
        target = self.path()
        for attempt in range(5):
            try:
                text = target.read_text(encoding="utf-8")
                break
            except FileNotFoundError:
                return {}
            except OSError:
                if attempt == 4:
                    raise
                time.sleep(0.05)
        try:
            data = json.loads(text)
            if not isinstance(data, dict):
                raise ValueError("形が違います")
        except ValueError as exc:
            # 壊れている。捨てずに脇へよけて、空から始める
            aside = target.with_name(f"ui_memory.壊れていた.{int(time.time())}.json")
            with _lock:
                os.replace(target, aside)
            if self.log:
                self.log.warning("画面の覚えが壊れていたので脇へよけました: %s (%s)", aside, exc)
            return {}
        return {k: v for k, v in data.items() if self._known(k) and isinstance(v, str)}

    def values(self) -> dict[str, str]:
        """画面に埋める値。読めなければ空(画面は出す)。"""
        try:
            with _lock:
                return self.load()
        except OSError as exc:
            if self.log:
                self.log.warning("画面の覚えを読めませんでした: %s", exc)
            return {}

    def apply(self, body: Any) -> dict[str, str]:
        """画面からの頼み {set, remove, take} を書く。書けなければ OSError。"""
        if not isinstance(body, dict):
            raise Refused("形が違います")
        put, take = body.get("set") or {}, body.get("take") or {}
        drop = body.get("remove") or []
        if not (isinstance(put, dict) and isinstance(take, dict) and isinstance(drop, list)):
            raise Refused("形が違います")
        for key, value in [*put.items(), *take.items()]:
            if not self._known(key):
                raise Refused("知らない名前です")
            if not isinstance(value, str) or len(value) > MAX_VALUE:
                raise Refused("大きすぎるか、文字ではありません")
        with _lock:
            before = self.load()
            data = dict(before)
            for key, value in take.items():
                data.setdefault(key, value)
            data.update(put)
            for key in drop:
                data.pop(key, None)
            if len(data) > MAX_KEYS:
                raise Refused("置いてある数が多すぎます")
            if data != before:
                self._write(data)
            return data

    def _write(self, data: dict[str, str]) -> None:
        target = self.path()
        target.parent.mkdir(parents=True, exist_ok=True)
        tmp = target.with_suffix(".json.tmp")
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump(data, fh, ensure_ascii=False, indent=1)
            fh.flush()
            os.fsync(fh.fileno())
        for attempt in range(5):                  # Windows は読んでいる最中だと一瞬断られる
            try:
                os.replace(tmp, target)
                return
            except PermissionError:
                if attempt == 4:
                    raise
                time.sleep(0.05)

    # -- 画面 ----------------------------------------------------------
    def tag(self, token: str) -> str:
        """`<head>` の先頭に置く台本。値と合言葉を埋める(HTML を抜け出す字は逃がす)。"""
        head = {"token": token, "path": PATH, "values": self.values(), "names": list(self.names),
                "themeKey": self.theme_key, "theme": shell_theme() if self.theme_key else ""}
        text = json.dumps(head, ensure_ascii=True).replace("<", "\\u003c").replace(">", "\\u003e")
        return "<script>" + _SCRIPT.replace("__HEAD__", text) + "</script>"

    # -- Flask ---------------------------------------------------------
    def install(self, app: Any) -> None:
        """受け口と、テンプレートの `ui_memory_tag()` を足す。**守り(合言葉)の直後に呼ぶ** ──
        書き込みの錠・使える画面かの確かめ・業務のDBより手前で答える(見た目の値なので要らない)。"""
        from flask import jsonify, request
        from markupsafe import Markup

        @app.before_request
        def _ui_memory():                         # noqa: ANN202 - Flask のフック
            if request.path != PATH:
                return None
            if request.method == "GET":
                return jsonify({"values": self.values()})
            if request.method != "POST":
                return jsonify({"error": {"code": "method", "message": "使えない呼び方です"}}), 405
            if (request.content_length or 0) > MAX_BODY:
                return jsonify({"error": {"code": "too_large", "message": "大きすぎます"}}), 413
            try:
                return jsonify({"values": self.apply(request.get_json(silent=True, force=True))})
            except Refused as exc:
                return jsonify({"error": {"code": "refused", "message": str(exc)}}), 400
            except OSError as exc:
                if self.log:
                    self.log.warning("画面の覚えを書けませんでした: %s", exc)
                return jsonify({"error": {"code": "write_failed",
                                          "message": f"この端末に残せませんでした: {exc}"}}), 500

        @app.context_processor
        def _tag():                               # noqa: ANN202 - Flask のフック
            return {"ui_memory_tag": lambda: Markup(self.tag(app.config["TOKEN"]))}


def shell_theme() -> str:
    """大設定の「画面の色の既定」。日報複合ツールの中で起こされたときだけ。分からなければ空。"""
    if os.environ.get("ALLTOOLS_PORTAL") != "1" and os.environ.get("ALLTOOLS_SHELL") != "1":
        return ""
    custom = os.environ.get("ALLTOOLS_SETTINGS_PATH", "").strip()
    root = os.environ.get("ALLTOOLS_LOCAL_DIR", "").strip()
    if not root:
        base = next((os.environ[e].strip() for e in ("LOCALAPPDATA", "XDG_DATA_HOME")
                     if os.environ.get(e, "").strip()), "")
        root = os.path.join(base, "AllTools") if base else str(Path.home() / ".local/share/AllTools")
    path = Path(custom) if custom else Path(root) / "data" / "user_settings.json"
    try:
        value = json.loads(path.read_text(encoding="utf-8-sig")).get("theme_default")
    except (OSError, ValueError, AttributeError):
        return ""
    return value if value in ("light", "dark") else "light"


_SCRIPT = r"""(function () {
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
})();"""
