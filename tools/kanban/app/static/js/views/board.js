// 看板の描画と操作
//
// **業務判断はしない。** 押せるか・何色か・何と出すかはサーバが決めて
// ビューモデルに入れてくる(`kanban/presenters/board.py`)。ここがするのは
// 「ビューモデル → DOM」と「押された → サーバへ送る → 返ってきた盤面で描き直す」
// の2つだけ。
//
// **操作のたびに盤面ぜんぶを描き直す。** 押したボタンだけを書き換えると、
// 1回の操作で他の列も動く場合(注文中を押すと発送が消える等)に画面と
// サーバがずれる。差分を持たないほうが、この規模では確実で速い。

import { api, withLine } from '../api.js';
import * as desktop from '../desktop.js';
import { ask } from '../dialog.js';
import { isQuietLeave } from '../leave.js';
import { bad, ok, warn } from '../toast.js';

let line = '';
let busy = false;
// 押した升の処理中(押す前にコメントを見せる確認 〜 送り終わる まで)。`busy` は送って
// いるあいだだけなので、確認の小窓を出しているあいだに次の升を押すと、2つ目の確認が
// 1つ目の小窓のボタンを付け替え、**1つ目の押下が消えたうえ、そのコメントは見せない
// まま既読になっていた**。処理中に押された升は預かって、終わってから順に押す
let acting = false;
// 送っている最中に押された升(行番号と種類と、押したときの版)。**捨てずに**、送り終えたら
// 順に押し直す。以前は黙って捨てていたので、続けて2行を押すと2つ目が発注されないことがあった
let waiting = [];
let sending = '';        // いま送っている升(「行番号:種類」)。この升の二度押しは預からない
let pendingTab = null;   // 送っている最中に押されたラインのタブ(終わってから切り替える)

// 盤を返す要求の通し番号。**後から出した要求の盤だけを描く。**
//
// 以前は返ってきた順に描いていたので、タブを LVC → HVC と続けて押し、LVC の返事が
// 遅れて届くと、HVC のタブのまま LVC の盤が出た。そのまま押すと、版がたまたま
// 同じ HVC の同じ番号の行が動いた(LVC のつもりで HVC を発送した)。自動更新の
// 遅れた返事が、押した直後の新しい盤を古い盤で上書きすることもあった
//
// 決め方は2段: まず**サーバの状態の番号**(`board.stamp`。盤を作る前の状態。増えるだけ)が
// 新しい盤を描く。同じ状態なら、あとから頼んだほうを描く(コメント・既読は状態の番号を
// 進めないので、そこは頼んだ順で決める)
let boardSeq = 0;        // いちばん新しく出した要求の番号
let shownSeq = 0;        // いま描いている盤の番号
let shownStamp = 0;      // いま描いている盤の、サーバの状態の番号
let actionEpoch = 0;     // 押して送った回数(自動更新の読み直しが、そのあいだに押されたかを見る)
let alerts = [];         // 「発送処理中に注文が取り消されました」(サーバが決めて渡す)
let canComment = false;  // この画面でコメントを書けるか(倉庫参照は読むだけ)
let commentSide = '';    // 書くときの名乗り(現場 / 倉庫)
let openThread = null;   // いま開いているやり取り { line, mgmt_no }
let poll = null;
let lastToken = '';

export function start(initial, initialLine) {
  line = initialLine || '';
  wireTabs();
  wireToolbar();
  wireBoard();
  wireComments();
  wireLeaving();
  wireDropped();
  wireScrollHints();

  if (initial) applyPayload({ board: initial });
  else if (line) reload();

  loadReports();
  startPolling();
}

// ------------------------------------------------------------------
// 描画
// ------------------------------------------------------------------
/** いま描いている看板(管理番号 → 行)。押す前にコメントを見せるかを決めるのに使う */
let rowsByNo = new Map();
/** いま描いている盤が読むだけ(倉庫参照・併用時の参照だけのライン)か。押せないボタンの説明に使う */
let readOnlyBoard = false;

function render(board) {
  const host = document.getElementById('board');
  if (!host || !board) return false;
  // **いま選んでいるラインの盤しか描かない。** 遅れて届いた別のラインの盤を描くと、
  // タブと盤が食い違ったまま押せてしまう
  if (line && board.line && board.line !== line) return false;

  host.dataset.line = board.line || line;
  host.removeAttribute('aria-busy');
  readOnlyBoard = Boolean(board.read_only);
  rowsByNo = new Map();
  for (const group of board.groups) {
    for (const r of group.rows) rowsByNo.set(String(r.mgmt_no), { ...r, material: group.material });
  }
  host.innerHTML = '';
  for (const group of board.groups) {
    host.appendChild(frame(group));
  }

  const note = document.getElementById('note');
  if (note) note.textContent = board.note || '';

  setCount('c-reset', board.batch_reset_count);
  setCount('c-ship', board.batch_ship_count);
  // 倉庫参照で現場のライン1つを併用している端末は、ラインのタブで現場の盤と倉庫参照の盤が
  // 入れ替わる。一括確認は現場の盤でだけ、「参照専用」の帯は倉庫参照の盤でだけ出す
  if (board.mode) {
    const reset = document.getElementById('batch-reset');
    if (reset) reset.hidden = board.mode !== 'site';
    const readOnly = document.getElementById('read-only-note');
    if (readOnly) readOnly.hidden = board.mode !== 'view';
  }
  renderAlerts(board.alerts || []);
  const missing = document.getElementById('table-missing');
  if (missing) { missing.hidden = !board.missing_table; missing.textContent = board.missing_table || ''; }
  canComment = Boolean(board.can_comment);
  commentSide = board.comment_side || '';
  renderCommentAlerts(board.comment_alerts || []);
  // 開いたままのやり取りに新しいコメントが届いたら、その場で出し直す
  if (openThread) loadThread(openThread.line, openThread.mgmt_no, { quiet: true });

  if (!board.groups.length) {
    host.innerHTML =
      '<div class="empty">このラインに表示する資材がありません。</div>';
  }
  fitColumns(host);
  scheduleScrollHints();
  return true;
}

let measureCtx = null;

/**
 * 段組みの 1 列の幅を、**いちばん長いサイズが 1 行に収まる幅**にする(VER3.6.2)。
 *
 * 決め打ちの幅だと、長いサイズ(「2000 × 90 × 18 : 10本」)のあるラインでは折り返して
 * 行が 2 段になり、短いラインでは列が無駄に広くて列の数が減る。どちらもスクロールが
 * 増えるので、描いた看板の文字の幅を測って決める。画面が狭くて収まらないときは
 * (列が 1 本になるまで)折り返しに任せる
 */
function fitColumns(host) {
  const sizes = host.querySelectorAll('.row .cell--size');
  if (!sizes.length) { host.style.removeProperty('column-width'); return; }
  measureCtx = measureCtx || document.createElement('canvas').getContext('2d');
  let text = 0;
  for (const el of sizes) {
    const cs = getComputedStyle(el);
    measureCtx.font = `${cs.fontStyle} ${cs.fontWeight} ${cs.fontSize} ${cs.fontFamily}`;
    // 錠前の印(::before)のぶんも見込む
    const lock = el.closest('.row--locked') ? parseFloat(cs.fontSize) * 1.3 : 0;
    text = Math.max(text, measureCtx.measureText(el.textContent).width + lock);
  }
  const first = sizes[0];
  const cs = getComputedStyle(first);
  const pad = parseFloat(cs.paddingLeft) + parseFloat(cs.paddingRight)
    + parseFloat(cs.borderLeftWidth) + parseFloat(cs.borderRightWidth);
  const row = first.closest('.row');
  const frame = first.closest('.frame');
  // 行のうちサイズ以外(発送・注文中・コメントと間)と、箱の枠と余白
  const rest = row.getBoundingClientRect().width - first.getBoundingClientRect().width;
  const around = frame.getBoundingClientRect().width - row.getBoundingClientRect().width;
  const rem = parseFloat(getComputedStyle(document.documentElement).fontSize) || 16;
  const want = Math.ceil(text + pad + rest + around + 2);
  host.style.columnWidth = `${Math.max(want, 15 * rem)}px`;
}

function frame(group) {
  const el = document.createElement('section');
  el.className = 'frame';

  const title = document.createElement('div');
  title.className = 'frame__title';
  title.textContent = group.material;
  el.appendChild(title);

  const rows = document.createElement('div');
  rows.className = 'frame__rows';
  for (const r of group.rows) rows.appendChild(row(r));
  el.appendChild(rows);
  return el;
}

function row(r) {
  const el = document.createElement('div');
  el.className = 'row' + (r.locked ? ' row--locked' : '') + (r.alert ? ' row--alert' : '');
  if (r.alert) el.title = r.alert;
  el.dataset.no = r.mgmt_no;
  el.dataset.rev = r.rev;

  el.appendChild(cell(r.size, r, 'size', r.non_permanent));
  el.appendChild(cell(r.ship, r, 'ship', false));
  el.appendChild(cell(r.hold, r, 'hold', false));
  el.appendChild(commentCell(r));
  return el;
}

/**
 * 💬 ボタン。数は**共有DBにある**いまのやり取りの件数、赤い点は未読。
 * この端末で書いてまだ共有DBへ届いていないもの(ほかの端末には見えない)は「+N未送信」と別に出す
 */
function commentCell(r) {
  const el = document.createElement('button');
  el.type = 'button';
  const unsent = r.comments_unsent || 0;
  el.className = 'cell cell--comment' + (r.comments || unsent ? ' has-comments' : '') + (r.unread ? ' is-unread' : '');
  el.dataset.kind = 'comment';
  el.textContent = `💬${r.comments || ''}` + (unsent ? `+${unsent}未送信` : '');
  el.title = r.comments || unsent
    ? `コメント ${r.comments} 件${r.unread ? `(未読 ${r.unread} 件)` : ''}`
      + (unsent ? `・この端末からまだ共有へ届いていないコメント ${unsent} 件(ほかの端末には見えていません)` : '')
    : 'コメントを書く・読む';
  el.setAttribute('aria-label', el.title);
  return el;
}

function cell(view, r, kind, nonPermanent) {
  const el = document.createElement('button');
  el.type = 'button';
  el.className = `cell cell--${kind}`;
  if (nonPermanent) el.classList.add('cell--non-permanent');
  // 押せないものはラベルとして見せる(押せる見た目にしない)
  if (!view.enabled) el.classList.add('cell--label');
  el.dataset.state = view.state;
  el.dataset.kind = kind;
  el.disabled = !view.enabled;
  el.textContent = view.label;

  // 錠前の行は「なぜ押せないか」をホバーで読めるようにする。
  // 押しても何も起きないだけだと、壊れているようにしか見えない
  const tip = r.locked && kind === 'size' ? r.locked_note : view.tip;
  // 押せないものは、マウスを乗せると**押せないことを言葉でも**出す(VER3.6.2。見た目は
  // 破線の枠と斜線。components.css)。読むだけの盤では「参照だけ」と添える
  const why = view.enabled ? '' : (readOnlyBoard ? '参照だけ(押せません)' : '押せません');
  const title = [tip, why].filter(Boolean).join('\n');
  if (title) el.title = title;
  return el;
}

function setCount(id, n) {
  const el = document.getElementById(id);
  if (!el) return;
  el.textContent = n;
  // 0 件なら押しても何も起きない。押す前に分かるようにボタンごと止める
  const btn = el.closest('button');
  if (!btn) return;
  btn.disabled = !n;
  // 止めたわけをマウスを乗せたときにも出す(元の説明は控えておく)
  if (btn.dataset.tip === undefined) btn.dataset.tip = btn.title || '';
  btn.title = n ? btn.dataset.tip : `${btn.dataset.tip}\n対象がないので押せません`.trim();
}

// ------------------------------------------------------------------
// はみ出した看板の印(VER3.6.2)
// ------------------------------------------------------------------
// **スクロールしないと見えない看板を見落とさない。** 盤が画面に収まりきらないとき、
// はみ出している向き(下・右)の画面の端に「▼ 下にまだあります(n 件)」を出す。
// 見えていない看板に色の付いたもの(発注・発送・注文中)があれば、その数も添える
// ── 見落として困るのはそちら。スクロールしきったら消す。押すとその向きへ送る。
// 資材の箱は中でスクロールしない(段組みで全部を縦に並べる)ので、印は画面の端だけ

let hintFrame = 0;

/** 次に描く前に 1 回だけ数え直す(続けて呼ばれてもまとめる) */
function scheduleScrollHints() {
  if (hintFrame) return;
  hintFrame = requestAnimationFrame(() => { hintFrame = 0; updateScrollHints(); });
}

/** 見えていない看板(行)の数と、そのうち色の付いたもの */
function hiddenRows(beyond) {
  let total = 0;
  let lit = 0;
  for (const el of document.querySelectorAll('#board .row')) {
    if (!beyond(el.getBoundingClientRect())) continue;
    total += 1;
    if (el.querySelector('.cell[data-state]:not([data-state="neutral"])')) lit += 1;
  }
  return { total, lit };
}

function setHint(id, show, arrow, where, counts) {
  const el = document.getElementById(id);
  if (!el) return;
  el.hidden = !show;
  if (!show) return;
  const n = counts.total
    ? `(<b>${counts.total}</b> 件${counts.lit ? `・うち色付き <b>${counts.lit}</b> 件` : ''})`
    : '';
  el.innerHTML = `${arrow} ${where}にまだあります${n}`;
}

function updateScrollHints() {
  const root = document.scrollingElement || document.documentElement;
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  // 端まで 4px 以内なら「しきった」とみなす(倍率で端数が出る)
  const moreDown = root.scrollHeight - (root.scrollTop + root.clientHeight) > 4;
  const moreRight = root.scrollWidth - (root.scrollLeft + root.clientWidth) > 4;
  setHint('scroll-more', moreDown, '▼', '下', moreDown ? hiddenRows((r) => r.bottom > vh + 1) : {});
  setHint('scroll-more-right', moreRight, '▶', '右', moreRight ? hiddenRows((r) => r.right > vw + 1) : {});
}

function wireScrollHints() {
  window.addEventListener('scroll', scheduleScrollHints, { passive: true });
  window.addEventListener('resize', scheduleScrollHints);
  // 帯(取り消し・コメント・届いていない操作)が出入りして盤の位置が変わったときも
  // (body は高さが画面に固定なので、中身の入れ物を見る)
  if (window.ResizeObserver) {
    new ResizeObserver(scheduleScrollHints).observe(document.getElementById('main') || document.body);
  }
  const page = () => Math.max(120, Math.round(window.innerHeight * 0.8));
  const down = document.getElementById('scroll-more');
  if (down) down.addEventListener('click', () => window.scrollBy({ top: page(), behavior: 'smooth' }));
  const right = document.getElementById('scroll-more-right');
  if (right) right.addEventListener('click', () => window.scrollBy({ left: Math.round(window.innerWidth * 0.8), behavior: 'smooth' }));
  scheduleScrollHints();
}

/** 盤を返す要求を出す前に呼ぶ。返ってきた盤はこの番号と一緒に `applyPayload` へ渡す */
function nextSeq() {
  boardSeq += 1;
  return boardSeq;
}

/**
 * 返ってきた盤で描き直す。`seq` は要求を出したときの番号(`nextSeq`)。
 * **いま描いている盤より前に出した要求の盤は描かない**(遅れて届いた古い盤)。
 * 描いたら(盤が無い返事なら何もしなくても)true。
 */
function applyPayload(payload, seq) {
  if (!payload) return false;
  let drawn = true;
  if (payload.board) {
    drawn = false;
    const stamp = Number(payload.board.stamp || 0);
    const newer = stamp > shownStamp
      || (stamp === shownStamp && (seq === undefined || seq > shownSeq));
    if (newer) {
      drawn = render(payload.board);
      if (drawn) {
        shownStamp = stamp;
        if (seq !== undefined) shownSeq = seq;
        // 盤が変わったら、印刷ボタンの数(発送明細・非常設品リスト)も読み直す。
        // 以前は開いたとき・ラインを替えたとき・↻ だけで、押しても数が変わらなかった
        scheduleReports();
      }
    }
  }
  if ('pending' in payload) setPending(payload.pending, payload.failures);
  if ('undelivered' in payload) {
    setUndelivered(payload.undelivered, payload.undelivered_since, payload.undelivered_why,
                   payload.undelivered_events);
  }
  if ('draft_scope' in payload) setDraftScope(payload.draft_scope);
  if ('dropped' in payload) setDropped(payload.dropped);
  if ('presence' in payload) setOpenTerminals(payload.presence);
  return drawn;
}

function setPending(n, failures) {
  const el = document.getElementById('rb-pending');
  if (!el) return;
  el.textContent = failures ? `${n} (要確認 ${failures})` : String(n);
  el.style.color = failures ? 'var(--bad)' : '';
}

// いま開いている他の端末を帯に出す(VBA の Form状態管理)。
//
// 倉庫が確認している最中に現場が開いていれば、**これから看板が出るかも
// しれない**と身構えられる。VBA 版は自分でダブルクリックしないと分から
// なかったが、ここは帯の定期取得に相乗りするので押さなくても変わる。
//
// **返事が来なくなっただけの相手を「開いている」と言わない。** 異常終了で
// 印が立ったままの相手は `stale` として別に見せる ── 一度でも嘘をつくと、
// この表示は二度と信じてもらえない。
function setOpenTerminals(list) {
  const slot = document.getElementById('rb-open-slot');
  const el = document.getElementById('rb-open');
  if (!slot || !el) return;

  const rows = list || [];
  if (!rows.length) { slot.hidden = true; el.textContent = ''; return; }

  slot.hidden = false;
  el.innerHTML = '';
  for (const p of rows) {
    const chip = document.createElement('span');
    chip.className = 'who' + (p.stale ? ' who--stale' : '');
    chip.textContent = p.label + (p.stale ? '?' : '');
    const quietMin = Math.round((p.quiet_sec || 0) / 60);
    chip.title = p.stale
      ? `${p.label} は${quietMin ? ` ${quietMin} 分ほど` : ''}更新がありません(異常終了したのかもしれません)。`
        + `最後の更新: ${p.stamp || '不明'}`
      : `${p.label} が開いています${p.host ? `(${p.host})` : ''}。最後の更新: ${p.stamp || '不明'}`;
    el.appendChild(chip);
  }
}

// ------------------------------------------------------------------
// 操作
// ------------------------------------------------------------------
// 発送処理中に注文が取り消されました(赤なし・緑あり)
// ------------------------------------------------------------------
// 倉庫が発送したのを、この端末が取り込む前に赤を消すと起きる。倉庫は物を
// 出しているので、**現場に確かめてもらうまで帯を出し続ける**。消えるトースト
// にしない(見落とすと、発送した物の行方が分からなくなる)。
function renderAlerts(list) {
  alerts = list;
  markTabs(list);
  const box = document.getElementById('alerts');
  if (!box) return;
  box.innerHTML = '';
  box.hidden = !list.length;
  if (!list.length) return;

  const head = document.createElement('b');
  head.textContent = `⚠ ${list[0].message}(${list.length} 件)`;
  const note = document.createElement('p');
  note.textContent = list.some((a) => a.can_acknowledge)
    ? '倉庫はすでに発送しています。資材を確かめてから「確認した」を押してください。'
    : '倉庫は発送しましたが、現場が注文を取り消しています。現場の確認待ちです。';
  box.append(head, note);

  // 倉庫は全ラインぶん出る。ラインの名前を付け、別のラインならそこへ開ける
  // (現場はラインが 1 本なのでタブが無く、名前も要らない)
  const withLineName = Boolean(document.getElementById('line-tabs'));
  const ul = document.createElement('ul');
  for (const a of list) {
    const li = document.createElement('li');
    const text = document.createElement('span');
    text.textContent = (withLineName ? `【${a.line_label}】` : '')
      + `${a.material} ${a.size}(管理番号 ${a.mgmt_no})`
      + (a.shipped_at ? ` ── 発送: ${a.shipped_at}` : '');
    li.append(text);
    if (a.can_acknowledge) {
      const btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'btn btn--sm';
      btn.textContent = '確認した';
      btn.addEventListener('click', () => acknowledge(a));
      li.append(btn);
    } else if (a.line !== line) {
      const tab = document.querySelector(`#line-tabs .tab[data-line="${CSS.escape(a.line)}"]`);
      if (tab) {
        const go = document.createElement('button');
        go.type = 'button';
        go.className = 'btn btn--sm';
        go.textContent = `${a.line_label} を開く`;
        go.addEventListener('click', () => tab.click());
        li.append(go);
      }
    }
    ul.append(li);
  }
  box.append(ul);
}

/** ラインのタブに ⚠ を付ける(どのラインで起きているか、タブを見て分かるように) */
function markTabs(list) {
  const lines = new Set(list.map((a) => a.line));
  for (const tab of document.querySelectorAll('#line-tabs .tab')) {
    tab.classList.toggle('tab--alert', lines.has(tab.dataset.line));
    if (lines.has(tab.dataset.line)) tab.title = '発送処理中に注文が取り消された看板があります';
    else tab.removeAttribute('title');
  }
}


/**
 * 「発送処理中に注文が取り消されました」を確かめた。`inFlow` は押した升の処理の中から
 * 呼ぶとき(サイズを押した・送ったら断られた)。それ以外(帯の「確認した」)は、
 * 送っている最中なら**黙って捨てずに、そう言う**(以前は押しても何も起きなかった)。
 */
async function acknowledge(a, inFlow = false) {
  if (!inFlow && (busy || acting)) {
    warn('ほかの操作を送っています。終わってから、もう一度「確認した」を押してください。');
    return;
  }
  if (!(await ask(`${a.message}。\n\n${a.material} ${a.size}(管理番号 ${a.mgmt_no})\n`
               + '倉庫はすでに発送しています。資材を確かめましたか？\n\n'
               + '「確かめた」を押すと発送の印(緑)を消します。もう一度必要なら、そのあとで出し直してください。',
               { ok: '確かめた', cancel: 'やめる' }))) return;
  if (!inFlow) acting = true;
  try {
    const r = await send('/api/board/acknowledge', { line, mgmt_no: a.mgmt_no, rev: a.rev });
    if (r) ok('確認しました(発送の印を消しました)');
  } finally {
    if (!inFlow) { acting = false; settle(); }
  }
}

// ------------------------------------------------------------------
// コメント(倉庫 ⇔ 現場のやり取り)
// ------------------------------------------------------------------
// 看板ごと。届いた(赤を消した)ら画面からは片付く(共有DBには残る)。
// 相手が書いたものは 💬 に赤い点と、盤面の上の帯で知らせる。開いたら既読。
function renderCommentAlerts(list) {
  const lines = new Set(list.map((a) => a.line));
  for (const tab of document.querySelectorAll('#line-tabs .tab')) {
    tab.classList.toggle('tab--comment', lines.has(tab.dataset.line));
  }
  const box = document.getElementById('comment-alerts');
  if (!box) return;
  box.innerHTML = '';
  box.hidden = !list.length;
  if (!list.length) return;
  const total = list.reduce((n, a) => n + a.unread, 0);
  const head = document.createElement('b');
  head.textContent = `💬 新しいコメント ${total} 件`;
  box.append(head);
  const withLineName = Boolean(document.getElementById('line-tabs'));
  const ul = document.createElement('ul');
  for (const a of list) {
    const li = document.createElement('li');
    const text = document.createElement('span');
    text.textContent = (withLineName ? `【${a.line_label}】` : '')
      + `${a.material} ${a.size}(管理番号 ${a.mgmt_no}) ── ${a.last_side} ${a.last_at}「${a.last_body}」`;
    const btn = document.createElement('button');
    btn.type = 'button';
    btn.className = 'btn btn--sm';
    btn.textContent = '開く';
    btn.addEventListener('click', () => openComments(a.line, a.mgmt_no));
    li.append(text, btn);
    ul.append(li);
  }
  box.append(ul);
}

// ------------------------------------------------------------------
// 書きかけ(下書き)
// ------------------------------------------------------------------
// **書きかけのコメントを画面の外へ消さない。**
//
//     打った行が消えることがありました
//
// ── とんでもない話である。以前は Esc・枠の外・「閉じる」で何も訊かずに閉じ、
// 開き直すと欄を空にしていた。覆いが外れたときの自動の読み直し、窓を閉じる・
// 再読込でも、書きかけは消えた。相手が状態を変えて書けなくなると、欄ごと隠した。
// いまは看板ごと(ライン:管理番号)にこの端末へ置き(打つたびに)、開いたら戻す。
//
// **接続先(共有DB)ごとに分けて置く**(`draft_scope`。サーバが接続先から作る印)。以前は
// ライン:管理番号だけで置いていたので、参照パスを変えても前の接続先で打った書きかけが残り、
// 新しい接続先の同じ番号の看板に出た・閉じるたびに「送っていないコメント(書きかけ)」と訊かれた。
// 置き場はブラウザではなくこの端末のファイル(`uiMemory`。`ui_memory.py`)。1件ずつ別の名前で置く
// (2つの画面で別の看板に打っても、片方が片方を消さない)
const DRAFT_HEAD = 'kanban.comments.draft/';
const OLD_DRAFT_KEY = 'kanban.comments.drafts';   // 前の版がブラウザに置いた場所(1回だけ引き取る)
let draftScope = null;    // いまの接続先の印(盤が届くまでは決まっていない)
let drafts = new Map();

const draftHead = (scope) => `${DRAFT_HEAD}${encodeURIComponent(scope)}/`;
/** この端末に置けているか(置けない = 閉じると消える) */
const draftsSaved = () => uiMemory.saved();

/** 前の版がブラウザに置いた書きかけを引き取る。置けてからブラウザの分を消す */
function takeOldDrafts(scope) {
  let all;
  try { all = JSON.parse(localStorage.getItem(OLD_DRAFT_KEY) || 'null'); } catch (e) { all = null; }
  if (!all || typeof all !== 'object') return;
  const found = {};
  const add = (s, mine) => {
    for (const [k, v] of Object.entries(mine || {})) {
      if (typeof v === 'string' && v.trim()) found[draftHead(s) + k] = v;
    }
  };
  // もっと前の置き方(接続先で分けていない)は、はじめに見た接続先のものとして引き取る
  add(scope, Object.fromEntries(Object.entries(all).filter(([k]) => k !== 'scopes')));
  for (const [s, mine] of Object.entries(all.scopes || {})) add(s, mine);
  uiMemory.take(found, () => { try { localStorage.removeItem(OLD_DRAFT_KEY); } catch (e) { /* 残ってもよい */ } });
}

function loadDrafts(scope) {
  const head = draftHead(scope);
  return new Map(uiMemory.keys(head).map((k) => [k.slice(head.length), uiMemory.getItem(k)])
    .filter(([, v]) => v && v.trim()));
}

let draftsTold = false;
/** 開いたときに残っていた書きかけを知らせる。**勝手に送らない** ── 場所だけ言う */
function tellDrafts() {
  if (draftsTold) return;
  draftsTold = true;
  if (!draftCount()) return;
  warn(`前回の書きかけがあります(${draftPlaces()})。まだ送っていません。看板のコメントを開くと続きから打てます。`);
}

/** 接続先の印が届いた・変わった。その接続先の書きかけだけを使う(ほかの接続先の分は持ち込まない) */
function setDraftScope(scope) {
  const next = String(scope || '');
  if (next === draftScope) return;
  if (draftScope !== null) saveOpenDraft();
  else takeOldDrafts(next);
  draftScope = next;
  drafts = loadDrafts(next);
  tellDrafts();
}

// ほかの画面で打った・送った分に合わせる
uiMemory.onChange(() => { if (draftScope !== null) drafts = loadDrafts(draftScope); });

function threadKey(t) {
  return t ? `${t.line}:${t.mgmt_no}` : '';
}

function setDraft(key, text) {
  if (!key) return;
  if (text && text.trim()) drafts.set(key, text);
  else drafts.delete(key);
  if (draftScope === null) return;
  if (drafts.has(key)) uiMemory.setItem(draftHead(draftScope) + key, text);
  else uiMemory.removeItem(draftHead(draftScope) + key);
}

/** まだ送っていない書きかけの数 */
function draftCount() {
  return [...drafts.values()].filter((v) => v.trim()).length;
}

/** 書きかけがどの看板か(「AIM 3番」など。訊くときに添える ── どこに残っているか分からないと消せない) */
function draftPlaces(max = 3) {
  const keys = [...drafts.entries()].filter(([, v]) => v.trim()).map(([k]) => k);
  const names = keys.slice(0, max).map((k) => {
    const [l, no] = k.split(':');
    return `${l} ${no}番`;
  });
  return names.join('・') + (keys.length > max ? ` ほか ${keys.length - max} 件` : '');
}

/** いま開いているやり取りの書きかけ(欄の中身)を置く */
function saveOpenDraft() {
  if (!openThread) return;
  setDraft(threadKey(openThread), document.getElementById('cm-body').value);
}

/**
 * 画面を離れるとき(窓を閉じる・再読込・こちらの都合の読み直し・日報複合ツールの窓を閉じる)に
 * 書きかけを置き、残っていれば訊く。
 */
function wireLeaving() {
  // 覆いが外れたなどで、こちらの都合で読み直す(leave.js)。置けなければ止める
  window.addEventListener('app:before-reload', (ev) => {
    saveOpenDraft();
    if (draftCount() && !draftsSaved()) ev.preventDefault();
  });
  // 窓・タブを閉じる・再読込。書きかけを**この端末に下書きとして置けなかったときだけ**止めて訊く
  // (ブラウザの決まった文言「このページを離れますか？」)。
  //
  //     下書きを残せるときは訊かないにしてください
  //
  // 置けていれば、次に開いたときに戻せるので訊かない。この窓はブラウザが出すもので画面の中には
  // 出せず、出しているあいだは画面のタイマーが止まる ── 心拍が途切れ、置いたまま約110秒で
  // ブラウザ版のサーバが終わっていた(「確かめの窓を出したまま約90秒で終わる」と同じ形)
  window.addEventListener('beforeunload', (ev) => {
    saveOpenDraft();
    if (isQuietLeave() || !draftCount() || draftsSaved()) return;
    ev.preventDefault();
    ev.returnValue = '';
  });
  // 日報複合ツールの窓の×・終了(外枠が先に頼んでくる)。すぐ「受けた」を返し、書きかけを
  // 置いて、残っていれば閉じてよいかを訊いてから「済んだ」を返す(日報と同じ約束)
  window.__alltoolsHandlesClose = true;
  // 管理者以外停止で止めると決まったら、開いているコメントの書きかけを下書きに置く(`remote_stop_band.js`)
  window.__remoteStopFlush = () => { saveOpenDraft(); return uiMemory.settled(); };
  // この端末に下書きとして置けない書きかけは、止めると消える。「残っているもの」に数えて、送るのを待つ
  const settingsUnsaved = window.__remoteStopUnsaved;
  window.__remoteStopUnsaved = () => {
    saveOpenDraft();
    const n = draftCount();
    const mine = n && !draftsSaved() ? [`コメントの書きかけ ${n} 件(${draftPlaces()}。この端末に残せません)`] : [];
    return mine.concat(typeof settingsUnsaved === 'function' ? settingsUnsaved() : []);
  };
  window.addEventListener('message', async (event) => {
    const data = event.data;
    if (event.source !== window.parent || window.parent === window) return;
    if (!data || data.type !== 'alltools:before-close') return;
    const reply = (type, extra = {}) => {
      try { window.parent.postMessage({ type, seq: data.seq, ...extra }, event.origin); }
      catch (e) { /* 親がもう居ない */ }
    };
    reply('alltools:before-close-ack');
    if (data.silent) {                    // 外からの停止: 訊かずに置き、置けなかったものだけ答える
      let left = [];
      try { await window.__remoteStopFlush(); left = window.__remoteStopUnsaved(); }
      catch (e) { left = ['書きかけを残せたか確かめられません']; }
      reply('alltools:before-close-done', { ok: !left.length, left });
      return;
    }
    let okToClose = true;
    try {
      saveOpenDraft();
      await uiMemory.settled();
      const n = draftCount();
      if (n) {
        // 外枠は「受けた」のあと「済んだ」を待つ(本人が読むあいだ見切らない)。
        // この端末に残せないときは、閉じると消えるので「閉じない」を既定にする
        okToClose = await ask(`まだ送っていないコメント(書きかけ)が ${n} 件あります(${draftPlaces()})。\n`
          + (draftsSaved() ? 'この端末に下書きとして残し、次に開いたときに出します。' : 'この端末に残せません。閉じると消えます。')
          + '\n\n閉じますか？', { ok: '閉じる', cancel: '閉じない', danger: !draftsSaved() });
      }
    } catch (e) { okToClose = true; }
    reply('alltools:before-close-done', { ok: okToClose });
  });
}

function wireComments() {
  const modal = document.getElementById('comment-modal');
  if (!modal) return;
  const body = document.getElementById('cm-body');
  // 書きかけがあれば訊く(閉じても下書きとして残す。送ったつもりで閉じるのを防ぐ)
  let asking = false;
  const close = async () => {
    if (asking) return;
    saveOpenDraft();
    if (body.value.trim()) {
      asking = true;
      let yes = false;
      try {
        yes = await ask('まだ送っていないコメントがあります(送るには「送る」)。\n'
          + '閉じても下書きとしてこの端末に残し、次に開いたときに出します。\n\n閉じますか？',
          { ok: '閉じる', cancel: '書き続ける' });
      } finally {
        asking = false;
      }
      if (!yes) { body.focus(); return; }
      if (modal.hidden) return;        // 訊いているあいだに閉じられた
    }
    modal.hidden = true;
    openThread = null;
    reload();
  };
  document.getElementById('cm-close').addEventListener('click', close);
  modal.addEventListener('click', (ev) => { if (ev.target === modal) close(); });
  document.addEventListener('keydown', (ev) => { if (!modal.hidden && ev.key === 'Escape') close(); });
  document.getElementById('cm-form').addEventListener('submit', (ev) => { ev.preventDefault(); postComment(); });
  document.getElementById('cm-fold').addEventListener('click', () => {
    try { uiMemory.setItem(FOLD_KEY, folded() ? '0' : '1'); } catch (e) { /* この画面のあいだだけ */ }
    applyFold();
  });
  body.addEventListener('input', () => { saveOpenDraft(); countChars(); });
  // 書けなくなったあとの書きかけは読むだけになる。要らなければここで捨てる
  // (捨てないと、閉じるたび・離れるたびに「送っていないコメントがあります」と訊かれる)
  const discard = document.getElementById('cm-discard');
  if (discard) {
    discard.addEventListener('click', async () => {
      if (!(await ask('この看板の書きかけ(下書き)を消しますか？\n消すと戻せません。',
        { ok: '消す', cancel: 'やめる', danger: true }))) return;
      body.value = '';
      saveOpenDraft();
      discard.hidden = true;
      document.getElementById('cm-form').hidden = body.readOnly;
      countChars();
    });
  }
  body.addEventListener('keydown', (ev) => {
    // Ctrl+Enter で送る(Enter だけでは送らない ── 改行のつもりで押して送ってしまう)
    if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) { ev.preventDefault(); postComment(); }
  });
}

function countChars() {
  const body = document.getElementById('cm-body');
  const max = Number(body.maxLength) || 200;
  document.getElementById('cm-count').textContent = `${body.value.length} / ${max}`;
  document.getElementById('cm-send').disabled = !body.value.trim() || body.readOnly;
}

async function openComments(l, mgmtNo) {
  // 前に開いていたやり取りの書きかけを置いてから、開く看板の書きかけを戻す
  saveOpenDraft();
  openThread = { line: l, mgmt_no: String(mgmtNo) };
  const body = document.getElementById('cm-body');
  body.value = drafts.get(threadKey(openThread)) || '';
  const shown = await loadThread(l, mgmtNo, { quiet: false });
  if (!shown || threadKey(openThread) !== `${l}:${mgmtNo}`) return;   // もっと新しく開いたものがある
  const modal = document.getElementById('comment-modal');
  modal.hidden = false;
  if (canComment && !body.readOnly) {
    body.focus();
    body.setSelectionRange(body.value.length, body.value.length);
  }
}

/** やり取りを読んで描く。**開いている看板の返事だけ**を描く(前に開いた看板の遅い返事は捨てる) */
async function loadThread(l, mgmtNo, { quiet }) {
  const seq = nextSeq();
  try {
    const q = new URLSearchParams({ line: l, mgmt_no: mgmtNo, view: line });
    const r = await api.get(`/api/comments?${q}`);
    if (!openThread || threadKey(openThread) !== `${r.line}:${r.mgmt_no}`) return false;
    drawThread(r);
    // 既読にしたので、未読の印を消した盤面をもらう(開いたままの描き直しでは使わない)
    if (!quiet && r.board) applyPayload({ board: r.board }, seq);
    return true;
  } catch (e) {
    if (!quiet) bad(e.message);
    return false;
  }
}

function drawThread(r) {
  document.getElementById('cm-title').textContent = `💬 ${r.material} ${r.size}`;
  document.getElementById('cm-sub').textContent =
    `${r.line_label} / 管理番号 ${r.mgmt_no} ── ボタンが押されると確認済みの区切りが入り、`
    + '届いたら(赤と緑を消したら)前の回へ畳みます';
  const list = document.getElementById('cm-thread');
  list.innerHTML = '';
  if (!r.open.some((c) => c.kind !== '確認')) {
    const p = document.createElement('p');
    p.className = 'cm-empty';
    p.textContent = 'まだコメントはありません。';
    list.append(p);
  }
  // 届くまでは開いたまま(赤 → 返事 → 黄 → 緑 と続けて読める)。確認済みの分は自分で畳める
  const lastMark = r.open.map((c) => c.kind).lastIndexOf('確認');
  r.open.forEach((c, i) => {
    const el = c.kind === '確認' || c.kind === '片付け' ? closeMark(c) : bubble(c, r.side);
    if (i < lastMark) el.classList.add('cm-confirmed');
    list.append(el);
  });
  const fold = document.getElementById('cm-fold');
  fold.hidden = lastMark < 0;
  applyFold();
  list.scrollTop = list.scrollHeight;

  const hist = document.getElementById('cm-history');
  const closed = document.getElementById('cm-closed');
  closed.innerHTML = '';
  hist.hidden = !r.closed.length;
  const past = r.closed.filter((c) => c.kind !== '片付け').length;
  document.getElementById('cm-history-sum').textContent = `前の回のやり取り(${past} 件)`;
  // 古い順(返事が問いかけの下に来る)。「何をして確認済みになったか」を区切りに出す
  for (const c of r.closed) closed.append(c.kind === '片付け' ? closeMark(c) : bubble(c, r.side));

  // **書けなくなっても、書きかけは隠さない。** 開いているあいだに相手が状態を変えて
  // 書けない段階になると、以前は欄ごと隠していた(打った文が見えなくなる)。読むだけに
  // して理由を添え、写し取れるように残す
  const form = document.getElementById('cm-form');
  const bodyEl = document.getElementById('cm-body');
  const draft = bodyEl.value.trim();
  form.hidden = !r.can_comment && !draft;
  bodyEl.readOnly = !r.can_comment;
  const discard = document.getElementById('cm-discard');
  if (discard) discard.hidden = r.can_comment || !draft;
  document.getElementById('cm-send').hidden = !r.can_comment;
  document.getElementById('cm-send').textContent = `送る(${r.side}として)`;
  bodyEl.maxLength = r.max_len || 200;
  bodyEl.placeholder = r.hint || '';
  // 書けないときは理由(段階が違う)を言う。倉庫参照は「読むだけ」
  const ro = document.getElementById('cm-readonly');
  ro.hidden = r.can_comment;
  ro.textContent = (r.cannot_reason || '倉庫参照モードでは読むだけです。')
    + (!r.can_comment && draft
      ? ' 書きかけはこの端末に下書きとして残しています(送れるようになったら送れます。写し取ることもできます)。'
      : '');
  countChars();
}

/** 区切り: 何をして確認済みになったか(確認)・前の回へ畳んだか(片付け) */
function closeMark(c) {
  const el = document.createElement('div');
  el.className = 'cm-closemark';
  el.textContent = `── ${c.at.slice(5, 16)} ${c.body}(${c.kind === '片付け' ? 'ここでこの回は終わり' : 'ここまで確認済み'})`;
  return el;
}

// 確認済みの分を畳むか(この端末に覚える。はじめは開いたまま)
const FOLD_KEY = 'kanban.comments.fold';
function folded() {
  try { return uiMemory.getItem(FOLD_KEY) === '1'; } catch (e) { return false; }
}
function applyFold() {
  const on = folded();
  const list = document.getElementById('cm-thread');
  list.classList.toggle('is-folded', on);
  const n = list.querySelectorAll('.cm-item.cm-confirmed').length;
  document.getElementById('cm-fold').textContent = on ? `確認済みの ${n} 件を開く` : '確認済みを畳む';
}

function bubble(c, mySide) {
  const el = document.createElement('div');
  el.className = 'cm-item' + (c.side === mySide ? ' is-mine' : '');
  const meta = document.createElement('div');
  meta.className = 'cm-meta';
  meta.textContent = `${c.side || ''} ${c.at.slice(5, 16)}`;
  const text = document.createElement('div');
  text.className = 'cm-text';
  text.textContent = c.body;
  el.append(meta, text);
  // この端末で書いて、まだ共有DBへ届いていない(ほかの端末には見えていない)
  if (c.unsent) {
    const read = document.createElement('div');
    read.className = 'cm-read cm-unsent';
    read.textContent = 'まだ共有へ届いていません(この端末だけ。届きしだい送ります)';
    el.append(read);
    return el;
  }
  // 自分の側が書いたものは、**相手側が読んだか**を添える(既読は側ごとに共有している)
  if (c.side === mySide) {
    const read = document.createElement('div');
    read.className = 'cm-read' + (c.read ? ' is-read' : '');
    read.textContent = c.read
      ? `✓ 既読 ${c.read.at.slice(5, 16)}(${c.read.side} ${c.read.host})`
      : 'まだ読まれていません';
    el.append(read);
  }
  return el;
}

// 送っている最中か / 送っている最中にもう一度送るよう頼まれたか
let posting = false;
let postAgain = false;

/**
 * 書いたコメントを送る。**送った分だけを欄から消す。**
 *
 * 以前は送っている最中の Ctrl+Enter を黙って捨て、返事が来たら欄を丸ごと空にして
 * いた ── 送っているあいだに打ち足した分が消えた。いまは送った文だけを取り除き、
 * 打ち足した分は残す。送っている最中にもう一度頼まれたら、終わってから続けて送る。
 */
async function postComment() {
  if (!openThread) return;
  if (posting) {
    postAgain = true;
    ok('いま送っています。続けて書いた分は、そのあとで送ります');
    return;
  }
  const bodyEl = document.getElementById('cm-body');
  if (bodyEl.readOnly) return;
  const raw = bodyEl.value;
  const text = raw.trim();
  if (!text) return;
  const thread = { ...openThread };
  const key = threadKey(thread);
  posting = true;
  postAgain = false;
  document.getElementById('cm-send').disabled = true;
  const seq = nextSeq();
  let sent = false;
  try {
    const r = await api.post('/api/comments', { ...thread, body: text, view: line });
    sent = true;
    // 送った文だけを取り除く(送っているあいだに打ち足した分は残す)。別の看板を
    // 開き直していたら、その看板の下書きから取り除く
    const same = threadKey(openThread) === key;
    const now = same ? bodyEl.value : (drafts.get(key) || '');
    let rest = now;
    if (now.startsWith(raw)) rest = now.slice(raw.length).replace(/^\s+/, '');
    else if (now.trim() === text) rest = '';
    else warn('送った文のあとで書き直した文が欄に残っています。確かめてから送ってください。');
    setDraft(key, rest);
    if (same) {
      bodyEl.value = rest;
      drawThread(r);
    }
    if (r.board) applyPayload({ board: r.board }, seq);
    ok('コメントを送りました');
  } catch (e) {
    // 開いているあいだに相手が状態を変えて、いまは書けない段階になった。
    // **書いた文は欄に残す**(読むだけにして理由を添える。drawThread)
    if (e.code === 'comment_closed' && e.body) {
      if (threadKey(openThread) === key) drawThread(e.body);
      if (e.body.board) applyPayload({ board: e.body.board }, seq);
      warn(`${e.message} 書いた文は下書きとして残しています。`);
      postAgain = false;
      return;
    }
    bad(e.message);
    postAgain = false;
  } finally {
    posting = false;
    countChars();
    if (sent && postAgain && threadKey(openThread) === key && bodyEl.value.trim()) {
      postAgain = false;
      postComment();
    }
  }
}

// ------------------------------------------------------------------
// 押す前にコメントを見せる(押すと確認済みになり、前の回へ移る)
// ------------------------------------------------------------------
// コメントは段階に結び付いている(kanban/domain/comments.py)。赤・黄・緑・赤を消す、の
// どのボタンでも、それまでのコメントは確認済みになる。**相手のコメントを読んでからでないと
// 押せない**: 未読のある看板は、押す前に中身を見せてから進める(もう読んだなら何も訊かない)。
// 届いたばかりで画面にまだ出ていない未読は、サーバが断って知らせる(send の unread_comments)。
//
// **小窓は一度に 1 つ。** 呼ぶのは押した升の処理の中(`acting` のあいだ)だけで、その
// あいだに押された升は預かる(hold)。小窓のボタンを付け替えて前の押下を消さない。
const ACTION_LABEL = { size: '赤を付ける / 消す', ship: '発送(緑)', hold: '注文中(黄)' };

/** 見せて「進める」を選んだら true。相手からの未読が無ければ何も訊かずに true */
async function confirmComments(nos, action) {
  const targets = nos.map((no) => rowsByNo.get(String(no))).filter((r) => r && r.unread);
  if (!targets.length) return true;
  const threads = [];
  let seq = 0;
  for (const r of targets) {
    try {
      const q = new URLSearchParams({ line, mgmt_no: r.mgmt_no, view: line });
      seq = nextSeq();
      threads.push(await api.get(`/api/comments?${q}`));   // 開いた = 見せた(既読になる)
    } catch (e) { /* 取れなかった看板は飛ばす(押す操作は止めない) */ }
  }
  const shown = threads.filter((t) => t.open && t.open.length);
  if (!shown.length) return true;

  const modal = document.getElementById('cm-confirm');
  const list = document.getElementById('cm-confirm-list');
  document.getElementById('cm-confirm-action').textContent = action;
  list.innerHTML = '';
  for (const t of shown) {
    const head = document.createElement('b');
    head.className = 'cm-confirm__head';
    head.textContent = `${t.material} ${t.size}`;
    list.append(head);
    for (const c of t.open) list.append(c.kind === '確認' ? closeMark(c) : bubble(c, t.side));
  }
  modal.hidden = false;
  document.getElementById('cm-confirm-go').focus();
  const go = await new Promise((resolve) => {
    const done = (v) => {
      modal.hidden = true;
      document.getElementById('cm-confirm-go').onclick = null;
      document.getElementById('cm-confirm-stop').onclick = null;
      resolve(v);
    };
    document.getElementById('cm-confirm-go').onclick = () => done(true);
    document.getElementById('cm-confirm-stop').onclick = () => done(false);
  });
  // 見せたので未読の印を消した盤面にする(やめたときも、読んだことは変わらない)
  const last = threads[threads.length - 1];
  if (last && last.board) applyPayload({ board: last.board }, seq);
  return go;
}

// ------------------------------------------------------------------
function wireBoard() {
  const host = document.getElementById('board');
  if (!host) return;

  host.addEventListener('click', (ev) => {
    const cell = ev.target.closest('.cell');
    if (!cell || cell.disabled) return;
    const rowEl = cell.closest('.row');
    if (!rowEl) return;
    const kind = cell.dataset.kind;

    // 💬 は読むだけなので、送っている最中でも開く(以前は黙って捨てていた)
    if (kind === 'comment') { openComments(host.dataset.line || line, rowEl.dataset.no); return; }

    // **出ている盤が、選んでいるラインの盤でなければ押させない**(タブを切り替えて、
    // 新しいラインの盤がまだ届いていないあいだ)
    if (host.dataset.line && host.dataset.line !== line) {
      warn('ラインを読み込んでいます。盤が切り替わってから押してください。');
      return;
    }
    if (busy || acting) { hold(rowEl.dataset.no, kind, rowEl.dataset.rev); return; }
    press(rowEl, cell);
  });
}

/** 押した升を送る(押す前の確かめ 〜 送り終わる まで `acting`) */
async function press(rowEl, cell) {
  const kind = cell.dataset.kind;
  acting = true;
  try {
    // 赤なし・緑ありの行でサイズを押した → 出し直す前に確かめてもらう
    if (kind === 'size' && rowEl.classList.contains('row--alert')) {
      const a = alerts.find((x) => x.line === line && x.mgmt_no === rowEl.dataset.no);
      if (a && a.can_acknowledge) { await acknowledge(a, true); return; }
    }

    // **押すとコメントは確認済みになる**(前の回へ移る)。いまのコメントがあれば、押す前に見せる
    if (!(await confirmComments([rowEl.dataset.no], ACTION_LABEL[kind] || '押す'))) return;

    // 版は**押したときに見ていた**もの。確かめているあいだにその行が変わっていれば、
    // サーバが断っていまの盤を出す(見ていない状態に対して押さない)
    const body = {
      line,
      mgmt_no: rowEl.dataset.no,
      rev: Number(rowEl.dataset.rev),
    };

    // 「発注中 + 発送済み」でサイズを押したときだけ確認する。
    // VBA と同じ問いかけで、[はい] のときだけ両方を戻す
    if (kind === 'size' && cell.dataset.state === 'ordered') {
      const ship = rowEl.querySelector('.cell--ship');
      if (ship && ship.dataset.state === 'shipped') {
        if (!(await ask('この資材は届いていますか？\n' +
                        '「届いた」を押すと、発注状態と発送状態の両方がクリアされます。',
                        { ok: '届いた', cancel: 'やめる' }))) return;
        body.delivered = true;
      }
    }

    sending = `${body.mgmt_no}:${kind}`;
    try {
      await send(`/api/board/${kind === 'size' ? 'order' : kind}`, body, ACTION_LABEL[kind]);
    } finally {
      sending = '';
    }
  } finally {
    acting = false;
    settle();
  }
}

/**
 * 送っている最中の押下を預かる。同じ升の二度押しは1回にする(押し直しで取り消さない)。
 * **押したときの版も覚える。** 押し直すときに版が変わっていたら(送っているあいだに
 * その行が動いた)、見ていない状態に対して押すことになるので押さずに知らせる。
 */
function hold(no, kind, rev) {
  if (kind === 'comment' || sending === `${no}:${kind}`) return;
  if (waiting.some((w) => w.no === no && w.kind === kind)) return;
  waiting.push({ line, no, kind, rev: String(rev) });
}

/** 処理が終わったら、預かったタブの切り替え・押下を順に片付ける */
function settle() {
  setTimeout(() => {
    if (busy || acting) return;
    if (pendingTab) {
      const tab = pendingTab;
      pendingTab = null;
      waiting = [];   // 前のラインで預かった押下は、ラインを変えたら捨てる(drain と同じ)
      switchTab(tab);
      return;
    }
    drain();
  }, 0);
}

/** 預かった押下を1つずつ、描き直した盤面の升で押し直す(ラインを変えたら捨てる) */
function drain() {
  if (busy || acting || !waiting.length) return;
  const next = waiting.shift();
  if (next.line !== line) { waiting = []; return; }
  const rowEl = document.querySelector(`#board .row[data-no="${CSS.escape(next.no)}"]`);
  const cell = rowEl && rowEl.querySelector(`.cell[data-kind="${next.kind}"]`);
  if (!rowEl || !cell || cell.disabled) { drain(); return; }
  if (rowEl.dataset.rev !== next.rev) {
    const r = rowsByNo.get(String(next.no));
    warn(`${r ? `${r.material} ${(r.size && r.size.label) || ''}` : `管理番号 ${next.no}`} は、送っているあいだに状態が変わったので`
      + `「${ACTION_LABEL[next.kind] || '押す'}」を押しませんでした。いまの状態を見てから押し直してください。`);
    drain();
    return;
  }
  press(rowEl, cell);
}

function wireToolbar() {
  wireModeSwitch();
  on('refresh', async () => {
    const btn = document.getElementById('refresh');
    btn.disabled = true;
    btn.textContent = '↻ 読み込み中…';
    const seq = nextSeq();
    try {
      const r = await api.post(withLine('/api/refresh', line), {});
      applyPayload(r, seq);
      if (r.imported === false) {
        warn(r.import_message || '共有DBから取り込めませんでした。前回取り込めた内容を表示しています。');
      } else {
        ok('更新しました');
      }
      loadReports();
    } catch (e) {
      bad(e.message);
    } finally {
      btn.disabled = false;
      btn.textContent = '↻ 更新';
    }
  });

  on('batch-reset', () => batch('batch-reset', 'batch_reset', '届いた資材を一括確認する',
    (n) => `${n} 件の資材到着を確認し、表示を元に戻しますか？`,
    (r) => `${r.done} 件をリセットしました`, '元に戻す'));

  on('batch-ship', () => batch('batch-ship', 'batch_ship', 'まとめて発送済みにする',
    (n) => `このラインの未発送品 ${n} 件を、まとめて発送済みにしますか？`,
    (r) => `${r.done} 件を発送済みにしました`, '発送済みにする'));
}

/**
 * 一括(届いた資材を一括確認 / 表示中のラインを全て発送済みに)。
 *
 * **訊いたときに画面に出ていた行だけを動かす。** 以前は押した時点のサーバの状態で
 * 選び直していたので、「3 件を〜しますか？」に OK したあとに取り込みで増えた看板
 * まで動いた。訊いた行と版(`[{mgmt_no, rev}]`)を送り、サーバは版が同じ行だけを
 * 動かして、飛ばした行を返す。
 */
async function batch(path, flag, action, question, done, okLabel) {
  if (busy || acting) {
    warn('ほかの操作を送っています。終わってから、もう一度押してください。');
    return;
  }
  acting = true;
  try {
    const nos = [...rowsByNo.values()].filter((r) => r[flag]).map((r) => r.mgmt_no);
    if (!(await confirmComments(nos, action))) return;
    // 小窓のあとに描き直されていれば、その盤で数え直して訊く
    const items = [...rowsByNo.values()].filter((r) => r[flag])
      .map((r) => ({ mgmt_no: String(r.mgmt_no), rev: r.rev }));
    if (!items.length) { warn('対象の看板がもうありません(ほかの端末が先に動かしました)。'); return; }
    if (!(await ask(question(items.length), { ok: okLabel, cancel: 'やめる' }))) return;
    const r = await send(`/api/board/${path}`, { line, items }, action);
    if (r) {
      ok(done(r));
      if (r.skipped && r.skipped.length) {
        warn(`${r.skipped.length} 件は、確かめたあとに状態が変わったので動かしませんでした`
          + `(管理番号 ${r.skipped.join('、')})。いまの盤を見てから、必要なら押し直してください。`);
      }
    }
  } finally {
    acting = false;
    settle();
  }
}

/** 送って、返ってきた盤面で描き直す。断られたときも描き直す */
async function send(path, body, action = '押す', tries = 0) {
  busy = true;
  actionEpoch += 1;
  const seq = nextSeq();
  try {
    const r = await api.post(path, body);
    applyPayload(r, seq);
    return r;
  } catch (e) {
    // サーバは断るときも更新後の盤面を一緒に返す。押す前の状態に
    // 戻さず、**いま本当にどうなっているか**を出す
    applyPayload(e.body, seq);
    if (e.code === 'unread_comments' && tries < 3) {
      // 届いたばかりの相手のコメントがあった(画面にまだ出ていなかった)。見せてから押し直す
      busy = false;
      if (await confirmComments((e.body && e.body.unread_nos) || [], action)) {
        return send(path, body, action, tries + 1);
      }
      return null;
    }
    if (e.code === 'cancelled_while_shipping') {
      // 画面が古くて、赤なし・緑ありに気付かずに押した。確かめてもらう
      const a = alerts.find((x) => x.line === body.line && x.mgmt_no === body.mgmt_no);
      if (a && a.can_acknowledge) { busy = false; await acknowledge(a, true); return null; }
      warn(e.message);
    } else if (e.status === 409) warn(e.message);
    else if (e.status === 422 || e.status === 403 || e.status === 400) warn(e.message);
    else bad(e.message);
    return null;
  } finally {
    busy = false;
    settle();
  }
}

function on(id, fn) {
  const el = document.getElementById(id);
  if (el) el.addEventListener('click', fn);
}

// ------------------------------------------------------------------
// ライン切り替え
// ------------------------------------------------------------------
function wireTabs() {
  const tabs = document.getElementById('line-tabs');
  if (!tabs) return;
  tabs.addEventListener('click', (ev) => {
    const tab = ev.target.closest('.tab');
    if (!tab) return;
    // 送っている最中は、終わってから切り替える(以前は黙って捨てていた)
    if (busy || acting) {
      pendingTab = tab;
      ok(`送り終えたら ${tab.textContent.trim()} に切り替えます`);
      return;
    }
    switchTab(tab);
  });
}

/**
 * 「⇄ 現場モードへ」など。権限のあるほかのモードへ切り替える。
 *
 * **デスクトップ版は、その場で切り替わる**(外枠が Python だけを立て直す。書き戻しを
 * 済ませてから)。設定の奥まで行かなくてよい。ブラウザ版はモードがポートに結びついて
 * いるので、次に開いたときから。
 */
function wireModeSwitch() {
  document.querySelectorAll('[data-switch-mode]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const mode = btn.dataset.switchMode;
      const label = btn.dataset.label;
      btn.disabled = true;
      try {
        const r = await api.post('/api/mode', { mode });
        if (desktop.isHosted) {
          warn(`${label}に切り替えています…(書き戻しを済ませてから開き直します)`);
          await desktop.restartApp();
          return;
        }
        ok(r.message || `次にアプリを開いたときから${label}になります。`);
      } catch (e) {
        bad(e.message);
      } finally {
        btn.disabled = false;
      }
    });
  });
}

async function switchTab(tab) {
  if (!tab || !tab.isConnected) return;
  line = tab.dataset.line;
  document.querySelectorAll('#line-tabs .tab').forEach((t) => {
    t.setAttribute('aria-selected', String(t === tab));
  });
  // 新しいラインの盤が届くまで、前のラインの盤は押せない(wireBoard が断る)
  const host = document.getElementById('board');
  if (host && host.dataset.line !== line) host.setAttribute('aria-busy', 'true');
  await reload();
  loadReports();
}

/**
 * いま選んでいるラインの盤を取り直す。描けたら true。
 *
 * **返事が届いたときに、頼んだときと同じラインを選んでいる・そのあいだに押されて
 * いない、ときだけ描く。** 押した返事(新しい盤)を、その前に頼んだ読み直しの返事
 * (古い盤)で上書きしない。
 */
async function reload() {
  const want = line;
  const epoch = actionEpoch;
  const seq = nextSeq();
  try {
    const r = await api.get(withLine('/api/board', want));
    if (want !== line) return false;
    if (epoch !== actionEpoch || busy) return false;   // 押した返事のほうが新しい
    return applyPayload(r, seq);
  } catch (e) {
    if (want === line) bad(e.message);
    return false;
  }
}

// ------------------------------------------------------------------
// 印刷
// ------------------------------------------------------------------
let reportSeq = 0;
let reportTimer = null;

/** 印刷ボタンの数を少し後に読み直す(続けて押したときは最後の 1 回だけ) */
function scheduleReports() {
  if (reportTimer) clearTimeout(reportTimer);
  reportTimer = setTimeout(() => { reportTimer = null; loadReports(); }, 250);
}

async function loadReports() {
  const host = document.getElementById('reports');
  if (!host) return;
  const want = line;
  const mine = ++reportSeq;
  try {
    const r = await api.get(withLine('/api/report/available', want));
    if (mine !== reportSeq || want !== line) return;   // もっと新しく頼んだ / ラインが変わった
    host.innerHTML = '';
    for (const rep of r.reports) {
      const a = document.createElement('a');
      a.className = 'btn btn--sm';
      a.href = `${rep.url}&t=${encodeURIComponent(window.APP.token)}`;
      a.target = '_blank';
      a.rel = 'noopener';
      a.dataset.title = rep.label;   // デスクトップ版の帳票の窓の題(desktop.js)
      a.innerHTML = `🖨 ${rep.label} <span class="count">${rep.count}</span>`;
      if (!rep.count) {
        // 0 件でも押せるようにしておく(「無い」ことを確かめたい場面がある)
        a.title = '印刷する明細はありません';
        a.style.opacity = '.6';
      }
      host.appendChild(a);
    }
  } catch (e) {
    if (mine === reportSeq) host.innerHTML = '';
  }
}

// ------------------------------------------------------------------
// 自動更新
// ------------------------------------------------------------------
// 他の端末(倉庫や別の現場)が動かした結果を、押さなくても反映する。
// tkinter 版の `refresh_interval_sec` と同じ役目。
//
// **VBA 版は画面をダブルクリックしないと更新されなかった。** 押す人と
// 押さない人が出て、押し忘れた端末だけ古い盤を見ていた ── ここは
// 誰も押さなくても追いつくようにする。
//
// **変わっていなければ描き直さない。** 描き直すとホバー中のツールチップが
// 消え、押しかけたボタンが作り直される。
//
// **重ねて回さない。** 前の回の返事が遅れているあいだに次の回を始めると、遅れた
// 返事が新しい盤を上書きした。**描けたときだけ「見た」ことにする**(`lastToken`)
// ── 読み直しに失敗したのに見たことにすると、次に何かが変わるまで古い盤のままだった。
function startPolling() {
  const ms = window.APP.boardPollMs || 5000;
  if (poll) clearInterval(poll);

  let ticking = false;
  const tick = async () => {
    if (ticking || busy || acting || document.hidden) return;
    ticking = true;
    try {
      const s = await api.get('/api/status');
      setPending(s.pending, s.failures);
      setUndelivered('undelivered' in s ? s.undelivered : s.pending, s.undelivered_since,
                     s.undelivered_why, s.undelivered_events);
      if ('draft_scope' in s) setDraftScope(s.draft_scope);
      if ('dropped' in s) setDropped(s.dropped);
      setOpenTerminals(s.presence);
      setFreshness(s.import_age_sec, s.import_stale, s.last_import_at, s.import_problem);
      if ('closed_day' in s) setClosedDay(s.closed_day);
      if (s.token !== lastToken) {
        if (!lastToken) lastToken = s.token;
        else if (!busy && !acting && await reload()) lastToken = s.token;
      }
    } catch (e) { /* 接続断は health.js が帯で知らせる */ }
    finally { ticking = false; }
  };

  // **1 回目は待たない。** 開いた直後の数秒だけ「誰も開いていない」に
  // 見えると、身構えるための表示として意味をなさない
  tick();
  poll = setInterval(tick, ms);

  // **画面に戻ってきたら、待たずに 1 回取り直す。**
  //
  // 隠れているあいだは上の tick が何もしない。そのうえブラウザは裏の
  // タブの setInterval を間引く(Chrome は 5 分隠れると 1 分に 1 回まで
  // 落とす)ので、戻ってきた直後にそのまま待たせると、**最大 1 分ほど
  // 古い盤を見せてしまう** ── 見ている人には「更新されない」に見える。
  const catchUp = () => { if (!document.hidden) tick(); };
  document.addEventListener('visibilitychange', catchUp);
  window.addEventListener('focus', catchUp);
  window.addEventListener('pageshow', catchUp);
  // PC のスリープ明け・凍結が解けたとき(app.js が気付いて知らせる)。
  // 見えたままスリープしたタブには visibilitychange が来ない
  window.addEventListener('app-resumed', catchUp);
}

// 共有へ届いていないもの。共有フォルダが見えない間に押した発注・発送・コメントは、この端末に
// 預かったまま。以前は帯の「未送信 N」だけで、相手(倉庫・現場)に届いていないことが分からなかった。
// つながると自動で送る(書き戻しが数秒ごとに確かめる)ので、押し直しは要らない。
// **送っていないコメントも数える**(以前は看板の状態だけで、コメントが届いていなくても
// 帯が出なかった)。看板履歴(集計の記録)だけが残っているときは、そう添える
function setUndelivered(count, since, why, events) {
  const el = document.getElementById('undelivered');
  if (!el) return;
  if (count && since) {
    el.hidden = false;
    el.textContent = `⚠ ${count} 件がまだ共有に届いていません(${why || '共有DBに届きません'}。${since.slice(5, 16)} から)。`
      + 'この端末に預かっているので、押し直さなくてかまいません。つながると自動で送ります。'
      + 'それまで相手(倉庫・現場)の画面には出ません。'
      + (events ? `(集計の記録 ${events} 件も送っていません)` : '');
    return;
  }
  if (events) {
    el.hidden = false;
    el.textContent = `⚠ 集計の記録(看板履歴)${events} 件をまだ送れていません。`
      + 'この端末に預かっていて、届くようになったら自動で送ります(看板の状態とコメントは届いています)。';
    return;
  }
  el.hidden = true;
}

// 届かなかった操作(発注・発送など)。理由は 3 つ(`reason`):
// ・removed … マスタ管理で消された(入れ替わった)看板への操作。消せるのは共有DBで発注・発送・
//   注文中でない看板だけだが、ほかの端末が押してまだ送っていない操作は消す端末から見えない
// ・conflict … ほかの端末が先に同じ看板を操作していた(古い盤のまま押した)。書き戻しは押した
//   ときに見えていた値の行にだけ書くので、送らずに下ろした(相手の発送・発注を消さない)
// ・switched … 接続先(共有DB)を変えた。前の接続先宛ての操作・コメントを新しい接続先へは送らない
// 黙っていると、押した人は届いたと思ったままになる。「わかった」で閉じる(この端末に覚えている)
function setDropped(list) {
  const el = document.getElementById('dropped');
  const text = document.getElementById('dropped-text');
  if (!el || !text) return;
  const notes = Array.isArray(list) ? list : [];
  if (!notes.length) { el.hidden = true; return; }
  const describe = (n, withTime) => {
    const what = [n.material, n.size].filter(Boolean).join(' ');
    return `${n.label || n.line} ${n.mgmt_no}番${what ? `(${what})` : ''}の${n.what}`
      + (withTime && n.at ? `(${String(n.at).slice(5, 16)})` : '');
  };
  const removed = notes.filter((n) => n.reason !== 'conflict' && n.reason !== 'switched').map((n) => describe(n, true));
  const conflict = notes.filter((n) => n.reason === 'conflict').map((n) => describe(n, false));
  const switched = notes.filter((n) => n.reason === 'switched').map((n) => describe(n, true));
  const parts = [];
  if (switched.length) {
    parts.push(`⚠ 接続先(共有DB)を変えたので、前の接続先へ送れていなかった${switched.join('、')}は`
      + '新しい接続先へは送りませんでした。要るなら、いまの盤で押し直す・書き直してください。');
  }
  if (conflict.length) {
    parts.push(`⚠ ほかの端末が先に操作していたので、${conflict.join('、')}は送りませんでした。`
      + '盤を見直して、要ればもう一度押してください。');
  }
  if (removed.length) {
    parts.push(`⚠ マスタ管理で消された看板への操作は届きませんでした: ${removed.join('、')}。`
      + '倉庫・現場には出ていません。必要なら看板を足し直してから押し直してください。');
  }
  text.textContent = parts.join(' ');
  el.hidden = false;
}

function wireDropped() {
  document.getElementById('dropped-ok')?.addEventListener('click', async () => {
    try {
      const r = await api.post('/api/dropped/clear', {});
      setDropped(r.dropped);
    } catch (e) { /* 閉じられなくても次の確かめでまた出るだけ */ }
  });
}

// 取り込みが止まっていないか(帯の「最終取り込み」)
//
// **自動更新は、動かなくなったことが見えて初めて信用できる。** 共有
// フォルダが落ちていると、画面は元気に動いているのに中身だけ古いまま
// になる ── VBA 版の「更新できていないのに気付かない」と同じ形。
// 取り込めていない時間が延びたら、そう言う。
// 土曜・日曜・祝日の「業者に注文できない日です」(案内だけ。発注は止めない)。日付はサーバ
// (この端末の時計)が決める。開いたままでも、日付が変われば次の確かめで出し直す・消す
function setClosedDay(text) {
  const el = document.getElementById('closed-day');
  if (!el) return;
  if (el.textContent !== (text || '')) el.textContent = text || '';
  el.hidden = !text;
}

function setFreshness(ageSec, stale, at, problem) {
  const slot = document.getElementById('rb-fresh-slot');
  const el = document.getElementById('rb-fresh');
  if (!slot || !el) return;

  if (!stale) { slot.hidden = true; return; }
  slot.hidden = false;
  const min = Math.floor((ageSec || 0) / 60);
  el.textContent = min >= 1 ? `${min} 分前` : 'まだ一度も';
  el.title = at
    ? `共有DBから取り込めていません。盤は ${at} に取り込んだときのままです。共有フォルダに届いているか確かめてください`
    : '共有DBからまだ一度も取り込めていません。共有フォルダに届いているか確かめてください';
  // 読めなかった表と理由(共有フォルダは見えていて、1 つの表だけ読めないこともある)
  if (problem) el.title += `\n読めなかったもの: ${problem}`;
}
