/*
  views/entry.js — 日報入力画面

  **業務の判断はサーバが持つ。** ここがやるのは3つだけ:
    1. 入力欄から値を集める
    2. サーバへ送る
    3. 返ってきたビューモデルを画面へ写す

  「CON が 0 なら単重は空」のような規則をここへ書かない ── 書いた瞬間、
  テストのある `logic/calculations.py` と分かれる。
*/

import { api, tokenUrl } from "../api.js";
import { openPage } from "../desktop.js";
import { lineLabel } from "../line_label.js";
import { toast, toastError } from "../toast.js";
import { beforeLeave, go, mayAsk, noteKept, onSaved, pageSignal, refresh } from "../nav.js";
import { paintRibbon, showShiftMoved } from "../ribbon.js";
import { paintOtherTerminal } from "../other_terminal.js";
import { playKey } from "../sound.js";
// 開閉と焦点の戻しは1か所に置く(作業者選択・全停入力と同じ作り)
import { open as openModal, close as closeModal } from "./modals.js";
// **打てるタブは1枚だけ。** 2枚に打つと、後から保存したほうで上書きされ、
// 先に打ったぶんが黙って消える(`tab_lock.js` に理由を書いてあります)
import * as tabLock from "../tab_lock.js";
import { confirmPush, watch as watchJob } from "../progress.js";

// 欄から離れてから送るまでの間合い(ms)。連続入力の途中で送らない
const SETTLE_MS = 120;

/*
  **欄ごとの間合い**(v4.24.0)。前は画面に1つだけで、ロット番号の7桁目を
  打った瞬間や次の欄から離れた瞬間に、**別の欄の「決まる値を決める」や
  ロット引きを取り消していました** ── 取り消された欄の値は、次に誰かが
  送るまでサーバに届きません。欄(と種類)ごとに持ちます。
*/
const settleTimers = new Map();

function later(key, fn) {
  clearTimeout(settleTimers.get(key));
  settleTimers.set(key, setTimeout(() => { settleTimers.delete(key); fn(); }, SETTLE_MS));
}

function stopTimers() {
  for (const timer of settleTimers.values()) clearTimeout(timer);
  settleTimers.clear();
}

/* ================================================================
   写した印 ── **誰が入れた開始時刻か**

   終了時刻を打つと、その値が次の行の開始時刻に入ります(`Same_Text`)。
   ところが写すだけで消さないので、**1行目を直の終わりの時刻に直すと、
   2行目には前の値が残ります**:

       1行目の終了 14:59 → 2行目の開始に 14:59 が入る
       1行目を 15:00 に直す → 引き継ぎは止まるが、14:59 は残ったまま

   消してよいのは**ツールが入れた値だけ**です。人が打った値は、何が
   あっても消しません。見分けるために、写した行をここに覚えておいて
   毎回サーバへ添えます ── **消すかどうかを決めるのはサーバ**
   (`logic/navigation.carry_decision`)で、こちらは「まだ誰も触って
   いない」という事実を運ぶだけです。

   人がその欄を打った時点で印を落とします。画面を開き直しても落ちます
   ── そのときは「人が打った値」として扱われ、消えません。**迷ったら
   消さないほうへ倒します。**
   ================================================================ */
const carried = new Set();

// 最後に描いた紙。**変わったら印は全部捨てます** ── 行番号は紙ごとの
// 番号なので、ページを切り替えたあとも持っていると、**別の紙の2行目**を
// ツールが入れた値だと思い込みます
let carriedSheet = "";

/*
  **打った順番。** 欄に打つたびに1つ進め、その欄に覚えます(`data-edit-at`)。
  サーバへ頼んだときの番号と比べて、**頼んだあとに打った欄は、返ってきた値で
  書き換えません。** 時の欄に「18」と打ち終えて分へ移った直後に、「1」の
  ときに頼んだ答えが返って「1」へ戻っていた(打った値が黙って消える)。
*/
let editSeq = 0;
function touched(el) { if (el) el.dataset.editAt = String(++editSeq); }

/*
  **打ちかけがあるかは、中身で見る**(v4.24.0)。

  前は「打った回数」と「書けた回数」を比べていました。打った(`input`)ときしか
  数えないので、**✕ で行を空にした・ダブルクリックで時刻を入れた・etc の印を
  押した・理由を書いた・昼稼働を付けた・上の行と同じ・作業者を選んだ**は、
  どれも「打っていない」扱いでした ── 移る前に置かれず、黙って消えていました
  (打った値が勝手に戻ることがありました)。ほかにも同じ処理をしている箇所が
  あると思われるので、数えるのをやめて、**最後に書けた中身と、いまの中身を
  比べます。** 欄を書き換える道が増えても、ここは直さずに済みます。
*/
let lastSavedSnap = "";

/** 画面の中身(写した印・画面のキーは含めない ── 打った値だけ)。 */
function snap() {
  const { rows, header, checks, day_shift: dayShift } = collect();
  return JSON.stringify({ rows, header, checks, dayShift });
}

const unsaved = () => snap() !== lastSavedSnap;

/** いまの中身を「書いたもの」にする。済んだ操作のあと、移る前に呼ぶ(`nav.markSaved`)。 */
function markSaved() { lastSavedSnap = snap(); }

/**
 * 書けた応答のあと。**送ったあとに誰も触っていなければ**、塗り終えた画面が
 * そのまま書いた中身です(サーバは決めた値ごと書いて、同じものを返す)。
 * 触っていれば、送った中身までが書けたもの。
 *
 * `typed` は**塗る前に**見ておく(塗ると、塗った欄も「動いた」に数えるので)。
 */
function noteSaved(sentSnap, typed) {
  lastSavedSnap = typed ? sentSnap : snap();
}

/*
  **描いた回数**(v4.24.0)。画面を引き直す(`start()`)たびに1つ進めます。

  モジュールは画面を引き直しても読み直されないので、前の画面で出した要求の
  答えが、**引き直したあとの新しい画面へ塗られていました**(前のページの12行が
  新しいページに出て、自動保存がそれを書く)。答えが返ったときに、頼んだときの
  回と違えば捨てます。画面を出るときは要求そのものも取り消します(`pageSignal`)。
*/
let gen = 0;
const live = (mine) => mine === gen;

/*
  **日報入力の表がいま画面にあるか**(v4.40.3)。画面を出たあとに走った後始末が、ほかの画面の上で
  中身を集めると**空の12行**になります。それを保存として送ると、置いたばかりの打ちかけを空で
  上書きしていました(欄を離れた答えを待つうちに「記録を見る」へ移ったとき)。表の無い所からは送らない。
*/
const onScreen = () => Boolean(document.getElementById("grid-body"));

/** 画面の中身を送る要求。**画面を出たら取り消す**(`api.post` の `signal`)。 */
function send(path, data, options = {}) {
  return api.post(path, data, { ...options, signal: pageSignal() });
}

/*
  **保存は1本ずつ、送る瞬間の中身で。**

  自動保存は欄を離れた答えのあとに走り、そのときの中身(打ちかけの「A110」)を
  持って出ます。続けて閉じる前の保存(「A1100-O」)が出ると、2本が同時に
  サーバへ着き、**古いほうがあとに書かれて**新しい中身を上書きすることが
  ありました。保存はここで1列に並べ、中身は順番が来たときに集めます。
*/
let saveChain = Promise.resolve();
function inOrder(send) {
  const run = saveChain.then(send, send);
  saveChain = run.catch(() => {});
  return run;
}

/** 写した印を落とす(人が触った / 行を空にした)。 */
function forgetCarried(row) {
  carried.delete(Number(row));
}

// 欄には `<input>` と `<select>`(合紙・停止理由の記号)がある
function inputs() {
  return [...document.querySelectorAll("#grid-body [data-family]")];
}

/* ================================================================
   入力制限 (VBA `LOT*_KeyPress` + `MoveText` の入口側)

   **規則はサーバが決める。** どの欄に何が打てて、何文字で次へ行くかは
   `nippou/logic/input_rules.py` が持っていて、欄の属性として降りてくる:

       data-charset     digits / alnum_upper / any
       maxlength        打てる上限(短い欄だけ)
       data-advance-at  この長さまで入ったら次の欄へ
       data-next        飛び先のファミリ

   ここは属性のとおりに振る舞うだけ ── 「開始時は2桁」をここに書くと、
   同じ規則が Python と2か所に分かれる。

   **これは親切であって関門ではない。** 貼り付け・IME・古いブラウザは
   通り抜けるので、欄を離れたときのサーバ側の判定(`move_text` が数字で
   ない欄を空にする)は今までどおり効かせる。
   ================================================================ */

/**
 * 打たれた文字を、その欄の形へ直す。**弾く前に直す。**
 *
 * 全角で打たれた `Ｎ７１３１Ｔ０` を `N7131T0` にします ── IME が全角の
 * ままだった、貼り付けた元が全角だった、はどちらも現場で起きます。
 * 弾いてしまうと「打てているのに入らない」になるので、直せるものは
 * 直して受けます(サーバ側の `input_rules.normalize` と同じ考え方)。
 */
function fold(charset, text) {
  if (charset !== "alnum_upper" && charset !== "digits") return text;
  return text.normalize("NFKC");
}

/** その文字を打ってよいか。`charset` はサーバが付けた印。 */
function allowed(charset, ch) {
  if (charset === "digits") return /[0-9.\-]/.test(ch);
  if (charset === "alnum_upper") return /[0-9A-Za-z]/.test(ch);
  return true;
}

/*
  LOTNO は、**欄を離れなくても引きます。**

  以前は欄から離れたとき(blur)だけ引いていました。打っている途中に
  共有ファイルを7回読みに行かせないためです。ところが現場の打ちかたは
  「LOTNOを打って、そのまま画面を見る」で、**離れるまで何も出ません** ──
  離れないかぎり材・調質も入らないので、打ったのに空のままに見えます。

  VBA は `LOT*_Change` で、**7桁そろった時点**で引いていました。そこへ
  戻します。読みに行くのは7桁ちょうどのときだけなので、1〜6桁を打って
  いるあいだは一度も行きません(打ち終わりの1回だけ)。

  同じ番号で二度引かないよう、最後に引いたものを覚えておきます ──
  覚えないと、8桁目を打って消すたびに引き直します。
*/
const LOT_LENGTH = 7;
const lastLookedUp = new Map();     // 行 → 最後に引いたロット番号

function maybeLookup(el) {
  if (el.dataset.family !== "LOT") return false;
  const row = Number(el.dataset.row) || 0;
  const value = String(el.value || "").trim();
  if (value.length !== LOT_LENGTH) {
    // 7桁から外れたら覚えを捨てる。打ち直したら引き直せるように
    if (lastLookedUp.get(row) !== value) lastLookedUp.delete(row);
    return false;
  }
  if (lastLookedUp.get(row) === value) return false;
  lastLookedUp.set(row, value);
  later(`lot:${row}`, () => lookupLot(row));
  return true;
}

function wireLimits(el) {
  const charset = el.dataset.charset;
  if (!charset || charset === "any") return;

  // 打った瞬間に弾く。**打ててしまってから消すと、何が悪かったのか
  // 分からない**(VBA は KeyPress で弾いていた)
  el.addEventListener("beforeinput", (event) => {
    if (!event.data) return;                 // 削除・変換確定は触らない
    // **全角で打たれたものは弾かない。** 直せる形なら通して、下の
    // `input` で半角へ直す(`fold`)── 弾くと打ち直しになる
    for (const ch of fold(charset, event.data)) {
      if (!allowed(charset, ch)) { event.preventDefault(); return; }
    }
  });

  /** 欄の中身を、その欄の形へ直す。**変換が終わってから呼ぶ。** */
  function tidy() {
    let text = fold(charset, el.value);
    if (charset === "alnum_upper") text = text.toUpperCase();
    const kept = [...text].filter((ch) => allowed(charset, ch)).join("");
    if (kept !== el.value) {
      const at = el.selectionStart;
      el.value = kept;
      try { el.setSelectionRange(at, at); } catch { /* select 等 */ }
    }
  }

  // 貼り付け・IME はここまで来る。**全角→半角と大文字へ直すのもここ**
  el.addEventListener("input", (event) => {
    // 【変換中は触らない】
    // IME で打っているあいだも `input` は飛んできます。そこで
    // `el.value` を書き換えると**変換そのものを壊します** ── 打った
    // かなが消える、候補の窓が欄から外れた場所に出たまま残る、確定
    // しても打ち直しになる。「予測変換がおかしい」と言われていたのは
    // ここでした。確定を待ってから(`compositionend`)まとめて直します。
    if (event.isComposing) return;
    touched(el);
    // **その欄は人が打った。** 写した印を落とす ── 以後、ツールは
    // この行の開始時刻を消しません
    if (el.dataset.family === "KZ" || el.dataset.family === "KH") {
      forgetCarried(el.dataset.row);
    }
    tidy();
    advance(el);
    maybeLookup(el);
  });

  // 変換が確定した。ここで初めて直す ── かな・漢字は
  // `allowed()` を通らないので、確定した瞬間に落ちます
  el.addEventListener("compositionend", () => {
    touched(el);
    tidy();
    advance(el);
    maybeLookup(el);
  });
}

/**
 * 選ぶ欄を、**触っただけで変わらない**ようにする。
 *
 * 【停止理由が勝手に入っていた】
 * 12行の表は横にも縦にも長いので、指は一日じゅうこの上を滑ります。
 * その途中に停止理由の選ぶ欄があり、
 *
 *   ・欄の上でホイールを回すと、**画面ではなく中身が動く**
 *   ・矢印キーで隣の行へ行こうとすると、開いていなくても選び直る
 *
 * ── どちらも「触ってしまった」だけで、止まってもいない分が停止として
 * 集計・グラフ・CSVまで通ります。**打っていないものが入るのが、いちばん
 * 直しにくい間違い**です(打ち間違いと違って、見直しても気づけない)。
 *
 * そこで、**開いてから選んだときだけ**変えます。ホイールは画面のほうへ
 * 通し、Esc と Delete は「(停止なし)」へ戻す道にします。
 */
function guardSelect(el) {
  if (!el.dataset.nowheel) return;

  // ホイールは画面を送るもの。**欄の中身を送るものではない**
  el.addEventListener("wheel", (event) => {
    if (document.activeElement !== el) return;    // 開いていなければ素通し
    event.preventDefault();                       // 中身は動かさない
    window.scrollBy(0, event.deltaY);             // 画面は動かす
  }, { passive: false });

  el.addEventListener("keydown", (event) => {
    // **消す道を用意する。** 間違えて入れてしまったとき、一覧を開いて
    // 先頭を探させない ── その場で Delete を押せば空に戻る
    if (event.key === "Delete" || event.key === "Backspace") {
      if (!el.value) return;
      event.preventDefault();
      el.value = "";
      el.dispatchEvent(new Event("change", { bubbles: true }));
    }
  });
}

/**
 * 決まった長さまで入ったら、次の欄へ飛ぶ (VBA `MoveText` の `Mcount`)。
 *
 * 開始時・開始分・終了時・終了分は2文字、作業人数は1文字、停止時間は
 * 3文字。「08」「50」と打てば指を動かさずに次へ進める ── これが
 * 現場の速さの source なので、落とすと入力が目に見えて遅くなる。
 */
function advance(el) {
  const at = Number(el.dataset.advanceAt || 0);
  const next = el.dataset.next;
  if (!at || !next) return;
  if (el.value.length !== at) return;
  const target = document.getElementById(`${next}${el.dataset.row}`);
  if (!target) return;
  // **自動で進んだ時刻を覚える。** 2桁打って進んだ直後に、押し癖の Enter が
  // 来ると1つ飛ばしてしまうので、その1回だけ見送ります(`moveByEnter`)
  // (`performance.now()` で覚える ── 壁の時計は合わせ直しで後ろへ飛ぶと、
  // ずっとあとの Enter まで「進んだ直後」に見える)
  target.dataset.autoArrived = String(performance.now());
  revealStop(target);
  target.focus();
}

/* ================================================================
   作業停止①〜⑤ ── **表には1組ずつ出す**(v4.24.0)

     作業停止を5つまで入力できるようにしたい / 入力欄を広げすぎないように

   10欄を横に並べると表が横に流れるので、見出しの ①〜⑤ で出す組を
   切り替えます(`table.grid[data-stop-show]` と CSS)。隠れている組の欄も
   表の中にあり、集めて保存します。

   ・打って次の組へ進む(3桁で自動・Enter)と、その組を出す(`revealStop`)
   ・記号を空のまま Enter を押したら、残りの組は飛ばして枚数へ
   ・右の「停止」の欄に、どの組に入っているか(押すとその組へ)と合計の分
   ================================================================ */
/*
  作業停止①〜⑤の (記号, 時間) の欄の組と印。**組はサーバの `constants.STOP_SLOTS` の1か所**で、
  `entry.html` が JSON で渡します(前はここにも同じ組を書いていて、組を変えると画面だけ古いまま動いた)。
  このモジュールは日報入力の画面に入ったときに読まれるので、そのとき JSON はもうあります。
*/
const STOP_SEED = (() => {
  try {
    return JSON.parse(document.getElementById("entry-stop-slots")?.textContent || "null") || {};
  } catch (err) {
    console.warn("[entry] 作業停止の組を読めません:", err);
    return {};
  }
})();
const STOP_SLOTS = STOP_SEED.slots || [];
const STOP_MARKS = STOP_SEED.marks || [];
const STOP_SLOT_OF = Object.fromEntries(
  STOP_SLOTS.flatMap((pair, i) => pair.map((family) => [family, i + 1])));
const STOP_CODES = new Set(STOP_SLOTS.map(([code]) => code));

function gridTable() { return document.querySelector("table.grid"); }

function showStopSlot(no) {
  const table = gridTable();
  if (!table || !no) return;
  table.dataset.stopShow = String(no);
  for (const btn of table.querySelectorAll("[data-stop-to]")) {
    btn.setAttribute("aria-pressed", String(Number(btn.dataset.stopTo) === no));
  }
  paintStopSums();
}

/** その欄の組が隠れていれば出す(隠れた欄には焦点が入らない) */
function revealStop(el) {
  const no = STOP_SLOT_OF[el?.dataset?.family || ""];
  const table = gridTable();
  if (no && table && table.dataset.stopShow !== String(no)) showStopSlot(no);
}

/** 行ごとの「停止」の欄(どの組に入っているか・合計の分)と、見出しの印 */
function paintStopSums() {
  const table = gridTable();
  if (!table) return;
  const shown = Number(table.dataset.stopShow || 1);
  const used = new Set();
  for (const cell of table.querySelectorAll("[data-stopsum-row]")) {
    const row = cell.dataset.stopsumRow;
    let minutes = 0;
    const parts = [];
    STOP_SLOTS.forEach(([code, time], i) => {
      const c = (document.getElementById(`${code}${row}`)?.value || "").trim();
      const t = (document.getElementById(`${time}${row}`)?.value || "").trim();
      if (!c && !t) return;
      used.add(i + 1);
      const n = Number(t);
      if (t && !Number.isNaN(n)) minutes += n;
      const mark = STOP_MARKS[i] || String(i + 1);
      parts.push(`<button type="button" class="stopsum__b${i + 1 === shown ? " is-shown" : ""}"`
        + ` data-stop-jump="${i + 1}" data-row="${row}" tabindex="-1"`
        + ` title="作業停止${mark}: ${c || "(記号なし)"} ${t ? `${t}分` : ""}">${mark}</button>`);
    });
    cell.innerHTML = parts.length
      ? parts.join("") + `<span class="stopsum__min">${minutes ? `${minutes}分` : ""}</span>` : "";
  }
  for (const btn of table.querySelectorAll("[data-stop-to]")) {
    btn.classList.toggle("has-stop", used.has(Number(btn.dataset.stopTo)));
  }
}

/* ================================================================
   Enter で次の欄・Shift+Enter で前の欄 (v4.7.0)

   **行き先はサーバが決めます**(`logic/input_shortcuts.enter_targets` が
   `data-enter-next` / `data-enter-prev` として欄に付ける)。2桁で次へ飛ぶ
   のと同じ道を通り、行の最後の次は次の行のロット№です。

   打てない欄(読み取りのみ・使えない)は飛ばして、その先へ進みます。
   ================================================================ */
// 自動で進んだあと、この時間のうちに来た Enter は1回だけ見送る(ms)
const AUTO_ENTER_GRACE_MS = 800;

function enterStep(el, back) {
  const family = back ? el.dataset.enterPrev : el.dataset.enterNext;
  const shift = Number(back ? el.dataset.enterPrevRow : el.dataset.enterNextRow) || 0;
  if (!family) return null;
  return document.getElementById(`${family}${Number(el.dataset.row) + shift}`);
}

function moveByEnter(el, back) {
  // **押し癖の Enter で1つ飛ばさない。** 2桁で自動で進んだ直後の空の欄は、
  // 1回だけ見送る(もう1回押せば進む)
  const arrived = el.dataset.autoArrived ? Number(el.dataset.autoArrived) : null;
  delete el.dataset.autoArrived;
  if (!back && !el.value && arrived !== null
      && performance.now() - arrived < AUTO_ENTER_GRACE_MS) {
    return false;
  }
  let target = el;
  // **停止の記号を空のまま Enter → 残りの組は飛ばす**(5組を毎回くぐらせない)
  const skipStops = !back && STOP_CODES.has(el.dataset.family || "") && !el.value;
  // 打てない欄は飛ばす。**ぐるぐる回らないよう上限を置く**
  for (let i = 0; i < 40; i += 1) {
    target = enterStep(target, back);
    if (!target) return false;
    if (skipStops && STOP_SLOT_OF[target.dataset.family || ""]) continue;
    if (!target.disabled && !target.readOnly) {
      revealStop(target);
      target.focus();
      // Tab で入ったときと同じく中身を選ぶ(打てば置き換わる)
      if (target.tagName === "INPUT") target.select();
      return true;
    }
  }
  return false;
}

/* ================================================================
   入力の近道 (v4.7.0) ── **押した・離れたときだけ**値が入る

     枚数・包数のダブルクリック … 上の行と同じ(`copyAbove`)
     包数が空のまま離れた       … 1(サーバが `filled` で知らせる)
     終了の時/分の「直の終わり」 … その直の終わりの時刻(`stampShiftEnd`)

   どれも**決めるのはサーバ**(`logic/input_shortcuts`)。ここは送って、
   返ってきたとおりに塗り、入った欄を一瞬光らせるだけです。
   ================================================================ */

/** ツールが入れた欄を一瞬光らせる。**入ったことが目に見えるように。** */
function flash(row, families) {
  for (const family of families) {
    const el = document.getElementById(`${family}${row}`);
    if (!el) continue;
    el.classList.remove("is-filled");
    void el.offsetWidth;                 // もう一度光らせるため、いったん外す
    el.classList.add("is-filled");
    setTimeout(() => el.classList.remove("is-filled"), 1400);
  }
}

function paintFilled(filled) {
  if (!Array.isArray(filled)) return;
  for (const f of filled) {
    const el = document.getElementById(`${f.family}${f.row}`);
    // **入っていなければ光らせない。** 打っている欄は書き換えないので
    // (`paint`)、そのときは離れたときにもう一度入ります
    if (el && el.value === f.value) flash(f.row, [f.family]);
  }
}

/** 枚数・包数のダブルクリック ── 上の行と同じ枚数・包数。 */
async function copyAbove(input) {
  const row = Number(input.dataset.row);
  if (!row || input.readOnly || input.disabled) return;
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/state", {
      ...collect(), row, changed: "MAI", copy_above: { row },
    });
    if (!live(mine)) return;            // 引き直したあとの画面へは塗らない
    // 焦点のある欄も書き換える(いまダブルクリックした欄そのものなので)。
    // **頼んだあとに打った欄は別**(`since`)
    paint(body, { forceRow: row, since });
    const copied = body.copied;
    if (copied?.ok) {
      flash(row, Object.keys(copied.values || {}));
      toast(copied.message, "ok");
    } else if (copied?.message) {
      toast(copied.message, "warn");
    }
    if (body.weight_ask) await askWeight(body.weight_ask);
  } catch (err) {
    toastError(err);
  }
  if (live(mine)) maybeAutosave();
}

/* ---- 「直の終わり」── 終了の時/分に入っているあいだ、そのすぐ下に出す ---- */
let endChipRow = 0;
let endChipTimer = null;

function endChip() { return document.getElementById("shift-end-chip"); }

function showEndChip(input) {
  const chip = endChip();
  const text = document.getElementById("shift-end-text")?.textContent.trim();
  if (!chip || !text || input.readOnly || input.disabled) { hideEndChip(); return; }
  clearTimeout(endChipTimer);
  endChipRow = Number(input.dataset.row) || 0;
  chip.hidden = false;
  // 終了の「時」の欄の左下に置く(時・分のどちらに居ても同じ所)
  const anchor = document.getElementById(`SZ${endChipRow}`) || input;
  const at = anchor.getBoundingClientRect();
  const below = at.bottom + 3;
  const top = below + chip.offsetHeight + 8 <= window.innerHeight
    ? below : Math.max(8, at.top - chip.offsetHeight - 3);
  chip.style.left = `${Math.max(8, Math.min(at.left, window.innerWidth - chip.offsetWidth - 8))}px`;
  chip.style.top = `${top}px`;
}

function hideEndChip() {
  clearTimeout(endChipTimer);
  const chip = endChip();
  if (chip) chip.hidden = true;
  endChipRow = 0;
}

async function stampShiftEnd(row) {
  if (!row) return;
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/state", {
      ...collect(), row, changed: "SH", stamp: { row, which: "shift_end" },
    });
    if (!live(mine)) return;
    paint(body, { forceRow: row, since });
    if (body.stamp && !body.stamp.ok && body.stamp.message) {
      toast(body.stamp.message, "warn");
    } else if (body.stamp?.ok) {
      flash(row, ["SZ", "SH"]);
    }
    if (body.weight_ask) await askWeight(body.weight_ask);
  } catch (err) {
    toastError(err);
  }
  if (live(mine)) maybeAutosave();
}

/** 画面の入力内容をひとまとめにする。サーバへはこの形で送る。 */
function collect() {
  const rows = {};
  for (const el of inputs()) {
    const row = el.dataset.row;
    (rows[row] ||= {})[el.dataset.family] = el.value;
  }
  const header = {};
  for (const el of document.querySelectorAll("[data-header]")) {
    header[el.dataset.header] = el.value;
  }
  const checks = {};
  for (const el of document.querySelectorAll("[data-check]")) {
    checks[el.dataset.check] = el.checked;
  }
  // 理由は**行の値**。表の列には出していないので、別の欄から拾って
  // 行へ混ぜる(サーバから見れば他の欄と同じ `rows[行].reason`)
  for (const el of document.querySelectorAll("[data-reason]")) {
    (rows[el.dataset.reason] ||= {}).reason = el.value;
  }
  // 休憩の時刻も**行の値**(`rows[行].break_range`。v4.37.0)
  for (const el of document.querySelectorAll("[data-break]")) {
    (rows[el.dataset.break] ||= {}).break_range = el.value;
  }
  return {
    rows, header, checks,
    // ツールが入れた開始時刻が、まだ人に触られずに残っている行
    carried: [...carried],
    day_shift: document.getElementById("hd-day-shift")?.checked || false,
    // **この画面が自分を何の直だと思っているか。** 添えないと、開いたまま
    // 17:00 をまたいだことをサーバが見分けられません(`#sheet-key`)
    opened: openedKey(),
  };
}

/**
 * サーバが描いた「この画面の直」。**画面は自分で覚えません。**
 *
 * 覚えさせると、描かれたほうと覚えたほうが必ず食い違います ── 出どころは
 * `entry.html` の `#sheet-key` ただ1つで、`paint()` がそれも塗り替えます。
 */
function openedKey() {
  const el = document.getElementById("sheet-key");
  if (!el) return null;
  const loaded = Number(el.dataset.tabLoaded);
  return {
    report_date: el.dataset.openedDate || "",
    shift: el.dataset.openedShift || "",
    page: Number(el.dataset.openedPage || 1),
    // **ラインとページまで名乗る**(v4.24.0)。書き先がこの画面のページと違えば、
    // サーバは書きません(`entry.screen_mismatch`)。描いた時刻は、全停入力の
    // ように画面の外から同じページが書き直されたあとの古い画面を見分けるため
    line: el.dataset.openedLine || "",
    ...(Number.isFinite(loaded) && loaded > 0 ? { loaded } : {}),
  };
}

/**
 * サーバが返したビューモデルを画面へ写す。**判断はしない。**
 *
 * `forceRow` はその行だけ、焦点のある欄も書き換える。ロット番号から
 * 行を埋めたときに要る ── LOT を離れた指はたいてい次の欄(材・調質)に
 * 移っていて、そこを守ると**埋めたはずの値が1つだけ入らない。**
 * 打った値ではなくサーバが引いてきた値なので、上書きしてよい。
 */
function paint(view, { forceRow = 0, since = null } = {}) {
  if (!view) return;
  // **画面のページと書き先が違う、の断りには画面が付いていない**(v4.24.0)。
  // 塗ると、見るだけ・作業者の関門まで「無い」扱いで外れます
  if (view.page_moved && !view.rows) return;
  // **別の紙になったら、写した印は捨てる。** 行番号は紙ごとの番号です
  const sheet = `${view.report_date || ""}|${view.line || ""}|`
              + `${view.shift || ""}|${view.page || ""}`;
  if (sheet !== carriedSheet) {
    carried.clear();
    carriedSheet = sheet;
  }
  // **写した印はサーバの言うとおりに持ち直す。** 付いていない応答
  // (ロット引きなど、引き継ぎを通らない道)では触りません
  if (Array.isArray(view.carried)) {
    carried.clear();
    for (const row of view.carried) carried.add(Number(row));
  }
  // 頼んだあとに打った(書き換わった)欄は書き換えない(返ってきたのは打つ前の値の答え)
  const newer = (el) => since !== null && Number(el.dataset.editAt || 0) > since;
  for (const el of inputs()) {
    const next = view.rows?.[el.dataset.row]?.[el.dataset.family];
    if (next === undefined || next === el.value) continue;
    // 頼んだあとに打った欄は書き換えない(返ってきたのは打つ前の値の答え)
    if (since !== null && Number(el.dataset.editAt || 0) > since) continue;
    // 入力中の欄は書き換えない(カーソルが飛ぶ)
    const typing = el === document.activeElement;
    if (typing && Number(el.dataset.row) !== forceRow) continue;
    el.value = next;
    // **書き換えたことも「その欄が動いた」に数える。** これより前に頼んだ答えが
    // あとから着いても、いま入れた値を古い値へ戻さない(ロットで引いた材が、
    // 引く前に頼んだ答えで空へ戻っていた)
    touched(el);
  }
  // 作業者などの上の欄・チェックも同じ決まり(前は焦点のある欄しか守らず、
  // 打ち終えて離れた直後に着いた古い答えで戻っていた)
  for (const el of document.querySelectorAll("[data-header]")) {
    const next = view.header?.[el.dataset.header];
    if (next === undefined || next === el.value) continue;
    if (el === document.activeElement || newer(el)) continue;
    el.value = next;
    touched(el);
  }
  for (const el of document.querySelectorAll("[data-check]")) {
    const next = view.checks?.[el.dataset.check];
    if (next === undefined || next === el.checked) continue;
    if (newer(el)) continue;
    el.checked = next;
    touched(el);
  }
  paintStopSums();
  const lead = document.getElementById("page-lead");
  if (lead && view.page) {
    lead.textContent = `第${view.page}ページ / 全${view.page_count || 1}ページ`;
  }
  // **帯と「この画面の直」は毎回塗り直す。** サーバが描いたきりだと、
  // 開いたまま 17:00 をまたいだときに**画面が「1直」と言いながら
  // 2直へ書く**ことになります
  paintRibbon(view.ribbon);
  paintKey(view);
  paintSheet(view);
  paintFlow(view.flow);
  paintPrevShift(view.prev_shift);
  paintReadOnly(view);
  paintReason(view, since);
  paintBreak(view, since);
  paintMarks(view.marks);
  paintGMarks(view.g_marks);
  paintLot(view.lot);
  // 引き継ぎ(Same_Text)が起きたら、サーバが指した欄へ移る
  if (view.focus) document.getElementById(view.focus)?.focus();
  if (view.message) toast(view.message, "ok");
  paintTimeProblem(view.time_problem);
  paintBadRows(view.bad_rows);
  paintHandover(view.handover);
  paintShiftTimesNote(view.shift_times_note);
  paintLineNote(view.line_note);
  paintNeedsWorker(view);
  paintSheets(view.sheets);
  paintShiftFindings(view.shift_findings);
  paintPushMark(view.push_mark);
  paintPushButton(view);
  paintOtherTerminal(view.other_terminal);
  paintLotDuplicates(view.lot_duplicates);
  paintFilled(view.filled);
  // 「直の終わり」の時刻(**開いている直の**終わり)。直が変われば変わる
  if (typeof view.shift_end === "string") {
    const text = document.getElementById("shift-end-text");
    if (text) text.textContent = view.shift_end;
    if (!view.shift_end) hideEndChip();
  }
}

/**
 * 紙の束 ── **VBA の シートタブ に当たるもの。**
 *
 *     直終わりに保存が済み　次直が登録すると前直分はどうなりますか？
 *     消えるのですか？
 *
 * 消えません。並べるのは、**消えていないことを目で見せる**ためです ──
 * VBA はシートのタブが並んでいたので、発行すれば束に1枚増えて、
 * そこへ移ったことも、前の紙が残っていることも読めました。
 *
 * **並びも札の状態もサーバが決めます**(`logic/sheet_strip.py`)。
 * ここは写して、押されたら開くだけ。応答のたびに組み直すので、
 * 保存・次ページ発行・直の切り替わりが、そのまま束に出ます。
 */
function paintSheets(strip) {
  const box = document.getElementById("sheets");
  const row = document.getElementById("sheets-row");
  if (!box || !row) return;
  const sheets = strip?.sheets || [];
  box.hidden = !sheets.length;
  // **鍵も塗り直す。** 日付とラインは束が自分で持ちます ── 隣から
  // 拾うと、まだ入っていない時点で押されて空の紙が開きます
  if (strip?.report_date) box.dataset.sheetsDate = strip.report_date;
  if (strip?.line) box.dataset.sheetsLine = strip.line;
  const note = document.getElementById("sheets-note");
  if (note) note.textContent = strip?.summary || "";

  // **作り直します。** 札は多くて9枚(3直×3ページ)なので、差分を取る
  // よりまるごと組むほうが短く、食い違いも起きません
  row.textContent = "";
  for (const sheet of sheets) {
    const tab = document.createElement("button");
    tab.type = "button";
    tab.className = "sheets__tab" + (sheet.now ? " is-now" : "");
    tab.setAttribute("role", "listitem");
    tab.dataset.sheetShift = sheet.shift;
    tab.dataset.sheetPage = String(sheet.page);
    tab.dataset.sheetOpen = sheet.open_as || "";
    tab.title = sheet.note || "";
    tab.setAttribute("aria-label", sheet.note || sheet.label || "");
    if (sheet.now) tab.setAttribute("aria-current", "true");

    const label = document.createElement("b");
    label.className = "sheets__label";
    label.textContent = sheet.label || "";
    const mark = document.createElement("span");
    mark.className = `sheets__mark sheets__mark--${sheet.state || ""}`;
    mark.textContent = sheet.mark || "";
    tab.append(label, mark);
    row.append(tab);
  }
}

/**
 * 直の時間の出どころ ── **控えで動いているなら、そう言う。**
 *
 * 決めるのはサーバ(`logic/shift.shift_times_note`)。取り込めば消えます。
 */
function paintShiftTimesNote(text) {
  const box = document.getElementById("shift-times-note");
  if (!box) return;
  box.textContent = text || "";
  box.hidden = !text;
}

/**
 * この端末のラインを決めていない関門(`work_context.terminal_line_note`)。
 * 表を伏せるのは `paintNeedsWorker`(`needs_line`)、断るのはサーバです。
 */
function paintLineNote(text) {
  const box = document.getElementById("terminal-line-note");
  if (!box) return;
  const words = document.getElementById("terminal-line-text");
  if (words) words.textContent = text || "";
  box.hidden = !text;
}

/**
 * 前の直の始末 ── **押し忘れのまま次の直が進むのを止める関門。**
 *
 * 決めるのはサーバ(`logic/handover.decide`)。ここは出すだけです。
 *
 * **止まるのと、知らせるのは別です。** `blocked` は「この直はまだ
 * 1ページも打っていない」ときだけ立ちます ── 打ち始めた人を途中で
 * 止めないためです。`any_left` のほうは共有へ出るまで立ったままなので、
 * 打ち始めたあとも帯は残ります。
 */
function paintHandover(handover) {
  const box = document.getElementById("handover");
  if (!box) return;
  const left = !!handover?.any_left;
  box.hidden = !left;
  document.body.classList.toggle("handover-blocked", !!handover?.blocked);
  if (!left) return;

  // **主語。** 「前の直 9月12日 1直 のこと」── 下の帯(いまの直)と
  // 言い合っているように読まれないための札です(決めるのはサーバ)
  const about = document.getElementById("handover-about");
  if (about) about.textContent = handover.about || "";

  const text = document.getElementById("handover-text");
  if (text) text.textContent = handover.message || "";

  const list = document.getElementById("handover-list");
  if (list) {
    list.replaceChildren();
    for (const line of handover.problems || []) {
      const li = document.createElement("li");
      li.textContent = line;
      list.append(li);
    }
  }
  // 引き継いだあとに残る一行。**片付いたことにはしません**
  const notes = document.getElementById("handover-notes");
  if (notes) {
    notes.replaceChildren();
    for (const line of handover.notes || []) {
      const li = document.createElement("li");
      li.textContent = line;
      notes.append(li);
    }
  }
  const take = document.getElementById("handover-take");
  if (take) take.hidden = !(handover.actions || []).includes("take");
}

/**
 * 直の始まり ── **まず作業者を選ぶ。**
 *
 * 決めるのはサーバ(`view.needs_worker`)。作業者が空のあいだは12行の表と
 * 保存の並びを伏せ、作業者のカードだけを残します。
 *
 * **消すのではなく伏せます。** 消すと「何も無い画面」に見えますが、
 * 伏せてあるだけなら「まだ触れない」と読めます。
 *
 * 選んだ時点で `settle` がサーバへ行き、`needs_worker` が下りて
 * ここが呼ばれ直します ── 画面側で解除を判断しません。
 */
/**
 * 集計から除く作業者・班のページは、**梱包作業時間と作業停止を打たない**(v4.51.0)。
 * 共有へ保存するときに「時間を割り振る」と同じ計算で自動で入る(`app/auto_time.py`)。
 */
const AUTO_TIME_FAMILIES = new Set(["KZ", "KH", "SZ", "SH", "S", "TH", "SS", "THS", "STH", "THT",
                                    "S4", "TH4", "S5", "TH5"]);
function paintTimeLock(view) {
  const locked = !!view?.time_locked;
  for (const el of document.querySelectorAll("#grid-body [data-family]")) {
    if (!AUTO_TIME_FAMILIES.has(el.dataset.family)) continue;
    if (locked) {
      if (!el.dataset.autoLocked) { el.dataset.autoLocked = "1"; el.readOnly = true; el.tabIndex = -1; }
      // **グレーにして、触ったら「入力の必要はありません」**(v4.52.3。打っても入らないだけだと「なぜ？」)
      el.classList.add("auto-locked");
      el.title = "入力の必要はありません(時間は自動で入ります)";
    } else if (el.dataset.autoLocked) {
      delete el.dataset.autoLocked; el.readOnly = false; el.removeAttribute("tabindex"); el.title = "";
      el.classList.remove("auto-locked");
    }
  }
  if (!paintTimeLock.wired) {
    paintTimeLock.wired = true;
    const tell = (event) => {
      const el = event.target?.closest?.("#grid-body [data-auto-locked]");
      if (!el) return;
      event.preventDefault();
      el.blur();
      toast("入力の必要はありません", "info");
    };
    document.addEventListener("mousedown", tell, true);
    document.addEventListener("focusin", tell, true);
  }
  const note = document.getElementById("auto-time-note");
  if (note) note.hidden = !locked;
}

function paintNeedsWorker(view) {
  paintTimeLock(view);
  // **伏せる理由は2つあります。** 作業者がまだ決まっていない(こちら)と、
  // 前の直が片付いていない(`handover.blocked`)── どちらでも表は伏せ
  // ますが、出す帯と押させるボタンが違います
  //
  // **3つめはラインが決まっていない(`needs_line`、v4.3.0)。** いちばん
  // 先です ── どのラインの日報かが決まらないと、作業者も前の直も
  // 意味を持ちません。このときは作業者のカードまで伏せます
  const noLine = !!view?.needs_line;
  const blocked = !noLine && !!view?.handover?.blocked;
  const need = noLine || !!view?.needs_worker || blocked;
  // **4直・5直と重なる時間は、作業者より先に直を選ぶ**(v4.49.0 `shift_pick`)。
  // 選ぶまで作業者のカードも止めます(選んだ直の紙に作業者を入れるため)
  const picking = !noLine && !blocked && !!view?.shift_pick?.choices?.length;
  paintShiftPick(view?.shift_pick);
  const box = document.getElementById("start-shift");
  // 前の直が先。**2つの帯を同時に出さない** ── どちらから触るのかが
  // また分からなくなります
  if (box) box.hidden = noLine || !view?.needs_worker || blocked;
  const now = box?.querySelector(".start-shift__now");
  if (now && view?.report_date) {
    now.textContent = `${view.report_date} ${view.shift}`;
  }
  document.body.classList.toggle("needs-worker", need && !blocked && !noLine);
  document.body.classList.toggle("needs-line", noLine);
  // 表と保存の並びだけ止める。**作業者のカードと帯は残す** ── そこを
  // 触ってほしいので
  //
  // 表の中だけでは足りませんでした。**全停入力と次ページ発行は、押した
  // 時点で1ページを書いて保存します** ── 表が伏せてあっても、この2つは
  // 押せてしまい、「誰の直か分からない紙」が1枚できます
  // (「作業者を選ぶ前に全停入力できてしまう」)。印は HTML 側の
  // `data-need-worker` で、断るのはサーバです。
  const grid = document.getElementById("grid-body");
  // 作業者のカードは**ラインが決まっていないときだけ**伏せる(作業者を
  // 選ばせる帯では、そこを触ってほしいので開けておく)
  const card = document.querySelector('[data-step-for="worker"]');
  // **`data-need-worker` のボタンは作業者のカードの中にあります**(全停入力・次ページ発行・
  // 時間を割り振る)。カードの側でも数えると、上で止めたものを `noLine`(false)で外して
  // しまい、**作業者を選ぶ前でも押せていました**。カードの側からは除きます
  const locked = [
    ...[...(grid ? grid.querySelectorAll("input, select, textarea, button") : []),
        ...document.querySelectorAll("[data-need-worker]")].map((el) => [el, need]),
    ...[...(card ? card.querySelectorAll("input, select, textarea, button") : [])]
      .filter((el) => el.dataset.needWorker === undefined)
      .map((el) => [el, noLine || picking]),
  ];
  const why = noLine
    ? "先に「ラインを決める」で、この端末のラインを決めてください"
    : picking ? "先に、どちらの直かを選んでください"
    : "先に「作業者を選ぶ」でこの直の作業者を決めてください";
  for (const [el, lock] of locked) {
    const named = el.dataset.needWorker !== undefined;
    if (lock) {
      // **自分で止めたものだけ印を付ける。** 既に止まっているもの
      // (呼出中の「次ページ発行」)に印を付けると、作業者が決まった
      // ときにこちらが勝手に押せるようにしてしまいます
      if (el.disabled) continue;
      el.dataset.needWorkerLocked = "1";
      el.disabled = true;
      if (named) {
        el.dataset.needWorkerTitle = el.title || "";
        el.title = why;
      }
    } else if (el.dataset.needWorkerLocked) {
      delete el.dataset.needWorkerLocked;
      el.disabled = false;
      if (named) {
        el.title = el.dataset.needWorkerTitle || "";
        delete el.dataset.needWorkerTitle;
      }
    }
  }
}

/**
 * 「どちらの直ですか」(4直・5直と重なる時間の直の始まり。v4.49.0)。
 *
 * 決めるのはサーバ(`view.shift_pick`)。選ぶとその直に固定され、画面を引き直して
 * 作業者を選びます。選べる直が無ければ伏せて、「作業者を選ぶ」を出します。
 */
function paintShiftPick(pick) {
  const host = document.getElementById("shift-pick");
  if (!host) return;
  const choices = pick?.choices || [];
  host.hidden = !choices.length;
  const start = document.getElementById("start-pick-staff");
  if (start) start.hidden = !!choices.length;
  // 「まず作業者を選んでください」は直を選ぶまで伏せる(2つ言うと、どちらが先か読めない)
  const text = document.getElementById("start-shift-text");
  if (text) text.hidden = !!choices.length;
  const why = document.getElementById("shift-pick-why");
  if (why) why.textContent = pick?.message || "";
  const box = document.getElementById("shift-pick-choices");
  if (!box) return;
  const same = [...box.querySelectorAll("button")].map((b) => `${b.dataset.pickDate}|${b.dataset.pickShift}|${b.textContent}`).join(",")
    === choices.map((c) => `${c.report_date}|${c.shift}|${c.label}`).join(",");
  if (same) return;
  box.replaceChildren(...choices.map((c) => {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "btn btn--primary btn--lg";
    btn.dataset.pickDate = c.report_date;
    btn.dataset.pickShift = c.shift;
    btn.textContent = c.label;
    return btn;
  }));
}

async function pickShift(button) {
  try {
    const body = await api.post("/api/entry/pick-shift", {
      report_date: button.dataset.pickDate, shift: button.dataset.pickShift });
    toast(body.message, "ok");
    // 開く紙が変わる(選んだ直の紙)。**書いたものとしてから移る**
    markSaved();
    location.href = body.next || "/";
  } catch (err) {
    toastError(err);
    if (err.body?.choices) paintShiftPick(err.body);
  }
}

/**
 * 「この画面の直」を、サーバが返した保存先に合わせる。
 *
 * **書いた先をそのまま写す。** 直の変わり目で「打っていた直へ入れる」を
 * 選んだときは、サーバはそちらへ書いて、そちらを返してきます ── ここで
 * 時計の直に戻してしまうと、次の保存でまた同じことを訊かれます。
 */
function paintKey(view) {
  const el = document.getElementById("sheet-key");
  if (!el || !view.report_date || !view.shift) return;
  el.dataset.openedDate = view.report_date;
  el.dataset.openedShift = view.shift;
  el.dataset.openedPage = String(view.page || 1);
  // ライン も持たせる ── 断りの中の「その直を開く」が、**同じ直の
  // ページ移動**(誰でも)と**他の直の呼び出し**(管理者)のどちらかを
  // 選ぶのに要ります(`openFinding`)
  el.dataset.openedLine = view.line || "";
  // **塗るのは「いまどこへ書いているか」だけ。** 題は動かないので触らない
  // ── `textContent` でまるごと書き換えると、大きく出している組み方
  // (`.sheet-key__now`)が消えて1行の地の文に戻ります
  const now = el.querySelector(".sheet-key__now");
  // 見せる字は `line_label`(ラインが決まっていなければ「未設定」。L1 と出さない)
  const text = `${view.report_date} ${view.shift} ／ ${view.line_label || view.line || ""}`;
  if (now) now.textContent = text;
  else el.textContent = text;
}

/**
 * 紙1枚の埋まりぐあいと、重量のトン表記。
 *
 * **紙は12行しかない。** 残りが読めないと、13行目を打とうとして手が
 * 止まる ── 数え方も文言もサーバが決める(`view.used_rows` ほか)。
 */
function paintSheet(view) {
  const left = document.getElementById("rows-left");
  const guide = view.page_guide;
  if (left && guide) {
    // **一言はサーバのもの**(`page_guide.rows_text`)。12行目が終了まで
    // 入ったか・前のページを直しているかで変わる
    left.textContent = guide.rows_text || "";
    left.dataset.mode = guide.mode || "";
    if (view.sheet_full) left.dataset.full = "1"; else delete left.dataset.full;
  }
  paintPageGuide(guide);
  // 使い切ったら「新しいページ」を次の一手として立てる
  const next = document.getElementById("new-page");
  if (next) next.classList.toggle("btn--primary", !!view.sheet_full);

  const tons = document.getElementById("weight-t");
  if (tons) tons.textContent = view.weight_t ? `${view.weight_t} T` : "";
}

/**
 * ページの案内(v4.8.0 → v4.9.0)── 表のすぐ上の**1行**。
 *
 *     12行目まで済んだ … 「次ページ発行」で第N+1ページへ・引き継ぐもの [ここへ]
 *     赤い行がある     … 先に赤い行を直す
 *     出した直後       … 前のページの直し方                         [ページへ]
 *     前のページを直す … 直して「保存(確定)」、続きは「最新のページに戻る」
 *
 * **出すかどうかも中身もサーバが決める**(`presenters/entry.page_guide`)。
 * くわしくはマウスを乗せると出ます(`data-hint` ← `detail`)。
 */
const GUIDE_SHOWN = new Set(["ready", "fix", "issued", "editing"]);

function paintPageGuide(guide) {
  const box = document.getElementById("page-guide");
  if (!box || !guide) return;
  const shown = GUIDE_SHOWN.has(guide.mode);
  box.hidden = !shown;
  box.dataset.mode = guide.mode || "";
  if (!shown) return;
  const text = document.getElementById("page-guide-text");
  if (text) {
    text.textContent = guide.text || "";
    text.dataset.hint = guide.detail || "";
  }
  const buttons = { "goto-new-page": "page-guide-goto", "goto-pages": "page-guide-pages",
                    back: "page-guide-back" };
  for (const [action, id] of Object.entries(buttons)) {
    const btn = document.getElementById(id);
    if (btn) btn.hidden = guide.action !== action;
  }
}

/**
 * 「この直は共有へ保存済み(16:52 山田)」の印。**決めるのはサーバ**(`logic/push_mark`)。
 *
 *     現ツールでは何をもってこの直を打ち切ったと確認するのか?
 *
 * 保存の応答のたびに塗り直します ── 共有へ保存したあとに行を直して保存すると、
 * その応答で「共有へ保存したあとに直した行があります」に変わります。
 * 付いていない応答(ロット引きなど)では触りません。
 */
function paintPushMark(mark) {
  const el = document.getElementById("push-mark");
  if (!el || !mark) return;
  el.hidden = !mark.shown;
  el.dataset.state = mark.state || "none";
  el.dataset.level = mark.level || "quiet";
  el.textContent = mark.text || "";
}

/**
 * 直ひと回りの動線。**済み・いまどこか・次の一言を決めるのはサーバ**
 * (`presenters/flow.py`)。ここは写すだけ。
 */
function paintFlow(flow) {
  if (!flow) return;
  const head = document.querySelector(".flow__head");
  if (head) head.textContent = flow.headline || "";
  for (const item of flow.steps || []) {
    const el = document.querySelector(`#steps [data-step="${item.key}"]`);
    if (!el) continue;
    if (item.done) el.dataset.done = "1"; else delete el.dataset.done;
    if (item.current) {
      el.dataset.current = "1";
      el.setAttribute("aria-current", "step");
    } else {
      delete el.dataset.current;
      el.removeAttribute("aria-current");
    }
    // 件数(「直すところが2件」「未保存 2ページ」)は打つたびに変わる
    const note = el.querySelector(".step__text small");
    if (note) note.textContent = item.note || "";
    // **いまやることにだけ**、そこへ行くものを付ける。
    //   別の画面 → リンク / この画面 → そのボタンまで運ぶ「ここへ」
    // (押したときの動きは `app.js` が document で受けている)
    el.querySelector(".step__go")?.remove();
    if (!item.current) continue;
    if (item.url && item.url !== "/") {
      const a = document.createElement("a");
      a.className = "btn btn--sm btn--primary step__go";
      a.href = item.url;
      a.textContent = item.action || "開く";
      el.appendChild(a);
    } else if (item.focus) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn btn--sm btn--primary step__go";
      btn.dataset.goto = item.focus;
      btn.textContent = "ここへ";
      el.appendChild(btn);
    }
  }
}

/**
 * 前の直に1ページも無い、の帯。**出すかどうかを決めるのはサーバ**
 * (`logic/prev_shift.py`)。一度「分かりました」を押せば、その直では
 * もう出ません(覚えるのもサーバ)。
 */
function paintPrevShift(state) {
  const box = document.getElementById("prev-shift");
  if (!box || !state) return;
  box.hidden = !state.warn;
  if (!state.warn) return;
  const message = document.getElementById("prev-shift-message");
  const reason = document.getElementById("prev-shift-reason");
  if (message) message.textContent = state.message || "";
  if (reason) reason.textContent = state.reason || "";
}

/**
 * 見るだけの帯と、打てなくする処理。**決めるのはサーバ**(`view.read_only`)。
 *
 * 他の直の過去データを、管理者モードでないまま開いている状態です。
 * 保存は前から 403 で断っていましたが、**打つことはできました** ──
 * 断られるのは押したときなので、それまでは直せているつもりで手を
 * 動かします(「管理者モード終わった後でも1直データが開いてたら
 * いじれるのはNG」)。
 *
 * 押し間違いだけでこうなるのではありません。管理者が過去の直を開いた
 * まま直の変わり目をまたぐと、管理者モードは自動で外れ、呼出モードは
 * わざと残ります ── **誰も何も操作していないのに**この状態になります。
 *
 * 触れなくするのは `#main` の中の、この帯より下だけ。帯そのもの(出口の
 * 2つ)と、左の並び・帯の「終了」は残します。
 *
 * **直の時間が過ぎたかも、画面では決めません。** 日勤は残業の終わり(19:00)
 * まで打てて、ほかの直は直の終わりちょうどで閉じます(v4.34.2)── その時刻を
 * 決めるのはサーバの `anchor_standing` だけで、ここは `read_only` を写すだけ。
 */
function paintReadOnly(view) {
  const box = document.getElementById("read-only");
  if (!box) return;
  const only = !!view?.read_only;
  box.hidden = !only;
  const what = document.getElementById("read-only-what");
  if (what && view?.report_date) {
    what.textContent = `${view.report_date} ${view.shift} 第${view.page}ページ`;
  }
  applyReadOnly(only);
}

/**
 * 見るだけの状態を、画面に効かせる。
 *
 * **描かれた直後にも呼びます。** 帯そのものはサーバが描いています
 * (`entry.html` の `hidden`)が、触れなくするのは JS の仕事なので、
 * `paint()` を待つと**最初の1回だけ打ててしまいます** ── 過去データを
 * 開いたまま画面を開き直した人が、まさにその1回に当たります。
 */
function applyReadOnly(only) {
  document.body.classList.toggle("is-readonly", only);
  const scope = document.getElementById("main");
  if (!scope) return;
  for (const el of scope.querySelectorAll("input, select, textarea, button")) {
    if (el.closest("#read-only")) continue;
    if (only) {
      if (!el.disabled) el.dataset.readOnlyLocked = "1";
      el.disabled = true;
    } else if (el.dataset.readOnlyLocked) {
      delete el.dataset.readOnlyLocked;
      el.disabled = false;
    }
  }
}

/*
  理由 (紙の「ヨ：その他（理由を記載）」)

  **いつでも書く欄ではない。** 作業停止の記号で「その他」を選んだとき
  だけ開く ── どの記号が「その他」かを決めるのはサーバ
  (`presenters/entry.py:other_stop_codes`)で、ここは `reason_open` を
  写すだけ。記号の一覧をJSへ持ってくると、マスタを差し替えた日に
  ここだけ古いまま残る。

  **開いた瞬間にポップアップを出す。** 選んだその場で書けるので、画面の
  上へ戻って空欄を探さずに済む。閉じても入力は消えず、「理由を書く…」で
  開き直せる。
*/
/*
  **もう聞いた行**(v4.32.0)。前は「空のいちばん上の行」1つだけを覚えていたので、ある行で
  ポップアップを「やめる」と、その行が空のまま「いちばん上」に居座り、**ほかの行で「その他」を
  選んでも聞かなくなっていました**。行ごとに覚え、「その他」でなくなった行は忘れます
  (選び直せばまた聞く)。
*/
const reasonAsked = new Set();

/**
 * 理由の欄を、**行ごとに**並べ直す。
 *
 * 紙の「ヨ：その他（理由を記載）」は欄が1つしかなく、VBA もそれに
 * 合わせてページに1つでした。**紙の都合であって、書きたいことの都合では
 * ありません** ── 停止理由で「その他」を選ぶのは行ごとなので、理由も
 * 行ごとに持ちます(紙と共有へ出すときだけ1つにまとめます)。
 *
 * **どの行に欄が要るかを決めるのはサーバ**(`presenters/entry.
 * reason_entries`)です。ここは受け取った並びをそのまま写します。
 */
function paintReason(view, since = null) {
  const host = document.getElementById("reason-rows");
  const entries = view.reason_entries;
  if (!host || entries === undefined) return;

  const typing = document.activeElement;
  const keep = typing && typing.dataset && typing.dataset.reason;
  // 頼んだあとに書いた理由(`since` より後に動いた欄)
  const newer = (input) => Boolean(input) && since !== null
    && Number(input.dataset.editAt || 0) > since;

  // いま打っている欄は作り直さない(カーソルが飛ぶ)
  const have = new Map([...host.querySelectorAll("[data-reason-row]")]
    .map((el) => [el.dataset.reasonRow, el]));
  const wanted = new Set(entries.map((e) => String(e.row)));
  for (const [row, el] of have) {
    if (wanted.has(row)) continue;
    // **書いてある理由の欄は消さない**(v4.24.0)。打っている最中・頼んだあとに
    // 書いたものは、答えが「要らない」と言っても消すと戻せません。次の答えで
    // 要らないままなら、そのとき消えます(空の欄はすぐ消す)
    const input = el.querySelector("input");
    if (input && String(input.value || "").trim()
        && (input === typing || newer(input) || since === null)) continue;
    el.remove();
  }

  for (const entry of entries) {
    const row = String(entry.row);
    let box = have.get(row);
    if (!box) {
      box = document.createElement("div");
      box.className = "reason__row";
      box.dataset.reasonRow = row;
      const label = document.createElement("label");
      label.htmlFor = `reason-${row}`;
      label.textContent = entry.label;
      const input = document.createElement("input");
      input.type = "text";
      input.id = `reason-${row}`;
      input.dataset.reason = row;
      input.size = 44;
      input.placeholder = "例: 棚卸し準備、点検表の差し替え";
      input.addEventListener("blur", () => settle());
      // **書いたら数える**(打ちかけの見張り・遅れて着いた答えから守る)
      input.addEventListener("input", () => touched(input));
      box.append(label, input);
      // 行の順に差し込む(並べ替えではなく、入れる場所を選ぶ)
      const after = [...host.querySelectorAll("[data-reason-row]")]
        .find((el) => Number(el.dataset.reasonRow) > entry.row);
      host.insertBefore(box, after || null);
    }
    const input = box.querySelector("input");
    if (input && input !== keep && input.value !== entry.text && !newer(input)) {
      input.value = entry.text;
      touched(input);
    }
    if (entry.empty) box.dataset.empty = "1"; else delete box.dataset.empty;
    let lot = box.querySelector(".lead");
    if (entry.lot) {
      if (!lot) { lot = document.createElement("span"); lot.className = "lead"; box.append(lot); }
      lot.textContent = entry.lot;
    } else if (lot) {
      lot.remove();
    }
  }

  const none = document.getElementById("reason-empty");
  if (none) none.hidden = entries.length > 0;

  // 「その他」を選んだのに空の行があれば、そこへ促す ── **止めません**
  const note = document.getElementById("reason-note");
  const empty = entries.filter((e) => e.empty).map((e) => e.label);
  if (note) {
    note.innerHTML = empty.length
      ? `<b>${empty.join("、")}</b>の理由がまだ空です。何があったのかを書いてください。`
      : '作業停止の記号で<b>「その他」</b>を選ぶと、<b>その行ごと</b>に書けます。';
  }

  // **その行で「その他」になった瞬間だけ**ポップアップを出す。出し続けると、欄を離れる
  // たびに割り込んで入力が進まない。「その他」でなくなった行は忘れる(選び直せばまた聞く)
  const present = new Set(entries.map((e) => String(e.row)));
  for (const row of [...reasonAsked]) {
    if (!present.has(row)) reasonAsked.delete(row);
  }
  const fresh = entries.find((e) => e.empty && !reasonAsked.has(String(e.row)));
  for (const row of present) reasonAsked.add(row);
  if (fresh) askReason(fresh);
}

/*
  休憩の時刻(v4.37.0)。作業停止で休憩(記号 0)を選んだ行ごと。**どの行に欄が要るかと、合わない
  ところはサーバが決める**(`presenters/entry.break_entries`)。聞き方は理由と同じ(選んだ瞬間に
  1度だけポップアップ。休憩でなくなった行は忘れる)。ありえない時刻はサーバの保存(確定)が断る。
*/
const breakAsked = new Set();
/** 窓で入れた行(サーバの確かめが返ったら、合わなければもう一度聞く) */
let breakCheckRow = null;
/** 窓で入れたときの打った番号。これより前に頼んだ返事(古い返事)では窓を出さない */
let breakEditSeq = 0;
/** 行ごとに、いま出ている「合わないところ」(新しく合わなくなったかを見る) */
const breakProblemSeen = new Map();
/** 開いてから1回は塗った(読み込んだだけの合わないところでは窓を出さない) */
let breakSeeded = false;

function paintBreak(view, since = null) {
  const host = document.getElementById("break-rows");
  const entries = view.break_entries;
  if (!host || entries === undefined) return;
  const typing = document.activeElement;
  const keep = typing && typing.dataset && typing.dataset.break;
  const newer = (input) => Boolean(input) && since !== null
    && Number(input.dataset.editAt || 0) > since;
  const have = new Map([...host.querySelectorAll("[data-break-row]")]
    .map((el) => [el.dataset.breakRow, el]));
  const wanted = new Set(entries.map((e) => String(e.row)));
  for (const [row, el] of have) {
    if (wanted.has(row)) continue;
    const input = el.querySelector("input");
    if (input && String(input.value || "").trim()
        && (input === typing || newer(input) || since === null)) continue;
    el.remove();
  }
  for (const entry of entries) {
    const row = String(entry.row);
    let box = have.get(row);
    if (!box) {
      box = document.createElement("div");
      box.className = "reason__row";
      box.dataset.breakRow = row;
      const label = document.createElement("label");
      label.htmlFor = `break-${row}`;
      label.textContent = entry.label;
      const input = document.createElement("input");
      input.type = "text";
      input.id = `break-${row}`;
      input.dataset.break = row;
      input.size = 16;
      input.placeholder = "例: 11:30〜12:30";
      input.addEventListener("blur", () => settle());
      input.addEventListener("input", () => touched(input));
      box.append(label, input);
      const after = [...host.querySelectorAll("[data-break-row]")]
        .find((el) => Number(el.dataset.breakRow) > entry.row);
      host.insertBefore(box, after || null);
    }
    const input = box.querySelector("input");
    if (input && input !== keep && input.value !== entry.text && !newer(input)) {
      input.value = entry.text;
      touched(input);
    }
    if (entry.empty) box.dataset.empty = "1"; else delete box.dataset.empty;
    // 休憩の分と、合わないところ(作り直す。打っている欄には触らない)
    for (const el of box.querySelectorAll(".lead, .break__problem")) el.remove();
    if (entry.minutes) {
      const lead = document.createElement("span");
      lead.className = "lead";
      lead.textContent = `休憩 ${entry.minutes} 分`;
      box.append(lead);
    }
    for (const text of entry.problems || []) {
      const warn = document.createElement("span");
      warn.className = "msg msg--error break__problem";
      warn.textContent = text;
      box.append(warn);
    }
  }
  const none = document.getElementById("break-empty");
  if (none) none.hidden = entries.length > 0;
  const note = document.getElementById("break-note");
  const empty = entries.filter((e) => e.empty).map((e) => e.label);
  if (note) {
    note.innerHTML = empty.length
      ? `<b>${empty.join("、")}</b>の休憩の時刻がまだ空です。何時から何時まで休んだかを書いてください。`
      : '作業停止で<b>休憩</b>を選ぶと、<b>その行ごと</b>に何時から何時までかを書けます。';
  }
  const present = new Set(entries.map((e) => String(e.row)));
  for (const row of [...breakAsked]) {
    if (!present.has(row)) breakAsked.delete(row);
  }
  const fresh = entries.find((e) => e.empty && !breakAsked.has(String(e.row)));
  for (const row of present) breakAsked.add(row);
  // 理由のポップアップが開いていれば重ねない(次の答えで聞く)
  const reasonOpen = !document.getElementById("reason-modal")?.hidden;
  const breakOpen = !document.getElementById("break-modal")?.hidden;
  if (fresh && (reasonOpen || breakOpen)) breakAsked.delete(String(fresh.row));
  else if (fresh) { askBreak(fresh); return; }

  // **合わないまま素通りさせない**(v4.38.1)。窓で入れた直後に合わなければ、もう一度
  // 窓を出す。あとから表の分だけ打ち直して合わなくなったときも、新しく合わなくなった
  // 行は窓で知らせる(下の一覧の赤だけでは見落とす)。開いた直後(読み込んだだけ)は出さない
  // 窓で入れる前に頼んだ返事が遅れて着いたときは、古い値の「合わない」なので見送る
  // (入れ直した直後に古い返事で窓が開き直り、閉じられなくなるのを防ぐ)
  if (since !== null && since < breakEditSeq) return;
  const checked = breakCheckRow;
  breakCheckRow = null;
  let ask = null;
  for (const entry of entries) {
    const row = String(entry.row);
    const sig = (entry.problems || []).join("\n");
    const before = breakProblemSeen.get(row);
    breakProblemSeen.set(row, sig);
    if (!sig || ask) continue;
    if (row === checked || (breakSeeded && sig !== before)) ask = entry;
  }
  for (const row of [...breakProblemSeen.keys()]) {
    if (!present.has(row)) breakProblemSeen.delete(row);
  }
  breakSeeded = true;
  const typingBreak = document.activeElement?.dataset?.break;
  if (ask && !reasonOpen && !breakOpen && !typingBreak) askBreak(ask, ask.problems);
}

function askBreak(entry, problems = []) {
  const text = document.getElementById("break-text");
  const minutes = document.getElementById("break-minutes");
  const note = document.getElementById("break-minutes-note");
  const why = document.getElementById("break-why");
  const list = document.getElementById("break-problems");
  if (!text || !entry) return;
  text.dataset.row = String(entry.row);
  text.value = document.getElementById(`break-${entry.row}`)?.value || "";
  // **先に分**。休憩(0)の欄が1つなら、窓でその欄の分を聞く。2つ以上に分けて打って
  // あるときは合計を見せるだけ(どの欄へ入れるか決められないので、表で直す)
  const fields = entry.minute_fields || [];
  if (minutes) {
    minutes.dataset.field = fields.length === 1 ? fields[0] : "";
    minutes.value = entry.minutes || "";
    minutes.readOnly = fields.length !== 1;
  }
  if (note) {
    note.textContent = fields.length > 1
      ? `(休憩を ${fields.length} つの欄に分けて打っています。分は表の欄で直してください)` : "分";
  }
  if (why) {
    why.textContent = `${entry.label}の作業停止で休憩を選んでいます。`
      + "先に①休憩の分、次に②何時から何時まで休んだかを入れてください。";
  }
  if (list) {
    list.replaceChildren(...(problems || []).map((p) => {
      const li = document.createElement("li");
      li.textContent = p;
      return li;
    }));
    list.hidden = !(problems && problems.length);
  }
  openModal("break-modal");
  const first = minutes && !minutes.readOnly && (!minutes.value || (problems && problems.length))
    ? minutes : text;
  first.focus();
  first.select();
}

/** 窓の中で断る(閉じない)。 */
function breakRefuse(message, focusId) {
  const list = document.getElementById("break-problems");
  if (list) {
    const li = document.createElement("li");
    li.textContent = message;
    list.replaceChildren(li);
    list.hidden = false;
  }
  document.getElementById(focusId)?.focus();
}

function askReason(entry) {
  const text = document.getElementById("reason-text");
  const why = document.getElementById("reason-why");
  if (!text || !entry) return;
  text.dataset.row = String(entry.row);
  text.value = document.getElementById(`reason-${entry.row}`)?.value || "";
  if (why) {
    why.textContent =
      `${entry.label}の作業停止で「その他」を選んでいます。`;
  }
  openModal("reason-modal");
  text.focus();
  text.select();
}

/*
  時間計算の断り (VBA `時間計算` の MsgBox)

  **VBA は MsgBox で止めていたが、ここは止めない。** 打っている途中で
  ダイアログが出ると、続きが打てなくなる ── 12行を続けて打つ現場では
  それだけで手が止まります。代わりに、その行に印を付けて文言を出します。

  作業時間の欄は**サーバが空のまま返します**(VBA も `Exit Sub` して
  何も書かなかった)。だから「直さないと時間が出ない」ことが画面で
  分かり、断りを見落としても計算だけが通ることはありません。
*/
let lastProblem = "";

/**
 * 直っていない行の印。**消えない印。**
 *
 * 断りの文言はトーストと帯に出ますが、どちらも数秒で消えるか、画面を
 * スクロールすると目に入らなくなります ── それで「警告は出ているのに
 * 入力が進められてしまう」状態になっていました。行そのものに印を残し、
 * 保存(確定)も断ります(`/api/entry/save`)。
 *
 * 何行目が悪いかを決めるのは**サーバ**(`logic/work_time.problems`)です。
 */
function paintBadRows(rows) {
  const bad = new Map((rows || []).map((b) => [String(b.row), b]));
  for (const tr of document.querySelectorAll("#grid-body tr")) {
    const found = bad.get(tr.dataset.row);
    if (found) {
      tr.dataset.bad = "1";
      tr.title = found.message;
    } else {
      delete tr.dataset.bad;
      tr.removeAttribute("title");
    }
  }
  // 直すところが何行あるか。**保存を押す前に見えるところへ**
  const note = document.getElementById("bad-note");
  if (note) {
    note.hidden = bad.size === 0;
    note.textContent = bad.size
      ? `直すところが ${bad.size}行 あります。直すまで保存(確定)できません。`
      : "";
  }
  const save = document.getElementById("save");
  if (save) save.classList.toggle("btn--blocked", bad.size > 0);
}

/**
 * LOT の重複(v4.44.10)。**打った時点で、重複した行と相手の行に印を付ける。**
 *
 * 重複したままだと保存(確定)も自動保存も断られます。押してから知るのでは、
 * そのあいだの打ちかけが手元に残りません。数えるのはサーバ(保存の断りと同じ1か所
 * `routes/entry._duplicate_lots`)で、ここは印と帯を塗るだけ ── 直れば次の応答で外れます。
 * 帯は直すまで残します。トーストは**新しく重複したときだけ**(打つたびに鳴らさない)。
 * 付いていない応答(断りだけの応答など)では触りません。
 */
let lastDup = "";
function paintLotDuplicates(dup) {
  if (!dup) return;
  const rows = new Set();
  for (const item of dup.items || []) for (const n of item.rows || []) rows.add(String(n));
  for (const tr of document.querySelectorAll("#grid-body tr")) {
    if (rows.has(tr.dataset.row)) tr.dataset.dupLot = "1";
    else delete tr.dataset.dupLot;
  }
  const note = document.getElementById("lot-dup-note");
  if (note) {
    note.hidden = !dup.text;
    note.textContent = dup.text || "";
  }
  const sign = (dup.items || []).map((i) => `${i.lot}:${(i.rows || []).join(",")}`).join("|");
  if (sign && sign !== lastDup) toast(dup.text, "error");
  lastDup = sign;
}

/**
 * 「共有へ保存」のボタン(v4.46.5)。**呼び出して直している他の直では「直した直を共有へ送る」**
 * にして、その直だけを送る(管理者が前の日を直したら、その場で共有へ)。同じ直のページを
 * 戻っているだけのときは今までどおり押せない(「最新のページに戻る」が先)。
 */
function paintPushButton(view) {
  const btn = document.getElementById("push-shared");
  if (!btn || !view) return;
  if (view.recall_other) {
    btn.dataset.scope = "recalled";
    btn.textContent = "直した直を共有へ送る";
    btn.disabled = Boolean(view.read_only);         // 見るだけで開いているときは送らない
    btn.removeAttribute("title");
  } else {
    delete btn.dataset.scope;
    btn.textContent = "共有へ保存";
    btn.disabled = Boolean(view.recall);
    if (view.recall) btn.title = "前のページを開いています。先に「最新のページに戻る」を押してください";
    else btn.removeAttribute("title");
  }
}

function paintTimeProblem(problem) {
  for (const tr of document.querySelectorAll("#grid-body tr")) {
    delete tr.dataset.problem;
  }
  const box = document.getElementById("time-note");
  if (!problem) {
    lastProblem = "";
    if (box) { box.hidden = true; box.textContent = ""; }
    return;
  }

  const tr = document.querySelector(`#grid-body tr[data-row="${problem.row}"]`);
  if (tr) tr.dataset.problem = "1";
  if (box) {
    box.hidden = false;
    box.textContent = problem.message;
    box.className = "msg msg--warn";
  }

  // **同じ断りで鳴らし続けない。** 欄を離れるたびに送るので、押さえないと
  // 直すまで鳴り続ける(サーバ側の `SoundGate` は1分ごとの判断用)
  const seen = `${problem.reason}:${problem.row}`;
  if (problem.sound && seen !== lastProblem) {
    playKey("negative_time").catch(() => { /* 鳴らなくても文言は出ている */ });
  }
  lastProblem = seen;
}

/* ================================================================
   etc欄の押しボタン (VBA SPCommand〜MICommand + CommandLook_For)

   **押した状態は持たない。** 値は etc 欄の文字そのもので、行を移る
   たびにサーバがそこから読み直した結果(`view.marks`)を写すだけ。
   持たせると、過去データを開いたときやページを移ったときに食い違う。
   ================================================================ */
let markRow = 0;      // いまボタンが効く行(VBA の `UFdaily.RowCount`)
let lastMarks = null; // サーバが最後に返した行ごとの印。行を移るとき塗り直す

function paintMarks(marks) {
  if (marks) lastMarks = marks;
  const label = document.getElementById("marks-row");
  if (label) label.textContent = markRow ? String(markRow) : "—";
  const active = new Set((lastMarks && lastMarks[String(markRow)]) || []);
  for (const btn of document.querySelectorAll("[data-mark]")) {
    const on = markRow && active.has(btn.dataset.mark);
    btn.classList.toggle("btn--primary", !!on);
    btn.setAttribute("aria-pressed", on ? "true" : "false");
    /*
      【押せなくするのをやめました ── 「2回押して効く」の正体】
      以前ここは、行を選んでいないあいだ `btn.disabled = true` に
      していました。**無効のボタンは click を出しません。** つまり
      押しても、toast も出なければ音もしない ── 何も起きません。

          1度目 … 押す → 何も起きない(無効だった)
          その後 … 表のどこかを触る → 行が決まってボタンが生きる
          2度目 … 押す → 効く

      押した人からは「2回押さないと効かない」に見えます。原因が
      画面に出ないので、なおさら分かりません。

      いまは**いつでも押せます。** 行が決まっていなければ、押したときに
      決めます(`rowForMarks`)── どの行に効いたかは、すぐ左の
      「いま N 行目」に出ます。
    */
    btn.disabled = false;
  }
  const note = document.getElementById("marks-note");
  if (note) {
    note.textContent = markRow
      ? "" : "押すと、打ちかけの行(無ければ1行目)に付きます";
  }
}

/**
 * ボタンを押したとき、どの行に効かせるか。
 *
 * 選んでいればその行。選んでいなければ**打ちかけの行**(何か入っている
 * いちばん下の行)、それも無ければ1行目。勝手に決めますが、決めた行は
 * 「いま N 行目」に出るので、どこに付いたかは見えます。
 */
function rowForMarks() {
  if (markRow) return markRow;
  let last = 0;
  for (const el of inputs()) {
    if (el.dataset.family === "ET") continue;   // etc欄そのものは数えない
    if (String(el.value || "").trim()) {
      last = Math.max(last, Number(el.dataset.row) || 0);
    }
  }
  return last || 1;
}

/**
 * Gコースのロットの印(寸法の欄の「G」── v4.17.0)。**どの行に付けるかはサーバ**
 * (`presenters/entry.g_marks`)。付いていない応答では触らない。
 */
function paintGMarks(marks) {
  if (!marks) return;
  for (const el of document.querySelectorAll("[data-gmark-row]")) {
    const mark = marks[el.dataset.gmarkRow];
    el.hidden = !mark;
    el.textContent = mark ? mark.text : "G";
    el.title = mark ? mark.title : "";
    if (mark) el.setAttribute("aria-label", mark.title);
    else el.removeAttribute("aria-label");
  }
}

/*
  ロット番号を打ったあと (VBA `SQLiteLot検索`)

  サーバが3つのファイルを辿った結果だけを写す。**引けなかったことは
  画面に出すが、打ったロット番号は消さない** ── そのあと手で埋められる。
*/
function paintLot(lot) {
  if (!lot) return;
  const cell = document.getElementById(`LOT${lot.row}`);

  if (lot.state === "choose") {
    askAllocation(lot);
    return;
  }
  if (lot.state === "filled") {
    // **選んだ引当をマウスで確かめられるようにする。** 埋まった値が
    // どの受注のものかは、画面のどこにも出ていない
    if (cell) {
      cell.title = `受注 ${lot.order_no}`
        + (lot.hiki_no ? ` / 引当 ${lot.hiki_no}` : "")
        + (lot.auto_marks && lot.auto_marks.length
           ? `\n自動: ${lot.auto_marks.join("、")}` : "");
      cell.dataset.filled = "1";
    }
    if (lot.message) toast(lot.message, "ok");
    // Gコースのロット。**寸法が SIKALOT の製造の寸法と違う**ので、引いたときに言う
    if (lot.g_course) toast(lot.g_course.message, "info");
    showPackNote(lot);
    return;
  }
  if (lot.state === "short") return;      // 7桁そろうまでは黙って待つ

  // 引けなかった。理由を出して、手入力に任せる
  if (cell) { delete cell.dataset.filled; cell.title = lot.message || ""; }
  if (lot.message) toast(lot.message, "warn");
}

/*
  包装仕様の注意 (VBA `PackagingSpecificationNo` → `MsgBox`)

  **コイルだけ目の前に出す。** VBA は `If arr(0) <> "板" Then MsgBox`
  ── 板は検査側で出るので、日報では etc 欄へ入れるだけでした。
  出す・出さないの判断はサーバ(`is_coil`)で、ここは写すだけ。
*/
function showPackNote(lot) {
  const note = lot.note;
  if (!note || !note.has_note) return;

  if (!note.is_coil) {
    // 板。**帯に出して流す** ── 手を止めさせるほどではないが、
    // 気づかないまま進むのも困る
    toast(note.message, "warn");
    return;
  }

  const where = document.getElementById("note-where");
  if (where) {
    where.textContent =
      `${lot.row}行目 ロット ${lot.lot_no} / 包装仕様 ${note.pack_spec_no}`
      + `(${note.shape})`;
  }
  const list = document.getElementById("note-list");
  if (list) {
    list.replaceChildren();
    for (const text of note.comments || []) {
      const item = document.createElement("li");
      item.textContent = text;
      list.append(item);
    }
  }
  openModal("note-modal");
}

/* 引当が複数あるとき。**選ぶまで何も書き換えない** */
let pickedHiki = "";

function askAllocation(lot) {
  const host = document.getElementById("hiki-rows");
  if (!host) return;
  pickedHiki = "";
  host.replaceChildren();
  for (const a of lot.choices || []) {
    const tr = document.createElement("tr");
    const pick = document.createElement("td");
    const radio = document.createElement("input");
    radio.type = "radio";
    radio.name = "hiki-pick";
    radio.value = a.hiki_no;
    radio.addEventListener("change", () => { pickedHiki = a.hiki_no; });
    pick.appendChild(radio);
    tr.appendChild(pick);
    for (const text of [a.hiki_no, a.order_no, a.quantity || "全量",
                        a.adjust_no || ""]) {
      const td = document.createElement("td");
      td.textContent = text;
      tr.appendChild(td);
    }
    // 行のどこを押しても選べる(小さい丸を狙わせない)
    tr.addEventListener("click", () => { radio.checked = true; pickedHiki = a.hiki_no; });
    host.appendChild(tr);
  }
  const why = document.getElementById("hiki-why");
  if (why) {
    why.textContent =
      `ロット ${lot.lot_no} には引当が${(lot.choices || []).length}件あります。`
      + "選んだ引当で ＶＣ・単重・合紙・EX が決まります。";
  }
  const apply = document.getElementById("hiki-apply");
  if (apply) apply.dataset.row = String(lot.row);
  openModal("hiki-modal");
}

/** ロット番号でサーバに引かせる。`hiki_no` を添えるとその引当で埋める。 */
async function lookupLot(row, hikiNo = "") {
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/lot",
                            { ...collect(), row, hiki_no: hikiNo });
    // **引き直したあとの画面へは塗らない**(前のページの行が新しいページに出る)
    if (!live(mine)) return;
    // **その行は焦点があっても書き換える。** LOT を離れた指は次の欄に
    // 移っているので、守ると材・調質だけが入らない(引いているあいだに
    // 打った欄だけは、打った値のまま)
    paint(body, { forceRow: row, since });
    // 前の直から続くロット。**検入枚数を残りの枚数にするか訊く**(v4.41.0。決めるのはサーバ)
    if (body.lot && body.lot.carry) await askCarry(body.lot.carry, mine);
  } catch (err) {
    toastError(err);
  }
}

/*
  前の直で同じロットを途中まで作業していた(`logic/lot_carry`)。

      2直に LOTA を入力した場合に「1直で15枚作業しています」と出し「検入数を変えますか?」

  はい → 検入枚数を残りの枚数へ(打ったのと同じに数え、欄を離れたときと同じ道で決め直す)。
  いいえ → 仕掛ロットの枚数のまま。作業した枚数が検入枚数以上のときは訊かずに知らせる。
*/
async function askCarry(carry, mine) {
  if (!carry.ask) {
    toast(carry.message, "warn");
    return;
  }
  if (!confirm(carry.message)) return;
  if (!live(mine)) return;
  const box = document.getElementById(`KEN${carry.row}`);
  if (!box || box.readOnly || box.disabled) return;
  box.value = carry.next;
  touched(box);
  toast(`${carry.row}行目の検入枚数を ${carry.next} にしました`, "ok");
  await settle(carry.row, "KEN");
}

/** 欄から離れたときに、決まる値を決めてもらう。 */
async function settle(row, changed = "") {
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/state", { ...collect(), row, changed });
    if (!live(mine)) return;            // 引き直したあとの画面へは塗らない
    paint(body, { since });
    // **重量を計算し直してよいか聞く。**
    //
    // VBA は重量が入っている行を触りませんでした(現物を量った値のほうが
    // 正しいため)。そのぶん、枚数を打ち直しても重量は前のまま ──
    // 食い違ったまま保存できます。黙って上書きも、黙って据え置きも
    // 重すぎるので、ここで聞きます。聞くかどうかを決めたのはサーバで
    // (`calculations.weight_needs_asking`)、ここは出して返すだけ。
    if (body.weight_ask) await askWeight(body.weight_ask);
  } catch (err) {
    toastError(err);
  }
  if (live(mine)) maybeAutosave();
}

/**
 * その行を空にする(✕)。
 *
 * **1行ずつ手で消すのが手間**でした ── 12個の欄を1つずつ選んで消して
 * 回ることになります。打ち間違えた行を消すだけなのに。
 *
 * **下の行は繰り上がりません。** 紙は12行の罫線が引かれた用紙で、
 * 行番号は紙の行番号です。繰り上げると、紙と画面で行がずれます。
 *
 * 消したあとは `settle` を通します ── 合計も作業時間も、消したぶんを
 * 引いて出し直す必要があるので。
 */
/**
 * 開始・終了の時/分をダブルクリック ── **いまの時刻を時と分の2欄へ**。
 *
 *     普通に入力も可能だが、ダブルクリックで2つのテキストボックスを
 *     簡単に埋めれる
 *
 * 時刻を決めるのは**サーバ**です(分の1の位を 0 か 5 に寄せる規則も
 * `logic/work_time.stamp`)。ここは「どの行の開始/終了か」を添えて、
 * 打ったときと同じ道(`/api/entry/state`)を通すだけ ── 作業時間の計算・
 * 次の行への引き継ぎも、打ったときと同じに走ります。
 *
 * 見るだけの画面(読み取りのみ・使えない欄)では何もしません。
 */
async function stampTime(input) {
  const which = input.dataset.stamp;
  const row = Number(input.dataset.row);
  if (!which || !row || input.readOnly || input.disabled) return;
  // **人が入れた値**として扱う(ツールが写した開始時刻の印は落とす)
  if (which === "start") forgetCarried(row);
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/state", {
      ...collect(), row, changed: which === "start" ? "KH" : "SH",
      stamp: { row, which },
    });
    if (!live(mine)) return;
    // 焦点のある欄も書き換える(いまダブルクリックした欄そのものなので)。
    // **頼んだあとに打った欄は別**(`since`)
    paint(body, { forceRow: row, since });
    if (body.stamp && !body.stamp.ok && body.stamp.message) {
      toast(body.stamp.message, "warn");
    }
    if (body.weight_ask) await askWeight(body.weight_ask);
  } catch (err) {
    toastError(err);
  }
  if (live(mine)) maybeAutosave();
}

/*
  ---- 行を空にする (✕) ----

  確かめは**押した ✕ のすぐ下**に出す(`#row-ask`)。ブラウザの確かめ
  (`confirm`)は画面のいちばん上に出るので、✕ から遠く、毎回マウスを
  運ぶ手間がありました。「空にする」が ✕ のすぐ下にあるので、続けて押すだけ。
  Esc・ほかの所を押す・表や画面を動かすと、何もせずに閉じます。
*/
let askingRow = 0;

function askClearRow(btn) {
  const row = Number(btn.dataset.clearRow);
  const tr = document.querySelector(`#grid-body tr[data-row="${row}"]`);
  const box = document.getElementById("row-ask");
  if (!tr || !box) return;
  const filled = [...tr.querySelectorAll("[data-family]")]
    .some((el) => String(el.value || "").trim());
  // **空の行は黙って何もしない。** 確かめを出しても答えは1つしかない
  if (!filled) { closeRowAsk(); return; }
  askingRow = row;
  // どの行かは番号と LOT で言う(行そのものも塗る ── CSS の aria-expanded)
  const lot = String(tr.querySelector('[data-family="LOT"]')?.value || "").trim();
  document.getElementById("row-ask-text").textContent =
    `${row}行目${lot ? `(${lot})` : ""}を空にしますか?`;
  box.hidden = false;
  // ✕ のすぐ下に置く ── 行の中身(LOT など)を隠さない。下に入らなければ上へ
  const at = btn.getBoundingClientRect();
  const left = Math.min(at.left - 2, window.innerWidth - box.offsetWidth - 8);
  const below = at.bottom + 4;
  const top = below + box.offsetHeight + 8 <= window.innerHeight
    ? below : Math.max(8, at.top - box.offsetHeight - 4);
  box.style.left = `${Math.max(8, left)}px`;
  box.style.top = `${top}px`;
  for (const other of document.querySelectorAll("[data-clear-row][aria-expanded]")) {
    other.removeAttribute("aria-expanded");
  }
  btn.setAttribute("aria-expanded", "true");
  document.getElementById("row-ask-yes").focus();
}

function closeRowAsk({ refocus = false } = {}) {
  const box = document.getElementById("row-ask");
  if (!box || box.hidden) return;
  box.hidden = true;
  const btn = document.querySelector(`[data-clear-row="${askingRow}"]`);
  btn?.removeAttribute("aria-expanded");
  if (refocus) btn?.focus();
  askingRow = 0;
}

async function clearRow(row) {
  const tr = document.querySelector(`#grid-body tr[data-row="${row}"]`);
  if (!tr) return;
  for (const el of tr.querySelectorAll("[data-family]")) {
    if (el.disabled || el.readOnly) continue;
    el.value = "";
    // **人が消した欄。** 前に頼んだ答えが遅れて着いても、消す前の値へ戻さない
    touched(el);
  }
  // 空にした行は、写した値も含めて無くなった
  forgetCarried(row);
  await settle(row, "");
  toast(`${row}行目を空にしました`, "ok");
}

/*
  ---- 順に打つ (v4.29.0) ── 行番号のダブルクリック ----

      日報を入力:VBAに合った機能なのだが作業時間の開始から順にmsgboxに入力していく
      モードがありました(マウスによる操作を減らす)同じ機能である必要はないが、
      作業開始 0815 enter 作業終了 0911 enter 作業人数 3 enter ~梱包数まで
      入力とエンターだけでも いけるモードはつくれないか 行の数字ダブルクリックで発火させる

  1 欄ずつ聞き、Enter で**表の欄へそのまま入れて**次へ進む(入れたら、欄を離れたときと
  同じくサーバへ送る ── 計算・重量の確かめ・包数の 1 は打ったときと同じに走る)。

    ・空のまま Enter … 今の値のまま次へ(開いたときは今の値が入っていて、選んである)
    ・Shift+Enter    … 前へ
    ・Esc / ほかの所を押す … やめる(それまでに入れたぶんは残る)

  **確かめるのは形だけ**(時刻は 4 桁の時分・人数や枚数は数字)。中身の良し悪しは
  これまでどおりサーバと保存前の確かめが見る。
*/
const SEQ_STEPS = [
  { key: "start", label: "作業開始", fields: ["KZ", "KH"], kind: "hhmm",
    hint: "時分を 4 桁で(例 0815)。3 桁(815)・8:15 でも入ります" },
  { key: "end", label: "作業終了", fields: ["SZ", "SH"], kind: "hhmm",
    hint: "時分を 4 桁で(例 0911)" },
  { key: "HIT", label: "作業人数", fields: ["HIT"], kind: "num", hint: "例 3" },
  { key: "AI", label: "合紙", fields: ["AI"], kind: "pick" },
  { key: "MAI", label: "個装単位 枚数", fields: ["MAI"], kind: "num", hint: "例 50" },
  { key: "TUT", label: "梱包単位 包数(梱包数)", fields: ["TUT"], kind: "num",
    hint: "例 2。空のままなら、枚数があれば 1 が入ります" },
];

const seq = { row: 0, step: 0 };

function seqField(family, row = seq.row) {
  return document.getElementById(`${family}${row}`);
}

/** 選ぶ欄(合紙)の選べるもの。空(選ばない)は 0、ほかは並びの番号 */
function seqChoices(step) {
  const el = seqField(step.fields[0]);
  return el ? [...el.options].map((o) => o.value) : [];
}

/** その欄の今の値を、聞く欄に出す形で(時刻は 0815) */
function seqCurrent(step) {
  const values = step.fields.map((f) => String(seqField(f)?.value || "").trim());
  if (step.kind === "hhmm") {
    const [h, m] = values;
    return h || m ? `${h.padStart(2, "0")}${m.padStart(2, "0")}` : "";
  }
  return values[0];
}

/**
 * 打たれた字を、その欄へ入れる値に読む。**読めなければ理由を返す。**
 * 返すのは { values: [欄ごとの値] } か { error }。空のままは { keep: true }。
 */
function seqParse(step, raw) {
  const text = String(raw || "").normalize("NFKC").trim();
  if (step.kind === "pick") {
    const choices = seqChoices(step);
    if (!text) return { keep: true };
    if (/^\d+$/.test(text)) {
      const n = Number(text);
      if (n === 0) return { values: [""] };
      const named = choices.filter((c) => c);
      if (n >= 1 && n <= named.length) return { values: [named[n - 1]] };
    }
    if (choices.includes(text)) return { values: [text] };
    return { error: `${choices.filter((c) => c).map((c, i) => `${i + 1}=${c}`).join("・")}・0=空 のどれかで` };
  }
  if (!text) return { keep: true };
  if (step.kind === "hhmm") {
    const digits = text.replace(/[:：.\s]/g, "");
    if (!/^\d{3,4}$/.test(digits)) return { error: "時分を 4 桁の数字で(例 0815)" };
    const h = Number(digits.slice(0, -2));
    const m = Number(digits.slice(-2));
    if (h > 23) return { error: "時は 0〜23 で" };
    if (m > 59) return { error: "分は 0〜59 で" };
    return { values: [String(h).padStart(2, "0"), String(m).padStart(2, "0")] };
  }
  if (!/^\d+(\.\d+)?$/.test(text)) return { error: "数字で" };
  return { values: [text] };
}

function seqPaint() {
  const step = SEQ_STEPS[seq.step];
  const input = document.getElementById("seq-entry-input");
  document.getElementById("seq-entry-title").textContent = `${seq.row}行目を順に打つ`;
  document.getElementById("seq-entry-count").textContent = `${seq.step + 1} / ${SEQ_STEPS.length}`;
  document.getElementById("seq-entry-label").textContent = step.label;
  let hint = step.hint || "";
  if (step.kind === "pick") {
    const named = seqChoices(step).filter((c) => c);
    hint = `${named.map((c, i) => `${i + 1} = ${c}`).join(" / ")} / 0 = 空(字でも入ります)`;
  }
  document.getElementById("seq-entry-hint").textContent = hint;
  const error = document.getElementById("seq-entry-error");
  error.hidden = true;
  error.textContent = "";
  // 進み具合 ── どこまで入れて、いまどこか
  const list = document.getElementById("seq-entry-steps");
  list.replaceChildren(...SEQ_STEPS.map((s, i) => {
    const li = document.createElement("li");
    if (i === seq.step) li.setAttribute("aria-current", "step");
    const now = seqCurrent(s);
    // 進み具合は短く(「梱包単位 包数(梱包数)」→「梱包単位 包数」)
    li.append(`${s.label.replace(/\s*[(（].*?[)）]/g, "")} `);
    if (now) {
      const b = document.createElement("b");
      b.textContent = s.kind === "hhmm" ? `${now.slice(0, 2)}:${now.slice(2)}` : now;
      li.append(b);
    } else {
      li.append("—");
    }
    return li;
  }));
  input.inputMode = step.kind === "pick" ? "text" : "numeric";
  input.value = seqCurrent(step);
  input.focus({ preventScroll: true });
  input.select();
}

function seqPlace(row) {
  const box = document.getElementById("seq-entry");
  const cell = document.querySelector(`#grid-body tr[data-row="${row}"] td.rowno`);
  if (!box || !cell) return;
  // 行のすぐ下(行の中身を隠さない)。下に入らなければ上へ
  const at = cell.getBoundingClientRect();
  const below = at.bottom + 4;
  const top = below + box.offsetHeight + 8 <= window.innerHeight
    ? below : Math.max(8, at.top - box.offsetHeight - 4);
  const left = Math.min(Math.max(8, at.left), window.innerWidth - box.offsetWidth - 8);
  box.style.left = `${Math.max(8, left)}px`;
  box.style.top = `${top}px`;
}

function seqOpen(row) {
  const box = document.getElementById("seq-entry");
  if (!box || !row) return;
  // 見るだけの直・使えない欄(呼び出し中の鍵など)では開かない
  const locked = SEQ_STEPS.some((s) => s.fields.some((f) => {
    const el = seqField(f, row);
    return !el || el.disabled || el.readOnly;
  }));
  if (locked) { toast("この行はいま打てません", "warn"); return; }
  closeRowAsk();
  seq.row = row;
  seq.step = 0;
  for (const tr of document.querySelectorAll("#grid-body tr")) delete tr.dataset.focus;
  const tr = document.querySelector(`#grid-body tr[data-row="${row}"]`);
  if (tr) tr.dataset.focus = "1";
  // 行を画面の中ほどへ(窓を行の下か上に置く余地を作る)。**中身を入れてから測って置く**
  tr?.scrollIntoView({ block: "center" });
  box.hidden = false;
  seqPaint();
  seqPlace(row);
}

function seqClose({ next = false } = {}) {
  const box = document.getElementById("seq-entry");
  if (!box || box.hidden) return;
  box.hidden = true;
  const row = seq.row;
  seq.row = 0;
  // 打ち終えたら次の行のロット№へ(続けて打てる)。やめたときは、いた欄へ
  const target = next ? (seqField("LOT", row + 1) || seqField("TUT", row))
                      : seqField(SEQ_STEPS[seq.step]?.fields[0] || "KZ", row);
  if (target && !target.disabled) {
    target.focus();
    if (target.tagName === "INPUT") target.select();
  }
}

/** いまの欄を表へ入れる。**読めなければ止まって理由を出す** */
function seqCommit() {
  const step = SEQ_STEPS[seq.step];
  const got = seqParse(step, document.getElementById("seq-entry-input")?.value);
  if (got.error) {
    const error = document.getElementById("seq-entry-error");
    error.textContent = got.error;
    error.hidden = false;
    document.getElementById("seq-entry-input")?.select();
    return false;
  }
  const row = seq.row;
  if (got.keep) {
    // 包数を空のまま通った ── 欄を離れたときと同じく送る(枚数があれば 1 が入る)
    if (step.key === "TUT") later(`settle:TUT${row}`, () => settle(row, "TUT"));
    return true;
  }
  let changed = false;
  step.fields.forEach((family, i) => {
    const el = seqField(family);
    if (!el || el.value === got.values[i]) return;
    el.value = got.values[i];
    // **人が打った値**(前に頼んだ答えが遅れて着いても戻さない)
    touched(el);
    changed = true;
  });
  if (!changed) return true;
  // 開始時刻を人が入れた ── 写した印は落とす(以後ツールは消さない)
  if (step.key === "start") forgetCarried(seq.row);
  // 欄を離れたときと同じく送る(計算・重量の確かめ・包数の 1)
  const family = step.fields[step.fields.length - 1];
  later(`settle:${family}${row}`, () => settle(row, family));
  return true;
}

function seqKey(event) {
  if (event.key === "Escape") {
    event.preventDefault();
    seqClose();
    return;
  }
  if (event.key !== "Enter") return;
  // 日本語の変換を確定する Enter は取らない
  if (event.isComposing || event.keyCode === 229) return;
  event.preventDefault();
  if (event.shiftKey) {
    if (seq.step > 0) { seq.step -= 1; seqPaint(); }
    return;
  }
  if (!seqCommit()) return;
  if (seq.step + 1 >= SEQ_STEPS.length) {
    toast(`${seq.row}行目を打ち終えました`, "ok");
    seqClose({ next: true });
    return;
  }
  seq.step += 1;
  seqPaint();
}

/** 「重量を変更しますか？」。**はい**なら、その行だけ計算し直す。 */
async function askWeight(ask) {
  if (!confirm(ask.message)) return;      // いいえ ── 入っている値のまま
  const mine = gen;
  try {
    const since = editSeq;
    const body = await send("/api/entry/state",
                            { ...collect(), row: ask.row, redo_weight: [ask.row] });
    if (!live(mine)) return;
    // 聞いているあいだ・頼んだあとに打った欄は、打った値のまま(`since`)
    paint(body, { since });
    toast(`${ask.row}行目の重量を ${ask.next} にしました`, "ok");
  } catch (err) {
    toastError(err);
  }
}

/*
  自動保存 (`NippouDB_AutoSave` 相当)。

  **書いてよいかはサーバが決める。** ここは「入力が動いた」と伝えるだけ。
  間引きの間隔も、呼出モード中に他の直へ書かないことも、画面には判断
  できない ── タブを開き直せば間引きは最初からになるし、いま何を開いて
  いるかもサーバしか知らない。

  応答の `saved` が false なら、まだその時ではなかっただけ(理由は
  `skipped`)。**失敗ではないので騒がない。**
*/
async function maybeAutosave() {
  // **打てるタブでなければ送らない。** サーバは 409 で断るので害は
  // ありませんが、断られるだけの要求を毎回飛ばすとログが埋まり、
  // 本当に断られた回が読めなくなります
  if (!tabLock.mayEdit()) return;
  if (!onScreen()) return;              // 日報入力を出たあと(空の中身を送らない)
  const note = document.getElementById("save-note");
  const mine = gen;
  try {
    // `mute`: 断られても「断られた」の音にしない(押していない場面で驚かせない ──
    // 下のトーストと同じ理由)
    let since = 0;
    let sent = "";
    const body = await inOrder(() => {
      // 順番が来たときに画面が引き直されていたら送らない(新しい画面の中身を
      // 前の画面の自動保存として送らない)
      if (!live(mine) || !onScreen()) return { saved: false, skipped: "" };
      since = editSeq;
      sent = snap();
      return api.post("/api/entry/save", { ...collect(), silent: true }, { mute: true });
    });
    if (!live(mine)) return;
    if (body.saved) noteSaved(sent, editSeq !== since);
    // **画面のページと書き先が違う。** 書いていません(`screen_mismatch`)。
    // 黙っていると、打ち続けた行がどこにも入らないまま進みます
    if (body.page_moved) { showPageMoved(body.page_moved); return; }
    // **見送られた理由が「直が変わった」なら、帯にも出す。** 1分ごとの
    // 見張りが拾うより先に分かるので、待たせない
    const moved = body.shift_changed;
    if (moved) showShiftMoved(moved.crossed ? moved.message : "");
    if (!note) return;
    if (body.saved) {
      note.textContent = `自動保存: ${body.saved_at || ""}`;
      note.dataset.state = "saved";
    } else {
      note.textContent = body.skipped || "";
      note.dataset.state = "waiting";
    }
  } catch (err) {
    // 自動保存の失敗はトーストにしない(操作していない場面で驚かせる)。
    // 明示的な保存のときに同じ理由が出る
    //
    // **理由は添えます。** 「自動保存できませんでした」だけでは、何を直せば書けるように
    // なるのか分かりません(LOT の重複は自動保存も断ります ── 直すまで打ちかけは手元に
    // 残りません)。理由はサーバの断りの一行目(通信が切れたときは api.js の文言)
    if (note) {
      const why = String(err?.message || "").split("\n")[0];
      note.textContent = why ? `自動保存できませんでした: ${why}` : "自動保存できませんでした";
      note.dataset.state = "failed";
    }
  }
}

/*
  集計CSVの書き出し結果。**出せなかったときだけ、はっきり出します。**

  保存は成功しているので騒ぎ立てません ── ただ、共有のフォルダへ届いて
  いないことに気づかないと、**古いCSVを最新だと思って読む人が出ます。**
  出せたときは出し先を静かに添えるだけ(`out-dir` の行に出ています)。
*/
function showExport(result) {
  const note = document.getElementById("export-note");
  if (!note) return;
  if (!result) {                    // 自動保存のときは付いてこない
    note.hidden = true;
    return;
  }
  note.hidden = false;
  note.textContent = result.message || "";
  note.className = result.ok ? "msg msg--info" : "msg msg--warn";
}

/**
 * 断り1件ずつに「どの直の、どのページの話か」を添える。
 *
 * サーバはページと行(`page` / `row`)を持たせて返しますが、**どの直の
 * ものか**は結果ぜんぶで1つ(チェック・保存)か、直ごとの束(共有へ保存)
 * です。開くボタンを出すにはその2つを1件ずつに落とす必要があるので、
 * ここで混ぜます。
 */
function withAt(findings, key) {
  return (findings || []).map((f) => ({
    ...f,
    at: {
      report_date: key?.report_date || "", line: key?.line || "",
      shift: key?.shift || "", page: f.page || 0,
    },
  }));
}

/**
 * 断りに書いてある場所へ、実際に行く。
 *
 * **「そのページを開いて直してください」だけでは開けません。**
 * 9月15日の1直を名指しで断られても、そこへ行く道が画面に無く、
 * 「1直は見たくても見れない　当然治せない」で止まっていました。
 *
 * 行き方は2つあり、**どちらになるかは相手が誰の記録か**で決まります:
 *
 *     いまの直・いまのライン … ページ移動(`/api/settings/page`。誰でも)
 *     それ以外               … 呼び出し(`/api/settings/recall`。管理者)
 *
 * 通してよいかを決めるのはサーバ(`recall_refusal`)なので、ここは
 * どちらの口を叩くかだけを選びます。
 */
async function openFinding(at) {
  const el = document.getElementById("sheet-key");
  const sameShift = el
    && el.dataset.openedDate === at.report_date
    && el.dataset.openedShift === at.shift
    && (el.dataset.openedLine || "") === (at.line || "");
  try {
    // 移る前に打ちかけを置く。**確定はしない**(`draft`)── 直しに行く
    // ために開くのだから、直っていないことを理由に止めては意味がない
    if (!await saveDraft()) return;
    const body = sameShift
      ? await api.post("/api/settings/page", { page: at.page || 1 })
      : await api.post("/api/settings/recall", {
          report_date: at.report_date, line: at.line,
          shift: at.shift, page: at.page || 1,
        });
    toast(body.message, "ok");
    // 書き先が替わった。**置いた中身を「書いたもの」にしてから移る**(閉じる
    // 間際の送信が、前のページの中身を開いた先へ送らないように)
    markSaved();
    location.href = body.next || "/";
  } catch (err) { toastError(err); }
}

/**
 * 確かめた結果を1か所に出す。**下見も、断られたときも同じ場所。**
 *
 * 出どころは3つあります(「この直をチェック」/「保存(確定)」に断られた /
 * 「共有へ保存」に断られた)が、**見た目は1つ**にします ── 同じ7項目
 * なので、場所や形が変わると別のものに見えます。
 */
function showFindings(message, ok, findings, source = "") {
  const panel = document.getElementById("check-panel");
  const head = document.getElementById("check-head");
  const list = document.getElementById("check-list");
  if (!panel || !head || !list) return;
  head.textContent = message;
  head.className = `msg msg--${ok ? "ok" : "error"}`;
  list.replaceChildren(...(findings || []).map(findingItem));
  // どこから出したか(`save` … 保存(確定)・次ページ発行に断られた)。下の `dropSaveRefusal`
  panel.dataset.source = source;
  panel.hidden = false;
}

/**
 * 「保存(確定)」に断られたときの欄を下げる(**次の保存が通った・別の理由で断られた**とき)。
 *
 * 前は残したままでした。直して「保存しました」と出ても、すぐ上に赤い「保存できません ──
 * 梱包数が…」が出たままで、**直したのにまだ駄目なのか**と読めます。別の理由(開始と終了が
 * 同じ)で断られたときも、直したあとの古い断りが並んだままでした。
 *
 * 下げるのは保存の断りだけです。「この直をチェック」・共有へ保存の断りは、押した人が
 * 読み終えるまで残します(保存しただけでは直っていないことがあるので)。
 */
function dropSaveRefusal() {
  const panel = document.getElementById("check-panel");
  if (panel && panel.dataset.source === "save") panel.hidden = true;
}

/** 断りの一文の頭(1行目)。中身は下の一覧に1件ずつ出るので、見出しでは繰り返さない */
function firstLine(message) {
  return String(message || "").split("\n")[0];
}

/**
 * 断り1件を `<li>` にする。**出す場所が変わっても同じ形。**
 *
 * 「この直をチェック」も、断られたときも、押す前から出している帯
 * (`#shift-findings`)も、ここを通ります ── 同じ7項目なので、場所で
 * 形が変わると別のものに見えます。
 */
function findingItem(f) {
  const li = document.createElement("li");
  li.textContent = (f.where ? `${f.where} ` : "") + f.message;
  // **「いま直せ」と「直の終わりに要る」は別の話。**
  // 8時に1行目を打った人に「17時まで入れろ」とだけ出ると、
  // 打ち間違いだと思って探し始めます
  if (f.at_shift_end) {
    const when = document.createElement("b");
    when.className = "badge badge--todo";
    when.textContent = "直の終わりまでに";
    li.prepend(when, " ");
  }
  if (f.how) {
    const how = document.createElement("span");
    how.className = "lead";
    how.textContent = ` — ${f.how}`;
    li.append(how);
  }
  // **直しに行くボタンを、断りの隣に置く。** 「1ページ 1行目」と
  // 言われても、いま出ているのが2ページ目なら、その行は画面のどこにも
  // ありません ── 「停止内訳にない記号です　いや何も入ってませんけど」
  // は、これで起きていました
  const el = document.getElementById("sheet-key");
  const sameShift = f.at && el
    && el.dataset.openedDate === f.at.report_date
    && el.dataset.openedShift === f.at.shift
    && (el.dataset.openedLine || "") === (f.at.line || "");
  // **いま出ているものへ行くボタンは出しません。** ページの分からない
  // 断り(直ぜんぶの話。休憩・作業時間の合計)は、その直を開いていれば
  // もう目の前にあります
  const here = sameShift
    && (!f.at.page
        || Number(el.dataset.openedPage || 0) === Number(f.at.page));
  if (f.at && f.at.report_date && f.at.shift && !here) {
    const go = document.createElement("button");
    go.type = "button";
    go.className = "btn btn--sm";
    go.style.marginInlineStart = "var(--sp-2)";
    go.textContent = f.at.page
      ? `${f.at.report_date} ${f.at.shift} ${f.at.page}ページ目を開く`
      : `${f.at.report_date} ${f.at.shift} を開く`;
    go.addEventListener("click", () => { openFinding(f.at); });
    li.append(" ", go);
  }
  return li;
}

/**
 * この直の直すところ ── **押す前から出しておく帯。**
 *
 *     設定タブ内で不備は当然確認できるとしても（管理者用）
 *     入力しか一般作業者は開かないので
 *     そこで何故ダメかが見えないと意味がないかと
 *
 * 7項目の結果が画面に出るのは、これまで**何かを押して断られたとき**
 * だけでした。前の直のぶんは上の帯が理由まで残していたのに、自分が
 * いま打っている直は、直の終わりに断られるまで分かりません。
 *
 * **分けるのはサーバ**(`logic/entry_findings`)。ここは写すだけです ──
 * 「いま直すもの」と「直の終わりまでに」を混ぜると、1行目から赤い
 * 画面になって、そのうち誰も読まなくなります。
 */
function paintShiftFindings(standing) {
  const box = document.getElementById("shift-findings");
  const head = document.getElementById("shift-findings-head");
  const list = document.getElementById("shift-findings-list");
  if (!box || !head || !list) return;
  if (!standing || !standing.counted) {
    box.hidden = true;
    return;
  }
  box.hidden = false;
  box.dataset.level = standing.level || "";
  // **主語を先に。** 上の赤い帯は前の直、この帯はいまの直のこと
  const about = document.getElementById("shift-findings-about");
  if (about) about.textContent = standing.about || "";
  head.textContent = standing.headline || "";
  // **いま直すものが先。** 終わりまでのぶんは後ろに、灰色の印つきで
  const rows = [...(standing.now || []), ...(standing.at_end || [])];
  const at = {
    report_date: standing.report_date, line: standing.line,
    shift: standing.shift,
  };
  list.replaceChildren(...rows.map(
    (f) => findingItem({ ...f, at: { ...at, page: f.page || 0 } })));
}

/*
  保存(確定)。

  **直の変わり目をまたいでいたら、サーバが 409 で止めます**(書く前に)。
  そのときは「どちらの直へ入れるか」を出し、選ばれた答えを添えて
  投げ直します ── 選択肢も文言もサーバのもので、ここは出して返すだけ。

  `shiftChoice` が付いているのは、その投げ直しのときだけです。

  **書けたかどうかを返します。** ページ移動は「先に保存してから移る」ので、
  書けていないのに移ると打ちかけが消えます。
*/
async function saveNow(shiftChoice = "") {
  const mine = gen;
  let since = 0;
  try {
    // 確定保存には `silent` を付けない。**間引きの対象外**で、
    // 押したときは必ず書く(サーバが判断するのは自動保存だけ)
    let sent = "";
    const body = await inOrder(() => {
      since = editSeq;
      sent = snap();
      const payload = collect();
      if (shiftChoice) payload.shift_choice = shiftChoice;
      return api.post("/api/entry/save", payload);
    });
    if (!live(mine)) return Boolean(body.saved);
    const typed = editSeq !== since;
    // **保存を待つあいだに打った欄は、打った値のまま**(`since`)。前は応答で
    // 画面ぜんぶを塗り直していて、押してから打った1文字が消えていました
    paint(body, { since });
    if (body.saved) noteSaved(sent, typed);
    // 書けたのだから、帯の知らせも前に断られた欄も、もう役目を終えている
    if (body.saved) {
      showShiftMoved("");
      dropSaveRefusal();
    }
    showExport(body.export);
    return Boolean(body.saved);
  } catch (err) {
    if (!live(mine)) return false;
    if (err.status === 409 && err.body?.shift_changed?.crossed) {
      // **断りではなく、聞き返し。** トーストは出さない ── 数秒で
      // 消えるものに「どちらへ入れるか」を任せられない
      if (err.body) paint({ ...err.body, message: "" }, { since });
      showShiftMoved(err.body.shift_changed.message);
      return askShift(err.body.shift_changed);
    }
    // **画面のページと書き先が違う**(409 `page_moved`)。書いていません。
    // 画面ぜんぶは付いてこないので塗らない
    if (err.body?.page_moved) {
      showPageMoved(err.body.page_moved);
      return false;
    }
    // 422(LOT重複)は画面ぜんぶも返ってくる。断られた画面が
    // 古いままにならないよう、そちらも写す(待つあいだに打った欄は残す)
    if (err.body) paint({ ...err.body, message: "" }, { since });
    // 保存前チェックで断られたときは、**「この直をチェック」と同じ場所へ**。
    // トーストは数秒で消えるので、7項目の断りをそこだけに載せると、
    // 目を離した隙に「なぜ保存できないのか」が画面から消えます
    if (err.body?.check_findings?.length) {
      showFindings(firstLine(err.body.message), false,
                    withAt(err.body.check_findings, err.body), "save");
      if (err.body.sound) {
        playKey(err.body.sound).catch(() => { /* 文言は出ている */ });
      }
    } else {
      // 別の理由(行の時刻・LOT の重複など)で断られた。前の保存の断りはもう古い
      dropSaveRefusal();
    }
    toastError(err);
    return false;
  }
}

/**
 * 打ちかけのまま置く。**確定ではないので、7項目の関門を通りません。**
 *
 * ページを見に行く前に呼びます ── 見るだけの操作を関門で止めると、
 * 「1ページ目が直っていないので1ページ目を開けない」になります。
 * 直すために開くのですから、そこは通します。
 *
 * 置けたかどうかを返します(直の変わり目の聞き返しなど、置けない場面は
 * まだあります ── そのときは移りません)。
 */
async function saveDraft() {
  return (await placeDraft()).ok;
}

/**
 * 打ちかけを置いて、**どうなったか**を返す(`saveDraft` の中身)。
 *
 *     ok      … 置けた(または置くまでもない ── 空の紙)
 *     crossed … 直が変わっていて見送られた。**置けていません**(どちらへ入れるかを訊く)
 *     moved   … 画面のページと書き先が違って見送られた。**置けていません**
 *
 * 前は「見送られた(skipped)」をまとめて「置けた」と読んでいたので、直の
 * 変わり目に読み直しを押すと、打ちかけがどこにも置かれないまま消えていました。
 */
async function placeDraft(shiftChoice = "") {
  const mine = gen;
  let since = 0;
  try {
    let sent = "";
    const body = await inOrder(() => {
      since = editSeq;
      sent = snap();
      const payload = { ...collect(), draft: true };
      // 直の変わり目で選ばれた答え(`askShift`)。打ちかけのまま、選んだ直へ置く
      if (shiftChoice) payload.shift_choice = shiftChoice;
      return api.post("/api/entry/save", payload);
    });
    if (!live(mine)) return { ok: Boolean(body.saved) };
    if (body.page_moved) {
      showPageMoved(body.page_moved);
      return { ok: false, moved: body.page_moved };
    }
    if (body.shift_changed?.crossed) {
      paint({ ...body, message: "" }, { since });
      // 置けなかった理由を帯に出す(移る・読み直す前なら、このあと訊きます)
      showShiftMoved(body.shift_changed.message);
      return { ok: false, crossed: body.shift_changed };
    }
    // **打っていない紙は「書けなかった」ではありません。**
    // サーバは1行も打っていない紙を作りません(空の紙を残さないため)。
    // ここを「保存できなかった」と読むと、移る手前で止まります
    const ok = Boolean(body.saved) || Boolean(body.skipped);
    const typed = editSeq !== since;
    paint({ ...body, message: "" }, { since });
    if (ok) noteSaved(sent, typed);
    return { ok };
  } catch (err) {
    if (!live(mine)) return { ok: false };
    if (err.body?.page_moved) {
      showPageMoved(err.body.page_moved);
      return { ok: false, moved: err.body.page_moved };
    }
    if (err.body) paint({ ...err.body, message: "" }, { since });
    // **空の紙は、失いようがない。**
    //
    //     直してほしいといいつつないから直せないんですが
    //
    // 断りの「◯ページ目を開く」は、移る前に打ちかけを置きます。
    // その保存が「まだ1行も打っていません」で断られると、開くほうまで
    // 黙って止まっていました ── 開いたばかりの画面は空なので、
    // **直しに行こうとするときほど**止まります
    if (err.code === "empty_sheet") { markSaved(); return { ok: true }; }
    toastError(err);
    return { ok: false };
  }
}

/**
 * 画面のページと書き先が違う(`screen_mismatch`)。**書いていません。**
 *
 * トーストは数秒で消えるので、保存の並びの一言にも残します。画面を引き直す
 * までは、この画面の保存はどれも同じ断りになります。
 */
function showPageMoved(found) {
  const text = found?.message || "画面のページと書き先が違うので保存しませんでした";
  toast(text, "warn");
  const note = document.getElementById("save-note");
  if (note) {
    note.textContent = "画面のページと書き先が違うので保存しませんでした ── 画面を読み直してください";
    note.dataset.state = "failed";
  }
}

/**
 * どちらの直へ入れるかを訊く。**選ばれるまで1行も書かれていない。**
 *
 * 書けたかどうかで解ける約束を返します(選ばずに閉じたら false)── 移る前・
 * 読み直す前の保存がこれを待ちます(v4.24.0。待たずに移ると、選ぶ前に
 * 打ちかけが画面ごと消えていました)。
 */
function askShift(moved, { draft = false } = {}) {
  const why = document.getElementById("shift-modal-why");
  const box = document.getElementById("shift-modal-choices");
  const modal = document.getElementById("shift-modal");
  if (!why || !box || !modal) {
    // 置き場所が無い画面。**黙って諦めない** ── 選べないままだと
    // 保存できないので、せめて理由は出す
    toast(moved.message, "warn");
    return Promise.resolve(false);
  }
  let answer = () => {};
  const done = new Promise((resolve) => { answer = resolve; });
  // 選ばずに閉じた(✕・Esc・背景)。**閉じ方は modals.js が持つ**ので、窓が
  // 隠れたことで見る
  const watch = new MutationObserver(() => {
    if (modal.hidden && !picking) { watch.disconnect(); answer(false); }
  });
  let picking = false;
  why.textContent = moved.message;
  box.replaceChildren();
  for (const choice of moved.choices || []) {
    const row = document.createElement("button");
    row.className = "pick__row";
    row.type = "button";
    row.innerHTML = "";
    const head = document.createElement("b");
    head.textContent = choice.label;
    const note = document.createElement("small");
    note.textContent = choice.note || "";
    row.append(head, note);
    row.addEventListener("click", async () => {
      picking = true;
      watch.disconnect();
      closeModal("shift-modal");
      // 移る前の保存なら打ちかけのまま置く(確定の関門は通さない)
      answer(draft ? (await placeDraft(choice.value)).ok : await saveNow(choice.value));
    });
    box.appendChild(row);
  }
  openModal("shift-modal");
  watch.observe(modal, { attributes: true, attributeFilter: ["hidden"] });
  return done;
}

/*
  [最新のページに戻る] (呼出モード中だけ出る)

  **直していた値を添えて送る。** サーバが呼出モードを解くより先に
  保存するので、「直して、戻る」で消えることがない
  (VBA `NippouDB_BackToCurrent` が先頭で silentMode 保存するのと同じ)。
*/
async function backToCurrent() {
  try {
    const body = await api.post("/api/settings/back", collect());
    toast(body.message, body.page_moved ? "warn" : "ok");
    // **書けたもの(か、書けない紙)として移る。** 閉じる間際の送信が、直していた
    // ページの中身を、戻った先の最新のページへ書いていました
    markSaved();
    location.href = body.next || "/";
  } catch (err) { toastError(err); }
}

/**
 * 画面を出る前(ほかの画面へ・「終了」)。**打ちかけを置いてから出る。**
 *
 * 自動保存は1分に1回なので、そのあいだに打った行は画面にしか無い。
 * 置けなければ、移ってよいかを訊く(黙って捨てない)。
 */
async function keepTyped() {
  if (!unsaved() || !tabLock.mayEdit()) return true;
  const placed = await placeDraft();
  if (placed.ok) { noteKept(); return true; }
  if (!mayAsk()) return false;
  // **直が変わっていた。** どちらへ入れるかを訊いてから移る(訊かずに移ると、
  // 打ちかけはどこにも置かれずに消えます)
  if (placed.crossed && await askShift(placed.crossed, { draft: true })) return true;
  if (placed.moved) {
    return confirm(`${placed.moved.message || "画面のページと書き先が違います。"}\n\n`
                   + "このまま続けると、この画面の打ちかけは消えます。続けますか?");
  }
  return confirm("打ちかけの行を保存できませんでした。\n"
                 + "このまま続けると、保存していない行は消えます。続けますか?");
}

export function start() {
  // **新しい画面の回。** これより前に出した要求の答えは、この画面へ塗らない
  gen += 1;
  beforeLeave(keepTyped);
  // 前に閉じたとき、確定していない行を黙って置いていた。**勝手に確定しない** ── 知らせるだけ
  if (uiMemory.getItem("nippou.entry.kept")) {
    uiMemory.removeItem("nippou.entry.kept");
    toast("前回の書きかけがあります。まだ保存(確定)していません。内容を確かめて「保存」を押してください。", "warn");
  }
  // 済んだ操作(全停入力・帯の ✕ など、ほかの部品)のあとに「書いたもの」にする口
  onSaved(markSaved);
  // 作業停止①〜⑤の切り替え(見出しの ①〜⑤・行の「停止」の欄)
  document.addEventListener("click", (ev) => {
    const to = ev.target.closest?.("[data-stop-to]");
    if (to) { showStopSlot(Number(to.dataset.stopTo)); return; }
    const jump = ev.target.closest?.("[data-stop-jump]");
    if (jump) {
      const no = Number(jump.dataset.stopJump);
      showStopSlot(no);
      document.getElementById(`${STOP_SLOTS[no - 1][0]}${jump.dataset.row}`)?.focus();
    }
  }, { signal: pageSignal() });
  document.addEventListener("focusin", (ev) => revealStop(ev.target),
                            { capture: true, signal: pageSignal() });
  // **作業停止は記号と時間を組で**(v4.46.5)。組の欄から、組の外の欄へ移ろうとしたとき、
  // 記号だけ(時間が空・0)か時間だけなら、足りないほうの欄へ戻して言う ──
  // 「停止理由選択後時間を入れなくても進めれる」。組の中(記号⇔時間)の行き来は止めない。
  // 保存(確定)・新しいページはサーバも断る(`logic/work_time.stop_pair_problem`)
  document.getElementById("grid-body")?.addEventListener("focusout", (ev) => {
    const el = ev.target;
    const no = STOP_SLOT_OF[el?.dataset?.family || ""];
    if (!no || el.readOnly || el.disabled) return;
    const next = ev.relatedTarget;
    // 画面の外(ボタン・別の窓)へ出たときは止めない(保存はサーバが断る)
    if (!next || !next.closest?.("#grid-body")) return;
    const [codeFamily, timeFamily] = STOP_SLOTS[no - 1];
    const row = el.dataset.row;
    if (next.dataset?.row === row && [codeFamily, timeFamily].includes(next.dataset?.family)) return;
    const code = document.getElementById(`${codeFamily}${row}`);
    const time = document.getElementById(`${timeFamily}${row}`);
    if (!code || !time) return;
    const hasCode = Boolean((code.value || "").trim());
    const minutes = Number(String(time.value || "").replace(/[^0-9.]/g, "")) || 0;
    const mark = STOP_MARKS[no - 1] || String(no);
    let back = null;
    let message = "";
    if (hasCode && minutes <= 0) {
      back = time;
      message = `${row}行目：作業停止${mark}の時間(分)を打ってください(停止でなければ記号を消す)`;
    } else if (!hasCode && minutes > 0) {
      back = code;
      message = `${row}行目：作業停止${mark}の記号を選んでください(停止でなければ時間を消す)`;
    }
    if (!back) return;
    toast(message, "warn");
    // 移った先の焦点が決まってから戻す
    setTimeout(() => { revealStop(back); back.focus(); back.select?.(); }, 0);
  }, { signal: pageSignal() });
  for (const name of ["input", "change"]) {
    document.addEventListener(name, (ev) => {
      if (STOP_SLOT_OF[ev.target?.dataset?.family || ""]) paintStopSums();
    }, { signal: pageSignal() });
  }
  paintStopSums();
  // **どの欄でも、打ったら数える。** 打てる字に決まりのある欄(LOT・時刻)だけ
  // 数えていて、材・寸法のような自由な欄は「打っていない」扱いだった
  // (閉じる前に置かず、途中まで打った「A110」が残った)
  for (const name of ["input", "change"]) {
    document.addEventListener(name, (ev) => {
      const el = ev.target;
      if (el && el.matches
          && el.matches("[data-row][data-family], [data-header], [data-check]")) touched(el);
      // 理由の欄・昼稼働も同じ(前は数えておらず、書いても「打っていない」扱い)
      else if (el && el.matches && el.matches("[data-reason], #hd-day-shift")) touched(el);
    }, { capture: true, signal: pageSignal() });
  }
  // 閉じる・読み直す(F5)。返事は待てないので、置くだけ送る
  //
  // **送る中身には、この画面がどのページか(と描いた時刻)が入っています**
  // (`collect().opened`)。書き先がもう別のページなら、サーバは書きません
  // (`screen_mismatch`)── 次ページ発行・戻る・全停のあとの送信が、古い
  // ページの中身を新しい書き先へ書いていました
  window.addEventListener("pagehide", () => {
    if (unsaved() && tabLock.mayEdit()) {
      api.beacon("/api/entry/save", { ...collect(), draft: true });
    }
  }, { signal: pageSignal() });
  // **打つ画面はここだけなので、取り合うのもここだけ。** グラフや集計を
  // 2枚目で開くのはふつうの使い方なので、そこまで止めると邪魔になる
  tabLock.start();
  // **サーバが描いた「見るだけ」を、そのまま効かせる。** `paint()` を
  // 待つと最初の1回だけ打ててしまう(`applyReadOnly` に理由を書いてあります)
  applyReadOnly(!document.getElementById("read-only")?.hidden);
  // 直の始まりも同じ ── 帯はサーバが描いていますが、表を伏せるのは
  // JS の仕事なので、`paint()` を待つと**開いた直後だけ打ててしまいます**
  //
  // 前の直の始末も同じです。**サーバが描いた状態をそのまま効かせます**
  // ── ここを `paint()` に任せると、止まっているはずの画面が最初の
  // 1回だけ打ててしまい、関門の意味がなくなります
  const handoverBox = document.getElementById("handover");
  const pickBox = document.getElementById("shift-pick");
  paintNeedsWorker({
    needs_worker: !document.getElementById("start-shift")?.hidden,
    needs_line: !document.getElementById("terminal-line-note")?.hidden,
    // **開いた直後から**、集計から除く人のページの時間・停止を止める(v4.52.2。前は渡しておらず、
    // 開いた・開き直したページで打てていた。止まるのは作業者を選び直したときだけだった)
    time_locked: !document.getElementById("auto-time-note")?.hidden,
    handover: { blocked: handoverBox?.dataset.blocked === "1" },
    shift_pick: pickBox && !pickBox.hidden ? {
      message: document.getElementById("shift-pick-why")?.textContent || "",
      choices: [...pickBox.querySelectorAll("[data-pick-shift]")].map((b) => ({
        report_date: b.dataset.pickDate, shift: b.dataset.pickShift, label: b.textContent })),
    } : null,
  });
  document.body.classList.toggle(
    "handover-blocked", handoverBox?.dataset.blocked === "1");

  // 前の画面のぶんが残っていることがある(ES モジュールは読み直されない)
  stopTimers();
  // 「最後に引いたロット」も紙ごと(前のページの同じ行と同じ番号を打つと、
  // 引かないまま材・調質が空で残っていた)
  lastLookedUp.clear();
  askingRow = 0;
  lastProblem = "";
  // 紙を開き直したら、聞いた行は忘れる(開いた紙の空の「その他」は1度だけ聞く)
  reasonAsked.clear();
  breakAsked.clear();
  breakProblemSeen.clear();
  breakSeeded = false;
  breakCheckRow = null;
  breakEditSeq = 0;

  markRow = 0;
  pickedHiki = "";
  endChipRow = 0;
  // 画面が持って来た「行ごとの印」を出発点にする。無いと、開いた直後に
  // 行を選んでもボタンが点かない(サーバへ1度投げるまで分からない)
  lastMarks = null;
  try {
    const seed = document.getElementById("entry-marks");
    if (seed) lastMarks = JSON.parse(seed.textContent);
  } catch (err) {
    console.warn("[entry] 最初の印を読めません:", err);
  }
  paintMarks(null);

  // **開いた最初の一瞬から、直すところを出す。**
  //
  //     「入力しか一般作業者は開かないので
  //       そこで何故ダメかが見えないと意味がないかと」
  //
  // 応答を1つ待ってから描くと、そのあいだ帯が空のままです ── 空の帯は
  // 「何も無い」と読まれるので、サーバが描いたぶんをここで1度写します。
  try {
    const seed = document.getElementById("shift-findings-data");
    if (seed) paintShiftFindings(JSON.parse(seed.textContent));
  } catch (err) {
    console.warn("[entry] この直の直すところを読めません:", err);
  }

  // ---- グリッド ----
  // **停止の記号を消したら、組の時間も消す。休憩(0)を消したら休憩の時刻も消す**(v4.54.2)。
  //     休憩の番号入力時、時間入力を求めるが、休憩の番号を消した場合同時に入力した時間も消す
  // 消し忘れると「作業停止に休憩(0)が無いのに、休憩の時刻が書いてあります」で共有へ出せず残っていた
  for (const el of inputs()) {
    if (!STOP_CODES.has(el.dataset.family || "")) continue;
    el.addEventListener("focus", () => { el.dataset.was = el.value; });
    el.addEventListener("change", () => {
      const was = String(el.dataset.was ?? "").trim();
      const now = String(el.value || "").trim();
      el.dataset.was = el.value;
      if (!was || now) return;                       // 消したときだけ
      const row = el.dataset.row;
      const pair = STOP_SLOTS.find(([code]) => code === el.dataset.family);
      const minutes = pair && document.querySelector(
        `#grid-body [data-row="${row}"][data-family="${pair[1]}"]`);
      if (minutes && minutes.value) {
        minutes.value = "";
        minutes.dispatchEvent(new Event("input", { bubbles: true }));
      }
      if (was === "0") {
        const stillBreak = STOP_SLOTS.some(([code]) =>
          (document.querySelector(`#grid-body [data-row="${row}"][data-family="${code}"]`)?.value || "").trim() === "0");
        const range = document.querySelector(`[data-break="${row}"]`);
        if (!stillBreak && range && range.value) {
          range.value = "";
          range.dispatchEvent(new Event("input", { bubbles: true }));
        }
      }
      later(`settle:${el.id}`, () => settle(Number(row), el.dataset.family));
    });
  }
  for (const el of inputs()) {
    el.addEventListener("focus", () => {
      const tr = el.closest("tr");
      for (const other of document.querySelectorAll("#grid-body tr")) {
        delete other.dataset.focus;
      }
      if (tr) tr.dataset.focus = "1";
      // etcの押しボタンは**いま選んでいる行**に効く(VBA の RowCount)
      markRow = Number(el.dataset.row) || 0;
      paintMarks(lastMarks);
    });
    el.addEventListener("blur", () => {
      // ロット番号は、**打ち終わった時点**で `maybeLookup` がもう引いて
      // います。離れたときは、まだ引いていないぶんだけ引く(貼り付けの
      // 直後に離れた場合など)。同じ番号を二度引かないのは向こうの仕事
      if (el.dataset.family === "LOT") {
        // 打ち終わった時点で `maybeLookup` がもう引いています。まだ
        // 引いていないぶん(貼り付けた直後に離れた等)だけここで引く
        if (!maybeLookup(el)) {
          later(`settle:${el.id}`, () => settle(Number(el.dataset.row)));
        }
        return;
      }
      // **どの欄を直したかを添える。** 重量を計算し直してよいか聞くのは
      // 個装単位 枚数・梱包単位 包数 を直したときだけなので(サーバの
      // `calculations.weight_needs_asking`)、欄の名前が要る
      later(`settle:${el.id}`, () => settle(Number(el.dataset.row), el.dataset.family));
    });
    // 選ぶ欄(合紙・停止理由の記号)は、選んだ時点で決まる ── 離れるのを
    // 待つと、選んだのに合計が動かない時間ができる
    if (el.tagName === "SELECT") {
      el.addEventListener("change",
                          () => settle(Number(el.dataset.row),
                                       el.dataset.family));
      guardSelect(el);
    } else {
      wireLimits(el);
    }
  }

  // ---- ヘッダー ----
  for (const el of document.querySelectorAll("[data-header]")) {
    el.addEventListener("blur", () => settle());
    // **他から入れられたときも送る。** 「作業者を選ぶ」は値を書き込む
    // だけなので、blur が起きない ── 送らないと、次に何か打つまで
    // サーバは担当者が空のままだと思っている(手順の帯も進まない)
    el.addEventListener("change", () => settle());
  }
  document.getElementById("hd-day-shift")?.addEventListener("change", () => settle());

  // ---- etc の押しボタン ----
  for (const btn of document.querySelectorAll("[data-mark]")) {
    btn.addEventListener("click", async () => {
      // **1度目から効かせる。** 行が決まっていなければここで決める
      // (`paintMarks` に、押せなくしていた頃の話を書いてあります)
      markRow = rowForMarks();
      paintMarks(lastMarks);
      const mine = gen;
      try {
        const since = editSeq;
        const body = await send("/api/entry/mark",
                                { ...collect(), row: markRow, key: btn.dataset.mark });
        if (!live(mine)) return;
        // 印を待つあいだに打った欄は、打った値のまま(`since`)
        paint(body, { since });
      } catch (err) { toastError(err); }
    });
  }

  // ---- 引当を選ぶ ----
  document.getElementById("hiki-apply")?.addEventListener("click", async () => {
    if (!pickedHiki) { toast("引当を選んでください", "warn"); return; }
    const row = Number(document.getElementById("hiki-apply")?.dataset.row || 0);
    closeModal("hiki-modal");
    if (row) await lookupLot(row, pickedHiki);
  });

  // ---- 理由 (「その他」を選んだ行ごと) ----
  //
  // 欄そのものは `paintReason` が行ごとに作ります。ここはポップアップで
  // 書いたものを、その行の欄へ戻すところだけ
  document.getElementById("reason-apply")?.addEventListener("click", () => {
    const text = document.getElementById("reason-text");
    const row = text?.dataset.row;
    const field = row && document.getElementById(`reason-${row}`);
    if (field && text) {
      field.value = text.value.trim();
      touched(field);
      settle();
    }
    closeModal("reason-modal");
  });

  // 最初に描かれている欄にも配線する(以後は `paintReason` が付ける)
  for (const el of document.querySelectorAll("[data-reason]")) {
    el.addEventListener("blur", () => settle());
    el.addEventListener("input", () => touched(el));
  }

  // ---- 休憩の時刻 (休憩を選んだ行ごと。v4.37.0) ----
  document.getElementById("break-apply")?.addEventListener("click", () => {
    const text = document.getElementById("break-text");
    const minutes = document.getElementById("break-minutes");
    const row = text?.dataset.row;
    const field = row && document.getElementById(`break-${row}`);
    if (!field || !text) { closeModal("break-modal"); return; }
    // ① 分(休憩の欄が1つのときだけ、ここで入れる)。数字でなければ閉じずに聞き直す
    const target = minutes && !minutes.readOnly && minutes.dataset.field
      ? document.getElementById(`${minutes.dataset.field}${row}`) : null;
    if (target) {
      const typed = String(minutes.value || "").normalize("NFKC").trim();
      if (!/^\d+(\.\d+)?$/.test(typed) || Number(typed) <= 0) {
        breakRefuse("① 休憩の分を数字で入れてください(例: 60)", "break-minutes");
        return;
      }
      target.value = typed;
      touched(target);
    }
    // ② 時刻。空のままでは入れない(やめるときは「やめる」)
    if (!text.value.trim()) {
      breakRefuse("② 何時から何時までを入れてください(例: 11:30〜12:30)", "break-text");
      return;
    }
    field.value = text.value.trim();
    touched(field);
    // サーバの確かめが返ったら、この行が合わなければもう一度窓を出す(`paintBreak`)
    breakCheckRow = String(row);
    breakEditSeq = editSeq;
    closeModal("break-modal");
    settle();
  });
  document.getElementById("break-minutes")?.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); document.getElementById("break-text")?.focus(); }
  });
  document.getElementById("break-text")?.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") { ev.preventDefault(); document.getElementById("break-apply")?.click(); }
  });
  for (const el of document.querySelectorAll("[data-break]")) {
    el.addEventListener("blur", () => settle());
    el.addEventListener("input", () => touched(el));
  }

  // ---- チェックボックスの排他制御 ----
  for (const el of document.querySelectorAll("[data-check]")) {
    el.addEventListener("change", async () => {
      const mine = gen;
      try {
        // 押したこのチェックも答えに従う(排他)。頼んだあとに触ったものだけ残す
        const since = editSeq;
        const body = await send("/api/entry/check",
                                { ...collect(), name: el.dataset.check });
        if (!live(mine)) return;
        paint(body, { since });
      } catch (err) { toastError(err); }
    });
  }

  // ---- ライン ----
  //
  // **この画面からは変えません。** どのラインの端末かは据え付けのときに
  // 決まるもので、毎直選び直すものではありません(`app/routes/entry.
  // change_line` の説明)。変えるのは設定・管理者の「この端末のライン」。

  // ---- 保存 ----
  document.getElementById("save")?.addEventListener("click", () => saveNow());

  // ---- 新しいページ (VBA の「新規発行」) ----
  //
  // **いまのページを保存してから移る。** 押した人が2度手間を踏まないよう、
  // 保存もページ作りもサーバが1度で済ませる(途中で落ちても、打った12行は
  // 先に書かれている)。
  /*
    ---- 行を空にする (✕) ----

    **表そのものに委ねる。** 12個のボタンを1つずつ繋ぐと、ページを
    描き直すたびに繋ぎ直すことになります(`nav` の画面差し替えで実際に
    起きました)。表に1つだけ聞き手を置いて、押された行を読みます。
    確かめは ✕ のすぐ下(`askClearRow`)。
  */
  document.getElementById("grid-body")?.addEventListener("click", (event) => {
    const btn = event.target.closest?.("[data-clear-row]");
    if (!btn) return;
    if (askingRow === Number(btn.dataset.clearRow)) { closeRowAsk(); return; }
    askClearRow(btn);
  });
  {
    const signal = pageSignal();
    document.getElementById("row-ask-yes")?.addEventListener("click", () => {
      const row = askingRow;
      closeRowAsk();
      if (row) clearRow(row).catch(toastError);
    });
    document.getElementById("row-ask-no")?.addEventListener(
      "click", () => closeRowAsk({ refocus: true }));
    // ほかの所を押した・Esc・表や画面が動いた ── 何もせずに閉じる
    document.addEventListener("pointerdown", (event) => {
      if (!event.target.closest?.("#row-ask, [data-clear-row]")) closeRowAsk();
    }, { signal });
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && askingRow) closeRowAsk({ refocus: true });
    }, { signal });
    document.addEventListener("scroll", () => closeRowAsk(), { signal, capture: true });
    window.addEventListener("resize", () => closeRowAsk(), { signal });
  }
  // 順に打つ(v4.29.0)。ほかの所を押したら閉じる(入れたぶんは残る)
  {
    const signal = pageSignal();
    document.getElementById("seq-entry-input")?.addEventListener("keydown", seqKey, { signal });
    document.addEventListener("pointerdown", (event) => {
      if (!event.target.closest?.("#seq-entry, td.rowno")) seqClose();
    }, { signal });
    window.addEventListener("resize", () => { if (seq.row) seqPlace(seq.row); }, { signal });
  }
  // 開始・終了の時/分のダブルクリック。**欄ごとに繋がず、表に1つ**(上と同じ理由)
  // 枚数・包数のダブルクリックは「上の行と同じ」(v4.7.0)
  document.getElementById("grid-body")?.addEventListener("dblclick", (event) => {
    // 行の番号 ── その行を順に打つ(v4.29.0)。✕ は「空にする」のまま
    const rowno = event.target.closest?.("td.rowno");
    if (rowno && !event.target.closest?.("[data-clear-row]")) {
      event.preventDefault();
      window.getSelection?.()?.removeAllRanges();
      seqOpen(Number(rowno.closest("tr")?.dataset.row));
      return;
    }
    const input = event.target.closest?.("input[data-stamp]");
    if (input) {
      event.preventDefault();
      stampTime(input);
      return;
    }
    const pack = event.target.closest?.("input[data-copy-above]");
    if (pack) {
      event.preventDefault();
      copyAbove(pack);
    }
  });

  // Enter で次の欄・Shift+Enter で前の欄(v4.7.0)。**表に1つ**
  document.getElementById("grid-body")?.addEventListener("keydown", (event) => {
    if (event.key !== "Enter") return;
    // 日本語の変換を確定する Enter は取らない
    if (event.isComposing || event.keyCode === 229) return;
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const el = event.target.closest?.("[data-enter-next]");
    if (!el) return;
    event.preventDefault();
    moveByEnter(el, event.shiftKey);
  });

  // 「直の終わり」── 終了の時/分に入ったら、その下に出す
  {
    const signal = pageSignal();
    const chipBtn = document.getElementById("shift-end-btn");
    // **押しても欄から焦点を外さない。** 外れると押す前に消えてしまう
    chipBtn?.addEventListener("pointerdown", (event) => event.preventDefault());
    chipBtn?.addEventListener("click", () => {
      const row = endChipRow;
      hideEndChip();
      stampShiftEnd(row);
    });
    document.getElementById("grid-body")?.addEventListener("focusin", (event) => {
      const el = event.target;
      if (el?.dataset?.family === "SZ" || el?.dataset?.family === "SH") showEndChip(el);
      else hideEndChip();
    });
    document.getElementById("grid-body")?.addEventListener("focusout", () => {
      // 隣の欄(時 → 分)へ移るときに一瞬消えないよう、少し待ってから見る
      clearTimeout(endChipTimer);
      endChipTimer = setTimeout(() => {
        const family = document.activeElement?.dataset?.family;
        if (family !== "SZ" && family !== "SH") hideEndChip();
      }, 120);
    });
    // 表や画面が動いたら**付いて行く**(欄へ移ったときの自動の送りでも動くので、
    // 消すと出た途端に消えてしまう)
    const follow = () => {
      if (!endChipRow) return;
      const el = document.activeElement;
      if (el?.dataset?.family === "SZ" || el?.dataset?.family === "SH") showEndChip(el);
      else hideEndChip();
    };
    document.addEventListener("scroll", follow, { signal, capture: true });
    window.addEventListener("resize", follow, { signal });
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape") hideEndChip();
    }, { signal });
  }

  /*
    時間を割り振る(v4.30.0。設定でオンにした端末だけボタンがある)。

    **決めるのはサーバ**(`logic/time_split`・`/api/entry/distribute-times`)。まず
    `dry_run` で何行・どの時刻になるかを聞いて確かめ、はいなら同じ道で書く。ほかのページは
    サーバが書き、いまのページは返ってきた12行を塗っていつもどおり保存する。
    停止を先に渡した残りは梱包数の比で分ける(v4.34.0。梱包数が無ければ均等)。
  */
  /*
    LOTで時間を割り振る(v4.43.0)も同じ道。違うのは、選んでいる行のロットの行だけを、その始まり(直の開始か
    前のロットの終わり)から、そのロットの最後の行の終了(無ければ次のロットの開始、最後のロットならいまの時刻)
    までにすること(v4.43.1)。決めるのはサーバ(`/api/entry/distribute-lot` の `_pick_lot`)。
  */
  // 選んでいる行(最後に入った表の欄の行)。LOTで時間を割り振るは、その行のロットを割り振る(v4.43.1)
  let focusRow = 0;
  document.getElementById("grid-body")?.addEventListener("focusin", (event) => {
    const row = Number(event.target?.dataset?.row) || 0;
    if (row) focusRow = row;
  }, { signal: pageSignal() });
  const splitTimes = async (url) => {
    const mine = gen;
    const asked = { ...collect(), focus_row: focusRow };
    let plan;
    try {
      plan = await send(url, { ...asked, dry_run: true });
    } catch (err) {
      toastError(err);
      return;
    }
    if (!live(mine)) return;
    const pages = (plan.pages || []).map((n) => `${n}ページ`).join("・");
    const lot = plan.lot;
    const lines = lot ? [
      `ロット ${lot.lot} の ${plan.count} 行(${lot.first_row}〜${lot.last_row})に、${plan.start}〜${plan.end}(${plan.minutes}分)を割り振ります。`,
      `始まりは${lot.from}、終わりは${lot.until}/${plan.step === 5 ? "5分" : "1分"}刻み`,
    ] : [
      `${plan.shift} ${plan.start}〜${plan.end}(${plan.minutes}分)を、打った ${plan.count} 行に割り振ります。`,
      `${pages}/最初の行 ${plan.first} 〜 最後の行 ${plan.last}/${plan.step === 5 ? "5分" : "1分"}刻み`,
    ];
    if (lot?.note) lines.push(lot.note);
    // 梱包数に合わせるか・均等か(v4.34.0。文言はサーバが決める)
    if (plan.weight_note) lines.push(plan.weight_note);
    // EX・段取り・VC交換で長めにする所(v4.42.0。文言はサーバが決める)
    for (const note of plan.adjust_notes || []) lines.push(`・${note}`);
    // 休憩は時刻ごとに、もう打ってあれば足さない・無ければ飛ばしてまたぐ行に休憩「0」を入れる。
    // どの時刻をどうするか(「12:00 の休憩はもう入っているので足しません」)は**文言ごとサーバが決める**
    // (`break_notes`。`app/routes/entry._add_breaks`)── ここで組み立てると2か所で食い違う
    if (plan.rest?.skipped) lines.push("", plan.rest.skipped);
    const breakNotes = plan.break_notes || [];
    if (breakNotes.length) lines.push("", ...breakNotes);
    if (plan.overwrite) lines.push("", `開始・終了の時刻が入っている ${plan.overwrite} 行も書き換えます。`);
    lines.push("", "よろしいですか?");
    if (!confirm(lines.join("\n"))) return;
    try {
      const since = editSeq;
      const body = await send(url, { ...collect(), focus_row: focusRow });
      if (!live(mine)) return;
      // 知らせ(`body.message`)は `paint` が出す。ここでも出すと同じ文が2つ並ぶ
      paint(body, { since });
      maybeAutosave();
    } catch (err) {
      toastError(err);
    }
  };
  document.getElementById("time-split")?.addEventListener("click", () => splitTimes("/api/entry/distribute-times"));
  document.getElementById("time-split-lot")?.addEventListener("click", () => splitTimes("/api/entry/distribute-lot"));

  document.getElementById("new-page")?.addEventListener("click", async () => {
    /*
      **押す前に、いまの12行で確かめ直す**(v4.8.0)。

      前は先に「よろしいですか?」と聞いてから送り、OK を押したあとで
      「12行目まで埋めてから」と断られていました ── 断るなら聞く前に。
      手元の案内は最後に塗ったときのもので、打った直後に押すと古いことが
      あるので、いまの値を1度送って決め直してもらいます(決めるのはサーバ)。
    */
    let guide = null;
    const mine = gen;
    try {
      const since = editSeq;
      const fresh = await send("/api/entry/state", collect());
      if (!live(mine)) return;
      paint(fresh, { since });
      guide = fresh.page_guide;
    } catch (err) {
      toastError(err);
      return;
    }
    if (guide && !guide.ready) {
      toast(guide.reason || "まだ新しいページは出せません", "warn");
      return;
    }
    // 聞くことは1回にまとめてある(空いた行・いつもより多いページ・何が起きるか)
    if (!confirm(guide?.confirm
                 || "いまのページを保存して、次のページを発行します。よろしいですか?")) return;
    /*
      いつもよりページが多いとき、サーバが 422 + `needs_confirm` で聞き返す
      (`logic/pages.new_page_warning`)。**文言はサーバのものをそのまま
      出す** ── 何ページ目なのか・いつもの上限が何ページなのかを知っているのは
      サーバの側で、ここで書くと2か所で食い違う。

      はいと言われたら `confirm` を添えて同じ道へ投げ直す。**止めるのでは
      なく、確かめるだけ**なので、断り方は用意しない。
    */
    // **送る前の打った番号を覚える**(v4.39.2)。断られて画面を塗り直すとき、送ったあとに
    // 打った欄は戻さない(ほかの道と同じ。前は断りを受けた時点の番号で、打った欄が戻り得た)
    let sentAt = editSeq;
    const issue = (extra = {}) => {
      sentAt = editSeq;
      return api.post("/api/entry/newpage", { ...collect(), ...extra });
    };
    try {
      let body;
      try {
        // 上で聞いたぶんは「はい」をもらってある
        body = await issue({ confirm: true });
      } catch (err) {
        if (!err.body?.needs_confirm) throw err;
        if (!confirm(err.message)) return;
        body = await issue({ confirm: true });
      }
      toast(body.message, "ok");
      // **送った12行は、いまのページとして書けています。** 書けたものとして
      // から引き直す ── 前は「まだ保存していない」と思ったまま引き直したので、
      // 移る前の保存が第1ページの12行を、出したばかりの空の第2ページへ
      // 書いていました(打った行が消えることがありました)
      markSaved();
      // ページが変わったので画面ごと引き直す(空の12行が返ってくる)
      refresh();
    } catch (err) {
      if (!live(mine)) return;
      if (err.body) paint({ ...err.body, message: "" }, { since: sentAt });
      // 発行も**確定の入口**なので、断りは「この直をチェック」と
      // 同じ場所へ。トーストだけだと、消えたあとに理由が残りません
      if (err.body?.check_findings?.length) {
        showFindings(firstLine(err.body.message), false,
                    withAt(err.body.check_findings, err.body), "save");
        if (err.body.sound) {
          playKey(err.body.sound).catch(() => { /* 文言は出ている */ });
        }
      }
      toastError(err);
    }
  });

  document.getElementById("back-to-current")
    ?.addEventListener("click", backToCurrent);
  // 案内の箱の「最新のページに戻る」(前のページを直しているとき)
  document.getElementById("page-guide-back")
    ?.addEventListener("click", backToCurrent);

  /*
    ---- ページを切り替える (VBA `NippouDB_EditPage`) ----

    **先に、いま打っているページを打ちかけのまま置く。** 移ってから
    「さっきの行が無い」は取り返しがつかない ── 押した人は「ページを
    見に行く」としか思っていないので、置かずに移ると黙って消えます。

    **置くだけで、確定はしません**(`draft: true`)。確定にすると、
    1ページ目に間違いがあるだけで**1ページ目を見に行けなくなります** ──
    直すために開きたいのに、直っていないから開けない。止めるのは
    「保存(確定)」と「共有へ保存」で、見に行くことは止めません。

    動くのはページだけで、日付も直もラインも動きません。管理者モードは
    要りません(`services/nippou_service.edit_page` の説明)。
  */
  document.getElementById("page-switch")?.addEventListener("change", async (ev) => {
    const wanted = Number(ev.target.value);
    const now = Number(ev.target.dataset.now || 0);
    if (!wanted || wanted === now) return;
    try {
      // **置けていなければ移らない。** 直の変わり目で聞き返されている
      // 最中に移ると、選ぶ前に打ちかけが画面から消えます
      if (!await saveDraft()) {
        ev.target.value = String(now || wanted);
        return;
      }
      const body = await api.post("/api/settings/page", { page: wanted });
      toast(body.message, "ok");
      // 置いた中身は書けている。**書き先が替わったので、もう送らない**
      markSaved();
      refresh();
    } catch (err) {
      // 戻せないと、選んだページと出ている中身が食い違ったままになる
      ev.target.value = String(now || wanted);
      toastError(err);
    }
  });

  /*
    ---- 紙の束の札を押した ----

    **押す先は2つで、行き先が違います**(どちらかはサーバが決めていて、
    札に `data-sheet-open` で入っています ── `logic/sheet_strip`):

        page  … 同じ直の別ページ。**その場で切り替える**
                自分がさっき打った紙を自分で見直すだけなので、
                管理者モードは要りません(ページ選択欄と同じ道)
        paper … 別の直の紙。**読むだけで開く**(別窓)
                直すのは「記録を見る」から呼び出す道(管理者モード)で、
                ここから書き換えられるようにはしません

    いま開いている札は空なので、押しても何も起きません。

    札は応答のたびに組み直されるので、**受けるのは並びの側**です
    (札ごとに付けると、組み直した瞬間に効かなくなります)。
  */
  document.getElementById("sheets-row")?.addEventListener("click", async (ev) => {
    const tab = ev.target?.closest?.("[data-sheet-open]");
    if (!tab) return;
    const how = tab.dataset.sheetOpen;
    if (!how) return;                    // いま開いている紙
    const key = document.getElementById("sheets")?.dataset || {};
    if (how === "paper") {
      // **その直ぜんぶ**を出す ── 1ページだけ出しても、隣のページに
      // 書いてあることが読めません(「印刷」と同じ出しかた)
      const q = new URLSearchParams({
        report_date: key.sheetsDate || "", line: key.sheetsLine || "",
        shift: tab.dataset.sheetShift || "", page: "all",
      }).toString();
      openPage(tokenUrl(`/report/nippou?${q}`), "日報の紙");
      return;
    }
    const wanted = Number(tab.dataset.sheetPage);
    if (!wanted) return;
    try {
      // **置けていなければ移らない。** 移った先で打ちかけが消えます
      if (!await saveDraft()) return;
      const body = await api.post("/api/settings/page", { page: wanted });
      toast(body.message, "ok");
      markSaved();
      refresh();
    } catch (err) {
      toastError(err);
    }
  });

  /*
    ---- この直をチェック (VBA `ExecutePrintProcess` の5つの手続き) ----

    **押しても保存しませんし、止まりもしません。** やっているのは1つ ──
    保存済みのこの直の全ページを読み直して、「共有へ保存」が断る**7項目**に
    当ててみて、結果を並べるだけです。止めるのは「共有へ保存」の側で、ここは
    直の途中でも押せる下見です ── 直の終わりに断られてから12行を
    見直すより、途中で気づけるほうが直しやすい。

    画面に出ているページは**画面の中身**(打ったとおり)で見ます(v4.18.0)。
    以前は保存済みだけを見ていて、打った休憩が「保存(確定)」まで届かず
    「入れてるんだけどずっと出てますね」になっていました。まだ保存していない
    中身で見たときは、サーバが結果にそう添えます。
  */
  document.getElementById("check-shift")?.addEventListener("click", async () => {
    try {
      // 画面の中身も送る。**画面のページは打ったとおりで確かめる**(v4.18.0)
      const body = await api.post("/api/entry/verify", collect());
      showFindings(body.message, body.ok, withAt(body.findings, body));
      // 鳴らすのは1つだけ。VBA も1件目で鳴らして止めていた
      if (body.sound) playKey(body.sound).catch(() => { /* 文言は出ている */ });
    } catch (err) {
      toastError(err);
    }
  });

  /*
    ---- 共有へ保存 ----

    **押す場所を、押す人のいる画面に置く。** これは設定画面の奥にしか
    ありませんでした ── 直の終わりに毎回押すものが、設定を変えるための
    画面の中にあると、手順を覚えている人しか押せません。

    断られたとき(422)は、上の「確かめる」と**同じ場所に同じ形で**出します。
    別の見た目で出すと、同じ7項目だと分かりません。

    逃げ道(「設備移動のため保存」)はここには置きません ── 途中まででも
    通す判断は、書き先のパスや未保存の数を見ながらするものなので、
    設定画面の側に残します。断り文からそちらへ誘導します。
  */
  // 最後に押した共有へ保存のボタンの範囲(逃げ道の欄はこちらで押し直す)
  let lastScope = "current";

  /**
   * 共有へ保存する。`skip` は「設備移動のため保存」の打ち込み。
   *
   * `scope` は**どちらのボタンか**(v4.35.0、`logic/push_scope`):
   *
   *     "current"  … ふだんの「共有へ保存」。いまの直だけを確かめて送る
   *     "previous" … 赤い帯の「過去分を共有へ送る」。いまの直ではない未送信の
   *                  直を古い順に確かめて送る(いまの直の途中には引っかからない)。
   *                  直すところのある直だけ止めて、ほかは送る
   *
   *     現在の直と前直は処理の違うボタンを設けたほうがいいと思うのですが...
   *
   * 逃げ道の欄(「このまま共有へ保存」)は、**断られたほうのボタン**の範囲で
   * 押し直します(`lastScope`)。
   *
   * **断りは、この画面で完結させます。** 以前は「逃げ道は設定・管理者へ」
   * と誘導していましたが、**設定画面まで歩かせておいて、そこで同じ物を
   * もう1度読ませる**ことになります。打つ欄はこの下にあります。
   */
  async function pushShared(skip = "", scope = lastScope) {
    lastScope = scope;
    if (!(await confirmPush(scope))) return;
    const note = document.getElementById("save-note");
    // **送るのは DB の中身なので、打ちかけを先に置く**(v4.24.0)。前は画面に
    // しか無い行(自動保存の前に打った行)を置かずに送り、共有には1つ前の
    // 中身が出ていました。置けなければ送りません
    if (unsaved() && tabLock.mayEdit() && !(await saveDraft())) {
      toast("打ちかけの行を保存できなかったので、共有へは送りませんでした。"
            + "先に「保存(確定)」を押してください", "warn");
      return;
    }
    // **進み具合を出す**(確かめる → 送る → 写す → 月替わり)。`progress.js`
    const stop = watchJob("共有へ保存しています");
    // 送り切れたら出す、直の実績の確認画面(サーバが決めた道。空なら出さない)
    let review = "";
    try {
      // **押した人を添える。** 共有保存の履歴に「押した作業者」として残る
      // (いま欄に出ている作業者。前の直の残りを送るときは担当者と違う)
      const worker = document.querySelector('[data-header="worker"]')?.value || "";
      const body = await api.post("/api/settings/push",
                                  skip ? { skip, worker, scope } : { worker, scope });
      document.getElementById("check-panel").hidden = true;
      hideSkipBox();
      if (note) note.textContent = body.message || "";
      const held = body.held || [];
      toast(body.message || "共有へ保存しました",
            (body.failed || held.length) ? "warn" : "ok");
      /*
        **いまの直を送り切れたら、その直の実績のグラフを画面いっぱいに出す**(VBA `graphF`)。

            VBAでは入力完了後に保存で集計後のグラフを前面に出してました

        グラフが出たことが「保存を押した」確かめになります。出すかどうかは
        サーバが決めて道を返します(`routes/settings._after_push_review` ──
        いまの直のボタンで、1ページも残さず送れたときだけ)。過去分のボタン・
        送れなかったページがあるときは返さないので、今までどおりここに残ります。

        **移るのは応答を受け取ってから。** 応答は送る → 後始末(集計CSV・
        履歴・月替わり)が済んでから返るので、確認画面は送ったあとの数字を
        描きます(`shift_end.js` の「確定は確認より先」と同じ考え)
      */
      review = (scope === "current" && body.review) || "";
      if (!review) await refresh();
      // **止めた直を、断りと同じ形で並べる**(過去分のボタン)。送れた直は
      // 共有へ出て、止めた直は手元に残り赤い帯に出たままです。塗り直した
      // あとに出す(先に出すと塗り直しで消えます)
      if (held.length) {
        showFindings(String(body.message || "").split("\n")[0], false, heldFindings(held));
      }
    } catch (err) {
      if (err.status === 422 && err.body && err.body.reports) {
        // 直が複数まとまって断られることがある(共有へ未保存が溜まって
        // いるとき)。**どの直の話かを付けて**並べないと直しようがない
        const findings = heldFindings(err.body.reports.filter((r) => !r.ok));
        showFindings(err.message.split("\n")[0], false, findings);
        // **欄はいつでも出します。**
        //
        // 前は「通せるものだけのとき」しか出しませんでした。ところが
        // 断り文のほうは必ず「下に『設備移動のため保存』と打つと通せます」
        // と書くので、**欄の無い画面で「下に打て」と読まされる**ことに
        // なります(「入力できるような状態で表示すべき内容です」)。
        //
        // 通せないものが混ざっているときは、欄は出したまま打てなくし、
        // **何が残っているか**を並べます ── 打っても通らないことを、
        // 打つ前に読めるように。通せるかどうかを決めるのはサーバです
        // (`save_checks.unskippable`)
        showSkipBox(findings.length > 0, err.body.skip_phrase || "",
                    err.body.skip_blockers || []);
        if (note) note.textContent = "";
        return;
      }
      toastError(err);
    } finally {
      stop();                 // **必ず消す**(枠が出たままになる)
    }
    // 進み具合の枠を消してから移る(出る前の確かめ ── 打ちかけを置く ── も通る)
    if (review) await go(review);
  }

  /** 止められた直の断りを、**どの直の話か**を付けて1列に。 */
  function heldFindings(reports) {
    const findings = [];
    for (const report of reports) {
      const shift = `${report.report_date} ${lineLabel(report.line)} ${report.shift}`;
      for (const f of withAt(report.findings, report)) {
        findings.push({ ...f, where: `${shift} ${f.where || ""}`.trim() });
      }
    }
    return findings;
  }

  function hideSkipBox() {
    const box = document.getElementById("entry-skip");
    if (box) box.hidden = true;
    // **伏せるときに戻しておく。** 次に出したときが「通せるものだけ」
    // でも、前回止めたままだと打てません
    const input = document.getElementById("entry-skip-phrase");
    const push = document.getElementById("entry-skip-push");
    if (input) input.disabled = false;
    if (push) push.disabled = false;
    const warn = document.getElementById("entry-skip-blocked");
    if (warn) warn.hidden = true;
  }

  /**
   * 逃げ道の欄。`blockers` は**この逃げ道では通せない**断りたち。
   *
   * 1件でもあれば、欄は出したまま打てなくし、何が残っているかを並べます
   * ── 「打っても通らない」を打つ前に読めるように。
   */
  function showSkipBox(show, phrase, blockers = []) {
    const box = document.getElementById("entry-skip");
    if (!box) return;
    box.hidden = !show;
    if (!show) return;
    const text = document.getElementById("entry-skip-text");
    const input = document.getElementById("entry-skip-phrase");
    const push = document.getElementById("entry-skip-push");
    if (phrase && text) text.textContent = phrase;
    if (phrase && input) input.placeholder = phrase;
    for (const echo of box.querySelectorAll(".entry-skip-phrase-echo")) {
      if (phrase) echo.textContent = phrase;
    }

    const warn = document.getElementById("entry-skip-blocked");
    const list = document.getElementById("entry-skip-blockers");
    const blocked = blockers.length > 0;
    if (warn) warn.hidden = !blocked;
    // **「先に次を直してください」には、行く道を付ける。**
    //
    //     直してほしいといいつつないから直せないんですが
    //
    // 並べるだけでは、9月15日の1直を名指しされた人は記録を見るから
    // 探すしかありません(古い直は一覧からも溢れます)。`findingItem`
    // はサーバの `at` を見て「◯ページ目を開く」を添えます ── 上の
    // 断りの一覧と**同じ形**です
    if (list) {
      list.replaceChildren(...blockers.map(findingItem));
    }
    if (input) input.disabled = blocked;
    if (push) push.disabled = blocked;
    if (input && !blocked) input.focus();
  }

  // ふだんの「共有へ保存」── **いまの直だけ**(v4.35.0)。呼び出して直している他の直では
  // 「直した直を共有へ送る」── **その直だけ**(v4.46.5。`paintPushButton`)
  document.getElementById("push-shared")?.addEventListener("click", (ev) => {
    pushShared("", ev.currentTarget.dataset.scope || "current").catch(toastError);
  });

  /*
    ---- 前の直の始末 ----

    出口は2つ。**どちらも1押し**で、どちらも「直す」ことはしません。

      過去分を共有へ送る  … 中身が綺麗な前の直は、これで済みます。
                            押すことは直すことではないので、誰でも押せます。
                            送るのは**いまの直ではない**未送信の直だけで、
                            いまの直の途中(最終時間・休憩がまだ)には
                            引っかかりません(v4.35.0)
      直せないまま引き継ぐ … 誰が・いつ・何を残したまま引き継いだかを
                            記録して、入力を始められるようにします

    引き継ぎは片付けではありません ── 共有へ出るまで帯は残ります。
  */
  document.getElementById("handover-push")?.addEventListener("click", () => {
    pushShared("", "previous").catch(toastError);
  });

  document.getElementById("handover-take")?.addEventListener("click", async () => {
    const left = document.getElementById("handover-text")?.textContent || "";
    if (!confirm(`${left}\n\n直せないまま引き継ぎます。よろしいですか?`)) return;
    try {
      const body = await api.post("/api/entry/handover", {
        // 引き継いだ人の名前。**打ちかけの欄から送ります** ── まだ
        // 保存していない時点なので、サーバ側には入っていません
        worker: document.querySelector('[data-header="worker"]')?.value || "",
      });
      toast(body.message, "ok");
      refresh();
    } catch (err) { toastError(err); }
  });

  document.getElementById("entry-skip-push")?.addEventListener("click", () => {
    const input = document.getElementById("entry-skip-phrase");
    const typed = String(input?.value || "").trim();
    if (!typed) {
      toast("「設備移動のため保存」と打ってください", "warn");
      input?.focus();
      return;
    }
    // **合っているかを決めるのはサーバ**(`shift_check.normalize_skip`)。
    // ここで突き合わせると、言い回しを変えたときに2か所直すことになる。
    // 押し直すのは**断られたほうのボタン**の範囲(`lastScope`)
    pushShared(typed, lastScope).catch(toastError);
  });

  /*
    「印刷」── **保存とは別のボタン。**

    VBA は1つのボタンで 保存 も 集計 も 印刷 もやっていましたが、紙は
    **要るときだけ**出すものにしました。押さなければ1枚も出ませんし、
    押しても保存にはなりません(直を確定したことにもなりません ──
    途中で1枚刷っただけで催促が止まると、そのあとに打った行が
    確かめられないまま直が終わります)。

    開くのは**この直ぜんぶ**(`page=all`)です。いま見ているページだけを
    出すと、3ページある直を刷るのに3回押すことになります。1つ開いて
    1回 Ctrl+P すれば、紙はページの数だけ出ます。

    出るのは**保存されているぶん**です。打ちかけを載せたいなら、先に
    「保存(確定)」を押す ── ここで勝手に保存すると、2つのボタンを
    分けた意味が無くなります。
  */
  document.getElementById("print-page")?.addEventListener("click", (event) => {
    const b = event.currentTarget.dataset;
    // `save: 1` ── 出力先へも印刷用HTMLを残す(v4.39.0。紙の札・記録を見るは見るだけ)
    const q = new URLSearchParams({
      report_date: b.reportDate || "", line: b.line || "",
      shift: b.shift || "", page: "all", save: "1",
    }).toString();
    openPage(tokenUrl(`/report/nippou?${q}`), "日報の紙");
  });

  // 前の直の警告を閉じる。**覚えるのはサーバ** ── 画面に覚えさせると
  // タブを開き直すたびに出て、読まずに閉じる癖がつく
  /*
    見るだけの帯から、いまの直へ戻る。

    **出口を、断られる場所に置く。** これまで「最新のページに戻る」は保存の並びの
    中にあり、打てない画面をスクロールした先でした(「過去データの終了方法
    ／管理者モードの終了方法 これらがわからない」)。断っている帯の中に
    置けば、探さずに済みます。

    サーバは戻る前に、開いていたぶんを保存します ── 見るだけの画面
    なので普通は変わっていませんが、管理者モードが途中で外れた場合は
    それまでに直したぶんがあります。
  */
  /*
    ---- 次の直を始める ----

    直の時間が過ぎて見るだけになった画面からの出口です。固定していた直を
    手放すと、書き先はまた時計から決まり、**作業者を選んだ時点で新しい直に
    固定されます**(`logic/shift_anchor`)。

    **閉じるからには出口を置きます。** 止まったまま次へ進む道が無いと、
    次に座った人は何を押せばよいのか分かりません。
  */
  document.getElementById("shift-pick-choices")?.addEventListener("click", (event) => {
    const button = event.target.closest("[data-pick-shift]");
    if (button) pickShift(button);
  });

  document.getElementById("start-next-shift")?.addEventListener("click", async () => {
    // 打ちかけがあれば先に置く(置けずに「やめる」なら進まない)
    if (!(await keepTyped())) return;
    try {
      const body = await api.post("/api/entry/start-next", {});
      toast(body.message, "ok");
      // 開く紙が変わるので、値の入った古い画面を残せません。**書いたものと
      // してから移る**(閉じる間際の送信が、古い紙の中身を新しい直へ送らない)
      markSaved();
      location.href = body.next || "/";
    } catch (err) { toastError(err); }
  });

  document.getElementById("read-only-back")?.addEventListener("click", async () => {
    if (!(await keepTyped())) return;
    try {
      const body = await api.post("/api/settings/back", {});
      toast(body.message || "いまの直に戻りました", "ok");
      // **画面ごと引き直す。** 開く紙が変わるので、値の入った古い画面を
      // 残せません(書いたものとしてから ── 閉じる間際の送信を出さない)
      markSaved();
      location.href = "/";
    } catch (err) {
      toastError(err);
    }
  });

  document.getElementById("prev-shift-ack")?.addEventListener("click", async () => {
    document.getElementById("prev-shift").hidden = true;
    try {
      await api.post("/api/entry/prev-shift-ack", {});
    } catch (err) {
      // 閉じられればよい。次に開いたときまた出るだけ
    }
  });

  // **描かれたままの中身が出発点**(サーバが描いた = 書いてある中身)。
  // 1つだけ例外: まだ何も打っていない2ページ目以降は、前のページの最後の終了が
  // 1行目の開始に入って描かれます(v4.35.1 `routes/entry._carry_from_previous_page`)。
  // ここでは書かず、打ち始めたときの自動保存でほかの欄と一緒に書きます ──
  // 何も打たずに閉じれば空のページのまま残り、次に描くときにまた入ります
  // (ページを切り替えたときは、移る前に置く `saveDraft` で開始だけが書かれます。
  // 1行目の開始だけのページは空のページと同じに数えます ── v4.35.2 `logic/empty_pages`)
  markSaved();

  // 画面を出るときにタイマーを止める(`nav.js` が合図をくれる)
  pageSignal().addEventListener("abort", stopTimers, { once: true });
  // **画面を出たら、この画面の回は終わり**(v4.40.3)。前は次に日報入力へ入る(`start()`)まで回が
  // 進まず、出たあとに取り消された要求の後始末(`settle` の catch の自動保存など)が、まだこの画面に
  // いるつもりで走っていました
  pageSignal().addEventListener("abort", () => { gen += 1; }, { once: true });
}
