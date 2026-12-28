// save_out.js — 表・文を、選んだフォルダーへ直接書く窓(ブラウザ版。ダウンロードの代わり)
//
// **看板とカレンダーで同じ中身**(`tests/test_save_out.py` が見張る)。
// 書くのはサーバ(`save_out.py`)。同じ名前があれば番号を付け、上書きしない。
// 届かない・書けないときは、理由を出したまま選び直せる。書けたら場所と「フォルダーを開く」。

const FOLDER_KEY = 'save_out.folder';     // 前に選んだフォルダー(この端末)

function make(tag, className, text) {
  const el = document.createElement(tag);
  if (className) el.className = className;
  if (text !== undefined) el.textContent = text;
  return el;
}

function button(text, primary = false) {
  const b = make('button', `btn${primary ? ' btn--primary' : ''}`, text);
  b.type = 'button';
  return b;
}

/**
 * @param {(path: string, body: object) => Promise<object>} post サーバへ送る(ツールの api.post)
 * @param {{name: string, text: string, folder?: string, why?: string}} what
 *        `folder` … 最初に出す場所 / `why` … 先に試して書けなかったわけ
 * @returns {Promise<string>} 書いた場所。やめたら空
 */
export function saveOut(post, { name, text, folder = '', why = '' }) {
  return new Promise((resolve) => {
    let saved = '';
    const box = make('dialog', 'saveout');
    box.setAttribute('aria-label', 'フォルダーへ保存');
    box.append(make('h2', 'saveout__title', 'フォルダーへ保存'), make('p', 'saveout__name', name));

    const label = make('label', 'saveout__label', '保存するフォルダー');
    const input = make('input', 'saveout__path');
    input.type = 'text';
    input.spellcheck = false;
    label.append(input);
    const roots = make('div', 'saveout__roots');
    const list = make('ul', 'saveout__list');
    const note = make('p', 'saveout__note');
    note.setAttribute('role', 'status');
    const foot = make('div', 'saveout__foot');
    const cancel = button('やめる');
    const save = button('ここに保存', true);
    foot.append(cancel, save);
    box.append(label, roots, list, note, foot);

    const say = (message, bad = false) => {
      note.textContent = message || '';
      note.dataset.state = bad ? 'bad' : '';
    };

    let seq = 0;
    async function show(path, keep = false) {
      const mine = ++seq;
      let got;
      try { got = await post('/api/save-out/folders', { path }); } catch (e) { say(e.message, true); return; }
      if (mine !== seq || saved) return;
      input.value = got.path || path;
      if (!keep || got.message) say(got.message, Boolean(got.message));
      const go = (to, words) => {
        const b = button(words);
        b.addEventListener('click', () => show(to));
        return b;
      };
      roots.replaceChildren(...(got.parent ? [go(got.parent, '↑ 上へ')] : []),
        ...(got.roots || []).map((r) => go(r.path, r.name)));
      list.replaceChildren(...(got.dirs || []).map((d) => {
        const li = make('li');
        li.append(go(d.path, d.name));
        return li;
      }));
    }

    input.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); show(input.value.trim()); }
    });
    cancel.addEventListener('click', () => box.close());
    save.addEventListener('click', async () => {
      save.disabled = true;
      say('書いています…');
      try {
        const got = await post('/api/save-out', { name, text, folder: input.value.trim() });
        saved = got.path;
        uiMemory.setItem(FOLDER_KEY, got.folder);
        done(got);
      } catch (e) {
        say(`${e.message}\n別のフォルダーを選んで、もう一度「ここに保存」を押してください。`, true);
        save.disabled = false;
      }
    });

    function done(got) {
      const open = button('フォルダーを開く');
      const close = button('閉じる', true);
      open.addEventListener('click', async () => {
        try { await post('/api/save-out/open', { path: got.folder }); } catch (e) { say(e.message, true); }
      });
      close.addEventListener('click', () => box.close());
      const where = make('p', 'saveout__done', `保存しました: ${got.path}`);
      label.replaceWith(where);
      roots.remove();
      list.remove();
      say('');
      foot.replaceChildren(open, close);
      close.focus();
    }

    box.addEventListener('close', () => { box.remove(); resolve(saved); });
    document.body.append(box);
    box.showModal();
    if (why) say(`${why}\n別のフォルダーを選んで「ここに保存」を押してください。`, true);
    show(folder || uiMemory.getItem(FOLDER_KEY) || '', Boolean(why));
  });
}
