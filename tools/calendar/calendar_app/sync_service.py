"""取り込み元との同期を、プロセスに1つの背景処理として回す

【tkinter 版から何が変わったか】
tkinter 版は画面(``CalendarWindow``)が ``after()`` のタイマーを持ち、
同期スレッドの結果をキューで受け取っていた。**画面が同期の主体だった**ので、
窓を閉じれば同期も止まった。

Web 版に窓は無く、画面はいつでも開き直される。同期を画面に持たせると
「タブを開いている間だけ送られる」ことになり、閉じたとたんに送信待ちが
溜まる。そこで同期は**サーバ側のプロセスに1つ**だけ置き、画面は
``GET /api/sync`` でその状態を見るだけにした(設計上の規則:
同じ事実を2か所に持たない)。

【何を保証するか】
* 同時に2つ走らせない(``_running``)。取り込み元のロック競合を自分で
  作らないため
* 入力の直後に送る(``request(receive=False)``)。取り込みまでやると
  待たされるので、送りだけ
* 一定間隔で取り込む(``settings.sync_interval()``、既定20秒)
* 送れなくても例外を投げない。状態として持ち、画面が読む
  (入力は送信待ちに残るので失われない)

【接続について】
``sqlite3`` の接続はスレッドをまたげない。``AutoSync`` は自分で開き直すので、
ここでは接続を持ち回さない。
"""

from __future__ import annotations

import dataclasses
import threading
import time
from pathlib import Path
from typing import Optional

from . import config, db, settings, sources
from . import logging_utils
from .logging_utils import get_logger
from .sync.autosync import AutoSync, SyncState, SyncStatus

log = get_logger("sync_service")

# 同期が走っているあいだ、``/api/shutdown`` と ``idle_exit`` に見せる名前。
# 「実行中の処理があります」の一覧に出る
BUSY_LABEL = "取り込み元との同期"


#: 「いま同期」が、走っている背景の同期と続けて回す 1 回を待つ上限(秒)
NOW_WAIT_SEC = 60.0

#: 取り込み元のファイルを見失ったとき、参照パスのフォルダを探し直す間隔の下限(秒)。
#: マスタDBがもともと無い端末で、同期のたびにフォルダを読みに行かないため
REFIND_SEC = 60.0


class SyncService:
    """送信と取り込みを回す。**プロセスに1つ**。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._running = False
        #: 走っているあいだに頼まれた次の1回(``None`` = 頼まれていない。
        #: 真偽は「取り込みまでするか」)
        self._rerun: Optional[bool] = None
        self._status = SyncStatus()
        self._auto: Optional[AutoSync] = None
        self._stop = threading.Event()
        self._wake = threading.Event()
        self._thread: Optional[threading.Thread] = None
        self._last_error = ""
        #: 参照パスのフォルダに届かなかった理由(届いて探せたら空)
        self._unreadable = ""
        self._path = ""
        self._folder = ""
        #: 見失ったファイルを最後に探し直した時刻(``_follow_moved``)
        self._refound_at = 0.0
        self.reload()

    # ------------------------------------------------------------------
    # 設定
    # ------------------------------------------------------------------
    def reload(self) -> None:
        """設定を読み直して ``AutoSync`` を作り直す。

        設定画面から**参照パス**が変わったときに呼ぶ。送信先のファイルは
        フォルダの中から探す(``sources.find_data_db``)ので、上流が
        ファイル名を変えても追随する。
        """
        self._find()
        self._wake.set()

    def _find(self) -> bool:
        """参照パスのフォルダから取り込み元を探す。見つかれば ``True``。

        **起動したときに共有が見えなかっただけ**なら、あとで見えた時点で
        ここが見つけ直す(定期実行と「今すぐ同期」が呼ぶ)。以前は起動時の
        1回きりで、共有が落ちていた日はそのあいだずっと「参照パス未設定」
        扱いになり、登録まで断っていた。
        """
        try:
            # この端末の設定を読めないのを「参照パスが未設定」と取り違えない
            settings.load_checked()
            folder = config.data_db_dir_text() or settings.access_data_path()
            found = sources.find_data_db()
        except (sources.SourceError, settings.SettingsUnreadable) as exc:
            # **届かない・読めないのを「見つからない」と取り違えない。** 送り先を
            # 空にも別のファイル(旧設定・別フォルダのマスタ)にも替えず、いまのまま
            # 次の回に探し直す(``_ensure`` が ``_unreadable`` を見て呼び直す)
            with self._lock:
                self._unreadable = (str(exc) if isinstance(exc, sources.SourceError)
                                    else "この端末の設定ファイルを読めませんでした。"
                                         f"少しして自動でやり直します。({exc})")
                keep = self._auto is not None
            log.warning("取り込み元を探せませんでした(送り先は変えません): %s", exc)
            return keep
        path = str(found) if found else ""
        # 班員名簿はマスタDBにある。受信のたびに一緒に入れ直す
        master = None
        if path:
            try:
                master = sources.find_master_db()
            except sources.SourceError as exc:
                # マスタのフォルダに届かない。**保存用のフォルダの古いマスタへ移らない**
                # (``find_master_db``)。いま使っているマスタのまま(無ければ名簿は入れ直さない)
                previous = self._auto.master_path if self._auto is not None else ""
                master = Path(previous) if previous else None
                log.warning("マスタDBを探せませんでした(いまのまま): %s", exc)
        with self._lock:
            self._unreadable = ""
            changed = path != self._path or folder != self._folder
            self._path = path
            self._folder = folder
            self._auto = (AutoSync(config.sqlite_path(), path,
                                   master_path=str(master) if master else "")
                          if path else None)
        if changed or path:
            log.info("同期の設定を読み直しました: %s",
                     path or f"(見つかりません。参照パス: {folder or '未設定'})")
        return bool(path)

    def _follow_moved(self) -> None:
        """**取り込み元のファイルが無くなっていたら、参照パスのフォルダから探し直す。**

        宛先のファイルは ``_find`` のとき(起動・設定の保存)に1度決めて持ち続ける。
        以前はそのあと、ほかのPCや管理者がマスタDBを**名前・拡張子を変えて差し替える**
        (``.sqlite3`` → ``.db`` など。どちらも同じものとして拾う)と、消えた前のファイルを
        見続け、名簿・アクセス権限を入れ直せないまま**前の名簿で動いていた**(失敗は
        記録の奥に1行出るだけ)。起動したときにマスタDBが見えず、あとで置かれた場合も
        同じで、開き直すまで名簿が入らなかった。

        見るのは「いまのファイルがまだあるか」だけ(同期のたびに受信が見るのと同じ軽さ)。
        無いときだけフォルダを探す(``REFIND_SEC`` に1回まで)。共有ごと見えないときは
        何も変えない ── 送れない理由は同期がいつもどおり出す。
        """
        auto = self._auto
        if auto is None:
            return
        try:
            source_there = Path(auto.source_path).exists()
            master_there = bool(auto.master_path) and Path(auto.master_path).exists()
        except OSError:
            return
        if source_there and master_there:
            return
        now = time.monotonic()
        if now - self._refound_at < REFIND_SEC:
            return
        self._refound_at = now
        try:
            found = sources.find_data_db()
            if found is None:
                return
            master = sources.find_master_db()
        except sources.SourceError as exc:
            # 読めないのを「無くなった・別のファイルになった」と取り違えない。いまのまま
            log.info("取り込み元を探し直せませんでした(いまのまま): %s", exc)
            return
        if str(found) == auto.source_path and str(master or "") == auto.master_path:
            return
        log.info("取り込み元のファイルが変わっていたので探し直しました: %s / マスタ %s",
                 found, master or "(見つかりません)")
        self._find()

    def _ensure(self) -> bool:
        """取り込み元が決まっているか。参照パスがあって見失っているなら探し直す。"""
        if self._auto is not None:
            return True
        return (bool(self._folder) or bool(self._unreadable)) and self._find()

    @property
    def path(self) -> str:
        """いま送信先にしている取り込み元。見つかっていなければ空。"""
        return self._path

    @property
    def enabled(self) -> bool:
        """自動同期が使える状態か(共有ファイルが決まっていて、送る手段がある)。"""
        auto = self._auto
        if auto is None:
            # 参照パスはあるが、いま共有が見えない。見えれば送る(見つけ直す)
            return (bool(self._folder) or bool(self._unreadable)) and settings.auto_sync_enabled()
        return bool(auto.enabled and settings.auto_sync_enabled())

    @property
    def configured(self) -> bool:
        """共有の場所(参照パス)が決まっているか。

        **共有がいま見えなくても、参照パスがあれば決まっている。** 登録は
        送信待ちに残り、見えた時点で送る。断るのは場所が無いときだけ。
        """
        # 設定・共有を読めなかっただけなら、決まっていないとは言わない(登録は送信待ちに預かる)
        return self._auto is not None or bool(self._folder) or bool(self._unreadable)

    @property
    def reachable(self) -> bool:
        """取り込み元のファイルが見つかっているか(見えているか)。"""
        return self._auto is not None

    def is_busy(self) -> bool:
        """いま同期中か。``/api/shutdown`` と ``idle_exit`` が使う。"""
        with self._lock:
            return self._running

    def busy_labels(self) -> list[str]:
        """実行中の処理の名前。止める前の確認に出す(基盤仕様書 2.8)。"""
        return [BUSY_LABEL] if self.is_busy() else []

    # ------------------------------------------------------------------
    # 状態
    # ------------------------------------------------------------------
    def status(self) -> SyncStatus:
        """いまの同期状態。**通信はしない。**

        送信待ちの件数だけは毎回数え直す。前回の同期のあとに入力が
        あった場合、状態だけを持ち回すと古い件数を出してしまう。
        """
        # **写しを返す。** 以前は持っている状態そのものを書き換えていたので、同期の最中に
        # 画面が状態を見に来ると、同期が「前の状態」として覚えたものまで変わり、
        # 変わり目の記録(_note_change)が狂っていた
        with self._lock:
            status = dataclasses.replace(self._status)
        status.pending = self._pending_count()
        if not self.configured:
            status.state = SyncState.DISABLED
        elif self._auto is None:
            status.state = SyncState.OFFLINE
            status.message = (self._unreadable
                              or f"共有フォルダに取り込み元が見えません: {self._folder}")
        elif status.state is not SyncState.OFFLINE:
            status.state = SyncState.PENDING if status.pending else SyncState.SYNCED
        return status

    @staticmethod
    def _pending_count() -> int:
        """**画面に出すためだけ。** 数えられなければ 0(決めごとには使わない ──
        ``unsent_count`` / ``remember_exit`` は ``pending_count_checked`` を使う)。"""
        try:
            return pending_count_checked()
        except Exception as exc:                  # noqa: BLE001 - 表示のためだけ
            log.warning("送信待ちの件数を数えられませんでした: %s", exc)
            return 0

    # ------------------------------------------------------------------
    # 実行
    # ------------------------------------------------------------------
    def request(self, *, receive: bool = True) -> bool:
        """同期を1回頼む。すでに走っていれば何もしない。

        戻り値は「始めたか」。呼び出し元(画面)は待たない ── 状態は
        ``GET /api/sync`` で見に来る。
        """
        if not self._ensure():
            return False
        with self._lock:
            if self._running:
                # **頼まれたことを捨てない。** 以前はここで黙って返していたので、
                # 背景の取り込みの最中に登録すると、その登録は次の周期(既定20秒)
                # まで送られなかった。終わったらもう1回回す約束だけ残す
                self._rerun = bool(self._rerun) or receive
                return False
            self._running = True

        threading.Thread(target=self._run_once, args=(receive,),
                         name="sync-once", daemon=True).start()
        return True

    def sync_now(self, *, receive: bool = True) -> SyncStatus:
        """その場で同期して、終わってから状態を返す(「今すぐ同期」用)。

        画面が押した直後に結果を見せたいときだけ使う。定期実行は
        ``request()`` のほうを通す。
        """
        self.run_now(receive=receive)
        return self.status()

    def run_now(self, *, receive: bool = True, wait_sec: float = NOW_WAIT_SEC) -> bool:
        """その場で同期する。**頼んだあとに 1 回回り終えたら** ``True``。

        背景の同期がもう走っていたら、終わったあとにもう 1 回回す約束(``_rerun``)を
        残して、それが終わるまで待つ。以前は走っていれば何もせずに返したので、
        「いま同期」が背景の同期と重なると、同期していないのに「同期しました」と答えた。
        ``wait_sec`` を過ぎても終わらなければ ``False``(画面は「同期中」と出す)。
        """
        if not self._ensure():
            return False
        with self._lock:
            if self._running:
                self._rerun = bool(self._rerun) or receive
                waiting = True
            else:
                self._running = True
                waiting = False
        if not waiting:
            self._run_once(receive)
            return True
        deadline = time.monotonic() + max(0.0, wait_sec)
        while self.is_busy():
            if time.monotonic() >= deadline:
                return False
            time.sleep(0.1)
        return True

    def _run_once(self, receive: bool) -> None:
        """1回回す。走っているあいだに頼まれていれば、続けてもう1回。"""
        while True:
            self._run_one(receive)
            with self._lock:
                again = self._rerun
                self._rerun = None
                if again is None or self._stop.is_set():
                    self._running = False
                    return
            receive = again

    def _run_one(self, receive: bool) -> None:
        try:
            self._follow_moved()
        except Exception:                         # noqa: BLE001 - 探し直しで同期を止めない
            log.exception("取り込み元の探し直しで想定外のエラー")
        auto = self._auto
        # 同期1回ごとに追跡番号を立てる(``s=XXXXXX``)。その1回の送信・
        # 取り込みの行が揃う。画面の「今すぐ同期」から呼ばれたときは
        # 要求の番号(``r=``)のままにする ── 押した操作とつながるように
        token = (logging_utils.set_trace("s=" + logging_utils.new_id())
                 if logging_utils.current_trace() == "-" else None)
        with self._lock:
            before = dataclasses.replace(self._status)
        after = before
        try:
            if auto is None:
                return
            after = auto.sync_once(receive=receive)
            self._last_error = after.message if after.state is SyncState.OFFLINE else ""
        except Exception as exc:                  # noqa: BLE001 - 画面を止めない
            log.exception("同期中に想定外のエラー")
            after = SyncStatus(state=SyncState.OFFLINE, message=str(exc))
            self._last_error = str(exc)
        finally:
            with self._lock:
                self._status = after
            _note_change(before, after)
            if token is not None:
                logging_utils.reset_trace(token)

    # ------------------------------------------------------------------
    # 定期実行
    # ------------------------------------------------------------------
    def start(self) -> None:
        """定期実行を始める。2度呼んでも1つ。"""
        if self._thread is not None:
            return
        self._stop.clear()
        self._thread = threading.Thread(target=self._loop, name="sync-loop",
                                        daemon=True)
        self._thread.start()
        log.info("定期同期を始めました(%s秒間隔)", settings.sync_interval())

    def stop(self) -> None:
        self._stop.set()
        self._wake.set()

    def _loop(self) -> None:
        # 起動直後に1回。**他のラインの登録を先に見せる**ため、
        # 待たずに取り込む
        self.request(receive=True)
        while not self._stop.is_set():
            interval = max(5, settings.sync_interval())
            # ``_wake`` は設定が変わったときに立つ。間隔の途中でも起き直して、
            # 変えた設定がすぐ効くようにする
            self._wake.wait(timeout=interval)
            self._wake.clear()
            if self._stop.is_set():
                return
            if not settings.auto_sync_enabled():
                continue
            self.request(receive=True)


_offline_since: Optional[float] = None


def _note_change(before: SyncStatus, after: SyncStatus) -> None:
    """**同期の状態が変わったときだけ**残す。

    送れない理由は同期のたびに DEBUG で出ているが、20秒ごとに同じ行が
    並ぶだけで、「いつから送れなくなったか」「いつ戻ったか」が読み取りにくい。
    後追いで最初に知りたいのはその2つなので、変わり目を INFO/WARNING で残す。
    """
    global _offline_since
    if after.state is before.state:
        return
    if after.state is SyncState.OFFLINE:
        _offline_since = time.monotonic()
        log.warning("同期の状態: %s → %s(%s)", before.state.value,
                    after.state.value, after.message or "理由なし")
        return
    if before.state is SyncState.OFFLINE and _offline_since is not None:
        lasted = time.monotonic() - _offline_since
        _offline_since = None
        log.info("同期の状態: %s → %s(%.0f秒ぶりに戻りました。送信待ち %s件)",
                 before.state.value, after.state.value, lasted, after.pending)
        return
    log.info("同期の状態: %s → %s(送信待ち %s件)", before.state.value,
             after.state.value, after.pending)


# ---------------------------------------------------------------------------
# プロセスに1つ
# ---------------------------------------------------------------------------
_service: Optional[SyncService] = None
_service_lock = threading.Lock()


def current() -> Optional[Any]:
    """いまの同期(まだ無ければ None。作らない)。"""
    return _service


def use(service: Any) -> None:
    """同期を入れ替える(デスクトップ版で exe が受け持つとき。``follower.RemoteService``)。"""
    global _service
    with _service_lock:
        _service = service


def _by_exe() -> Optional[Any]:
    from . import follower

    return follower.owner()


def get_service() -> SyncService:
    global _service
    with _service_lock:
        if _service is None:
            _service = SyncService()
        return _service


#: 未送信を残したまま終わったことを覚えておく鍵(手元の ``_sync_meta``)。
#: **取り込み元には書けない** ── 書きたい場面は共有に届かない場面なので、
#: 手元に置いて、次につながったときに端末一覧へ載せる(``terminals``)
META_UNSENT_AT_EXIT = "unsent_at_exit"
META_UNSENT_EXIT_AT = "unsent_exit_at"


def pending_count_checked() -> int:
    """手元の送信待ちの件数。**数えられなければ例外のまま**(0 とは読まない)。"""
    from .sync import total_pending_count

    conn = db.connect()
    try:
        return total_pending_count(conn)
    finally:
        conn.close()


#: 送信待ちを数えられないときに ``unsent_count`` が返す数。**0 とは読まない**
#: ── 0 と読むと、まだ送っていない入力を残したまま粘らずに終わり、「未送信を残して
#: 終わった」の覚えも消していた
UNKNOWN_PENDING = 1


def unsent_count() -> int:
    """まだ取り込み元へ出せていない件数。``idle_exit`` が粘るかを決める。

    **送り先が決まっていなければ 0 を返す。** 待っても送れないので、
    粘る理由が無い(参照パスが未設定の端末を居座らせない)。
    数えられないときは ``UNKNOWN_PENDING``(残っているものとして粘る)。
    """
    service = get_service()
    if not service.configured:
        return 0
    try:
        return pending_count_checked()
    except Exception as exc:                      # noqa: BLE001 - 0 と読まずに粘る
        log.warning("送信待ちの件数を数えられませんでした(残っているものとして扱います): %s", exc)
        return UNKNOWN_PENDING


def request_send() -> None:
    """送信だけ1回頼む(``idle_exit`` が粘りはじめに呼ぶ)。

    定期実行を待たずに試させる ── **目覚めた直後**はここが効く。
    """
    get_service().request(receive=False)


def remember_exit(pending: int) -> None:
    """終わるときの未送信件数を手元に覚える。

    残して終わったことがどこにも残らないと、翌朝「あの連絡が来ていない」
    まで誰も気づけない。0 のときは**消す** ── 前回の記録が居座ると、
    直ったのに出続ける。
    """
    from .sync import total_pending_count

    if _by_exe() is not None:
        return                            # 覚えるのは exe(``send_before_exit``)
    try:
        conn = db.connect()
        try:
            if not pending:
                # **消すのは、数え直して本当に0件のときだけ。** 数え直せなければ覚えを
                # 変えない(例外で下へ)。「数えられない」を0と読んで消していた
                pending = total_pending_count(conn)
            db.set_meta(conn, META_UNSENT_AT_EXIT, str(pending) if pending else "")
            db.set_meta(conn, META_UNSENT_EXIT_AT,
                        db.now_string() if pending else "")
            conn.commit()
        finally:
            conn.close()
    except Exception as exc:                      # noqa: BLE001 - 覚え書きで止めない
        log.warning("終了時の未送信件数を覚えられませんでした: %s", exc)


#: 終わる前に送り切るのを待つ上限(秒)。共有に届かない日に、窓を閉じても
#: いつまでも終わらない、にしない(残ったものは次の起動で送る)
EXIT_SEND_SEC = 8.0


def send_before_exit(timeout: float = EXIT_SEND_SEC) -> int:
    """**終わる前に、未送信を送り切る。** 残った件数を返して覚える。

    ブラウザ版はタブが閉じても見張り(``idle_exit``)が粘って送り切る。
    デスクトップ版は窓を閉じたら終わるので、その粘りをここで受け持つ
    ── 閉じた端末の入力が、翌朝まで他のラインに届かない、を起こさない。
    送れなかった件数は ``remember_exit`` で覚え、端末一覧に出す(§8.4)。
    """
    owner = _by_exe()
    if owner is not None:
        return owner.send_before_exit(timeout)
    deadline = time.monotonic() + max(0.0, timeout)
    remaining = unsent_count()
    if remaining:
        log.info("終わる前に未送信 %s 件を送ります", remaining)
    while remaining and time.monotonic() < deadline:
        service = get_service()
        if not service.is_busy():
            service.sync_now(receive=False)
        else:
            time.sleep(0.2)
        before, remaining = remaining, unsent_count()
        if remaining and remaining >= before and not service.is_busy():
            break                       # 送っても減らない(届かない)。待っても同じ
    if remaining:
        log.warning("未送信 %s 件を残して終わります(次の起動で送ります)", remaining)
    remember_exit(remaining)
    return remaining


def last_unsent_exit() -> tuple[int, str]:
    """前回、未送信を残したまま終わったか。``(件数, 日時)``。無ければ ``(0, "")``。"""
    try:
        conn = db.connect()
        try:
            raw = db.get_meta(conn, META_UNSENT_AT_EXIT, "")
            when = db.get_meta(conn, META_UNSENT_EXIT_AT, "")
        finally:
            conn.close()
    except Exception as exc:                      # noqa: BLE001 - 表示のためだけ
        log.warning("前回の終了時の記録を読めませんでした: %s", exc)
        return 0, ""
    try:
        return int(str(raw).strip() or 0), str(when)
    except ValueError:
        return 0, ""


#: ``reset()`` が走っている同期を待つ上限 (秒)
RESET_WAIT_SEC = 5.0


def reset() -> None:
    """テスト用。**走っている同期が終わるまで待ってから**捨てる。

    待たないと、送信中のスレッドが取り込み元へ書いている最中に
    試験の一時フォルダが消され、``-journal`` が取り残されて
    「Directory not empty」でこけることがある(しかも**たまにしか**
    起きないので、原因に辿り着くまでが遠い)。
    """
    global _service
    with _service_lock:
        service = _service
        _service = None
    if service is None:
        return

    # 錠は先に離す。待っているあいだ ``get_service()`` を塞がない
    service.stop()
    deadline = time.monotonic() + RESET_WAIT_SEC
    while service.is_busy() and time.monotonic() < deadline:
        time.sleep(0.01)


def wait_idle(timeout: float = 5.0) -> bool:
    """同期が終わるまで待つ(テストと「今すぐ同期」の後始末用)。"""
    service = get_service()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if not service.is_busy():
            return True
        time.sleep(0.05)
    return False
