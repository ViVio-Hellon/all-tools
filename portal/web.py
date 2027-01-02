"""入口の画面と API(Flask)

デスクトップ版でもブラウザ版でも同じものを使う:

    デスクトップ版  外枠(Rust)が `portal://localhost/`(Windows は `http://portal.localhost/`)で
                    受けた要求を、`bridge.py` 経由でここへ渡す(ポートは使わない)
    ブラウザ版      `start_app.py` が 127.0.0.1 で待ち受け(8700〜)、ブラウザが開く

画面は1枚(`templates/shell.html`): 上に大きなタブ、下に各ツールの画面(iframe)と
大設定。ツールの画面の宛先は、デスクトップ版は外枠の独自の宛先、ブラウザ版は
各ツールのブラウザ版(ここが起こす。`browser_tools`)。

守り(各ツールと同じ):
- Host は 127.0.0.1 / localhost(デスクトップ版は外枠の宛先も)だけ
- `/api/*` は同じ画面からだけ(Fetch Metadata)・起動トークン(`X-Tool-Token`)が要る
- CORS の見出しは返さない。この画面を枠に入れてよいのは自分だけ
"""
from __future__ import annotations

import json
import os
import secrets
import threading
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Callable, Optional

from flask import Flask, jsonify, render_template, request

from . import admin_password, app_config, awake_clock, catalog as catalog_mod, distribution, identity as identity_mod
from . import shared_db, tab_rights, user_settings
from .browser_tools import busy_line as browser_busy_line
from .logging_utils import get_logger, log_dir
from .rights_store import store

log = get_logger("web")

PORTAL_DIR = Path(__file__).resolve().parent

#: ブラウザ版の外枠(exe)が各ツールの宛先を渡す環境変数
TOOL_URLS_ENV = "ALLTOOLS_TOOL_URLS"
TOKEN_EXEMPT = frozenset({"/api/health", "/api/alive"})

# 止める前に訊くための鉤(サーバが差し込む)。`None` なら止められない
_shutdown_hook: Optional[Callable[[], None]] = None
# ブラウザ版の各ツール(ブラウザ版のときだけサーバが差し込む)
_browser_tools = None
# 心拍(ブラウザ版の自動終了に使う)。時刻は**スリープを数えない時計**(`awake_clock`)。
# ブラウザ版の起動で見張りを立てる。立てていなければ(デスクトップ版・試験)ただの monotonic
_last_beat = awake_clock.now()
_beat_lock = threading.Lock()

#: 裏に回った画面を、心拍が無くても居るものとみなす長さ(秒・起きていた時間)。
#: **ブラウザが止めたタブからは何も来ない**ので、ここは「待つ」ではなく「置き去りの
#: 後始末」の長さ。7日 ── 窓を最小化したまま週末を越えても終わらない。閉じれば
#: 「閉じました」がその場で届くので、これを待つことはまず無い(日報と同じ決まり)
HIDDEN_KEEP_SEC = 7 * 24 * 3600.0
#: 閉じた画面を覚えておく長さ(秒)。遅れた合図は長くても数秒で着くので、十分に長く、
#: しかし増え続けない長さ(日報と同じ)
GONE_KEEP_SEC = 600.0
#: 表の画面を覚えておく長さ(秒)。表の画面は裏かどうかの判断に使わないので、
#: 声が途絶えたものは片付けるだけ(読み込みのたびにページ番号が変わり、増え続けないように)
VISIBLE_KEEP_SEC = 600.0


@dataclass
class _Screen:
    """開いている画面(大きなタブのページ1枚)の様子。"""

    seen: float                 # 最後に合図が来た時刻(`awake_clock`)
    hidden: bool = False        # 最後の合図で「裏に回っている」と言ったか


#: 開いている画面。鍵は読み込みごとのページ番号(`shell.js` の PAGE_ID)。
#: ブラウザは裏のタブのタイマーを間引き、Edge の「スリープ中のタブ」などはタブごと凍らせて
#: 心拍が止まる ── 裏に回った画面があるあいだは、心拍が途切れても終わらない
#: (日報・カレンダー・点検表と同じ決まり)。**画面は心拍のたびに見え方を言い添える**ので、
#: 裏のタブの間引かれた心拍で「表に戻った」と取り違えない
_screens: dict[str, _Screen] = {}
#: 閉じた画面と、閉じた時刻。閉じるときにも見え方が変わって「隠れます」が遅れて届くことがあり、
#: それで裏に戻すと、閉じたのにいつまでも終わらない
_left: dict[str, float] = {}


def _prune(now: float) -> None:
    """もう居ないとみなす画面・覚えておかなくてよい閉じた画面を外す。**`_beat_lock` の中で呼ぶ。**"""
    for page in [p for p, s in _screens.items()
                 if now - s.seen >= (HIDDEN_KEEP_SEC if s.hidden else VISIBLE_KEEP_SEC)]:
        del _screens[page]
    for page in [p for p, at in _left.items() if now - at >= GONE_KEEP_SEC]:
        del _left[page]


def _background_now(now: float) -> bool:
    """裏に回っている画面があるか。**`_beat_lock` の中で呼ぶ。**"""
    _prune(now)
    return any(s.hidden for s in _screens.values())


def forget_screens() -> None:
    """試験用。覚えている画面を全部忘れる。"""
    with _beat_lock:
        _screens.clear()
        _left.clear()


class CloseAsk:
    """外からの停止(ランチャー・`stop.bat`)の前に、ブラウザ版の画面へ打ちかけを置いてもらう。

    ブラウザ版の「終了」ボタンは、止める前に画面が各ツールの枠へ打ちかけを置いてもらう
    (`prepareFrames`)。ところが**外から** `/api/shutdown` を頼まれると、画面を通らずに
    止めていた ── 日報の打ちかけの行・開いている入力の窓は、画面が開いたまま消えた。

    外からの頼みは、開いている画面(問い合わせに来ている画面)に「閉じる前の頼み」を出し、
    返事を少しだけ待つ:
      全部の画面が「置けた」(`ok`)          → そのまま止める
      どれかが「閉じない」(`refused`)       → 止めない(409。画面で本人が選んだ)
      まだ置いている・答えない(`working`)    → 409 で「頼んでいます」と返す。あとで置けたと
                                              答えたら、入口が自分で止まる
    画面が1枚も居なければ、すぐ止める(画面を閉じたあと)。
    """

    PAGE_ALIVE_SEC = 75.0   # この間に声のあった画面は居るとみなす(裏のタブは1分に1回まで間引かれる)
    WAIT_SEC = 3.0          # 停止要求の中で返事を待つ(ランチャーは 5 秒で見切る)
    EXPIRE_SEC = 120.0      # これより遅い「置けた」では止めない(頼んだ人はもう待っていない)

    def __init__(self) -> None:
        self._cond = threading.Condition()
        self._pages: dict[str, float] = {}
        self._left: set[str] = set()     # 閉じた画面(閉じる間際の問い合わせが後から着いても戻さない)
        self._seq = 0
        self._asked_at = 0.0
        self._answers: dict[str, str] = {}
        self._waiting = 0               # いま返事を待っている停止要求の数

    # --- 画面の声 ---
    def seen(self, page: str, now: Optional[float] = None) -> None:
        if not page:
            return
        with self._cond:
            if page[:64] in self._left:
                return
            self._pages[page[:64]] = time.monotonic() if now is None else now

    def gone(self, page: str) -> None:
        with self._cond:
            self._pages.pop(page[:64], None)
            self._answers.pop(page[:64], None)
            if len(self._left) > 200:
                self._left.clear()
            self._left.add(page[:64])
            self._cond.notify_all()

    def live(self, now: Optional[float] = None) -> list[str]:
        now = time.monotonic() if now is None else now
        with self._cond:
            return [p for p, at in self._pages.items() if now - at <= self.PAGE_ALIVE_SEC]

    # --- 頼む・答える ---
    def pending(self, page: str) -> int:
        """その画面へ出ている頼み(番号)。もう答えた・期限切れなら 0。"""
        with self._cond:
            if not self._seq or time.monotonic() - self._asked_at > self.EXPIRE_SEC:
                return 0
            return 0 if self._answers.get(page) in ("ok", "refused") else self._seq

    def ask(self) -> int:
        """頼みを出す。まだ期限内の頼みがあれば、それを使い回す(続けて頼まれても1つ)。

        「閉じない」と答えた画面があれば新しく頼む ── 本人は打ちかけを片付けてから、
        もう一度止めにくる。同じ頼みのままだと、前の「閉じない」で断り続ける。
        """
        with self._cond:
            now = time.monotonic()
            # 「閉じない」と答えた頼みは使い回さない(次に頼まれたら、もう一度画面に訊く)
            refused = any(v == "refused" for v in self._answers.values())
            if not self._seq or refused or now - self._asked_at > self.EXPIRE_SEC:
                self._seq += 1
                self._asked_at = now
                self._answers = {}
            return self._seq

    def answer(self, page: str, seq: int, state: str) -> bool:
        """画面の返事。その頼みがまだ生きていれば真。"""
        with self._cond:
            if seq != self._seq or time.monotonic() - self._asked_at > self.EXPIRE_SEC:
                return False
            self._answers[page[:64]] = state
            self._cond.notify_all()
            return True

    def verdict(self, pages: list[str]) -> str:
        """`ok` / `refused` / `working`。"""
        with self._cond:
            return self._verdict(pages)

    def _verdict(self, pages: list[str]) -> str:
        states = [self._answers.get(p, "") for p in pages if p in self._pages]
        if any(s == "refused" for s in states):
            return "refused"
        return "ok" if all(s == "ok" for s in states) else "working"

    def wait(self, pages: list[str], timeout: float) -> str:
        deadline = time.monotonic() + timeout
        with self._cond:
            self._waiting += 1
            try:
                while True:
                    verdict = self._verdict(pages)
                    left = deadline - time.monotonic()
                    if verdict != "working" or left <= 0:
                        return verdict
                    self._cond.wait(left)
            finally:
                self._waiting -= 1

    def someone_waiting(self) -> bool:
        with self._cond:
            return self._waiting > 0

    def done(self) -> None:
        """止めると決めた(同じ頼みで2度止めない)。"""
        with self._cond:
            self._seq += 1
            self._asked_at = 0.0
            self._answers = {}


close_ask = CloseAsk()
ASKING_MESSAGE = ("開いている日報複合ツールの画面に、打ちかけを置いてから閉じるよう頼みました。"
                  "置けたら自分で終わります(画面に確認が出ていれば答えてください)")
REFUSED_MESSAGE = "日報複合ツールの画面で「閉じない」が選ばれました(保存していない入力があります)"


def set_shutdown_hook(hook: Optional[Callable[[], None]]) -> None:
    global _shutdown_hook
    _shutdown_hook = hook


def set_browser_tools(manager) -> None:
    global _browser_tools
    _browser_tools = manager


def last_beat() -> float:
    with _beat_lock:
        return _last_beat


def in_background() -> bool:
    """裏に回っている画面があるか(あれば心拍が途切れても終わらない)。

    裏に回ったまま `HIDDEN_KEEP_SEC`(7日)音沙汰の無い画面は数えない ── 閉じた合図を
    取りこぼしても、いつまでも終わらなくはならない。
    """
    with _beat_lock:
        return _background_now(awake_clock.now())


def _error(code: str, message: str, status: int):
    return jsonify({"ok": False, "error": {"code": code, "message": message}}), status


def _tool_urls() -> dict:
    """ブラウザ版の外枠が決めた、各ツールの宛先(`{"kanban": "http://127.0.0.1:…/"}`)。"""
    try:
        got = json.loads(os.environ.get(TOOL_URLS_ENV) or "{}")
    except ValueError:
        return {}
    return got if isinstance(got, dict) else {}


def create_app(*, token: Optional[str] = None, bridge: bool = False, view: str = "") -> Flask:
    """`bridge` は外枠(exe)の中で動いているか。`view` はその外枠がどちらか(`desktop` / `browser`)。"""
    view = view or ("desktop" if bridge else "browser")
    app = Flask(__name__, template_folder=str(PORTAL_DIR / "templates"),
                static_folder=str(PORTAL_DIR / "static"), static_url_path="/static")
    app.config.update(TOKEN=token or secrets.token_urlsafe(24), BRIDGE=bridge, VIEW=view,
                      JSON_AS_ASCII=False)
    app.json.ensure_ascii = False
    catalog = catalog_mod.load()

    # ------------------------------------------------------------------
    # 守り
    # ------------------------------------------------------------------
    @app.before_request
    def _check():                                 # noqa: ANN202 - Flask のフック
        host = (request.host or "").split(":")[0]
        allowed = ("127.0.0.1", "localhost")
        if app.config.get("BRIDGE"):
            allowed = allowed + app_config.BRIDGE_HOSTS
        if host not in allowed:
            log.warning("Host不一致で拒否: %s", request.host)
            return _error("bad_host", "このアドレスからは利用できません", 400)
        if not request.path.startswith("/api/"):
            return None
        site = request.headers.get("Sec-Fetch-Site")
        if site and site not in ("same-origin", "none"):
            log.warning("別のページからの要求を拒否: %s %s", site, request.path)
            return _error("cross_origin", "別のページからは利用できません", 403)
        if request.path in TOKEN_EXEMPT:
            return None
        supplied = request.headers.get("X-Tool-Token") or request.args.get("t", "")
        if not secrets.compare_digest(supplied.encode("utf-8"), app.config["TOKEN"].encode("utf-8")):
            return _error("bad_token", "この画面は無効になりました。日報複合ツールを開き直してください", 401)
        return None

    app_config.screen_memory().install(app)       # 守り(合言葉)の直後。画面が覚えておく値

    @app.errorhandler(user_settings.Unreadable)
    def _settings_unreadable(exc):                # noqa: ANN202 - Flask のフック
        # **この端末の設定ファイルを読めない。** 空とみなして書く(置き場所・パスワードを消す)のでも、
        # 既定のパスワードで通すのでもなく、理由を出して断る(少し待てば読めることが多い)
        log.warning("この端末の設定ファイルを読めないため断りました: %s %s: %s",
                    request.method, request.path, exc)
        return _error("settings_unreadable", str(exc), 503)

    @app.after_request
    def _headers(response):                       # noqa: ANN202 - Flask のフック
        response.headers["X-Content-Type-Options"] = "nosniff"
        response.headers["Content-Security-Policy"] = "frame-ancestors 'self'"
        response.headers["Referrer-Policy"] = "no-referrer"
        if request.path.startswith("/static/"):
            response.headers["Cache-Control"] = ("public, max-age=604800, immutable"
                                                 if request.args.get("v") else "no-cache")
        else:
            response.headers["Cache-Control"] = "no-store"
        return response

    # ------------------------------------------------------------------
    # 画面
    # ------------------------------------------------------------------
    @app.get("/")
    def shell():                                  # noqa: ANN202
        me = identity_mod.current()
        edition = app.config["VIEW"]
        tools = [{**t.to_dict(), "origin": app_config.origin_of(t.scheme) if edition == "desktop" else ""}
                 for t in catalog.tools]
        from . import access_guide, user_settings

        theme = user_settings.theme_default()
        return render_template(
            "shell.html", name=app_config.display_name(), version=app_config.version(),
            edition=edition, identity=me, theme=theme, access_guide=access_guide.view(), shell={
                "token": app.config["TOKEN"], "edition": edition,
                "version": app_config.version(), "name": app_config.display_name(),
                "tools": tools, "statusPollMs": app_config.status_poll_ms(),
                "healthPollMs": app_config.health_poll_ms(),
                "themeDefault": theme,
                "lostValues": app_config.lost_screen_values(os.environ.get(TOOL_URLS_ENV, "")),
            })

    # ------------------------------------------------------------------
    # 状態
    # ------------------------------------------------------------------
    @app.get("/api/health")
    def health():                                 # noqa: ANN202
        # `app_root` は外のランチャーが、止める前に「本当にこのツールか」を確かめるのに使う
        return jsonify({"app_id": app_config.app_id(), "version": app_config.version(),
                        "display_name": app_config.display_name(),
                        "edition": app.config["VIEW"],
                        "app_root": str(PORTAL_DIR.parent),
                        "pid": os.getpid(), "ready": True})

    @app.post("/api/alive")
    def alive():                                  # noqa: ANN202
        global _last_beat
        body = request.get_json(silent=True, force=True) or {}
        page = str(body.get("page") or "") if isinstance(body, dict) else ""
        page = page[:64]
        if page and body.get("leaving"):
            log.info("画面が閉じられました")
            close_ask.gone(page)          # 画面を閉じた(sendBeacon)。もう頼まない
            with _beat_lock:
                at = awake_clock.now()
                _screens.pop(page, None)
                _left[page] = at
                _prune(at)
            return jsonify({"ok": True})
        # 見え方(画面は心拍のたびに言い添える。言わない古い画面は「表」)
        hidden = bool(body.get("hidden")) if isinstance(body, dict) else False
        with _beat_lock:
            at = awake_clock.now()
            if hidden and page in _left:
                return jsonify({"ok": True})   # 閉じた画面から遅れて届いた「隠れます」
            was = _background_now(at)
            if page:
                _left.pop(page, None)
                _screens[page] = _Screen(seen=at, hidden=hidden)
            _last_beat = at
            now = _background_now(at)
        if now != was:
            log.info("画面が裏に回りました。心拍が途切れても終了しません" if now
                     else "画面が表に戻りました。心拍の見張りを再開します")
        close_ask.seen(page)
        return jsonify({"ok": True})

    @app.get("/api/close-ask")
    def close_ask_poll():                         # noqa: ANN202
        """ブラウザ版の画面が毎秒たずねる: 外から「閉じて」と頼まれていないか。"""
        page = request.args.get("page", "")
        close_ask.seen(page)
        return jsonify({"ok": True, "seq": close_ask.pending(page)})

    @app.post("/api/close-answer")
    def close_answer():                           # noqa: ANN202
        """画面の返事(`working` 置いている / `ok` 置けた / `refused` 閉じない)。

        頼んだ人がもう返事を待っていなければ(409 を返したあと)、置けた時点で入口が
        自分で止まる。そのときも途中の処理があれば止めない。
        """
        body = request.get_json(silent=True) or {}
        page = str(body.get("page") or "")
        state = str(body.get("state") or "")
        if state not in ("working", "ok", "refused"):
            return _error("bad_state", "返事が読めません", 400)
        close_ask.seen(page)
        log.info("画面の返事: %s (頼み %s)", state, body.get("seq"))
        if not close_ask.answer(page, int(body.get("seq") or 0), state):
            return jsonify({"ok": True, "stopping": False, "message": "頼みは取り下げられていました"})
        if state != "ok" or close_ask.someone_waiting():
            return jsonify({"ok": True, "stopping": state == "ok"})
        if close_ask.verdict(close_ask.live()) != "ok":
            return jsonify({"ok": True, "stopping": False})
        return _stop_now(force=False, why="外からの停止の頼み(画面が打ちかけを置いたあと)")

    @app.post("/api/log/client")
    def client_log():                             # noqa: ANN202
        """大きなタブの画面で起きたこと(画面のエラー・各タブの画面が出た)を記録に残す。

        画面(WebView)の中のことは、ここへ送らないと後から追えない。
        """
        body = request.get_json(silent=True) or {}
        text = str(body.get("message", "")).replace("\n", " ")[:2000]
        where = str(body.get("where", ""))[:300]
        suffix = f"({where})" if where else ""
        if body.get("level") == "error":
            log.error("画面のエラー: %s%s", text, suffix)
        else:
            log.info("画面: %s%s", text, suffix)
        return jsonify({"ok": True})

    @app.get("/api/tabs")
    def tabs():                                   # noqa: ANN202
        """この端末に出すタブ。初めての起動で写しが無ければ、少しだけ読むのを待つ。"""
        store.maybe_recheck()
        store.wait_first(shared_db.REACH_TIMEOUT_SEC + 2)
        me = identity_mod.current()
        decision = store.decide(me, catalog)
        return jsonify({"ok": True, "identity": me.to_dict(),
                        "tabs": [catalog.by_id(t).to_dict() for t in decision.tabs],
                        "default_tab": decision.default_tab,
                        "decision": decision.to_dict(catalog)})

    @app.get("/api/control")
    def control():                                # noqa: ANN202
        """外枠(exe)がたずねる: 最初に開くタブ・最初の画面を待つ時間・管理者以外停止の途中か。

        最初に開くタブの決め方は画面(`shell.js` の `firstTab`)と同じ。外枠はこのツールが
        使えるようになるまで待ってから「使えます」と知らせる。
        """
        from . import remote_stop

        store.wait_first(shared_db.REACH_TIMEOUT_SEC + 2)
        decision = store.decide(identity_mod.current(), catalog)
        first = decision.default_tab if decision.default_tab in decision.tabs else ""
        if not first:
            try:
                last = app_config.screen_memory().load().get("alltools.lastTab", "")
            except OSError:
                last = ""
            first = last if last in decision.tabs or last == "settings" else ""
        watcher = remote_stop.get()
        return jsonify({"ok": True, "first": first or (decision.tabs[0] if decision.tabs else ""),
                        "first_contact_min": user_settings.first_contact_min(),
                        "admin_stop": bool(watcher is not None and watcher.request)})

    @app.get("/api/settings")
    def settings_view():                          # noqa: ANN202
        return jsonify(_settings_view(catalog))

    # ------------------------------------------------------------------
    # 管理者の認証
    # ------------------------------------------------------------------
    @app.post("/api/settings/auth")
    def auth():                                   # noqa: ANN202
        body = request.get_json(silent=True) or {}
        if body.get("lock"):
            admin_password.session.lock()
            return jsonify({"ok": True, "admin": False})
        if not admin_password.session.unlock(str(body.get("password", ""))):
            return _error("bad_password", "パスワードが違います", 403)
        return jsonify({"ok": True, "admin": True})

    @app.post("/api/settings/password")
    def change_password():                        # noqa: ANN202
        body = request.get_json(silent=True) or {}
        result = admin_password.change(str(body.get("current", "")), str(body.get("new", "")),
                                       str(body.get("confirm", "")))
        if not result.ok:
            return _error(result.reason, result.message, 422)
        return jsonify({"ok": True, "message": result.message})

    def need_admin():
        if not admin_password.session.is_open():
            return _error("locked", "管理者パスワードで鍵を開けてください", 403)
        return None

    # ------------------------------------------------------------------
    # 画面の色の既定(この端末。鍵は要らない ── 見やすさの好みで、ほかの端末には効かない)
    # ------------------------------------------------------------------
    @app.post("/api/settings/theme")
    def change_theme():                           # noqa: ANN202
        from . import user_settings

        body = request.get_json(silent=True) or {}
        theme = str(body.get("theme", ""))
        if theme not in user_settings.THEMES:
            return _error("bad_value", "ライトかダークを選んでください", 400)
        user_settings.update({user_settings.KEY_THEME_DEFAULT: theme})
        log.info("画面の色の既定を変えました: %s", theme)
        label = "ダーク" if theme == "dark" else "ライト"
        return jsonify({"ok": True, "theme": theme,
                        "message": f"画面の色の既定を{label}にしました(各ツールで自分で選んだ色はそのままです)",
                        **_settings_view(catalog)})

    # ------------------------------------------------------------------
    # ブラウザ版: 最初の画面を待つ分(この端末。次に Start.vbs で開いたときから効く)
    # ------------------------------------------------------------------
    @app.post("/api/settings/first-contact")
    def change_first_contact():                   # noqa: ANN202
        from . import user_settings

        body = request.get_json(silent=True) or {}
        low, high = user_settings.FIRST_CONTACT_MIN_RANGE
        try:
            minutes = int(str(body.get("minutes", "")).strip())
        except ValueError:
            minutes = 0
        if not low <= minutes <= high:
            return _error("bad_value", f"{low}〜{high} の分(整数)で入れてください", 400)
        user_settings.update({user_settings.KEY_FIRST_CONTACT_MIN: minutes})
        log.info("最初の画面を待つ時間を変えました: %d 分", minutes)
        return jsonify({"ok": True,
                        "message": f"ブラウザ版で画面が開かなかったとき、{minutes}分待って終わるようにしました"
                                   "(次に Start.vbs で開いたときから効きます)",
                        **_settings_view(catalog)})

    # ------------------------------------------------------------------
    # 処理の切り替え(exe に移した業務を、ツールごとに Python の処理へ戻す。次に開いたときから効く)
    # ------------------------------------------------------------------
    @app.post("/api/settings/engine")
    def change_engine():                          # noqa: ANN202
        refused = need_admin()
        if refused:
            return refused
        from . import user_settings

        body = request.get_json(silent=True) or {}
        tool = next((t for t in (*catalog.tools, catalog.portal) if t.id == body.get("tool") and t.id in user_settings.RUST_TOOLS), None)
        if tool is None or not isinstance(body.get("python"), bool):
            return _error("bad_value", "ツールと、どちらの処理で動かすかを選んでください", 400)
        chosen = [t for t in user_settings.python_tools() if t != tool.id] + ([tool.id] if body["python"] else [])
        user_settings.update({user_settings.KEY_PYTHON_TOOLS: chosen or None})
        log.info("処理の切り替え: %s を %s で動かします", tool.id, "Python" if body["python"] else "exe")
        label = "前の処理(Python)" if body["python"] else "新しい処理(exe)"
        return jsonify({"ok": True,
                        "message": f"{tool.title}を{label}で動かします(日報複合ツールを次に開いたときから)",
                        **_settings_view(catalog)})

    # ------------------------------------------------------------------
    # 共有の DB の置き場所
    # ------------------------------------------------------------------
    @app.post("/api/settings/location")
    def change_location():                        # noqa: ANN202
        refused = need_admin()
        if refused:
            return refused
        from . import user_settings

        body = request.get_json(silent=True) or {}
        folder = str(body.get("folder", "")).strip()
        name = str(body.get("name", "")).strip()
        if name and ("/" in name or "\\" in name):
            return _error("bad_value", "ファイル名にフォルダを入れないでください", 400)
        user_settings.update({user_settings.KEY_SHARED_DIR: folder or None,
                              user_settings.KEY_SHARED_NAME: name or None})
        where = shared_db.location()
        log.info("共有の DB の置き場所を変えました: %s", where.path)
        result = store.sync(force=True)
        # **届かない場所でも「反映しました」とだけ出していた**(打ち間違いに気づけない)。
        # 届かない・読めないときは、そう言う(画面は `warn` で目立たせる)
        head = "共有の DB の置き場所を既定に戻しました" if not folder and not name else "共有の DB の置き場所を変えました"
        if result.error:
            message = f"{head}。ただし、{result.error}。場所が正しいか確かめてください"
        else:
            message = f"{head}: {where.path}"
        return jsonify({"ok": True, "message": message, "warn": bool(result.error),
                        "sync": result.to_dict(), **_settings_view(catalog)})

    # ------------------------------------------------------------------
    # 配布設定(置き場所・管理者パスワードを、配った先の端末で使う)
    # ------------------------------------------------------------------
    def distribution_action(action: Callable[[], Any]):
        refused = need_admin()
        if refused:
            return refused
        result = action()
        if not result.ok:
            return _error(result.reason or "failed", result.message, 422)
        store.sync_in_background()
        return jsonify({"ok": True, "message": result.message, **_settings_view(catalog)})

    @app.post("/api/distribution/export")
    def distribution_export():                    # noqa: ANN202
        return distribution_action(distribution.export)

    @app.post("/api/distribution/export-all")
    def distribution_export_all():                # noqa: ANN202
        """大設定の分と4ツールの分をまとめて書き出す。**1つ書き出せなくても 200 で、ツールごとの結果を返す。**"""
        refused = need_admin()
        if refused:
            return refused
        outcome = distribution.export_all()
        return jsonify({"ok": True, "message": outcome["message"], **_settings_view(catalog),
                        "all_ok": outcome["ok"], "exported": outcome["results"]})

    @app.post("/api/distribution/remove")
    def distribution_remove():                    # noqa: ANN202
        return distribution_action(distribution.remove)

    @app.post("/api/distribution/reapply")
    def distribution_reapply():                   # noqa: ANN202
        return distribution_action(distribution.reapply)

    # ------------------------------------------------------------------
    # タブ表示権限
    # ------------------------------------------------------------------
    @app.post("/api/rights/sync")
    def rights_sync():                            # noqa: ANN202
        result = store.sync(force=True)
        return jsonify({"ok": True, "sync": result.to_dict(), **_settings_view(catalog)})

    def write(action: Callable[[Path], Any], done: str):
        refused = need_admin()
        if refused:
            return refused
        try:
            # この端末の設定を読めなければ書かない(読めないのを「決めていない」と取り違えて、
            # 既定の共有の DB に書かない)
            path = shared_db.location(strict=True).path
        except shared_db.SourceError as exc:
            return _error(exc.code, str(exc), 503)
        if not shared_db.reachable(path):
            return _error("no_source", f"共有の DB に届きません: {path}", 422)
        try:
            action(path)
        except shared_db.SourceError as exc:
            status = {"stale_row": 409, "no_row": 409, "no_table": 409}.get(exc.code, 422)
            if status != 409:
                return _error(exc.code, str(exc), status)
            # **断ったら、手元の写しも読み直してから返す。** 写しが古いままだと、画面は
            # 読み直しても古い行(古い was)を出し、何度「保存する」を押しても 409 になっていた。
            # 読み直した表を一緒に返す(画面は打った値を残したまま、行の「いま」だけ差し替える)
            store.sync(force=True)
            body = {**_settings_view(catalog), "ok": False,
                    "error": {"code": exc.code, "message": str(exc)}}
            return jsonify(body), status
        store.sync(force=True)
        log.info("%s(%s)", done, identity_mod.current().label())
        return jsonify({"ok": True, "message": done, **_settings_view(catalog)})

    @app.post("/api/rights/create-table")
    def rights_create():                          # noqa: ANN202
        return write(lambda path: shared_db.create_table(path), "タブ表示権限の表を作りました")

    def values_from(body: dict, previous: Optional[str] = None) -> dict:
        """画面の値 → 表の値。`previous` は直す行の、読んだときの表示タブ(足すときは None)。"""
        tab_ids = [t for t in body.get("tab_ids", []) if catalog.by_id(str(t))]
        if "tab_ids" not in body:
            tabs = str(body.get("tabs", ""))
        elif previous is None:
            tabs = tab_rights.canonical_tabs(tab_ids, catalog)
        else:
            # チェックを変えていなければ表の文字のまま(知らない語・名前の並びを消さない)
            tabs = tab_rights.edited_tabs(previous, tab_ids, catalog)
        default = str(body.get("default_tab", "") or "").strip()
        default_tool = catalog.by_id(default) or catalog.find(default)
        return {"ログインID": str(body.get("login_id", "")).strip(),
                "PC名": str(body.get("pc_name", "")).strip(),
                "表示タブ": tabs,
                # この版が知らない既定タブ(新しいツール)は、書かれていたまま残す。
                # 以前は備考を直しただけで空になっていた
                "既定タブ": default_tool.title if default_tool else default,
                "有効": bool(body.get("enabled", True)),
                "備考": str(body.get("note", "")).strip()}

    def check_values(values: dict):
        if not values["ログインID"] and not values["PC名"]:
            return _error("bad_value", "ログインID か PC名 の少なくとも一方を入れてください"
                                       "(両方空の行は全員に効いてしまうので使えません)", 400)
        return None

    @app.post("/api/rights/add")
    def rights_add():                             # noqa: ANN202
        values = values_from(request.get_json(silent=True) or {})
        bad = check_values(values)
        if bad:
            return bad
        return write(lambda path: shared_db.insert(path, values), "タブ表示権限に1行足しました")

    @app.post("/api/rights/save")
    def rights_save():                            # noqa: ANN202
        body = request.get_json(silent=True) or {}
        raw_was = body.get("was") if isinstance(body.get("was"), dict) else {}
        values = values_from(body, previous=str(raw_was.get("tabs", "") or ""))
        bad = check_values(values)
        if bad:
            return bad
        try:
            key = int(body.get("key"))
        except (TypeError, ValueError):
            return _error("bad_value", "どの行かが分かりません", 400)
        was = _was(body.get("was") or {})
        return write(lambda path: shared_db.update(path, key, values, was), "タブ表示権限を直しました")

    @app.post("/api/rights/delete")
    def rights_delete():                          # noqa: ANN202
        body = request.get_json(silent=True) or {}
        try:
            key = int(body.get("key"))
        except (TypeError, ValueError):
            return _error("bad_value", "どの行かが分かりません", 400)
        was = _was(body.get("was") or {})
        return write(lambda path: shared_db.delete(path, key, was), "タブ表示権限から1行消しました")

    # ------------------------------------------------------------------
    # 案内表示(1.5.104 ── 日報から入口へ。どのタブを出していても出る。`guide_store`)
    # ------------------------------------------------------------------
    @app.get("/api/notice/due")
    def notice_due():                             # noqa: ANN202
        """いま出す案内(無ければ notice=null)。画面の1分ごとの見張りが聞く。"""
        from . import guide_store

        try:
            got = guide_store.due_now()
        except Exception:                         # noqa: BLE001 - 案内が出ないだけ
            log.exception("案内表示を確かめられませんでした")
            return jsonify({"ok": True, "notice": None})
        body = {"ok": True, **got.as_dict()}
        if got.notice is not None and got.notice.pick_worker:
            body["roster"] = guide_store.roster()
        return jsonify(body)

    @app.post("/api/notice/ack")
    def notice_ack():                             # noqa: ANN202
        """押した。**いま出している案内と同じ回**のときだけ受ける。名前を選ぶ案内は名前が要る。"""
        from . import guide_store

        body = request.get_json(silent=True) or {}
        notice_id = str(body.get("id", "")).strip()
        worker = " ".join(str(body.get("worker", "")).split())
        got = guide_store.due_now()
        if got.notice is None or got.notice.id != notice_id or \
                (str(body.get("report_date", "")), str(body.get("shift", ""))) != (got.report_date, got.shift):
            return _error("moved", "案内が変わりました。出し直します", 409)
        if got.notice.pick_worker and not worker:
            return _error("no_worker", "押した人の名前を選んでください", 422)
        shared, message = guide_store.record(got.notice, report_date=got.report_date, line=got.line,
                                             shift=got.shift, worker=worker, acked_shift=got.now_shift)
        return jsonify({"ok": True, "shared": shared, "message": message})

    @app.get("/api/notice/checks")
    def notice_checks():                          # noqa: ANN202
        """押した/押されていない一覧(この端末のライン。大設定)。"""
        from . import guide_store

        try:
            days = max(1, min(62, int(request.args.get("days", 14))))
        except ValueError:
            days = 14
        choice = guide_store.terminal_line()
        rows = guide_store.checks(line=choice.line, days=days)   # ラインが無くても PC名の案内は出す
        return jsonify({"ok": True, "line": choice.to_dict(), "days": days, "rows": rows,
                        "missed": sum(1 for r in rows if not r["acked"] and not r["now"])})

    def notice_view() -> dict:
        from . import guide_notice as rule, guide_store

        rows, error = [], ""
        try:
            path = guide_store.shared_path()
            guide_store.ensure_table(path)
            guide_store.import_old(path, only_if_untouched=True)
            rows = guide_store.read_rows(path)
        except shared_db.SourceError as exc:
            error = str(exc)
        problems = []
        for notice, row in zip(rule.parse(rows, guide_store.known_pcs()),
                               [r for r in rows if rule._flag(r.get("有効"), True)]):
            if notice.problems:
                problems.append(f"{notice.id}: {' / '.join(notice.problems)}")
        times, where = guide_store.shift_times(guide_store.terminal_line().line or "")
        # 直の外の時刻(1.5.116)・同じ ID の行(押した記録を ID で分けるので、同じ端末に当たると
        # 片方を押せばもう片方も押したことになる)を、出せない/気をつける案内として上に出す
        seen: dict[str, int] = {}
        for notice in rule.parse(rows, guide_store.known_pcs()):
            text = rule.time_outside(notice, times)
            if text:
                problems.append(f"{notice.id}({'・'.join(sorted(notice.lines)) or '全ライン'}): {text}")
            seen[notice.id] = seen.get(notice.id, 0) + 1
        for notice_id, count in seen.items():
            if count > 1:
                problems.append(f"{notice_id}: 同じ ID の行が {count}行あります。押した記録は ID で分けるので、"
                                "同じ PC に当たる行どうしは片方を押すともう片方も押したことになります"
                                "(行ごとに違う ID にしてください)")
        return {
            "rows": [{k: ("" if v is None else v) for k, v in r.items()} for r in rows],
            "columns": [{"name": n, "kind": k, "hint": rule.COLUMN_HINTS.get(n, ("", ()))[0],
                         "choices": list(rule.COLUMN_HINTS.get(n, ("", ()))[1])} for n, k in rule.COLUMNS],
            "row_key": shared_db.ROW_KEY, "problems": problems, "error": error,
            "line": guide_store.terminal_line().to_dict(), "lines": list(guide_store.LINE_NAMES),
            "times": {k: f"{a:%H:%M}〜{b:%H:%M}" for k, (a, b) in times.items()}, "times_from": where,
            "records": str(guide_store.record_folder() or ""),
            # 前の版の表(伝送用ファイル)。使っていないことを言う(そちらを直して効かない、を防ぐ)
            "old_table": guide_store.old_table(),
        }

    @app.get("/api/notice/settings")
    def notice_settings():                        # noqa: ANN202
        return jsonify({"ok": True, **notice_view()})

    def notice_write(action: Callable[[Path], Any], done: str):
        from . import guide_store

        refused = need_admin()
        if refused:
            return refused
        try:
            path = shared_db.location(strict=True).path
        except shared_db.SourceError as exc:
            return _error(exc.code, str(exc), 503)
        if not shared_db.reachable(path):
            return _error("no_source", f"共有の DB に届きません: {path}", 422)
        try:
            action(path)
        except shared_db.SourceError as exc:
            status = {"stale_row": 409, "no_row": 409}.get(exc.code, 422)
            return jsonify({"ok": False, "error": {"code": exc.code, "message": str(exc)},
                            **notice_view()}), status
        guide_store.reset()
        log.info("%s(%s)", done, identity_mod.current().label())
        return jsonify({"ok": True, "message": done, **notice_view()})

    def notice_values(body: dict) -> tuple[dict, str]:
        from . import guide_store

        values = {k: v for k, v in (body.get("values") or {}).items() if k in guide_store.EDIT_COLUMNS}
        return values, guide_store.check_values(values)

    @app.post("/api/notice/add")
    def notice_add():                             # noqa: ANN202
        from . import guide_store

        values, bad = notice_values(request.get_json(silent=True) or {})
        if bad:
            return _error("bad_value", bad, 400)
        return notice_write(lambda path: guide_store.insert(path, values), "案内表示に1行足しました")

    @app.post("/api/notice/save")
    def notice_save():                            # noqa: ANN202
        from . import guide_store

        body = request.get_json(silent=True) or {}
        values, bad = notice_values(body)
        if bad:
            return _error("bad_value", bad, 400)
        try:
            key = int(body.get("key"))
        except (TypeError, ValueError):
            return _error("bad_value", "どの行かが分かりません", 400)
        was = body.get("was") if isinstance(body.get("was"), dict) else {}
        return notice_write(lambda path: guide_store.update(path, key, values, was), "案内表示を直しました")

    @app.post("/api/notice/delete")
    def notice_delete():                          # noqa: ANN202
        from . import guide_store

        body = request.get_json(silent=True) or {}
        try:
            key = int(body.get("key"))
        except (TypeError, ValueError):
            return _error("bad_value", "どの行かが分かりません", 400)
        was = body.get("was") if isinstance(body.get("was"), dict) else {}
        return notice_write(lambda path: guide_store.delete(path, key, was), "案内表示から1行消しました")

    @app.post("/api/notice/import-old")
    def notice_import_old():                      # noqa: ANN202
        """前の版の表(伝送用ファイル)の行を写す。同じ中身の行が無いものだけ足す(1.5.105)。"""
        from . import guide_store

        copied = {"n": 0}

        def action(path):
            copied["n"] = guide_store.import_old(path)
        result = notice_write(action, "前の版の表から写しました")
        if isinstance(result, tuple):
            return result
        body = result.get_json()
        body["message"] = (f"前の版の表から {copied['n']}行写しました" if copied["n"]
                           else "写す行はありませんでした(同じ中身の行はもうあります)")
        return jsonify(body)

    @app.post("/api/notice/line")
    def notice_line():                            # noqa: ANN202
        """この端末のライン(案内表示に使う)。空にするとアクセス権限の表から。"""
        from . import guide_store

        refused = need_admin()
        if refused:
            return refused
        line = str((request.get_json(silent=True) or {}).get("line", "")).strip()
        if line and not guide_store._line_of(line):
            return _error("bad_value", f"ライン名は {'・'.join(guide_store.LINE_NAMES)}(中板は 中板3 のように)"
                                       "のどれかで入れてください", 400)
        user_settings.update({guide_store.KEY_LINE: line or None})
        guide_store.reset()
        return jsonify({"ok": True, "message": f"この端末のラインを {line or '(アクセス権限の表から)'} にしました",
                        **notice_view()})

    # ------------------------------------------------------------------
    # ブラウザ版: 各ツールのブラウザ版を起こす
    # ------------------------------------------------------------------
    @app.post("/api/tools/<tool_id>/open")
    def open_tool(tool_id: str):                  # noqa: ANN202
        urls = _tool_urls() if app.config["BRIDGE"] and app.config["VIEW"] == "browser" else {}
        if not urls and (app.config["BRIDGE"] or _browser_tools is None):
            return _error("not_browser", "ブラウザ版だけの操作です", 400)
        tool = catalog.by_id(tool_id)
        if tool is None:
            return _error("no_tool", "そのツールはありません", 404)
        decision = store.decide(identity_mod.current(), catalog)
        if tool.id not in decision.tabs:
            return _error("not_allowed", "この端末では、このツールのタブは出していません", 403)
        if urls:
            # 外枠(exe)が待ち受けている。Python を起こすのも外枠(この返事を見て起こす)
            return jsonify({"ok": True, "url": urls.get(tool.id, "")})
        try:
            url = _browser_tools.open(tool)
        except Exception as exc:                  # noqa: BLE001 - 理由を画面へ
            log.exception("%s のブラウザ版を起こせませんでした", tool.name)
            return _error("start_failed", str(exc), 502)
        return jsonify({"ok": True, "url": url})

    @app.get("/api/tools/status")
    def tools_status():                           # noqa: ANN202
        """ブラウザ版: 各ツールのブラウザ版が動いているか(`ids=a,b` で絞る)。"""
        if _browser_tools is None:
            return jsonify({"ok": True, "tools": []})
        raw = request.args.get("ids", "")
        ids = [i for i in raw.split(",") if catalog.by_id(i)] if raw else None
        return jsonify({"ok": True, "tools": _browser_tools.status(ids)})

    # ------------------------------------------------------------------
    # 管理者以外停止モード(`portal/stop_mode.py`・`portal/remote_stop.py`)
    # ------------------------------------------------------------------
    @app.get("/api/remote-stop")
    def remote_stop_view():                       # noqa: ANN202
        """大設定の欄: いまのお願いと、各 PC の様子(各 PC は Administrator の端末だけ)。"""
        from . import stop_mode
        return jsonify({"ok": True, **stop_mode.state()})

    @app.post("/api/remote-stop/start")
    def remote_stop_start():                      # noqa: ANN202
        """お願いを出す。`{"password": …, "reason": …}`。管理者パスワード **かつ** Administrator。"""
        from . import stop_mode
        body = request.get_json(silent=True) or {}
        return _remote_stop_reply(stop_mode.issue(str(body.get("password", "")), str(body.get("reason", ""))))

    @app.post("/api/remote-stop/clear")
    def remote_stop_clear():                      # noqa: ANN202
        """解除する(更新が終わった)。`{"password": …}`。"""
        from . import stop_mode
        body = request.get_json(silent=True) or {}
        return _remote_stop_reply(stop_mode.clear(str(body.get("password", ""))))

    @app.get("/api/remote-stop/screen")
    def remote_stop_screen():                     # noqa: ANN202
        """大きなタブの画面の帯: お願いを受けているか・残っているもの・一度だけ出す一言。"""
        from . import remote_stop
        return jsonify({"ok": True, **remote_stop.for_screen(
            take=True, page=request.args.get("page", ""), unsaved=request.args.get("unsaved"))})

    @app.post("/api/remote-stop/flushed")
    def remote_stop_flushed():                    # noqa: ANN202
        """画面が、止める前に各ツールの打ちかけを置き終えた(待たずに閉じる)。"""
        from . import stop_mode
        stop_mode.screens_flushed()
        return jsonify({"ok": True})

    # ------------------------------------------------------------------
    # 終わる
    # ------------------------------------------------------------------
    @app.post("/api/shutdown")
    def shutdown():                               # noqa: ANN202
        """止める(デスクトップ版は外枠から、ブラウザ版は「終了」と stop.bat から)。

        `check` は訊くだけ。ブラウザ版は、先に各ツールのブラウザ版に「終わってよいか」を
        訊き、途中の処理があれば 409 で理由を返す(`force` で止める)。
        """
        body = request.get_json(silent=True) or {}
        force = bool(body.get("force"))
        if _browser_tools is not None and not force:
            tools = _busy_tools()
            if tools:
                busy = [f"{t['title']}: {t['message']}" for t in tools]
                # ツールの断りがもう問いかけで終わっていれば重ねて訊かない
                # (「中断して終了しますか? それでも終了しますか?」になっていた)
                asked = all(b.rstrip().endswith(("?", "？")) for b in busy)
                message = "\n".join(busy) + ("" if asked else "\n\nそれでも終了しますか?")
                # `tools`・`line` は止める入口(stop.bat・launcher_stop.bat)の1行目に使う
                return jsonify({"stopped": False, "reason": "busy", "running": busy,
                                "message": message, "tools": tools,
                                "line": browser_busy_line(tools)}), 409
        if body.get("check"):
            return jsonify({"stopped": False, "can_stop": True})
        if _shutdown_hook is None:
            return _error("no_hook", "このプロセスは停止操作に対応していません", 501)
        # 外から(ランチャー・stop.bat)の頼み: 開いている画面に打ちかけを置いてもらってから。
        # 画面の「終了」ボタンは自分で置いてから頼む(`screens_ready`)
        if _browser_tools is not None and not force and not body.get("screens_ready"):
            pages = close_ask.live()
            if pages:
                close_ask.ask()
                log.info("外からの停止の頼み: 画面(%d枚)に打ちかけを置いてもらいます", len(pages))
                verdict = close_ask.wait(pages, CloseAsk.WAIT_SEC)
                if verdict == "refused":
                    return jsonify({"stopped": False, "reason": "refused", "running": [REFUSED_MESSAGE],
                                    "message": REFUSED_MESSAGE}), 409
                if verdict != "ok":
                    return jsonify({"stopped": False, "reason": "asking", "running": [ASKING_MESSAGE],
                                    "message": ASKING_MESSAGE}), 409
        return _stop_now(force=force, why="停止要求")

    return app


def _remote_stop_reply(result):
    from . import remote_stop, stop_mode
    payload = {"message": result.message, "state": stop_mode.state()}
    if result.ok:
        return jsonify({"ok": True, **payload})
    status = {remote_stop.REFUSE_PASSWORD: 403, remote_stop.REFUSE_NOT_ADMIN: 403,
              remote_stop.REFUSE_ALREADY: 409, remote_stop.REFUSE_NOT_ACTIVE: 409}.get(result.reason, 422)
    return jsonify({"ok": False, **payload, "error": {"code": result.reason, "message": result.message}}), status


def _busy_tools() -> list[dict]:
    """処理の途中のツール(`title`・`reason`・`message`)。`busy()` しか持たない係(試験の
    代わり)は、その文(「ツール: 断りの文」)から作る。"""
    if hasattr(_browser_tools, "busy_tools"):
        return _browser_tools.busy_tools()
    out = []
    for text in _browser_tools.busy():
        title, sep, message = str(text).partition(": ")
        if not sep:
            title, message = "", str(text)
        out.append({"title": title, "reason": " ".join(message.split()), "message": message})
    return out


def _stop_now(*, force: bool, why: str):
    """止める(応答を返してから)。途中の処理があれば止めない(`force` 以外)。"""
    if _browser_tools is not None and not force:
        tools = _busy_tools()
        if tools:
            busy = [f"{t['title']}: {t['message']}" for t in tools]
            log.info("%s: 途中の処理があるので止めません", why)
            return jsonify({"stopped": False, "stopping": False, "reason": "busy", "running": busy,
                            "message": "\n".join(busy), "tools": tools,
                            "line": browser_busy_line(tools)}), 409
    if _shutdown_hook is None:
        return _error("no_hook", "このプロセスは停止操作に対応していません", 501)
    log.info("%sを受け付けました (force=%s)", why, force)
    close_ask.done()
    hook = _shutdown_hook

    def later() -> None:
        if _browser_tools is not None:
            _browser_tools.stop_all(force=force)
        hook()

    threading.Timer(0.4, later).start()
    return jsonify({"stopped": True, "stopping": True, "message": "終了します"})


def _was(raw: dict) -> dict:
    """画面が読んだときの行(書く前に、同じ行のままか確かめる)。"""
    keys = {"login_id": "ログインID", "pc_name": "PC名", "tabs": "表示タブ",
            "default_tab": "既定タブ", "enabled": "有効", "note": "備考"}
    out = {}
    for key, column in keys.items():
        if key in raw:
            value = raw[key]
            out[column] = (1 if value else 0) if key == "enabled" else value
    return out


def _settings_view(catalog) -> dict:
    """大設定の画面に出すもの全部。"""
    me = identity_mod.current()
    snap = store.snapshot()
    rules = [tab_rights.Rule.from_row(r) for r in snap.rows]
    decision = store.decide(me, catalog)
    loc = shared_db.location()
    set_folder, set_name = shared_db.configured()
    fallback_folder, fallback_name = shared_db.fallback()
    tools = []
    for tool in catalog.tools:
        tools.append({**tool.to_dict(), "version": tool.version(), "dir": str(tool.dir),
                      "local": str(tool.local_root()), "logs": str(tool.local_root() / "logs")})
    from . import user_settings

    return {
        "ok": True,
        "identity": me.to_dict(),
        "theme_default": user_settings.theme_default(),
        "first_contact_min": user_settings.first_contact_min(),
        "first_contact_range": list(user_settings.FIRST_CONTACT_MIN_RANGE),
        "engines": [{"id": t.id, "title": t.title, "what": user_settings.RUST_TOOLS[t.id],
                     "python": t.id in user_settings.python_tools()}
                    for t in (*catalog.tools, catalog.portal) if t.id in user_settings.RUST_TOOLS],
        "decision": decision.to_dict(catalog),
        "admin": admin_password.session.peek(),
        # この端末の設定ファイルを読めない理由(読めないあいだは書かない。空なら読めている)
        "settings_error": user_settings.problem(),
        "password_custom": admin_password.is_custom(),
        # `folder` / `name` は効いている場所。欄に入れるのは**大設定で決めた値**(`set_*`)だけ
        # ── 効いている既定(環境変数・既定)を欄に入れると、「変える」を押したときに
        # 既定が大設定の値として書き込まれ、配布設定にも乗っていた
        "source": {**loc.to_dict(), "default_folder": fallback_folder,
                   "default_name": fallback_name, "set_folder": set_folder, "set_name": set_name,
                   "table": tab_rights.TABLE,
                   "state": snap.state, "imported_at": snap.imported_at,
                   "checked_at": snap.checked_at, "error": snap.last_error,
                   "cached_from": snap.source},
        "rules": [r.to_dict(catalog) for r in rules],
        "problems": tab_rights.problems(rules, catalog),
        "catalog": [t.to_dict() for t in catalog.tools],
        "tools": tools,
        "distribution": distribution.summary(),
        "app": {"name": app_config.display_name(), "version": app_config.version(),
                "root": str(app_config.APP_ROOT), "local": str(app_config.local_root()),
                "logs": str(log_dir())},
    }
