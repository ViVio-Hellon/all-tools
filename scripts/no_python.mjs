// Python の無い Windows で、新しい版(exe だけの版)を、前の版のデータの上で動かして確かめる(GitHub Actions)
//
//   node scripts/no_python.mjs --exe <一式の中の 日報複合ツール.exe> --home <scripts/old_data.py が作ったフォルダ> --mode window|browser
//
// - window: 現場と同じ窓(WebView2)を起こし、検査口からつなぐ。browser: ブラウザ版を起こし、Edge で開く
// - 前の版(Python)が書いた 日報・看板・カレンダー・点検表・大設定 が、そのまま見えること
// - 5つの画面を押して動かせること(看板を出す・連絡を足す・点検表を選ぶ・日報に打つ)、書いたものが閉じて開いても残ること
// - Python を1つも起こさないこと、止めたら何も残らないこと
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync } from "node:fs";
import { createServer } from "node:net";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { parseArgs } from "node:util";

const { chromium } = createRequire(process.env.PLAYWRIGHT_AT || import.meta.url)("playwright");
const { values: given } = parseArgs({ options: { exe: { type: "string" }, home: { type: "string" }, mode: { type: "string", default: "window" }, root: { type: "string" } } });
const WINDOWS = process.platform === "win32";
const want = JSON.parse(readFileSync(join(given.home, "want.json"), "utf8"));
const env = { ...process.env, ...JSON.parse(readFileSync(join(given.home, "env.json"), "utf8")), ...(given.root ? { ALLTOOLS_ROOT: given.root } : {}) };
const SAID = `新しい版(${given.mode})で書いた連絡`;
let bad = 0;
let shown = null;

function check(what, ok, detail = "") {
  if (!ok) bad += 1;
  console.log(`  ${ok ? "OK" : "NG"}  ${what}${ok ? "" : `  ${String(detail).slice(0, 1500)}`}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

/** 動いている Python の数(自分より後に起きたものだけを見るため、起こす前の一覧と比べる)。 */
function pythons() {
  const out = WINDOWS ? spawnSync("tasklist", ["/NH", "/FO", "CSV"], { encoding: "latin1" }).stdout : spawnSync("ps", ["-eo", "comm"], { encoding: "utf8" }).stdout;
  return out.split("\n").filter((l) => /python|^"?py\.exe/i.test(l)).length;
}

async function waited(what, look, seconds = 60) {
  const end = Date.now() + seconds * 1000;
  let why = "";
  for (;;) {
    try { const found = await look(); if (found) return found; } catch (e) { why = e.message; }
    if (Date.now() > end) throw new Error(`${what}: 待っても来ません ${why}`);
    await sleep(200);
  }
}

const freePort = () => new Promise((r) => { const s = createServer().listen(0, "127.0.0.1", () => { const { port } = s.address(); s.close(() => r(port)); }); });

/** 起こして、大きなタブの画面を返す。 */
async function open() {
  const port = await freePort();
  const more = { WEBVIEW2_USER_DATA_FOLDER: mkdtempSync(join(tmpdir(), "窓-")), WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS: `--remote-debugging-port=${port}` };
  const args = ["--launcher-protocol", "1", ...(given.mode === "browser" ? ["--browser"] : [])];
  const proc = spawn(given.exe, args, { env: { ...env, ...(given.mode === "window" ? more : {}) }, stdio: ["ignore", "pipe", "ignore"] });
  const ended = new Promise((r) => proc.on("exit", r));
  let said = "";
  proc.stdout.on("data", (d) => { said += d; });
  const ready = await waited("使えるようになる", () => {
    const events = said.split("\n").filter((l) => l.startsWith("{")).map((l) => JSON.parse(l));
    const no = events.find((e) => e.event === "error");
    if (no) throw new Error(JSON.stringify(no));
    return events.find((e) => e.event === "ready");
  }, 120);
  const browser = given.mode === "window" ? await chromium.connectOverCDP(`http://127.0.0.1:${port}`) : await chromium.launch(WINDOWS ? { channel: "msedge" } : {});
  const page = given.mode === "window" ? browser.contexts()[0].pages()[0] : await browser.newPage();
  shown = page;
  page.on("dialog", (d) => d.accept().catch(() => {}));
  if (given.mode === "window") await page.reload(); else await page.goto(ready.url);
  await page.waitForSelector("#tab-nippou", { timeout: 60000 });
  return { proc, ended, browser, page };
}

async function tab(page, id, inside) {
  await page.click(`#tab-${id}`);
  const frame = page.frameLocator(`#panel-${id} iframe`);
  await frame.locator(inside).first().waitFor({ timeout: 90000 });
  return frame;
}

async function close({ proc, ended, browser }) {
  const stop = () => new Promise((r) => { const p = spawn(given.exe, ["--stop"], { env, stdio: "ignore" }); p.on("exit", r); });
  const code = await waited("止まる", async () => { const c = await stop(); return c !== 3 && { c }; }, 90);
  check("止めると 0 が返る", code.c === 0, code.c);
  const done = await Promise.race([ended, sleep(40000).then(() => "終わらない")]);
  check("exe が終わる", done === 0, done);
  await browser.close().catch(() => {});
}

/** カレンダーの5月を出して、20日の内容を開く。 */
async function day(frame) {
  await waited("5月を出す", async () => {
    if ((await frame.locator("#cal-title").innerText()).replace(/\s/g, "") === "2026年5月") return true;
    await frame.locator("#cal-prev").click();
    await sleep(300);
    return false;
  }, 90);
  return frame.locator('#cal-grid [data-date="2026/05/20"]');
}

async function main() {
  const before = pythons();
  console.log(`■ ${given.mode}: 前の版のデータが見える`);
  let now = await open();
  let { page } = now;
  check("大設定の画面の色が、前の版で選んだもの", (await page.evaluate(() => window.SHELL.themeDefault ?? window.SHELL.config?.themeDefault)) === want["大設定"] || (await page.content()).includes(`"themeDefault": "${want["大設定"]}"`));

  const nippou = await tab(page, "nippou", 'nav a[href="/records"]');
  // 直が終わっていると、日報はひとりでに「実績」の画面を画面いっぱいに出す(前の版と同じ)。戻ってから開く
  const move = (to, seen) => waited(`日報の ${to}`, async () => {
    for (const id of ["#review-later", "#review-act"]) if (await nippou.locator(id).isVisible()) { await nippou.locator(id).click({ timeout: 5000 }); await sleep(1500); break; }
    if (!(await seen().isVisible())) await nippou.locator(`nav a[href="${to}"]`).first().click({ timeout: 5000 });
    await sleep(3500);
    return seen().isVisible();
  }, 90);
  await move("/records", () => nippou.locator("#records-table tbody tr").first());
  const keys = await nippou.locator("body").evaluate(async () => {
    const got = await (await fetch("/api/settings/db-keys?all=1", { headers: { "X-Tool-Token": window.APP?.token || "" } })).json();
    return got.keys.map((k) => [k.report_date, k.line, k.shift, k.page]);
  });
  const shape = (rows) => JSON.stringify(rows.map((r) => JSON.stringify(r)).sort());
  check(`日報: 前の版の ${want["日報"].length} ページが全部ある`, shape(keys) === shape(want["日報"]), JSON.stringify(keys));
  check("日報: 一覧に前の版の日が出る", (await nippou.locator("#records-table").innerText()).includes("2026年12月1日"));

  const kanban = await tab(page, "kanban", "#board .row");
  const size = (no) => kanban.locator(`#board .row[data-no="${no}"] .cell--size`);
  check("看板: 前の版で出した1番が、出したまま", (await size(1).getAttribute("data-state")) === "ordered");

  const calendar = await tab(page, "calendar", "#cal-grid [data-date]");
  let cell = await day(calendar);
  check("カレンダー: 前の版の連絡と休みが5月20日にある", await waited("5月20日", async () => (await calendar.locator("body").evaluate(async () => (await (await fetch("/api/day/2026/05/20", { headers: { "X-Tool-Token": window.APP?.token || "" } })).json()).items.length)) === 2, 30));
  check("カレンダー: 20日のマスに出る", (await cell.innerText()).trim().length > 2, await cell.innerText());

  const sheets = await tab(page, "inspection", "#items .item");
  check("点検表: 前の版で選んだ色", (await sheets.locator("html").getAttribute("data-theme")) === want["点検表"]);

  await page.click("#tab-settings");
  await page.locator("#pw-new").waitFor();
  check("大設定: 「処理の切り替え」の欄が無い", (await page.locator("#engine-card").count()) === 0);

  console.log(`■ ${given.mode}: 画面を押す`);
  const no = given.mode === "window" ? 2 : 3;
  await page.click("#tab-kanban");
  await size(no).click();
  await waited("看板が赤くなる", async () => (await size(no).getAttribute("data-state")) === "ordered", 30);
  check(`看板: ${no}番を押すと、出した印が付く`, true);

  await page.click("#tab-calendar");
  await cell.click();
  await calendar.getByRole("button", { name: /コメント・連絡/ }).first().click();
  const area = calendar.locator("textarea:visible").first();
  await waited("連絡を書く欄", async () => {                         // 宛先のラインと班は、はじめに出ているままで進む
    if (await area.isVisible()) return true;
    await calendar.getByRole("button", { name: "次へ" }).last().click({ timeout: 3000 }).catch(() => {});
    return false;
  }, 30);
  await area.fill(SAID);
  await calendar.getByRole("button", { name: "登録する" }).last().click();
  const body = () => calendar.locator("body").evaluate(async () => (await (await fetch("/api/day/2026/05/20", { headers: { "X-Tool-Token": window.APP?.token || "" } })).json()).detail);
  check("カレンダー: 連絡を足せる", await waited("連絡", async () => (await body()).includes(SAID), 30));

  await page.click("#tab-inspection");
  await sheets.locator("#items .item").first().click();
  check("点検表: 押すと選ばれる", (await sheets.locator("#sel-count").innerText()) === "1");

  await page.click("#tab-nippou");
  const lot = nippou.locator('input[data-family="LOT"]:visible').first();
  await move("/", () => lot);
  await lot.fill("N7100");
  await lot.press("Tab");
  check("日報: ロットを打てる", (await lot.inputValue()) === "N7100");

  check("Python を1つも起こしていない", pythons() <= before, pythons());
  await close(now);

  console.log(`■ ${given.mode}: 閉じて、もう一度開く`);
  now = await open();
  page = now.page;
  const again = await tab(page, "kanban", "#board .row");
  check("看板: 出した印が残っている", (await again.locator(`#board .row[data-no="${no}"] .cell--size`).getAttribute("data-state")) === "ordered");
  const calendar2 = await tab(page, "calendar", "#cal-grid [data-date]");
  check("カレンダー: 足した連絡が残っている", (await calendar2.locator("body").evaluate(async () => (await (await fetch("/api/day/2026/05/20", { headers: { "X-Tool-Token": window.APP?.token || "" } })).json()).detail)).includes(SAID));
  await close(now);
  console.log(`結果: ${bad ? `${bad}件 NG` : "全部 OK"}`);
  process.exit(bad ? 1 : 0);
}

main().catch(async (e) => {
  console.log(`  NG  ${e.stack}`);
  for (const f of shown?.frames() ?? []) console.log(`--- ${f.url()}\n${await f.evaluate(() => document.body.innerText.slice(0, 1200)).catch((x) => x.message)}`);
  spawnSync(given.exe, ["--stop", "--force"], { env, stdio: "ignore" });
  process.exit(1);
});
