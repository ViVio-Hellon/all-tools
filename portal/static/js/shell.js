/*
  shell.js — 大きなタブの画面

  ・タブ表示権限で決まったツールのタブと「大設定」を並べる(`/api/tabs`)
  ・選んだタブのツールの画面(iframe)を出す。ほかのタブの画面も**消さずに残す**
    (打ちかけ・開いている画面がそのまま。隠すだけ)
  ・最初のタブが出たら、ほかのタブのツールも順に裏で起こしておく(切り替えを待たせない)

  デスクトップ版(日報複合ツールの窓)では、さらに:
  ・各ツールの画面からの頼みごと(別窓・保存・フォルダの選択・立て直し)を外枠(Rust)へ
    取り次ぐ(`postMessage` → `__TAURI_INTERNALS__.invoke`)。**送り元の枠と宛先を確かめる**
  ・各ツールの Python の状態(起動中・停止)をタブの印に出す
  ・「終了」は外枠に頼む(全ツールに訊いてから、まとめて1つの確認)

  ブラウザ版(予備)では、各ツールのブラウザ版を入口の Python が起こし、その宛先を枠に出す。
*/
import { api } from "./api.js";
import { toast, toastError } from "./toast.js";
import * as settingsView from "./settings.js";
import * as remoteStop from "./remote_stop.js";
import { check as guideCheck } from "./guide_notice.js";

const S = window.SHELL || {};
const desktop = S.edition === "desktop";
const internals = window.__TAURI_INTERNALS__;
const TOOLS = new Map((S.tools || []).map((t) => [t.id, t]));
const SETTINGS = "settings";
const MARK = { nippou: "日", kanban: "看", calendar: "暦", inspection: "点", [SETTINGS]: "設" };
const LAST_KEY = "alltools.lastTab";
const PRELOAD_GAP_MS = 1500;

// ------------------------------------------------------------------
// 記録(画面の中で起きたことは、入口の Python のログへ送らないと後から追えない)
// ------------------------------------------------------------------
function report(level, message, where = "") {
  api.post("/api/log/client", { level, message: String(message || "").slice(0, 2000), where }).catch(() => {});
}
window.addEventListener("error", (event) => {
  report("error", event.message, `${event.filename || ""}:${event.lineno || 0}`);
});
// 確認ダイアログ(alert / confirm / prompt)がブラウザのもの(答えを待つ)か。置き換えられて
// いると `if (!confirm(..))` が訊かずに進む(外枠の native_dialogs.js が固定する。起動確認が見る)
function dialogsKind() {
  try {
    const native = (f) => typeof f === "function" && /\[native code\]/.test(Function.prototype.toString.call(f));
    return [window.alert, window.confirm, window.prompt].every(native) ? "native" : "replaced";
  } catch (err) {
    return "unknown";
  }
}
window.addEventListener("unhandledrejection", (event) => {
  const reason = event.reason;
  report("error", (reason && reason.message) || String(reason), "promise");
});

const tabsBar = document.getElementById("bigtabs");
const stage = document.getElementById("stage");

/** id → { panel, iframe, button, url, origin, loaded, lost, ended } */
const frames = new Map();
let order = [];           // いま出しているタブの並び(大設定を含む)
let current = "";
let decision = null;

// ------------------------------------------------------------------
// 外枠(Rust)への口
// ------------------------------------------------------------------
function invoke(cmd, args, options) {
  if (!internals) return Promise.reject(new Error("外枠がありません"));
  return internals.invoke(cmd, args, options);
}

/**
 * その枠のツールの宛先(送り元・宛先を確かめるのに使う)。
 *
 * ブラウザ版は、入口の Python がツールに宛先を渡さない(`origin: ""`。番号はツールを
 * 起こすまで分からない)。以前はここが空を返し、「終了」で各ツールに打ちかけを置く頼み
 * (`alltools:before-close`)を**1つも送っていなかった**(返事も捨てていた)。枠を作るときに
 * 枠の宛先(`http://127.0.0.1:<番号>`)を覚えておき、どこでもそれを使う。
 */
function originOf(id) {
  const entry = frames.get(id);
  if (entry && entry.origin) return entry.origin;
  const tool = TOOLS.get(id);
  return tool ? tool.origin : "";
}

/** 枠の宛先を覚える。デスクトップ版は独自の宛先(`kanban://localhost` は URL では "null" になる)のまま */
function frameOrigin(id, url) {
  if (desktop) return TOOLS.get(id)?.origin || "";
  try { return new URL(url, location.href).origin; } catch (err) { return ""; }
}

// ------------------------------------------------------------------
// タブ
// ------------------------------------------------------------------
function tabButton(id, title, sub, version = "") {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "bigtab" + (id === SETTINGS ? " bigtab--settings" : "");
  button.setAttribute("role", "tab");
  button.dataset.tab = id;
  button.id = `tab-${id}`;
  button.setAttribute("aria-controls", `panel-${id}`);
  button.setAttribute("aria-selected", "false");
  button.tabIndex = -1;
  button.style.setProperty("--c", `var(--tool-${id})`);
  const mark = document.createElement("span");
  mark.className = "bigtab__mark";
  mark.textContent = MARK[id] || title.slice(0, 1);
  mark.setAttribute("aria-hidden", "true");
  // 1段目: 短い名前と版。2段目: 正式名
  const head = document.createElement("span");
  head.className = "bigtab__head";
  const name = document.createElement("span");
  name.className = "bigtab__title";
  name.textContent = title;
  head.append(name);
  if (version) {
    const ver = document.createElement("span");
    ver.className = "bigtab__ver";
    ver.textContent = `VER${version}`;
    head.append(ver);
    button.title = `${sub} VER${version}`;
  }
  button.dataset.title = button.title;     // 権限から外れた印を外すときに戻す
  const small = document.createElement("span");
  small.className = "bigtab__sub";
  small.textContent = sub;
  const dot = document.createElement("span");
  dot.className = "bigtab__dot";
  dot.setAttribute("aria-hidden", "true");
  button.append(mark, head, small, dot);
  button.addEventListener("click", () => select(id));
  return button;
}

function renderTabs(ids) {
  tabsBar.replaceChildren();
  order = [...ids, SETTINGS];
  for (const id of ids) {
    const tool = TOOLS.get(id);
    tabsBar.append(tabButton(id, tool.title, tool.name, tool.version));
  }
  tabsBar.append(tabButton(SETTINGS, "大設定", "タブ表示権限"));
}

// 矢印キーで隣のタブへ(タブの帯にいるとき)
tabsBar.addEventListener("keydown", (event) => {
  const i = order.indexOf(current);
  let next = "";
  if (event.key === "ArrowRight") next = order[(i + 1) % order.length];
  else if (event.key === "ArrowLeft") next = order[(i - 1 + order.length) % order.length];
  else if (event.key === "Home") next = order[0];
  else if (event.key === "End") next = order[order.length - 1];
  if (!next) return;
  event.preventDefault();
  // 帯に置いたまま(以前はツールの画面へ入ってしまい、2回目の矢印キーがツールへ行っていた)
  select(next, { stay: true });
  document.getElementById(`tab-${next}`)?.focus();
});

// ------------------------------------------------------------------
// 画面(iframe)
// ------------------------------------------------------------------
async function toolUrl(id) {
  if (desktop) return `${originOf(id)}/`;
  // ブラウザ版: 入口の Python がそのツールのブラウザ版を起こし、宛先を返す
  const body = await api.post(`/api/tools/${encodeURIComponent(id)}/open`, {});
  return body.url;
}

function panelFor(id) {
  let entry = frames.get(id);
  if (entry) return entry;
  const panel = document.createElement("section");
  panel.className = "panel";
  panel.id = `panel-${id}`;
  panel.dataset.panel = id;
  panel.setAttribute("role", "tabpanel");
  panel.setAttribute("aria-labelledby", `tab-${id}`);
  panel.inert = true;
  stage.append(panel);
  entry = { panel, iframe: null, url: "", origin: "", loaded: false, starting: null, lost: false, ended: false };
  frames.set(id, entry);
  return entry;
}

/** そのツールの画面を用意する(まだなら)。起こすのはここ。 */
function ensureFrame(id) {
  const entry = panelFor(id);
  if (entry.iframe || entry.starting) return entry.starting || Promise.resolve(entry);
  entry.starting = (async () => {
    try {
      entry.url = await toolUrl(id);
      entry.origin = frameOrigin(id, entry.url);
    } catch (err) {
      showProblem(entry, TOOLS.get(id), err);
      return entry;
    } finally {
      entry.starting = null;
    }
    const iframe = document.createElement("iframe");
    iframe.title = TOOLS.get(id).name;
    // クリップボード(なぜなぜの写し・GW の写し)・音・全画面を、ツールの画面に許す
    iframe.allow = "clipboard-read; clipboard-write; autoplay; fullscreen";
    iframe.src = entry.url;
    iframe.addEventListener("load", () => {
      entry.loaded = true;
      sendTheme(id);
      // ブラウザ版は台本が入らないので、ここで残す(デスクトップ版はツールの画面が知らせてくる)
      if (!desktop && !entry.reported) {
        entry.reported = true;
        // 宛先は合言葉(t=)を落として残す
        report("info", `${TOOLS.get(id).title} の画面が出ました`, String(entry.url).split("?")[0]);
      }
    });
    entry.iframe = iframe;
    entry.lost = false;
    entry.ended = false;
    entry.panel.replaceChildren(iframe);
    return entry;
  })();
  return entry.starting;
}

/** 枠の代わりに知らせを出す(開けなかった・終了した)。「もう一度開く」で起こし直す */
function showNote(entry, title, text) {
  const id = entry.panel.dataset.panel;
  entry.iframe = null;
  entry.loaded = false;
  entry.reported = false;
  entry.reports = 0;
  entry.lastTitle = "";
  entry.missing = 0;
  entry.lost = false;
  entry.ended = false;
  const box = document.createElement("div");
  box.className = "panel--note";
  box.style.cssText = "position:absolute;inset:0";
  const card = document.createElement("div");
  card.className = "card note-card";
  const h = document.createElement("h1");
  h.textContent = title;
  const p = document.createElement("p");
  p.textContent = text;
  const retry = document.createElement("button");
  retry.type = "button";
  retry.className = "btn btn--primary";
  retry.textContent = "もう一度開く";
  retry.addEventListener("click", () => {
    entry.panel.replaceChildren();
    ensureFrame(id).then(() => { if (current === id) showPanel(id); });
  });
  card.append(h, p, retry);
  box.append(card);
  entry.panel.replaceChildren(box);
}

function showProblem(entry, tool, err) {
  tellOpened(entry.panel.dataset.panel, true);      // 理由の画面が出た
  showNote(entry, `${tool ? tool.name : ""}を開けませんでした`, (err && err.message) || String(err));
}

/**
 * ツールの処理が止まった・終わった知らせを、**枠の上に重ねて**出す(枠は消さない・読み直さない)。
 *
 *     打った行が消えることがありました
 *
 * 以前は、ツールの Python が落ちるとそのタブを黙って読み直し(デスクトップ版)、ブラウザ版は
 * 見張りが2回答えを得られないだけで枠を消していた ── 画面にしか無い打ちかけが、
 * 本人の知らないうちに消えていた。とんでもない話である。枠は残して写し取れるようにし、
 * 読み直すのは本人が「もう一度開く」を押したときだけにする。
 */
function showLost(entry, id, title, text, retry) {
  entry.panel.querySelector(".lostbar")?.remove();
  const bar = document.createElement("div");
  bar.className = "lostbar";
  bar.setAttribute("role", "alert");
  const b = document.createElement("b");
  b.textContent = title;
  const p = document.createElement("p");
  p.textContent = text;
  const again = document.createElement("button");
  again.type = "button";
  again.className = "btn btn--primary btn--small";
  again.textContent = "もう一度開く";
  again.addEventListener("click", retry);
  const small = document.createElement("button");
  small.type = "button";
  small.className = "btn btn--small";
  small.textContent = "小さくする";
  small.addEventListener("click", () => {
    bar.classList.toggle("is-small");
    small.textContent = bar.classList.contains("is-small") ? "説明を出す" : "小さくする";
  });
  bar.append(b, p, again, small);
  entry.panel.append(bar);
}

function clearLost(entry) {
  entry.lost = false;
  entry.ended = false;
  entry.panel.querySelector(".lostbar")?.remove();
}

/** 読み直すと画面の打ちかけが消える。本人に確かめてから */
function confirmDiscard(id) {
  const title = TOOLS.get(id)?.title || id;
  return confirm(`${title}の画面を読み直します。\n\nこの画面でまだ保存していない入力は消えます`
    + "(必要なら、先に写し取ってください)。読み直しますか?");
}

function showPanel(id) {
  for (const node of stage.querySelectorAll(".panel")) {
    const on = node.dataset.panel === id;
    node.classList.toggle("is-shown", on);
    node.inert = !on;
    if (node.dataset.panel === "starting" || node.dataset.panel === "none") node.hidden = !on;
  }
}

function select(id, { stay = false } = {}) {
  if (!order.includes(id)) return;
  current = id;
  if (manualBox && !manualBox.hidden) openManual(id);
  for (const button of tabsBar.querySelectorAll(".bigtab")) {
    const on = button.dataset.tab === id;
    button.setAttribute("aria-selected", on ? "true" : "false");
    button.tabIndex = on ? 0 : -1;
  }
  if (id === SETTINGS) {
    document.getElementById("panel-settings").hidden = false;
    showPanel(SETTINGS);
    settingsView.opened();
    remoteStop.cardOpened();
  } else {
    ensureFrame(id).then(() => {
      if (current !== id) return;
      showPanel(id);
      // 打てるように、選んだツールの画面へ入る。説明書を開いているあいだは説明書に
      // 置いたまま(ツールの画面へ入ると Esc・F1 が外枠に届かず、説明書を閉じられない)
      if (!manualBox.hidden || stay) return;
      try { frames.get(id)?.iframe?.contentWindow?.focus(); } catch (err) { /* 別の宛先 */ }
    });
    showPanel(id);
  }
  const title = id === SETTINGS ? "大設定" : TOOLS.get(id)?.title;
  document.title = `${S.name || "日報複合ツール"} — ${title}`;
  try { uiMemory.setItem(LAST_KEY, id); } catch (err) { /* 残せなくても困らない */ }
}

/*
  **終わろうとしているか**(入口 VER1.5.42)。終了を押してから終わるまでと、終わったあと。
  裏でツールを起こす順番待ち(`preloadOthers`)は定期の問い合わせと別のタイマーなので、前は終了しても
  止まらず、**終了したあとに**ツールを起こす要求を送っていました(入口が止めるのと競り合い、起こした
  ツールが残り得る)。
*/
let quitting = false;

/** 最初のタブが開いたら、ほかのツールも順に裏で起こしておく(終わろうとしていれば起こさない) */
async function preloadOthers(first) {
  const entry = frames.get(first);
  const started = Date.now();
  while (entry && !entry.loaded && Date.now() - started < 60000) {
    await new Promise((r) => setTimeout(r, 300));
  }
  for (const id of order) {
    if (id === SETTINGS || frames.get(id)?.iframe) continue;
    await new Promise((r) => setTimeout(r, PRELOAD_GAP_MS));
    if (quitting) return;
    ensureFrame(id);
  }
}

function firstTab(body) {
  const ids = body.tabs.map((t) => t.id);
  let last = "";
  try { last = uiMemory.getItem(LAST_KEY) || ""; } catch (err) { /* 無ければ無いで */ }
  if (body.default_tab && ids.includes(body.default_tab)) return body.default_tab;
  if (last && (ids.includes(last) || last === SETTINGS)) return last;
  return ids[0] || SETTINGS;
}

/** 外枠へ: 大きなタブの画面が出た(`shown` = そのタブの中身も出た)。外枠はこれを待って「使えます」と知らせる */
function tellOpened(tool, shown) {
  if (desktop) invoke("shell_opened", { tool, shown }).catch(() => {});
}

async function start() {
  let body;
  try {
    body = await api.get("/api/tabs");
  } catch (err) {
    toastError(err);
    body = { tabs: [], decision: { reason: (err && err.message) || "" } };
  }
  decision = body.decision;
  const ids = body.tabs.map((t) => t.id).filter((id) => TOOLS.has(id));
  renderTabs(ids);
  document.getElementById("panel-starting").hidden = true;
  // ツールのタブが1つも無い端末は、大設定を開く(登録のしかたと、この端末の ID・PC名が出る)
  const first = ids.length ? firstTab(body) : SETTINGS;
  if (S.lostValues) {                  // 1回だけ(このあとタブを開くと、覚えのファイルができる)
    toast("新しい版になりました。画面の色などの選びと、送っていない書きかけは、"
      + "今回だけ引き継げていないことがあります(押すと閉じます)", "ok", 0);
    report("info", "前の版の画面の値を引き取れない端末です(1回だけ知らせました)");
  }
  report("info", `大きなタブの画面がつながりました(${desktop ? "デスクトップ版" : "ブラウザ版"}): `
    + `${ids.join(",") || "ツールのタブなし"} / ${(decision && decision.source) || ""}`
    + ` [確認ダイアログ: ${dialogsKind()}]`);
  select(first);
  tellOpened(first, first === SETTINGS);
  if (ids.length) preloadOthers(first === SETTINGS ? ids[0] : first);
  every(followTabs, 60000);
}

/** 外れたと知らせたタブ(知らせるのは1度だけ) */
const noticed = new Set();

/** タブ表示権限が変わったか(1分ごと)。**増えたタブはその場で足す。** 減ったタブは次の起動で消す */
async function followTabs() {
  let body;
  try { body = await api.get("/api/tabs"); } catch (err) { return; }
  const ids = body.tabs.map((t) => t.id).filter((id) => TOOLS.has(id));
  const shown = order.filter((id) => id !== SETTINGS);
  const added = ids.filter((id) => !shown.includes(id));
  const removed = shown.filter((id) => !ids.includes(id));
  if (added.length) {
    renderTabs([...shown, ...added].sort((a, b) => [...TOOLS.keys()].indexOf(a) - [...TOOLS.keys()].indexOf(b)));
    select(current);
    toast(`タブが増えました: ${added.map((id) => TOOLS.get(id).title).join("、")}`);
  }
  // 減ったタブは、打ちかけ・途中の処理があるかもしれないので、その場では消さない。
  // **権限に戻ったタブは印を外す**(以前は戻しても「次に開いたときに消えます」のままで、
  // もう一度外れても知らせなかった)。印はタブを描き直すたびに付け直す
  const fresh = removed.filter((id) => !noticed.has(id));
  const back = shown.filter((id) => noticed.has(id) && ids.includes(id));
  for (const id of shown) {
    const button = document.getElementById(`tab-${id}`);
    const out = removed.includes(id);
    if (out) noticed.add(id); else noticed.delete(id);
    if (!button) continue;
    button.classList.toggle("is-removed", out);
    button.title = out ? "タブ表示権限から外れました。次に日報複合ツールを開いたときに消えます"
      : (button.dataset.title || "");
  }
  if (fresh.length) {
    toast(`${fresh.map((id) => TOOLS.get(id).title).join("、")} のタブは、この端末では出さない設定になりました。`
      + "次に日報複合ツールを開いたときに消えます。", "ok", 9000);
  }
  if (back.length) {
    toast(`${back.map((id) => TOOLS.get(id).title).join("、")} のタブは、また出す設定になりました(消えません)。`);
  }
  settingsView.decisionChanged(body.decision);
}

// ------------------------------------------------------------------
// ツールの画面からの頼みごと(デスクトップ版)
// ------------------------------------------------------------------
function frameOf(source) {
  for (const [id, entry] of frames) {
    if (entry.iframe && entry.iframe.contentWindow === source) return id;
  }
  return "";
}

window.addEventListener("message", async (event) => {
  const data = event.data;
  if (!data || typeof data !== "object" || typeof data.type !== "string") return;
  if (!data.type.startsWith("alltools:")) return;
  const id = frameOf(event.source);
  // **送り元を確かめる**: 自分が出した枠からで、その枠のツールの宛先であること
  if (!id || event.origin !== originOf(id)) return;
  if (data.type === "alltools:key") {
    keyFromTool(id, data);
    return;
  }
  if (data.type === "alltools:before-close-ack" || data.type === "alltools:before-close-done") {
    const wait = closeWaits.get(`${id}:${data.seq}`);
    if (wait) wait(data.type, data.ok !== false, Array.isArray(data.left) ? data.left.map(String) : []);
    return;
  }
  if (data.type === "alltools:ready") {
    // ツールの画面そのものが出た(外枠の「起動しています」・理由の画面ではない)。
    // ツールの待機画面 → 本体の画面と移るので、題名が変わったときに残す(1つの枠で5回まで)
    tellOpened(id, true);
    const entry = frames.get(id);
    const title = String(data.title || "").slice(0, 80);
    if (entry && title !== entry.lastTitle && (entry.reports || 0) < 5) {
      entry.lastTitle = title;
      entry.reports = (entry.reports || 0) + 1;
      entry.reported = true;
      report("info", `${TOOLS.get(id).title} の画面が出ました: ${title} [確認ダイアログ: ${data.dialogs || "?"}]`,
             String(data.path || ""));
    }
    return;
  }
  if (data.type === "alltools:drop-refused") {
    refuseDrop(data);
    return;
  }
  if (data.type === "alltools:dropped-file") {
    sendDropped(event, id, data);
    return;
  }
  if (data.type !== "alltools:invoke" || !desktop) return;
  const reply = (ok, value) => {
    try { event.source.postMessage({ type: "alltools:result", id: data.id, ok, value }, event.origin); }
    catch (err) { /* 枠が先に消えた */ }
  };
  try {
    let value;
    if (data.raw) {
      value = await invoke("tool_invoke_raw", data.raw, {
        headers: { ...(data.headers || {}), "x-alltools-tool": id, "x-alltools-cmd": String(data.cmd) },
      });
    } else {
      value = await invoke("tool_invoke", { tool: id, cmd: String(data.cmd), args: data.args || {} });
    }
    reply(true, value === undefined ? null : value);
  } catch (err) {
    reply(false, (err && err.message) || String(err));
  }
});

// ------------------------------------------------------------------
// ファイルのドラッグ&ドロップ(デスクトップ版)
// ------------------------------------------------------------------
// WebView2 に任せると、ツールの枠(iframe)の中の画面へ落としても届かなかった(現場の Windows)。
// 窓への落下は外枠(Rust)が OS の仕組みで受け、**位置と名前・大きさだけ**をここへ渡す
// (src-tauri/src/drops.rs)。その位置にあるツールの枠へ渡し、枠の中の台本(embed.js)が
// 落とす枠の要素に drop を起こす。中身は、**落とされた枠からの頼みにだけ**取り寄せて渡す
const drag = { over: "", files: [], folders: 0, drop: null, seq: 0 };

function frameAt(x, y) {
  const el = document.elementFromPoint(x, y);
  if (!el || el.tagName !== "IFRAME") return null;
  for (const [id, entry] of frames) {
    if (entry.iframe === el) return { id, el };
  }
  return null;
}

function postToFrame(id, message) {
  const entry = frames.get(id);
  try { entry.iframe.contentWindow.postMessage(message, originOf(id)); } catch (err) { /* 枠が先に消えた */ }
}

/*
  画面の色の既定(大設定)。大きなタブの画面に当て、4ツールの枠へ渡す。ツールは**自分で
  選んでいなければ**それで塗る(選んでいればそちらのまま)。枠の画面が移るたびに渡し直す
  (枠の `load`)── ツールは受けた既定を覚え、次に開くときは描く前に当てる。
*/
let themeDefault = S.themeDefault === "dark" ? "dark" : "light";

function sendTheme(id) {
  if (originOf(id)) postToFrame(id, { type: "alltools:theme", theme: themeDefault });
}

window.addEventListener("alltools:theme-default", (event) => {
  themeDefault = event.detail === "dark" ? "dark" : "light";
  document.documentElement.dataset.theme = themeDefault;
  for (const [id, entry] of frames) if (entry.iframe && entry.loaded) sendTheme(id);
});

function fileDrag(info) {
  if (!info || typeof info.kind !== "string") return;
  if (Array.isArray(info.files)) {
    drag.files = info.files;
    drag.folders = Number(info.folders) || 0;
  }
  // Windows の位置は物理の画素。CSS の大きさへ割り戻す(表示倍率・拡大縮小)
  const scale = info.physical ? (window.devicePixelRatio || 1) : 1;
  const x = Number(info.x) / scale;
  const y = Number(info.y) / scale;
  const hit = info.kind === "leave" ? null : frameAt(x, y);
  if (drag.over && (!hit || hit.id !== drag.over)) postToFrame(drag.over, { type: "alltools:drag", kind: "leave" });
  if (!hit) {
    drag.over = "";
    if (info.kind === "drop") refuseDrop({ reason: drag.files.length ? "target" : "folder" });
    return;
  }
  const rect = hit.el.getBoundingClientRect();
  const message = {
    type: "alltools:drag",
    kind: info.kind === "drop" ? "drop" : (hit.id === drag.over ? "over" : "enter"),
    x: x - rect.left - hit.el.clientLeft,
    y: y - rect.top - hit.el.clientTop,
    files: drag.files,
    folders: drag.folders,
  };
  if (info.kind === "drop") {
    drag.seq += 1;
    drag.drop = { id: hit.id, seq: drag.seq };
    message.seq = drag.seq;
    drag.over = "";
    report("info", `ファイルが落とされました: ${TOOLS.get(hit.id)?.title || hit.id} ← `
      + `${drag.files.map((f) => `${f.name}(${f.size} バイト)`).join("、") || "(ファイル無し)"}`
      + (drag.folders ? ` フォルダ ${drag.folders} 個` : ""));
  } else {
    drag.over = hit.id;
  }
  postToFrame(hit.id, message);
}

function refuseDrop(data) {
  const reason = data && data.reason;
  if (reason === "read") {
    toast(`落としたファイルを読めませんでした: ${String(data.message || "").slice(0, 300)}`, "ng", 9000);
  } else if (reason === "folder") {
    toast("フォルダは落とせません。ファイルを落としてください。", "ng", 6000);
  } else {
    toast("ここには落とせません。ツールの画面の点線の枠(「ここへ落とす」)の上で離してください。", "ng", 6000);
  }
}

/** 落とされた枠(ツールの画面)の頼みで、そのファイルの中身を外枠から取り寄せて渡す */
async function sendDropped(event, id, data) {
  const answer = (ok, value, transfer = []) => {
    try {
      event.source.postMessage({ type: "alltools:dropped-file", id: data.id, ok, value }, event.origin, transfer);
    } catch (err) { /* 枠が先に消えた */ }
  };
  // **いま落とされた枠からだけ**(ほかのタブの画面からは渡さない)
  if (!desktop || !drag.drop || drag.drop.id !== id || drag.drop.seq !== data.seq) {
    answer(false, "落としたファイルが見当たりません。もう一度落としてください");
    return;
  }
  const index = Number(data.index) || 0;
  const file = drag.files[index];
  if (file && file.size > 5 * 1024 * 1024) toast(`受け取っています… ${file.name}`);
  try {
    const value = await invoke("shell_dropped_file", { index });
    answer(true, value, value instanceof ArrayBuffer ? [value] : []);
  } catch (err) {
    answer(false, (err && err.message) || String(err));
  }
}

/** ツールの画面の中で押されたキー(タブの切り替え・読み直し) */
function keyFromTool(id, data) {
  if (data.action === "tab" && Number.isInteger(data.index)) {
    const next = order[data.index];
    if (next) select(next);
  } else if (data.action === "next") {
    select(order[(order.indexOf(current) + 1) % order.length]);
  } else if (data.action === "prev") {
    select(order[(order.indexOf(current) - 1 + order.length) % order.length]);
  } else if (data.action === "help") {
    openManual(id);
  } else if (data.action === "reload") {
    // ツールの画面の中の F5 / Ctrl+R(embed.js)。打ちかけを置いてから読み直す
    userReload(id);
  }
}

// この画面(タブの帯)で押されたキー
document.addEventListener("keydown", (event) => {
  if (event.key === "F1") {
    event.preventDefault();
    if (manualBox.hidden) openManual(); else closeManual();
    return;
  }
  if (event.key === "Escape" && !manualBox.hidden) {
    event.preventDefault();
    closeManual();
    return;
  }
  // F5 / Ctrl+R は**いま出しているツールの画面だけ**を読み直す(全タブを読み直さない)。
  // 読み直す前に、その画面へ打ちかけを置いてもらう(`userReload`)
  if (event.key === "F5" || ((event.ctrlKey || event.metaKey) && (event.key === "r" || event.key === "R"))) {
    event.preventDefault();
    userReload(current);
    return;
  }
  if (event.altKey && /^[1-9]$/.test(event.key)) {
    const next = order[Number(event.key) - 1];
    if (next) { event.preventDefault(); select(next); }
  }
});

/** そのツールの画面を読み直す(外枠が Python を立て直したあと・本人が確かめたあと)。 */
function reloadTool(id) {
  const entry = frames.get(id);
  if (!entry || !entry.iframe) return;
  clearLost(entry);
  entry.loaded = false;
  entry.iframe.src = entry.url;
}

/**
 * 本人の F5 / Ctrl+R(大きなタブの帯でも、ツールの画面の中でも)。
 *
 * 以前は打ちかけを置かずに、そのまま読み直していた(日報の入力中の行は画面の中にしか無い)。
 * 「終了」と同じ頼み(`alltools:before-close`)で打ちかけを置いてもらい、置けたとき・
 * 本人が「それでも」を選んだときだけ読み直す。
 */
const reloading = new Set();
async function userReload(id) {
  const entry = frames.get(id);
  if (!entry || !entry.iframe || reloading.has(id)) return;
  if (entry.lost || entry.ended) {
    // 処理が止まっている(打ちかけを置けない)。知らせの「もう一度開く」と同じ
    entry.panel.querySelector(".lostbar button")?.click();
    return;
  }
  reloading.add(id);
  try {
    const win = entry.iframe.contentWindow;
    const ok = win ? await askFrameToSave(id, win) : true;
    if (ok && frames.get(id) === entry && entry.iframe) reloadTool(id);
  } finally {
    reloading.delete(id);
  }
}

// ------------------------------------------------------------------
// 終える前に、各ツールの画面へ「打ちかけを置いて」と頼む
//
//     デスクトップ版の窓の×・終了では、日報の打ちかけはまだ保存されません:
//     保存するようにしてください
//
// 日報の入力中の行は**画面の中にしか無い**(自動保存は1分に1回)。窓の × ・
// 大きなタブの「終了」で、Python に「終わってよいか」を訊く前に、各ツールの
// 画面へ頼んで置いてもらう。受ける画面(日報・看板・カレンダー、それ以外は
// embed.js の受け皿)はすぐ「受けた」と返し、置き終えたら「済んだ」を返す。
// 受けない画面は返事をしないので、少し待ってから次へ進む。置けずに「閉じない」を
// 選ばれたら false。
//
// **「受けた」が来たら、「済んだ」を短い上限では見切らない。** 日報は置けなかったとき
// 「続けますか?」と訊く ── 本人が読んでいるあいだに 12 秒で見切って閉じていた
// (外枠も 15 秒で見切って閉じていた)。打った行が消えることがありました。
// 受けたあとに上限が来たら(画面が固まった)、**閉じない**ほうに倒す。
// ------------------------------------------------------------------
const closeWaits = new Map();
let closeSeq = 0;
const ACK_MS = 1200;            // 「受けた」を待つ(受けない画面はここで見切る)
const ACKED_MS = 10 * 60000;    // 受けたあと「済んだ」を待つ上限。来なければ閉じない
const ASKING_MS = 700;          // 受けたあとこれだけ済まなければ、その画面が本人に訊いているとみなす

/*
  **訊いている画面のタブを前に出す**。

      日報複合ツール VER1.5.81: .exe 起動にて上にある「終了」効かない。×も効かない

  ツールの画面は、閉じる前の確かめ(看板の「まだ送っていないコメントがあります」など)を
  **画面の中に**出す。ところが出していないタブの枠は見えず押せない(`.panel` は
  visibility:hidden・inert)。日報のタブで × を押すと、看板が裏のタブで訊いたまま
  答えを待ち、何も出ないまま 10 分止まっていた(そのあいだは × も「終了」も受けない)。
  受けたのに少し待っても済まない画面は、本人に訊いている。そのタブを出す(2つ以上なら1つずつ)。
  訊いているあいだにもう一度 × ・「終了」を押されたら、答えずに終えるかを訊く(`closeAgain`)。
*/
const askingFrames = new Map();     // key → { id, finish }(訊いている画面。古い順)

function showAsking() {
  const first = askingFrames.values().next().value;
  if (first && current !== first.id) select(first.id);
}

function askFrameToSave(id, win) {
  const seq = ++closeSeq;
  const key = `${id}:${seq}`;
  return new Promise((resolve) => {
    let acked = false;
    let asking = null;
    const finish = (ok) => {
      closeWaits.delete(key);
      clearTimeout(timer);
      clearTimeout(asking);
      if (askingFrames.delete(key)) showAsking();
      resolve(ok);
    };
    let timer = setTimeout(() => finish(true), ACK_MS);
    closeWaits.set(key, (type, ok) => {
      if (type === "alltools:before-close-ack" && !acked) {
        acked = true;
        clearTimeout(timer);
        asking = setTimeout(() => {
          askingFrames.set(key, { id, finish });
          showAsking();
        }, ASKING_MS);
        timer = setTimeout(() => {
          report("error", `${TOOLS.get(id)?.title || id} が「受けた」のあと「済んだ」を返しません。閉じずに残します`);
          toast(`${TOOLS.get(id)?.title || id} の返事が無いので、閉じるのをやめました`, "ng", 9000);
          finish(false);
        }, ACKED_MS);
      } else if (type === "alltools:before-close-done") {
        finish(ok);
      }
    });
    try { win.postMessage({ type: "alltools:before-close", seq }, originOf(id)); } catch (err) { finish(true); }
  });
}

/**
 * 外からの停止(ランチャー・`stop.bat`): **だれにも訊かずに**打ちかけを置いてもらい、
 * 置けなかったものの呼び名を返す(空なら全部置けた・無かった)。
 */
const QUIET_MS = 8000;          // 「受けた」のあと置き終わるのを待つ上限(外枠は10秒で見切る)
function keepFrame(id, win) {
  const seq = ++closeSeq;
  const key = `${id}:${seq}`;
  const title = TOOLS.get(id)?.title || id;
  return new Promise((resolve) => {
    const finish = (left) => { closeWaits.delete(key); clearTimeout(timer); resolve(left.map((t) => `${title}: ${t}`)); };
    let timer = setTimeout(() => finish([]), ACK_MS);      // 受けない画面(起動の途中など)には置くものが無い
    closeWaits.set(key, (type, ok, left) => {
      if (type === "alltools:before-close-ack") {
        clearTimeout(timer);
        timer = setTimeout(() => finish(["画面が答えません"]), QUIET_MS);
      } else {
        finish(left.length || ok ? left : ["保存していない入力"]);
      }
    });
    try { win.postMessage({ type: "alltools:before-close", seq, silent: true }, originOf(id)); }
    catch (err) { finish([]); }
  });
}

async function keepAllDrafts() {
  const asks = [];
  for (const [id, entry] of frames) {
    const win = entry.iframe && entry.iframe.contentWindow;
    if (win && originOf(id)) asks.push(keepFrame(id, win));
  }
  const left = (await Promise.all(asks)).flat();
  return left.concat(settingsView.unsaved().map((text) => `大設定: ${text}`));
}

/**
 * 閉じる前に、打ちかけを置いてもらう(大設定と、各ツールの画面)。
 *
 * 大設定(この画面そのもの)の打ちかけ ── 反映していない共有の DB の置き場所・保存して
 * いない行 ── も見る。以前は誰にも訊かれずに窓ごと消えていた。
 */
let discarded = null;     // 大設定の打ちかけを「閉じてよい」と答えた中身と時刻(続けて2度訊かない)
async function prepareFrames() {
  const dirty = settingsView.unsaved();
  const stamp = settingsView.unsavedStamp();
  const answered = discarded && discarded.stamp === stamp && Date.now() - discarded.at < 120000;
  if (dirty.length && !answered) {
    if (!confirm(`大設定に、まだ反映していない入力があります:\n\n${dirty.map((d) => `・${d}`).join("\n")}`
        + "\n\n閉じると、この入力は消えます。閉じますか?")) {
      select(SETTINGS);
      return false;
    }
    // 外枠は途中の処理の確認のあとにもう一度頼んでくる。同じ中身なら2度は訊かない
    discarded = { stamp, at: Date.now() };
  }
  const asks = [];
  for (const [id, entry] of frames) {
    const win = entry.iframe && entry.iframe.contentWindow;
    if (win && originOf(id)) asks.push(askFrameToSave(id, win));
  }
  const answers = await Promise.all(asks);
  return answers.every(Boolean);
}

// 外枠(Rust)から呼ばれる口
window.__shell = {
  /**
   * 終える前(窓の × ・「終了」)。各ツールの画面に打ちかけを置いてもらい、外枠へ返事。
   *
   * まず「待っています」(`waiting`)を外枠へ返す。外枠はこれを受けたら短い上限で
   * 見切らない ── この先、大設定の確認や、ツールの画面の「続けますか?」を本人が
   * 読んでいるあいだ(確認の窓はこの画面の動きを止めるので、途中で知らせられない)に、
   * 外枠が 15 秒で「閉じてよい」とみなして閉じていた。
   */
  async prepareClose() {
    await Promise.race([invoke("shell_prepared", { ok: true, waiting: true }).catch(() => {}),
                        new Promise((r) => setTimeout(r, 500))]);
    let ok = true;
    try { ok = await prepareFrames(); } catch (err) { ok = true; }
    invoke("shell_prepared", { ok }).catch(() => {});
  },
  /** 外からの停止(`--stop`)の前。訊かずに打ちかけを置き、置けなかったものを外枠へ答える */
  async keepDrafts(seq) {
    let left;
    try { left = await keepAllDrafts(); } catch (err) { left = ["書きかけを残せたか確かめられません"]; }
    invoke("shell_kept", { seq, left }).catch(() => {});
  },
  /**
   * 終わり方の途中で、もう一度 × ・「終了」が押された(外枠が呼ぶ)。
   *
   * 閉じる前の確認を出している画面があれば、そのタブを出して、**答えずに終えるか**を訊く。
   * 画面が固まって答えないときも、本人が窓を閉じられるように(待つ上限は 10 分ある)。
   */
  closeAgain() {
    const waiting = [...askingFrames.values()];
    if (!waiting.length) return;
    select(waiting[0].id);
    const names = [...new Set(waiting.map((w) => TOOLS.get(w.id)?.title || w.id))].join("・");
    if (!confirm(`${names}の画面に、閉じる前の確認が出ています。\n\n`
        + "その確認に答えずに、日報複合ツールを終了しますか?\n"
        + "(答えずに終えると、その画面でまだ保存していない入力は消えることがあります。"
        + "「キャンセル」で確認に戻ります)")) return;
    report("info", `閉じる前の確認に答えずに終了します: ${names}`);
    for (const w of waiting) w.finish(true);
  },
  /** そのツールの Python を立て直した → そのタブだけ読み直す(外枠が頼む) */
  reloadTool(id) { reloadTool(id); },
  /** そのツールの Python が落ちた。**枠は読み直さない**(打ちかけを残す)。知らせを重ねる */
  toolLost(id) {
    const tool = TOOLS.get(id);
    const title = tool?.title || id;
    const entry = frames.get(id);
    report("error", `${title} の処理(Python)が止まりました。画面は読み直さずに残します`);
    if (entry && entry.iframe) {
      entry.lost = true;
      postToFrame(id, { type: "alltools:python-lost" });
      showLost(entry, id, `${tool?.name || title}の処理が止まりました`,
        "画面はそのまま残しています(打ちかけの値は写し取れます。保存はできません)。"
        + "「もう一度開く」で処理を起こし直し、この画面を読み直します。", () => {
          if (!confirmDiscard(id)) return;
          invoke("shell_restart_tool", { tool: id })
            .then(() => toast(`${title} を起こし直しています`)).catch(toastError);
        });
    }
    if (id !== current) {
      toast(`${title} の処理が止まりました。画面はそのまま残しています(タブを開くと知らせが出ます)。`, "ng", 9000);
    }
  },
  /** 入口の Python が落ちた → **窓ごと読み直さない**(全タブの打ちかけが消える)。入口だけ起こし直す */
  portalLost() {
    report("error", "入口の処理(Python)が止まりました。起こし直します(画面は読み直しません)");
    settingsView.portalState("lost");
    toast("日報複合ツールの入口の処理が止まりました。起こし直しています(各タブの画面はそのままです)。", "ng", 9000);
  },
  portalBack() {
    settingsView.portalState("back");
    report("info", "入口の処理(Python)を起こし直しました");
    toast("日報複合ツールの入口の処理を起こし直しました。");
  },
  portalDown(text) {
    settingsView.portalState("down", String(text || ""));
  },
  select(id) { select(id); },
  /** 窓へのファイルの落下(外枠が OS から受けたもの)。落ちた場所のツールの枠へ渡す */
  fileDrag(info) { if (desktop) fileDrag(info); },
};

// ------------------------------------------------------------------
// 状態の印
// ------------------------------------------------------------------
async function pollStatus() {
  if (!desktop) {
    await watchBrowserTools();
    return;
  }
  try {
    const list = await invoke("shell_status");
    for (const item of list || []) {
      const dot = document.querySelector(`#tab-${item.id} .bigtab__dot`);
      if (dot) dot.dataset.phase = item.phase;
    }
    settingsView.statusChanged(list || []);
  } catch (err) { /* 次で */ }
}

/**
 * ブラウザ版: 開いたツールのブラウザ版が動いているか(数秒ごと)。
 *
 * **終わったとするのは、ツールの印が消えた・印の PID が居ないときだけ**(入口が確かめる。
 * `ended`)。待ち受けが答えないだけ(重い処理の途中)では終わったとしない ── 以前は
 * 2回答えないだけで枠を消し、打ちかけが消えていた。終わっても**枠は消さない**
 * (写し取れるように)。知らせを重ね、「もう一度開く」で開き直す。
 */
async function watchBrowserTools() {
  const ids = [...frames.entries()].filter(([, e]) => e.iframe && e.loaded && !e.ended).map(([id]) => id);
  if (!ids.length) return;
  let body;
  try { body = await api.get(`/api/tools/status?ids=${encodeURIComponent(ids.join(","))}`); }
  catch (err) { return; }
  for (const item of body.tools || []) {
    const entry = frames.get(item.id);
    if (!entry || !entry.iframe || entry.ended) continue;
    const dot = document.querySelector(`#tab-${item.id} .bigtab__dot`);
    if (item.running) {
      entry.missing = 0;
      if (dot) dot.dataset.phase = "started";
      continue;
    }
    if (item.ended === false) {
      // 答えないが、まだ居る(重い処理の途中・一時停止)。終わったとはしない
      entry.missing = 0;
      if (dot) dot.dataset.phase = "starting";
      continue;
    }
    entry.missing = (entry.missing || 0) + 1;
    if (entry.missing < 2) continue;
    if (dot) dot.dataset.phase = "quit";
    const tool = TOOLS.get(item.id);
    report("info", `${tool.title} のブラウザ版が終わりました(枠は残します)`);
    entry.ended = true;
    showLost(entry, item.id, `${tool.name}は終了しました`,
      "このツールのブラウザ版は止まっています。画面はそのまま残しています(打ちかけの値は写し取れます)。"
      + "ほかのタブはそのまま使えます。", () => {
        if (!confirmDiscard(item.id)) return;
        entry.panel.replaceChildren();
        entry.iframe = null;
        entry.ended = false;
        entry.missing = 0;
        ensureFrame(item.id).then(() => { if (current === item.id) showPanel(item.id); });
      });
  }
}

// ------------------------------------------------------------------
// 操作説明書(画面写真入り。portal/static/manual/)。いま出しているタブの説明書を、
// ツールの画面の上に重ねて開く(ツールの画面はそのまま。閉じれば元どおり)
// ------------------------------------------------------------------
const MANUALS = new Set(["portal", "nippou", "kanban", "calendar", "inspection"]);
const manualBox = document.getElementById("manual");
const manualFrame = document.getElementById("manual-frame");

function manualFor(id) {
  if (id === SETTINGS) return "portal";
  return MANUALS.has(id) ? id : "index";
}

function openManual(id = current) {
  const page = manualFor(id);
  const url = `/static/manual/${page}.html?v=${encodeURIComponent(S.version || "")}`;
  if (manualFrame.dataset.page !== page) {
    manualFrame.dataset.page = page;
    manualFrame.src = url;
  }
  manualBox.hidden = false;
  document.getElementById("help").setAttribute("aria-expanded", "true");
  document.getElementById("manual-close").focus();
}

function closeManual() {
  if (manualBox.hidden) return;
  manualBox.hidden = true;
  document.getElementById("help").setAttribute("aria-expanded", "false");
  try { frames.get(current)?.iframe?.contentWindow?.focus(); } catch (err) { /* 別の宛先 */ }
}

// 説明書の中をクリックすると、キーは説明書のページに届く(外枠には来ない)。
// 説明書は同じ宛先(portal/static/manual)なので、読み込むたびにそこでも Esc・F1 を受ける
manualFrame.addEventListener("load", () => {
  let doc;
  try { doc = manualFrame.contentDocument; } catch (err) { return; }
  if (!doc) return;
  doc.addEventListener("keydown", (event) => {
    if (event.key === "Escape" || event.key === "F1") {
      event.preventDefault();
      closeManual();
    }
  });
});

document.getElementById("help").addEventListener("click", () => {
  if (manualBox.hidden) openManual(); else closeManual();
});
document.getElementById("manual-close").addEventListener("click", closeManual);
document.getElementById("manual-index").addEventListener("click", () => {
  manualFrame.dataset.page = "index";
  manualFrame.src = `/static/manual/index.html?v=${encodeURIComponent(S.version || "")}`;
});

// ------------------------------------------------------------------
// 終了
// ------------------------------------------------------------------
document.getElementById("quit").addEventListener("click", async () => {
  if (desktop) {
    // 全ツールに「終わってよいか」を訊いてから、まとめて1つの確認(外枠の仕事)
    invoke("shell_close").catch(toastError);
    return;
  }
  // ブラウザ版: 止める前に各ツールの画面の打ちかけを置く(デスクトップ版は外枠が頼む)。
  // 頼んでいるあいだに新しいツールを起こさない(起こしたツールには頼んでいない)
  quitting = true;
  if (!(await prepareFrames())) { quitting = false; return; }
  try {
    // 打ちかけはいま置いた。入口に「画面へ頼む」をもう一度させない
    await api.post("/api/shutdown", { screens_ready: true });
    ended();
  } catch (err) {
    if (err.status === 409) {
      if (confirm(err.body.message || "実行中の処理があります。中断して終了しますか?")) {
        try { await api.post("/api/shutdown", { force: true }); ended(); } catch (e) { quitting = false; toastError(e); }
      } else {
        quitting = false;                 // 終わらないことにした
      }
      return;
    }
    quitting = false;
    toastError(err);
  }
});

/** 定期の問い合わせ。終了したら止める(止めないと、閉じた入口を叩き続けてエラーが並ぶ) */
const timers = [];
function every(fn, ms) {
  timers.push(setInterval(fn, ms));
}

let isEnded = false;
function ended() {
  if (isEnded) return;
  isEnded = true;
  quitting = true;
  timers.forEach(clearInterval);
  timers.length = 0;
  const dialog = document.getElementById("ended");
  for (const entry of frames.values()) entry.iframe?.remove();
  dialog.showModal();
}

document.getElementById("who").addEventListener("click", async () => {
  const text = document.getElementById("who").textContent;
  try {
    await navigator.clipboard.writeText(text);
    toast(`写しました: ${text}`);
  } catch (err) {
    window.prompt("この文を写してください", text);
  }
});

// ブラウザ版: 心拍(このタブを閉じたら、入口と各ツールのブラウザ版が自分で終わる)。
// 裏に回ったタブはタイマーが間引かれる・スリープ明けは遅れるので、表に戻ったときにもすぐ送る
const PAGE_ID = (crypto.randomUUID && crypto.randomUUID()) || `p${Date.now()}${Math.random().toString(36).slice(2)}`;
function heartbeat() {
  if (desktop) return;
  // 心拍のたびに**いまの見え方**を言い添える。言わないと入口は「表」と受け取る ──
  // 裏のタブでも最初の5分は20秒ごとのタイマーが動くので、裏に回った20秒後に「表に戻った」と
  // 取り違え、そのあとタブが黙って止まる(メモリセーバーの破棄など)と90秒で入口が終わっていた
  const beat = () => api.post("/api/alive", { page: PAGE_ID, hidden: document.visibilityState === "hidden" })
    .catch(() => {});
  beat();
  every(beat, 20000);
  // 裏に回る瞬間に「隠れます」と言う(`sendBeacon` は凍らされる直前でも届く)。裏のあいだは
  // 心拍が間引かれたり止まったりするが、入口はそれで終わらない。表に戻ったらすぐ心拍
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible") { beat(); return; }
    const hidden = new Blob([JSON.stringify({ page: PAGE_ID, hidden: true })], { type: "application/json" });
    if (!(navigator.sendBeacon && navigator.sendBeacon("/api/alive", hidden))) {
      api.post("/api/alive", { page: PAGE_ID, hidden: true }).catch(() => {});
    }
  });
  // 凍らされたタブが戻った(`resume` は document に届く。window で待っても来ない)
  document.addEventListener("resume", beat);
  // タブごと凍らされる直前(Chrome・Edge)。裏に回ったときと同じ合図を送る
  document.addEventListener("freeze", () => {
    if (navigator.sendBeacon) {
      navigator.sendBeacon("/api/alive", new Blob([JSON.stringify({ page: PAGE_ID, hidden: true })],
                                                  { type: "application/json" }));
    }
  });
  window.addEventListener("pageshow", beat);
  // 閉じた(ランチャーが画面を閉じた・タブを閉じた)。入口が居ない画面に頼んで待たないように
  window.addEventListener("pagehide", (event) => {
    if (event.persisted || !navigator.sendBeacon) return;
    navigator.sendBeacon("/api/alive", new Blob([JSON.stringify({ page: PAGE_ID, leaving: true })],
                                                { type: "application/json" }));
  });
}

/**
 * ブラウザ版: 外から(ランチャー・stop.bat)「閉じて」と頼まれたら、「終了」ボタンと同じく
 * 先に各ツールの画面へ打ちかけを置いてもらう。以前は画面を通らずに止められ、開いたままの
 * 画面の打ちかけが消えた。
 *
 * まず「置いています」(`working`)を返す ── この先の確認(大設定の打ちかけ・ツールの
 * 「続けますか?」)は画面の動きを止めるので、答えるまで返事ができない。置けたら `ok`、
 * 本人が「閉じない」を選んだら `refused`。止めるかは入口が決める(途中の処理があれば止めない)。
 */
let closeAsked = 0;
let closeAnswered = 0;
let askAgainNow = false;
async function watchCloseAsk() {
  if (desktop || closeAsked) return;
  let body;
  // 外枠(exe)は、頼みが来るまで最長20秒この問い合わせを持っている(裏のタブはタイマーが1分に1回まで
  // 間引かれるので、毎秒たずねるのでは止める頼みに間に合わない)。Python の入口はすぐ答える
  try { body = await api.get(`/api/close-ask?page=${encodeURIComponent(PAGE_ID)}&wait=20`); }
  catch (err) { return; }
  if (body.ended) {
    const box = document.getElementById("ended-text");
    if (box && body.message) box.textContent = body.message;
    ended();
    return;
  }
  const seq = Number(body.seq || 0);
  if (!seq || seq === closeAnswered) return;
  closeAsked = seq;
  if (body.silent) {
    try {
      let left;
      try { left = await keepAllDrafts(); } catch (err) { left = ["書きかけを残せたか確かめられません"]; }
      await api.post("/api/close-answer", { page: PAGE_ID, seq, left }).catch(() => {});
      closeAnswered = seq;
      askAgainNow = true;               // 「終了しました」をすぐ受け取れるように、間を空けずにたずねる
      report("info", left.length ? `外からの停止: 残せない入力があるので止めません: ${left.join("、")}`
        : "外からの停止: 打ちかけを残しました");
    } finally {
      closeAsked = 0;
    }
    return;
  }
  try {
    report("info", `外から閉じるよう頼まれました(${seq})。打ちかけを置いてもらいます`);
    await api.post("/api/close-answer", { page: PAGE_ID, seq, state: "working" }).catch(() => {});
    let ok = true;
    try { ok = await prepareFrames(); } catch (err) { ok = true; }
    let res = {};
    try {
      res = await api.post("/api/close-answer", { page: PAGE_ID, seq, state: ok ? "ok" : "refused" });
    } catch (err) {
      if (err.status === 409) {
        toast(`終了しませんでした: ${err.body.message || "実行中の処理があります"}`, "ng", 9000);
      }
    }
    closeAnswered = seq;
    if (res.stopping) ended();
    else if (!ok) toast("閉じるのをやめました(保存していない入力があります)。終えるときは「終了」から", "ng", 9000);
  } finally {
    closeAsked = 0;
  }
}

settingsView.install({ desktop, invoke, tools: TOOLS, reloadTabs: followTabs });
remoteStop.attachCard();

/**
 * 管理者以外停止: 止めると決まったら、各ツールの画面に打ちかけを置いてもらう(閉じる前の頼みと同じ)。
 * 大設定の打ちかけは訊かない(管理者の停止なので、確認で止まらない。期限はもう決まっている)。
 */
async function flushForRemoteStop() {
  quitting = true;                  // 置いているあいだに新しいツールを起こさない
  const asks = [];
  for (const [id, entry] of frames) {
    const win = entry.iframe && entry.iframe.contentWindow;
    if (win && originOf(id)) asks.push(askFrameToSave(id, win));
  }
  report("info", `管理者以外停止: 各ツールの画面(${asks.length})に打ちかけを置いてもらいます`);
  const answers = await Promise.all(asks);
  return answers.every(Boolean);
}
// 帯の問い合わせも「終了」で止める(終わった入口を叩き続けない)
timers.push(remoteStop.startBand({
  flush: flushForRemoteStop,
  ended: (text) => {
    const box = document.getElementById("ended-text");
    if (box) box.textContent = text;
    ended();
  },
  quit: () => document.getElementById("quit").click(),
  unsaved: () => settingsView.unsaved().map((text) => `大設定: ${text}`),
}));
heartbeat();
start();
// 案内表示(1.5.104 ── 日報から入口へ)。どのツールのタブを出していても、出していなくても出す。
// 出すかはサーバ(`portal/guide_notice.py`)。1分ごと
guideCheck();
every(guideCheck, 60_000);
// デスクトップ版は外枠に訊く(安い)。ブラウザ版は入口がツールの待ち受けを叩くので間を空ける
pollStatus();
every(pollStatus, desktop ? (S.statusPollMs || 2000) : 5000);
if (!desktop) {
  // 前の問い合わせが返ってから次をたずねる(外枠は返事を持って待つ)。外枠はすぐ次をたずねる
  (async () => {
    while (!isEnded) {
      const at = Date.now();
      await watchCloseAsk();
      const rest = askAgainNow ? 0 : 1000 - (Date.now() - at);
      askAgainNow = false;
      if (rest > 0) await new Promise((r) => setTimeout(r, rest));
    }
  })();
}
