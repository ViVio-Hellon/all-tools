"""日報入力画面 (tkinter版 `ui/app.py` + `ui/entry_grid.py`)

    GET  /                    画面
    POST /api/entry/state     入力内容を送り、決まる値を返してもらう
    POST /api/entry/save      保存する(`NippouDB_Save` 相当)
    POST /api/entry/line      ラインを変える
    POST /api/entry/check     チェックボックスの排他制御
    POST /api/entry/verify    この直をチェック(共有へ保存が断る7項目)
    POST /api/entry/close     直の終わり間際の自動確定(画面が1分ごとに叩く)
    POST /api/entry/prev-shift-ack  前の直が空の警告を閉じる

【なぜ入力のたびにサーバへ送るのか】
単重・包み数・排他制御・時刻の引き継ぎは**業務ルール**で、tkinter版では
`logic/` の純関数が持っていた。JS側に写すとテストの無い側に業務が分裂
するので、欄から離れたとき(blur)にまとめてサーバへ送り、決まった値を
受け取って画面に写す。相手は 127.0.0.1 なので往復は1ms程度で済む。
"""
from __future__ import annotations

from datetime import datetime
from typing import Any, NamedTuple, Optional

from flask import Blueprint, jsonify, render_template, request

from nippou import constants, work_context
from nippou.config import SETTINGS
from nippou.logging_setup import get_logger, log_button_click
from nippou.logic import (
    etc_marks,
    g_course,
    input_rules,
    load_factor,
    lot_fill,
    pages,
    validation,
)
from nippou.logic.shift import (ShiftCalculator, ShiftTimes, calculator_from_master,
                                parse_business_date, usable_pair)
from nippou.presenters import entry as presenter
from nippou.services import page_writer
from nippou.presenters import settings as settings_view
from nippou.services import lot_lookup
from nippou.services.nippou_service import (NippouService,
                                            format_business_date)

from .. import entry_exe, error_body, get_repo, shell
# どの画面からも使う「いまの直」の組み立て(段階2: 画面の道どうしで借りないよう `app/current.py` へ)。
# 日報入力の道の中では、これまでどおりの名前で使う
from ..current import (build_service, build_shift_calculator, current_calculator,  # noqa: F401
                       current_flow, ribbon_now, time_split_button, time_split_enabled,
                       time_split_factors, time_split_stop_kinds)
from ..current import current_target as _target  # noqa: F401

log = get_logger("app.routes.entry")

bp = Blueprint("entry", __name__)


# ------------------------------------------------------------------
# 共通の組み立て
# ------------------------------------------------------------------
def _shift_end_times(calc: ShiftCalculator) -> dict[str, tuple[str, str]]:
    """`Same_Text` が使う「直の正規の終了時刻」。"""
    t = calc.times

    def split(hhmm: str) -> tuple[str, str]:
        hour, minute = hhmm.split(":")
        return hour, minute

    found = {"日勤": split(t.end_day), "1直": split(t.end1),
             "2直": split(t.end2), "3直": split(t.end3)}
    for extra in t.extras:                        # 4直・5直(v4.49.0)
        found[extra.name] = split(extra.end)
    return found


def _carried_rows(payload: dict) -> set[int]:
    """画面が持っている「写した印」を読む。**読めないものは印にしません。**

    印が無い = 人が打った値、として扱います ── 迷ったら**消さない**
    ほうへ倒します(`logic/navigation.carry_decision`)。
    """
    found = payload.get("carried")
    if not isinstance(found, (list, tuple)):
        return set()
    rows = set()
    for item in found:
        try:
            row = int(item)
        except (TypeError, ValueError):
            continue
        if 1 <= row <= constants.ROW_COUNT:
            rows.add(row)
    return rows


def _load_state(report_date: str, line: str, shift: str, page: int):
    """保存済みがあれば読み、無ければ空。"""
    loaded = get_repo().load(report_date, line, shift, page)
    if loaded is None:
        return presenter.empty_state()
    header, details = loaded
    return presenter.from_records(header, details)


def _carry_from_previous_page(state, ctx, calc, key) -> bool:
    """**前のページの最後の終了を、このページの1行目の開始へ**(v4.35.1)。

        日報入力:ページを追加した場合に前ページの最終行の終了が開始に引き継がれていない
        例:1ページ12行目終了14:55
          2ページ1行目開始14:55

    ページの中では、終了を打つと次の行の開始へ入ります(`/api/entry/state` の
    `Same_Text`)。12行目からは写す先が無いので、**ページの変わり目だけ
    途切れていました** ── 次ページ発行は次のページを空で作るだけでした。

    【ページを描くときに入れる ── 書くのは画面の保存】
    ページの中の引き継ぎと同じ形です: 決めるのはサーバ
    (`logic/navigation.carry_across_pages`)、入れた値は**画面に出るだけ**で、
    そのページを打ち始めたときの自動保存・「保存(確定)」でほかの欄と一緒に
    書かれます。次ページ発行の経路(`new_page`)では入れません ── 入れるのは
    ここ1か所で、出したばかりのページも、開き直したページも同じ道を通ります。

    描くときなら、前のページを直してから戻ったときも、1行目の開始がまだ
    書かれていなければ直したあとの終了が入ります。

    何も打たずにページを切り替えると、移る前の打ちかけ(`saveDraft`)で開始だけが
    書かれます。**1行目の開始だけのページは空のページと同じに見る**ので(v4.35.2
    `logic/empty_pages.rows_are_empty`)、出したまま使わなかったページは
    「中身の無い紙」に数えられ、片付けられます。

    【前のページは保存してある中身で見る】
    ページを移る道はどれも、移る前にいまのページを書きます ── 次ページ発行は
    第1ページを保存してから第2ページを作り(`new_page`)、ページの切り替えと
    「最新のページに戻る」は打ちかけを置いてから移ります(`entry.js` の
    `saveDraft`・`settings._save_recalled`)。なので描く時点で、前のページは
    画面に出ていた中身のとおり保存されています。

    入れないのは:
        第1ページ        … 前のページが無い
        見るだけの画面   … 保存できない画面に、保存していない値を出さない
        何か打ってある   … 1行目の開始が空でも触らない(人が消したのかもしれない)
        前のページの最後の行が打ちかけ(終了がまだ)・直の終わりの時刻
    """
    report_date, line, shift, page = key
    if page <= 1 or _is_read_only(ctx, calc):
        return False
    loaded = get_repo().load(report_date, line, shift, page - 1)
    if loaded is None:
        return False
    previous = presenter.from_records(*loaded)
    return presenter.carry_from_previous_page(
        state, previous, day_temp=shift, shift_end_times=_shift_end_times(calc))


def _stop_choices() -> list:
    """停止理由の一覧。**1リクエストにつき1度だけマスタを引きます。**

    引き先は共有の伝送用ファイルで、ネットワークの向こうにあることも
    あります。1回の応答の中で「その他」の判定と7項目の記号チェックが
    別々に引くと、**欄から離れるたびに2往復**することになります。

    マスタが差し替わったら次の要求から新しいほうに合います ──
    覚えておくのは1リクエストのあいだだけなので。
    """
    from flask import g

    found = getattr(g, "_nippou_stop_choices", None)
    if found is None:
        found = presenter.stop_choices()
        g._nippou_stop_choices = found
    return found


def _other_codes() -> set[str]:
    """「その他」に当たる停止理由の記号。理由欄を開ける鍵。

    要求のたびにマスタを引き直します ── 入力の途中でマスタが差し替わって
    も、次の応答からは新しいほうに合います。読めなければ空集合
    (理由欄は開いたまま)。
    """
    return presenter.other_stop_codes(_stop_choices())


def _view(state, ctx, calc, *, message: str = "", focus: str = "",
          problem=None, other_codes=None, key=None) -> dict:
    """画面ぜんぶ。

    `key` を渡すと、`_target` の代わりにそれを保存先として描きます ──
    直の変わり目をまたいで「打っていた直へ入れる」が選ばれたときに要ります。
    **渡さないと、書いた先と画面の表示が食い違います**(1直へ書いたのに
    画面は2直、という形で出ます)。
    """
    told = entry_exe.view(state, key, message, problem)
    if told is not None:
        return told
    report_date, line, shift, page = key or _target(ctx, calc)
    _computed_totals_from_saved(state, report_date, line, shift, page)
    # 赤い行は先に数える ── ページの案内が「先に赤い行を直して」と言うため
    bad = _bad_rows(state, ctx, calc, shift=shift)
    body = presenter.view_model(
        state, report_date=report_date, line=line, shift=shift, page=page,
        page_count=get_repo().page_count(report_date, line, shift),
        # ページを選び直すための一覧。**開いている直のもの**を出す ──
        # 呼出中なら、その直のページ(いまの直ではない)
        pages=get_repo().saved_pages(report_date, line, shift),
        recall=ctx.recall.active,
        recall_other=_recall_is_other_shift(ctx, calc),
        # **見るだけかどうかもサーバが決める。** 判定は保存を断る条件と
        # 同じものです(下の 403)── 画面とサーバで別々に決めると、
        # 打てるのに保存できない(またはその逆)が起きます
        read_only=_is_read_only(ctx, calc),
        package_calc=ctx.package_calc_enabled(),
        message=message, focus=focus,
        other_codes=_other_codes() if other_codes is None else other_codes,
        bad_rows=len(bad))
    # 休憩の時刻の確かめは、直の時間とほかのページの休憩も入れて見る(保存の確かめと同じ)
    body["break_entries"] = _break_entries(state, report_date, line, shift, page)
    # **LOT の重複は、打った時点で行に印を付ける**(v4.44.10)。重複したままだと保存も
    # 自動保存も断るので(下の `save`)、押してから知るのでは打ちかけが手元に残りません。
    # 決まりは保存の断りと同じ1か所(`_duplicate_lots`)── 画面は印を付けるだけ
    body["lot_duplicates"] = _duplicate_lots(state)
    # 時間計算の断り。**入力は受け付けたうえで**画面に出す ── 打っている
    # 途中で保存できなくなるほうが困る(VBA は MsgBox で止めていた)
    body["time_problem"] = entry_exe.problem_json(problem)
    # **直っていない行の印。** トーストは数秒で消えるので、画面から目を
    # 離すと「出ていた」ことごと消えます。行そのものに印を残して、
    # 保存(確定)でも止めます(`/api/entry/save`)
    body["bad_rows"] = bad
    # 直ひと回りの動線。**保存したあとに何が残っているか**まで出す
    # (前半は打ちかけの値で進める ── 保存前でも帯が動くように)
    body["flow"] = current_flow(
        report_date, line, shift, recall=ctx.recall.active,
        worker=state.header.get("worker", ""),
        rows_used=presenter.used_rows(state)).as_dict()
    # 前の直に1ページも無ければ、一度だけ知らせる(`logic/prev_shift.py`)
    body["prev_shift"] = prev_shift_warning(ctx, calc).as_dict()
    # **後から作っている枠なら、そう言う**(v4.0.0「後日作ったことがわかる」)
    body["backfill"] = _backfill_view(ctx, report_date, line, shift, page)
    # **帯も一緒に返す。** 帯はサーバが描いた文字のままで、画面を移るまで
    # 更新されませんでした ── 開いたまま 17:00 をまたぐと、**画面が
    # 「1直」と言いながら2直へ書く**ことになります。応答のたびに渡して、
    # 画面はそのとおりに塗り替えます(`static/js/ribbon.js`)
    body["ribbon"] = ctx.ribbon(calc, page, key=(report_date, line, shift))
    body["prev_shift"] = prev_shift_warning(ctx, calc).as_dict()
    # 「直の終わり」の押しボタンに出す時刻(**開いている直の**終わり)
    body["shift_end"] = _shift_end_text(calc, shift)
    # **直の始めに「必ずやること」を1つ決める。**
    #
    # 「結局初めに何をするのかルール化が決まっていない」と言われました。
    # 開けば12行が打てる状態なので、直が変わったことにも、まだ何も
    # していないことにも、画面からは気づけません。
    #
    # 始まりは**作業者を選ぶこと**にします ── 作業者はどのみち必ず要る
    # ものなので、手間が1つ増えるわけではありません。選ぶまでは表を
    # 伏せ、選んだ時点で打てるようにします。
    #
    # **見るだけの画面では出しません。** 過去の直を開いているときに
    # 「作業者を選んでください」と出すと、直せないものを直せと言う
    # ことになります。
    #
    # **ラインが決まるまでは、作業者より先にそちらを決める**(v4.3.0)。
    # どのラインの日報かが決まらないまま作業者を選ばせても、保存は
    # 断るので(`line_refusal`)、手順が1つ先へ進んだように見えるだけです
    body["needs_line"] = not work_context.line_known(ctx)
    # **見せるラインの名前。** 決まっていなければ L1 と出さない(帯と同じ ──
    # 「未設定なら L1と出さないようにしてください」)。保存先のキーは
    # `line` のまま(画面が持ち回すもので、見せる字ではない)
    from nippou.logic import line_names
    body["line_label"] = (work_context.LINE_UNSET if body["needs_line"]
                          else line_names.label(line, ctx.maru_sub if line == ctx.line else ""))
    # **呼び出して過去の直を開いているあいだは伏せない。** 「作業者を先に選ぶ」は
    # 新しい直を始めるときの決まりです。前の直を直しに来た画面にまで当てると、
    # 作業者が空のこと自体が直すところの1つなので、**どこも直せない行き止まり**
    # になっていました(「記録を見るから呼び出したが、画面がロックされていて
    # 直せない、触れない」)。作業者が空なことは、直すところとして出し続けます
    body["needs_worker"] = bool(
        not body["read_only"] and not body["needs_line"] and not ctx.recall.active
        and not str(state.header.get("worker", "")).strip())
    # **集計から除く人のページは、時間・停止を打たない**(v4.51.0。共有へ保存のときに自動で入る)
    from .. import auto_time
    body["time_locked"] = auto_time.locked(state.header.get("worker", ""))
    # **4直・5直のあるラインで、重なる時間なら先に直を選ぶ**(v4.49.0)。選ぶまでは
    # 作業者も選ばせない(選んだ直の紙に作業者を入れるため)
    pick = [] if body["read_only"] or body["needs_line"] else shift_pick(ctx, calc)
    body["shift_pick"] = pick_view(pick)
    if pick:
        body["needs_worker"] = True
    # **直の始めに、前の直の始末をつける。**
    #
    # 押し忘れ・打ち間違いのまま直の時間が過ぎ、次の直がそのまま入力を
    # 進めてしまう ── ここに気づく人が居ないと、翌月の集計まで誰も
    # 気づきません。**気づく人が必ず1人いる場所**は直の始まりだけです。
    #
    # 止めるのは「まだ1ページも打っていない直」のあいだだけ
    # (`logic/handover.decide`)。打ち始めた人を途中で止めません。
    #
    # ラインが決まっていなければ数えません ── 仮の L1 の「前の直」を
    # 片付けさせても、この端末の直ではないかもしれません
    if body["needs_line"]:
        from nippou.logic.handover import Gate

        body["handover"] = Gate().as_dict()
    else:
        body["handover"] = _handover(ctx, key=(report_date, line, shift),
                                     read_only=body["read_only"]).as_dict()
    # **控えの時刻で動いているなら、黙らない。**
    #
    # 直の境界は時間マスタ(`shift_config`)から来ます。読めないときは
    # 控え(`ShiftTimes` の既定)に落ちますが、**落ちたことが画面のどこ
    # にも出ていませんでした** ── 催促も自動確定も最終時間チェックも
    # 控えの時刻で動くのに、誰も気づけません。
    from nippou.logic import shift as shift_logic

    try:
        body["shift_times_note"] = shift_logic.shift_times_note(
            get_repo().get_shift_times())
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("直の時間の出どころを確かめられませんでした")
        body["shift_times_note"] = ""
    # **ラインを決めていない端末は、黙って L1 で動かない**(配った先の端末)
    body["line_note"] = work_context.terminal_line_note()
    # **固定した直の様子。** まだ打てるのか、あと何分で見るだけになるのか
    # (`logic/shift_anchor`)。固定していなければ空で返ります
    body["anchor"] = ctx.anchor.as_dict()
    body["anchor_standing"] = anchor_standing(ctx, calc).as_dict()
    # **なぜ見るだけなのかで、出口が変わります**(`_read_only_reason`)
    body["read_only_reason"] = _read_only_reason(ctx, calc)
    # **紙の束。** その日・そのラインの紙を、直→ページの順に並べます
    # (`logic/sheet_strip`)。VBA の シートタブ に当たるものです ──
    # 前の直の紙が残っていること・いまどれを開いていることが、
    # 一目で分かるようにするため
    body["sheets"] = _sheet_strip(report_date, line, shift, page)
    # **この直の直すところ。押す前から出しておきます。**
    #
    #     「設定タブ内で不備は当然確認できるとしても（管理者用）
    #       入力しか一般作業者は開かないので
    #       そこで何故ダメかが見えないと意味がないかと」
    #
    # 前の直のぶんは引き継ぎの帯が理由まで出したままにしていますが、
    # **いま打っている直**は、直の終わりに断られるまで分かりませんでした。
    #
    # **画面のページは画面の中身で見ます**(v4.18.0)── 「入れてるんだけどずっと
    # 出てますね」(休憩)。保存済みだけを見ていたので、打った休憩が届いていません
    # でした(過去データを開いているあいだは自動保存もしない)
    body["shift_findings"] = _shift_findings(
        report_date, line, shift, admin=ctx.editor,
        screen=_screen_page(state, report_date, line, shift, page)).as_dict()
    # **この直を共有へ保存したか。** 画面の上に出し続けます(`logic/push_mark`)
    #
    #     現ツールでは何をもってこの直を打ち切ったと確認するのか?
    #
    # 「共有へ保存」はトーストが数秒出るだけで、目を離せば何も残りませんでした。
    # **開いている直**について出すので、過去の直を開いて(呼び出して)いるときも
    # その直のことが出ます
    body["push_mark"] = _push_mark(report_date, line, shift)
    # **同じ直を、ほかの端末でも打っている**(v4.44.10 `services/other_terminal`)。
    # 止めはしません(知らせだけ)。ここでは控えを読みに行かず、開いたとき・保存の前・
    # 1分ごとの見張りで見た答えを出します(欄を離れるたびに共有のフォルダを読まない)
    from nippou.services import other_terminal
    body["other_terminal"] = other_terminal.notice(
        report_date, line, shift, recall=ctx.recall.active, calc=calc)
    return body


def _duplicate_lots(state) -> dict:
    """このページで重複しているロット№と、その行。**保存の「LOTが重複しています」と同じ決まり。**

    ロット№が空の行(上の行の続き)は数えません(`validation.find_duplicate_lots`)。
    """
    lots = [state.value(r, "LOT") for r in range(1, constants.ROW_COUNT + 1)]
    rows = validation.duplicate_lot_rows(lots)
    items = [{"lot": lot, "rows": numbers} for lot, numbers in rows.items()]
    text = ""
    if items:
        where = "、".join(f"{i['lot']}({'・'.join(f'{n}行目' for n in i['rows'])})" for i in items)
        text = (f"LOTが重複しています: {where}。同じページに同じロット№は打てません ── "
                "直すまで保存(確定)も自動保存もできません。続きの行ならロット№を空けてください。")
    return {"items": items, "text": text}


def _scan_other_terminal(report_date: str, line: str, shift: str) -> None:
    """控えを読んで、ほかの端末が保存したこの直のページを覚える(`services/other_terminal`)。"""
    from nippou.services import other_terminal

    other_terminal.scan(get_repo(), report_date, line, shift)


def _push_mark(report_date: str, line: str, shift: str) -> dict:
    """「この直は共有へ保存済み(16:52 山田)」の印。**読めなくても画面は出す**(印が出ないだけ)。"""
    from nippou.logic import push_mark
    from nippou.services import push_history

    try:
        return push_history.mark(get_repo(), report_date, line, shift).as_dict()
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("共有へ保存済みの印を決められませんでした key=%s",
                      (report_date, line, shift))
        return push_mark.PushMark().as_dict()


def _computed_totals_from_saved(state, report_date: str, line: str, shift: str,
                                page: int) -> None:
    """計算で決まる合計欄(ﾛｯﾄ数・係数Lot数)は、**保存済みの値**で描く(v4.20.0)。

    保存のたびにサーバが数える欄で、画面からは打てません。なのに応答は画面が
    送ってきた値をそのまま返していたので、**保存の直前に出ていた自動保存の応答が
    あとから届くと、数えたばかりの値が空で塗り直されていました**(次の応答で戻る)。
    計算で決まる欄の出どころは保存済みのページだけ、にします。
    """
    from nippou.logic import load_factor

    fields = [name for name, auto in (
        ("lot_count", load_factor.applies(line)),
        ("coefficient_lot_count", load_factor.counts_coefficient(line))) if auto]
    if not fields:
        return
    try:
        loaded = get_repo().load(report_date, line, shift, page)
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("合計欄を読み直せませんでした key=%s", (report_date, line, shift, page))
        return
    if loaded is None:
        return
    header, _details = loaded
    for name in fields:
        state.header[name] = getattr(header, name, "") or ""


def _screen_page(state, report_date: str, line: str, shift: str, page: int):
    """画面の1ページを、確かめに渡す形へ(`shift_check.ScreenPage`)。"""
    from nippou.services import shift_check

    header, details = presenter.to_records(state, report_date, line, shift, page)
    return shift_check.ScreenPage(page=page, header=header, details=details)


def _shift_findings(report_date: str, line: str, shift: str, *,
                    admin: bool = False, screen=None):
    """いまの直を7項目に当てた結果(`logic/entry_findings`)。

    **覚えません。** 保存のすぐあとにも描くので、覚えると「直したのに
    帯が減らない」になります。読むのは手元の SQLite の数ページぶんで、
    重いのは停止記号のマスタのほう ── そちらは1リクエストに1度だけ
    引いたものを使い回します(`_stop_choices`)。

    読めなければ「確かめられなかった」を返します ── 「直すところは
    ありません」と出すと、**確かめていないことを確かめたことにする**
    ので、そちらのほうが危ない。
    """
    from nippou.logic import entry_findings
    from nippou.services import shift_check

    try:
        # 帯は**1ページでも保存してから**(これまでどおり)。打ち始めの1文字目から
        # 「休憩が足りません」を出さない
        if not get_repo().saved_pages(report_date, line, shift):
            return entry_findings.none()
        report = shift_check.run(
            get_repo(), report_date, line, shift, admin=admin,
            codes=sorted(presenter.stop_codes(_stop_choices())), screen=screen)
        if not report.pages:
            return entry_findings.none()
        return entry_findings.split(
            [f.as_dict() for f in report.findings], counted=True,
            report_date=report_date, line=line, shift=shift)
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("この直の直すところを数えられませんでした key=%s",
                      (report_date, line, shift))
        return entry_findings.none()


def _sheet_strip(report_date: str, line: str, shift: str, page: int) -> dict:
    """その日・そのラインの紙の束(`logic/sheet_strip`)。

    **読めなくても画面は出します。** 束は「どれを開いているか」を見せる
    ためのもので、これが引けないことを理由に入力を止める筋はありません。
    """
    from nippou.logic import sheet_strip

    try:
        saved = get_repo().saved_keys(line)
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("紙の束を読めませんでした key=%s/%s", report_date, line)
        saved = []
    return sheet_strip.build(saved, report_date=report_date, line=line,
                             current_shift=shift, current_page=page).as_dict()


def _handover(ctx, *, key: tuple[str, str, str], read_only: bool = False):
    """前の直の始末。**判断は `services/handover`。**

    読めなければ素通りさせます ── 関門そのものが画面を開けなくする
    ほうが重い(共有へ未送信の数は、レールの印にも出ています)。

    **1リクエストにつき1度だけ数えます。** 残っている直があると、
    その直の全ページを読んで7項目を走らせます ── 保存の関門と画面の
    描画で2度やると、そのぶんだけ押してから戻るまでが延びます。
    未送信が1つも無いときは `dirty` を1回引くだけで終わります。
    """
    from flask import g

    from nippou.logic.handover import Gate
    from nippou.services import handover

    memo = f"handover:{key}:{read_only}:{ctx.editor}"
    found = getattr(g, memo, None)
    if found is not None:
        return found
    try:
        found = handover.gate(get_repo(), current_key=key, admin=ctx.editor,
                              read_only=read_only)
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("前の直の始末を確かめられませんでした key=%s", key)
        found = Gate()
    setattr(g, memo, found)
    return found


def _opened_key(payload: dict):
    """画面が**自分を何の直だと思っているか**。

    `entry.html` が描かれた時の (報告日, 直, ページ) を、画面がそのまま
    送り返してきます。無ければ空 ── 判断は `logic/shift_boundary` が
    行い、空なら「またいでいない」に倒します(開いた直後・古い画面)。
    """
    from nippou.logic import shift_boundary

    raw = payload.get("opened")
    if not isinstance(raw, dict):
        return shift_boundary.Key()
    try:
        page = int(raw.get("page", 1) or 1)
    except (TypeError, ValueError):
        page = 1
    return shift_boundary.Key(report_date=str(raw.get("report_date", "")),
                              shift=str(raw.get("shift", "")),
                              page=max(1, page))


#: 画面のページと書き先が食い違ったとき、打ちかけ(自動保存・移る前の保存)を
#: 見送る理由。**書かずに 200 で返す**(誰も押していないので騒がない)
PAGE_MOVED_SKIP = "画面のページと書き先が違うので保存しませんでした"

#: **画面の外から書いたページ**と、その時刻(`awake_clock`)。
#:
#: 全停入力は、画面の12行を使わずにサーバが1ページを書きます。書く先が
#: 空のページ(=画面に出ているページ)のこともあるので、ページ番号だけでは
#: 「古い画面」を見分けられません ── 閉じる間際の送信が、打ちかけの空の行を
#: 全停の行の上へ書いていました。**その画面を描いた時刻より後に、画面の
#: 外から書かれたページ**へは、その画面からは書かせません。
# 画面の外から書いたページの印は services/page_writer の 1 か所(書く経路がみなそこを通る)
_WRITTEN_ASIDE = page_writer._WRITTEN_ASIDE
note_written_aside = page_writer.note_written_aside


def screen_mismatch(ctx, calc, payload: dict, target=None) -> Optional[dict]:
    """画面が出しているページと、**いまの書き先**が食い違っていないか(v4.24.0)。

    【打った行が、別のページに書かれていました】

        打った行が消えることがありました
        打った値が勝手に戻ることがありました

    ── とんでもない話である。書き先(`_target`)はサーバが覚えている1つ
    だけで、**画面がどのページを出しているかを見ていませんでした。**
    比べていたのは直の変わり目(報告日と直)だけです(`_crossing`)。そのため、

        次ページ発行   … 第1ページの12行が、出したばかりの空の第2ページへ
        最新のページに戻る / 帯の「✕」 … 直していた第1ページの中身が、
                         閉じる間際の送信で最新のページへ
        全停入力       … 打ちかけの空の行が、全停の行の上へ

    と、**画面に出ていないページへ、画面の中身が黙って書かれていました。**
    ほかにも同じ処理をしている箇所があると思われるので、比べるのはこの
    1か所にして、画面の中身を受け取る口(保存・発行・決まる値・ロット・印・
    排他・戻る前の保存)はどれもここを通します。

    見分け方:

        ライン       … 名乗っていれば必ず同じでなければならない
        呼出中       … 報告日・直・ページの3つとも、呼び出した紙と同じ
        呼出していない … 報告日と直が同じなのにページだけ違う
                       (報告日か直が違うのは直の変わり目 ── そちらは
                        `_crossing` が「どちらへ入れるか」を訊きます)

    画面が名乗らなければ比べません(開いた直後・古い画面。これまでどおり)。
    食い違っていれば、その中身(言うこと・画面のキー・書き先)を返します。
    """
    opened = _opened_key(payload)
    if not opened.filled:
        return None
    report_date, line, shift, page = target or _target(ctx, calc)
    raw = payload.get("opened") if isinstance(payload.get("opened"), dict) else {}
    seen_line = str(raw.get("line", "") or "").strip()
    differs = bool(seen_line) and seen_line != line
    if ctx.recall.active:
        differs = differs or ((opened.report_date, opened.shift, opened.page)
                              != (report_date, shift, page))
    elif (opened.report_date, opened.shift) == (report_date, shift):
        differs = differs or opened.page != page
    where = f"{opened.report_date} {opened.shift} 第{opened.page}ページ"
    now = f"{report_date} {shift} 第{page}ページ"
    found = {
        "opened": {**opened.as_dict(), "line": seen_line},
        "target": {"report_date": report_date, "line": line, "shift": shift,
                   "page": page},
    }
    if differs:
        found["message"] = (
            f"この画面は {where} を出していますが、書き先は {now} に"
            "変わっています。別のページへ書かないよう、保存しませんでした。"
            "画面を読み直してください(打ちかけは、出ているページを開き直して"
            "打ち直してください)")
        return found
    # 同じページでも、**この画面を描いたあとに画面の外から書かれていれば**古い
    # (全停入力。`note_written_aside`)。描いた時刻を名乗らない画面は比べない
    written = page_writer.written_aside_at((report_date, line, shift, page))
    try:
        loaded = float(raw.get("loaded")) if raw.get("loaded") not in (None, "") else None
    except (TypeError, ValueError):
        loaded = None
    if written is not None and loaded is not None and loaded < written:
        found["message"] = (
            f"{now} は、この画面を開いたあとに全停入力・取り込みなどで書き直されています。"
            "上書きしないよう、保存しませんでした。画面を読み直してください")
        return found
    return None


def page_moved_refusal(found: dict, *, silent: bool = False):
    """`screen_mismatch` の答えを応答にする。**どちらも書いていない。**

    打ちかけ(`silent`)は 200 で見送る ── 押した人がいないので騒がない。
    押した操作は 409(ぶつかった)── 送られたものは正しく、画面が古いだけ。

    **画面ぜんぶは返しません。** 返すと、画面は書き先のキーと**古いページの
    中身**を一緒に塗り、次の保存でそのまま書き先へ送ってしまいます。
    """
    if silent:
        return jsonify({"saved": False, "skipped": PAGE_MOVED_SKIP,
                        "page_moved": found}), 200
    body = error_body("page_moved", found["message"])
    body["saved"] = False
    body["page_moved"] = found
    return jsonify(body), 409


def _screen_key(ctx, calc, payload: dict):
    """決まる値を返すときに描く紙(キー)。**直の変わり目なら、画面が開いた直のまま。**

    `None` ならいつもどおり書き先(`_target`)で描きます。

    書き先で描くと、17:00 をまたいだ画面へ「2直」のキーが返り、画面は
    自分を2直だと思い直します ── 次の保存は「またいだ」と見なされず、
    1直のつもりで打った行が黙って2直へ入ります。どちらへ入れるかを訊く
    のは保存(`save`)なので、それまでは開いた紙のまま描きます。
    """
    if ctx.recall.active:
        return None
    opened = _opened_key(payload)
    if not opened.filled:
        return None
    report_date, line, shift, _page = _target(ctx, calc)
    if (opened.report_date, opened.shift) == (report_date, shift):
        return None
    return (opened.report_date, line, opened.shift, opened.page)


def _crossing(ctx, payload: dict, report_date: str, shift: str, page: int,
              current_date: str, current_shift: str):
    """直の変わり目をまたいだか。**2つの道を1つの判断に寄せる。**

        呼出していない … 画面が開いた直 と いま書こうとしている直 を比べる
        当直のページ移動中 … 開いたページの直 と 時計の直 を比べる
                         (`_target` は呼出のキーを返すので、画面と比べても
                          必ず一致してしまう ── 時計と比べなければならない)

    わざわざ過去を開いている場合(`was_current=False`)は**ここでは見ません。**
    その人は他の直を開いていると分かっていて開いているので、断るなら
    これまでどおり `recall_refusal` の 403 です。
    """
    from nippou.logic import shift_boundary

    current = shift_boundary.Key(current_date, current_shift,
                                 get_repo().latest_page(
                                     current_date, ctx.line, current_shift) or 1)
    if ctx.recall.active:
        if not ctx.recall.was_current:
            return shift_boundary.Crossing(opened=current, current=current)
        opened = shift_boundary.Key(ctx.recall.report_date, ctx.recall.shift,
                                    ctx.recall.page)
        return shift_boundary.check(opened, current)
    opened = _opened_key(payload)
    # 画面が何も言ってこないときは、いま書こうとしている先を写しておく
    # (またいでいない扱い)
    if not opened.filled:
        return shift_boundary.Crossing(
            opened=shift_boundary.Key(report_date, shift, page),
            current=current)
    return shift_boundary.check(opened, current)


def _backfill_view(ctx, report_date: str, line: str, shift: str,
                   page: int) -> Optional[dict]:
    """後から作っている(作った)枠なら、その印。そうでなければ None。

    呼出中だけ見ます ── 後から作る枠はいつも「記録を見る」から呼出の形で
    開くので(`/api/settings/backfill`)、いまの直を打っているときには出ません。
    """
    if not ctx.recall.active:
        return None
    from nippou.logic import backfill as rule
    try:
        found = get_repo().backfill_opened(report_date, line, shift, page)
    except Exception:                             # noqa: BLE001 - 帯が出ないだけ
        log.exception("後日作成の印を読めませんでした")
        return None
    if found is None:
        return None
    return {"stamp": rule.stamp_text(found),
            "key": f"{report_date} {_label(line)} {shift} 第{page}ページ"}


def _recall_is_other_shift(ctx, calc) -> bool:
    """開いているのが**他の直**か(同じ直のページ移動なら False)。

    言葉を分けるためだけに使います ── 同じ直のページ1を開いているのに
    「過去データを開いています」と出すと、自分がさっき打った紙を
    直しているだけなのに、触ってはいけないものに見えます。
    """
    # **時計から決まる直と比べる**(判定は `WorkContext.recall_is_this_shift`。
    # 帯の「第Nページを直し中」も同じものを見る)
    return ctx.recall.active and not ctx.recall_is_this_shift(calc)


def anchor_standing(ctx, calc, now: Optional[datetime] = None):
    """固定した直が、いまどうなっているか(`logic/shift_anchor.decide`)。

    固定していなければ「何も無い」が返るので、呼ぶ側は分岐せずに使えます。

    **閉じる時刻はここ1か所で決めます**(`ShiftCalculator.input_close_at`)。
    画面を伏せる(`_read_only_reason`)・保存を断る(`save` の 403)・1分の見張り
    (`/api/shift/key` → `static/js/shift_end.js`)・「この直を後から作る」の
    「この端末がまだ打てる直か」(`routes/settings`)が、みなここを通ります ── 日勤は残業の終わり(19:00)まで
    開いていて、ほかの直は直の終わりちょうどで閉じます(v4.34.2)。
    """
    from nippou.logic import shift_anchor

    now = now or datetime.now()
    if not ctx.anchor.filled:
        return shift_anchor.Standing()
    business = parse_business_date(ctx.anchor.report_date)
    end = (calc.shift_end_at(ctx.anchor.shift, business)
           if business is not None else None)
    close_at = (calc.input_close_at(ctx.anchor.shift, business)
                if business is not None else None)
    return shift_anchor.decide(
        ctx.anchor, now=now, shift_end=end,
        grace_minutes=SETTINGS.shift_grace_minutes, close_at=close_at)


def _keep_auto_times(state, ctx, calc, payload) -> None:
    """集計から除く人のページは、**時間・停止を画面から受け取らない**(v4.51.0 `app/auto_time`)。

    欄は画面で止めてあるが、古い画面・自動保存が空の欄で上書きしないよう、保存済みの値に戻す
    (共有へ保存のときに自動で割り振った時間を消さない)。
    """
    from .. import auto_time

    if not auto_time.locked(state.header.get("worker", "")):
        return
    try:
        report_date, line, shift, page = _target(ctx, calc)
        opened = payload.get("opened") if isinstance(payload.get("opened"), dict) else {}
        if opened.get("page"):
            page = int(opened.get("page"))
        saved = _load_state(report_date, line, shift, page)
    except Exception:                             # noqa: BLE001 - 戻せなければ空のまま(送るときに入る)
        log.exception("自動割り振りの時間を保存済みから戻せませんでした")
        return
    families = (*auto_time.TIME_FAMILIES, *auto_time._stop_families())
    for row in state.rows:
        before = saved.rows.get(row, {})
        for family in families:
            state.set(row, family, str(before.get(family, "") or ""))


def shift_pick(ctx, calc, now: Optional[datetime] = None) -> list:
    """**作業者を選ぶ前に、直を選んでもらう**ときの候補。選ばなくてよければ空(v4.49.0)。

        4、5直は時間もつながっていない、ただ早出残業はある
        重なる時間に、どちらの直かをどう決めますか？ → 作業者を選ぶ時に聞く

    4直・5直は 1〜3直と時刻が重なるので、時計だけでは決まりません。直をまだ固定して
    いない(直の始まり)ときに、なれる直が2つ以上あれば選んでもらいます。
    **4直・5直の行が無いライン・重ならない時間は空**(いままでと同じ)。
    呼出中(過去の紙を開いている)・固定済みのときも空。
    """
    if ctx.recall.active or ctx.anchor.filled:
        return []
    found = calc.candidates(now or datetime.now(), ctx.force_day_shift())
    return found if len(found) > 1 else []


def pick_view(pick: list) -> dict:
    """画面に出す「どちらの直ですか」。選ばなくてよければ空の辞書。"""
    if not pick:
        return {}
    names = " と ".join(c.label for c in pick)
    return {
        "message": f"この時間は {names} のどちらにもなれます。どちらの直ですか？",
        "choices": [{"report_date": format_business_date(c.business_date),
                     "shift": c.shift, "label": c.label} for c in pick],
    }


def anchor_on_worker(ctx, calc, state, now: Optional[datetime] = None) -> bool:
    """作業者が決まったら、**その瞬間の時計の直に固定する。**

    直の始まりは「作業者を選ぶこと」(v3.54.0)。その1つの操作で、
    **どの直へ書くかも決まる**ようにします ── 決めずに時計へ任せると、
    15:00 をまたいだ瞬間に書き先だけが動きます。

    15:05 に選んだなら 2直 です。迷いがありません。15:00 を過ぎてから
    1直の続きを打つのは「過ぎた直を直す」話なので、「記録を見る」から
    呼び出す道を通します。

    **呼出中は固定しません** ── 過去の紙を開いているだけなので。
    ラインが変わっていたら取り直します(別の紙になるため)。
    """
    from nippou.logic import shift_anchor

    if ctx.recall.active:
        return False
    if not str(state.header.get("worker", "")).strip():
        return False
    now = now or datetime.now()
    if shift_pick(ctx, calc, now):
        # 直がまだ決まっていない(4直・5直と重なる時間)。**時計の直へ勝手に固定しない**
        return False
    shift = calc.time_check(now, ctx.force_day_shift())
    if ctx.anchor.filled and not shift_anchor.should_restart(
            ctx.anchor, ("", ctx.line, shift)):
        return False

    report_date = format_business_date(
        calc.today_check(now, ctx.force_day_shift()))
    ctx.anchor = shift_anchor.start_key((report_date, ctx.line, shift), now)
    log.info("直を固定しました: %s %s %s (作業者が決まった時点)",
             report_date, ctx.line, shift)
    return True


def _label(line: str) -> str:
    """画面に出すライン名(正規の呼び名。v4.12.5)。"""
    from nippou.logic import line_names
    return line_names.label(line)


def _why_not_remembered() -> str:
    """覚えられなかった理由(設定ファイルを読めなかった・書けなかった)。分からなければ空。"""
    from nippou import user_settings

    reason = user_settings.last_problem()
    return f"({reason})" if reason else ""


def line_refusal():
    """**この端末のラインが決まるまで、日報を書く操作は断る**(v4.3.0)。

    決まっていれば `None`。決まっていなければ 409 の応答を返すので、
    呼び手はそのまま返します(次ページ発行・全停入力など、押した時点で
    1ページを書くもの)。保存は画面ぜんぶを返したいので `save` が自分で
    断ります(同じ判定 `work_context.terminal_line_decided`)。
    """
    if not work_context.line_known():
        return jsonify(error_body("line_undecided", work_context.LINE_GATE_MESSAGE)), 409
    # **直がまだ決まっていなければ1ページも書かない**(4直・5直と重なる時間。v4.49.0)
    pick = shift_pick(work_context.get_context(), current_calculator())
    if pick:
        return jsonify(error_body("shift_undecided", pick_view(pick)["message"])), 409
    return None


def _is_read_only(ctx, calc) -> bool:
    """**見るだけの画面か。**

    2つあります:

    1. 他の直の過去データを、管理者モードでないまま開いている
    2. **固定した直の終わりの時刻を過ぎた**(`logic/shift_anchor`)。
       日勤だけは残業の終わり(19:00)を過ぎたとき(`anchor_standing`。v4.34.2)

    2 を入れた理由。終わりの時刻を過ぎても打てたままにすると、忘れて
    立ち去った人の紙が開いたまま残り、**次に座った人がその続きを打つ
    羽目になります** ── それは頼めません。終わりの時刻ちょうどで閉じて、
    次の人は「作業者を選ぶ」から自分の直を始めます。

    条件は保存を断る条件(`/api/entry/save` の 403)と同じもので、
    **判定を2か所に置かない**ためにここ1つにまとめてあります。

    こうなるのは押し間違いだけではありません ── 管理者が過去の直を
    開いたまま直の変わり目をまたぐと、管理者モードは自動で外れ
    (`work_context.roll_over`)、呼出モードは**わざと残ります**
    (消すと保存先が黙って動くため)。誰も何も操作していないのに、
    この状態になります。
    """
    return bool(_read_only_reason(ctx, calc))


def _read_only_reason(ctx, calc) -> str:
    """**なぜ見るだけなのか。** 通せていないなら空。

    理由で出口が変わります ── 過去データを開いているなら「最新のページへ
    戻る」、直の時間が過ぎたなら「次の直を始める」。**理由を出さずに
    閉じると、どちらを押せばよいのか画面から読めません。**
    """
    if ctx.recall.active and not ctx.editor and _recall_is_other_shift(ctx, calc):
        return "recall"
    # **直しに来ている人は閉じません。**(`_fixing_past`)
    if _fixing_past(ctx):
        return ""
    # 過ぎた直を直すのは「記録を見る」から呼び出す道で、こちらは
    # 「いま打っている紙」の画面です
    if anchor_standing(ctx, calc).expired:
        return "anchor"
    return ""


def _fixing_past(ctx) -> bool:
    """**過去を直しに来ているか**(呼出モード + 管理者)。

    【ここが抜けていて、直す道が塞がっていました】

        直すために 記録を見るから 呼び出し 検入枚数を10に直して
        保存（確定）してもこれでよかったのかがわからない
        …は出たままだし

    出たままになるのは当然で、**保存そのものが通っていませんでした**。
    「終わった直へは打てない」(v3.57.1)の関門が、**過去を直しに来た
    画面にも当たっていた**からです。

    前の直の帯は「前の直の間違いは、この画面からは直せません」と書き、
    直す道として「記録を見る → 呼び出す」を指しています。その道の先で
    同じ関門に当たれば、**どこからも直せません。**

    呼び出しそのものが管理者モードでなければ通らない関門なので、ここまで
    来た人は「過去のページを直しに来た人」です。固定(いま打っている紙が
    どの直のものか)は、その人には当てはまりません。
    """
    return bool(ctx.recall.active and ctx.editor)


def prev_shift_warning(ctx, calc):
    """前の直が空かどうか。**タイマーで拾えなかったぶんの網。**

    催促も自動確定も画面が開いていないと動きません。抜けた直は次の直が
    気づくしかないので、ここで一度だけ知らせます。判断そのものは
    `logic/prev_shift.py` が持ち、ここは**事実を集めて渡すだけ**です。

    集めるのに失敗しても画面は出します ── 警告が出ないだけ。
    """
    from nippou.logic import prev_shift as prev

    report_date, line, shift = ctx.current_key(calc)
    try:
        business_date = ctx.business_date(calc)
        found = prev.previous_of(shift, business_date)
        if found is None:
            return prev.EmptyPrevShift(line=line)
        prev_name, prev_date = found
        prev_report_date = format_business_date(prev_date)
        # その日にもう一方の勤務(ふつうの直 / 4直・5直)が回っていれば、前の直は無いのが普通
        that_day = {str(r["shift"]) for r in get_repo().saved_keys(line)
                    if str(r["report_date"]) == prev_report_date}
        return prev.evaluate(
            report_date=report_date, line=line, shift=shift,
            prev_report_date=prev_report_date, prev_shift=prev_name,
            prev_has_data=bool(get_repo().saved_pages(
                prev_report_date, line, prev_name))
            or prev.other_pattern_ran(prev_name, that_day),
            seen_recently=_shift_seen_recently(line, prev_name, business_date),
            recall_mode=ctx.recall.active)
    except Exception:                             # noqa: BLE001 - 画面は出す
        log.exception("前直の警告を組み立てられませんでした %s/%s/%s",
                      report_date, line, shift)
        return prev.EmptyPrevShift(line=line)


def _shift_seen_recently(line: str, shift: str, business_date) -> bool:
    """そのラインは、最近その直を回しているか。

    **回していない直の「空」を知らせても狼少年になります。** 3直の無い
    ラインで毎朝「3直が空です」と出せば、本当に抜けた日にも読まれません。
    最近の保存を1件でも見つけたら「回している」と見なします。
    """
    from nippou.logic import prev_shift as prev
    from nippou.logic.shift import parse_business_date

    since = prev.seen_since(business_date)
    for row in get_repo().saved_keys(line):
        if row["shift"] != shift:
            continue
        day = parse_business_date(str(row["report_date"]))
        if day is not None and day >= since:
            return True
    return False


def _frequent_stops(line: str, choices: list[dict]) -> list[dict]:
    """停止記号の一覧の上に並べる「よく使う」(このラインの最近の保存から)。

    **読めなくても画面は出す。** 並ばないだけで、一覧そのものはいつもどおり。
    """
    from nippou.logic import input_shortcuts

    texts = {r["code"]: r["text"] for group in choices for r in group["reasons"]}
    if not texts:
        return []
    told = entry_exe.ask("frequent", texts=sorted(texts))
    if told is not None:
        return [{"code": code, "text": texts[code]} for code in told["go"]]
    try:
        used = get_repo().recent_stop_codes(line)
    except Exception:                             # noqa: BLE001 - 並ばないだけ
        log.exception("よく使う停止記号を数えられませんでした line=%s", line)
        return []
    return [{"code": code, "text": texts[code]}
            for code in input_shortcuts.frequent_codes(used, texts)]


def _recalculate(state, ctx, calc, *, shift: str = ""):
    """決まる値を決める。**時間計算の断りを返す。**

    直の規定時間(`GetShiftLimitMin`)は時間マスタから引く。管理者モード中は
    全直の最大を使う ── 他の直のデータを開いて精査することがあるため。

    `shift` を渡すとその直の規定時間で見ます。直の変わり目をまたいで
    「打っていた直へ入れる」を選んだとき、**書く先と同じ直の規定時間で
    見なければ**、直の終わり間際の行が理由もなく赤くなります。
    """
    if not shift:
        _, _, shift, _ = _target(ctx, calc)
    return presenter.recalculate(
        state, package_calc=ctx.package_calc_enabled(),
        shift_times=get_repo().get_shift_times(ctx.line),
        current_shift=shift, admin=ctx.editor)


def _break_entries(state, report_date: str, line: str, shift: str, page: int) -> list[dict]:
    """休憩の時刻の一覧(`presenter.break_entries`)に、直の時間とほかのページの休憩を渡す。

    ほかのページの休憩と重なっていても、保存(確定)で断られる前に画面で分かるように。
    読めなくても一覧は出す(そのページの中だけで見る)。
    """
    from nippou.logic import break_time
    from nippou.services.shift_check import check_bounds

    repo = get_repo()
    overtime_end = ""
    try:
        # 4直・5直は早出〜残業の終わりまで(保存の確かめと同じ物差し。v4.49.0)
        _times, start, end, overtime_end = check_bounds(repo, line, shift)
    except Exception:                                   # noqa: BLE001 - 直の時間が読めない日
        start, end = "", ""
    from nippou.logic.save_checks import latest_end
    window = break_time.shift_window(start, latest_end(shift, end, overtime_end))
    others: list[tuple[str, list]] = []
    try:
        for saved in repo.saved_pages(report_date, line, shift):
            if saved == page:
                continue
            loaded = repo.load(report_date, line, shift, saved)
            for d in (loaded[1] if loaded else []):
                ranges = break_time.parse_all(d.break_range or "") or []
                if ranges:
                    others.append((f"{saved}ページ {d.row_no}行目", ranges))
    except Exception:                                   # noqa: BLE001
        log.exception("ほかのページの休憩を読めませんでした")
    return presenter.break_entries(state, window=window, shift=shift, other_pages=others)


def _bad_rows(state, ctx, calc, *, shift: str = "") -> list[dict]:
    """**直っていない行、ぜんぶ。** 印を付けるのと、保存を止めるのに使う。

    打つのは自由です。止めるのは「保存(確定)」だけ ── 打っている途中で
    手が止まるほうが困るので、**間違ったまま残らないこと**のほうを
    関門にしています。

    `shift` の意味は `_recalculate` と同じ(書く先と同じ直で見る)。
    """
    if not shift:
        _, _, shift, _ = _target(ctx, calc)
    return [{"row": p.row, "reason": p.reason, "message": p.message,
             "field": p.field, "sound": p.sounds}
            for p in presenter.time_problems(
                state, shift_times=get_repo().get_shift_times(ctx.line),
                current_shift=shift, admin=ctx.editor)]


# ------------------------------------------------------------------
# 画面
# ------------------------------------------------------------------
@bp.get("/")
def index():
    ctx = work_context.get_context()
    calc = current_calculator()
    report_date, line, shift, page = _target(ctx, calc)
    # **読む前に**時刻を取る。読んだあとに取ると、そのあいだに別のタブが
    # 書いた行が「この画面より前」に数えられ、古い表が新しく見えます
    # (`logic/tab_lock.py`「引き継いだタブの画面は古い」)
    from nippou import awake_clock
    tab_loaded_at = awake_clock.now()
    # 開いたときに、ほかの端末がこの直を保存していないか見る(管理者が呼び出した直も)
    _scan_other_terminal(report_date, line, shift)
    told = entry_exe.ask("open")
    # 2ページ目から: まだ何も打っていないページなら、前のページの最後の終了を
    # 1行目の開始へ(v4.35.1 `_carry_from_previous_page`)
    if told is not None:
        view = told["body"]
    else:
        state = _load_state(report_date, line, shift, page)
        _carry_from_previous_page(state, ctx, calc, (report_date, line, shift, page))
        view = _view(state, ctx, calc)
    choices = presenter.stop_choices()
    from nippou.logic import input_shortcuts
    enter = input_shortcuts.enter_targets(
        c.family for c in presenter.COLUMNS if c.kind != "calc")

    return render_template(
        "entry.html",
        columns=presenter.COLUMNS,
        column_groups=presenter.column_groups(),
        # 紙の上(作業者名)と下(直実績合計)に分かれている。**同じ並びを
        # 画面でも使う** ── 上に合計を置くと「まだ打っていないのに
        # 枚数欄がある」ように見える
        top_fields=presenter.TOP_FIELDS,
        # 合計欄。**機側・NS1 は ﾛｯﾄ数・係数Lot数、AIM は ﾛｯﾄ数 も計算で決まる**
        total_fields=presenter.total_fields(line),
        lot_count_auto=load_factor.applies(line),
        coefficient_auto=load_factor.counts_coefficient(line),
        reason_field=presenter.REASON_FIELD,
        stop_pairs=presenter.STOP_PAIRS,
        stop_slot_of=presenter.STOP_SLOT_OF,
        # 作業停止①〜⑤の組と印。**組は `constants.STOP_SLOTS` の1か所**(JS へも JSON で渡す)
        stop_marks=constants.STOP_MARKS,
        stop_seed={"slots": constants.STOP_SLOTS, "marks": constants.STOP_MARKS},
        row_count=constants.ROW_COUNT,
        lines=constants.LINE_NAMES,
        # **入力制限はサーバが決める**(`logic/input_rules.py`)。画面は
        # 欄の属性として受け取って、そのとおりに振る舞うだけ
        input_attrs=input_rules.as_attributes,
        # 停止理由の記号は「打つ」ではなく「選ぶ」。伝送用ファイルの
        # 作業停止時間内訳_1/_2/_3 から引く
        stop_choices=choices,
        stop_codes=presenter.stop_codes(choices),
        # **入力の近道**(v4.7.0 `logic/input_shortcuts`)── 一覧の上の
        # 「よく使う」・欄の簡易説明(マウスを乗せると出る)・Enter の行き先
        frequent_stops=_frequent_stops(line, choices),
        input_hint=input_shortcuts.hint,
        enter_attrs=lambda family: input_shortcuts.enter_attributes(enter.get(family)),
        shift_end=_shift_end_text(calc, shift),
        # etc欄の押しボタン。**文言も並びもサーバが持つ**
        marks=etc_marks.choices(),
        stop_code_families=presenter.STOP_CODE_FAMILIES,
        # 紙にも表にも出ないが、行が持って回る欄(印刷範囲外の6つ+引当番号)。
        # **画面に置き場所が無いと、次に送るときに消える**
        extra_families=presenter.EXTRA_FAMILIES,
        interleaf_choices=presenter.INTERLEAF_CHOICES,
        view=view,
        # 保存を押すとここへ集計CSVが出ます。**押す前に見えるところへ**
        # ── グラフ画面と同じ `_out_dir.html` を使います
        out_dir=settings_view.output_dir_view(),
        maru_sub=ctx.maru_sub,
        # 「時間を割り振る」「LOTで時間を割り振る」のボタン(設定・管理者でそれぞれ使うにした端末だけ。
        # 配布設定でも配れる)
        time_split_shift=time_split_button("shift"),
        time_split_lot=time_split_button("lot"),
        tab_loaded_at=f"{tab_loaded_at:.3f}",
        **shell.shell_context("entry", ribbon=ctx.ribbon(calc, page)))


# ------------------------------------------------------------------
# API
# ------------------------------------------------------------------
@bp.post("/api/entry/state")
def update_state():
    """入力内容を受け取り、**決まる値を決めて**返す。

    `row` が付いていれば、その行の終了時刻を次の行へ引き継ぐかどうかも
    判定する(`Same_Text`)。保存はしない。
    """
    payload = request.get_json(silent=True) or {}
    told = entry_exe.reply("state", payload)
    if told is not None:
        return told
    ctx = work_context.get_context()
    calc = current_calculator()
    # **古いページの中身で、いまのページの値を決めない**(v4.24.0)。決めた値と
    # 一緒に書き先のキーが返ると、画面は古い12行を新しいページのものだと
    # 思い直し、次の自動保存でそのまま書きます(`screen_mismatch`)
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        return page_moved_refusal(moved)
    key = _screen_key(ctx, calc, payload)

    state = presenter.parse_state(payload)

    # **作業者が決まった時点で、書き先の直を固定する。**
    #
    # 作業者は「作業者を選ぶ」窓からでも、欄へ直に打ってでも決まります。
    # どちらも最後はここ(`settle`)を通るので、固定するならここ1か所です。
    anchor_on_worker(ctx, calc, state)

    # **入力の近道**(v4.7.0 `logic/input_shortcuts`)。重量を聞くかどうかの
    # 判定より先に入れる ── 写した枚数で重量が変わるなら、打ったときと
    # 同じように聞きます
    copied, filled = _apply_shortcuts(state, payload)

    # --- 重量を計算し直す前に、一声かける ---
    #
    # VBA は重量が入っている行を触りませんでした(現物を量った値のほうが
    # 正しいため)。そのぶん、枚数を打ち直しても重量は前のまま ──
    # **食い違ったまま保存できます。** 黙って上書きも、黙って据え置きも
    # 重すぎるので聞きます(`calculations.weight_needs_asking`)。
    ask = _weight_question(state, payload)
    if payload.get("redo_weight"):
        # 「はい」で戻ってきた。**その行の重量を空にしてから**計算させる
        # ── `apply_weights` は空の行だけ埋めるので、これで入り直す
        for row_no in payload.get("redo_weight") or []:
            values = state.rows.get(int(row_no))
            if values is not None:
                values["WEI"] = ""
        ask = None

    # **ダブルクリックで、いまの時刻を時と分の2欄へ**(`logic/work_time.stamp`)。
    # 計算し直す前に入れる ── 作業時間・引き継ぎも、打ったときと同じに通す
    stamped = _apply_stamp(state, ctx, payload.get("stamp"), calc=calc)

    problem = _recalculate(state, ctx, calc, shift=key[2] if key else "")

    marks = None
    row = payload.get("row")
    if isinstance(row, int) and 1 <= row <= constants.ROW_COUNT:
        _, _, shift, _ = key or _target(ctx, calc)
        # **値だけ運ぶ。焦点は動かさない。**
        #
        # VBA `Same_Text` は `KZ(num+1)` `KH(num+1)` に文字を入れるだけで、
        # 焦点はその行に残していました。Web版はここで `KZ{row+1}` へ
        # 飛ばしていて、**同じ行の梱包数・重量・実働・停止がまだ空なのに
        # 下の行へ連れて行かれる**状態でした。打つ順は紙のとおり
        # 「1行を左から右へ」なので、`FOCUS_CHAIN` に任せます。
        #
        # 直の終わりの時刻を打ったときは写さず、**前に写したぶんが
        # 残っていれば引っ込めます**(`logic/navigation.carry_decision`)。
        marks = presenter.carry_end_time(
            state, row, day_temp=shift, shift_end_times=_shift_end_times(calc),
            carried_rows=_carried_rows(payload))

    body = _view(state, ctx, calc, problem=problem, key=key)
    if marks is not None:
        # **写した印を画面へ返す。** 画面はこれを持ち直して、次に送って
        # きます ── 「ツールが入れた値が、まだ人に触られずに残っている
        # 行」が分かるのはこの往復だけです(`logic/navigation.carry_decision`)
        body["carried"] = sorted(marks)
    if ask:
        # 画面はこれを見て聞く。**聞くかどうかを決めるのはサーバ**で、
        # 画面は文言を出して「はい」を送り返すだけ
        body["weight_ask"] = ask
    if stamped is not None:
        body["stamp"] = stamped
    if copied is not None:
        body["copied"] = copied
    if filled:
        # 画面はこの欄を一瞬光らせる(**入ったことが見えるように**)
        body["filled"] = filled
    return jsonify(body)


@bp.post("/api/entry/distribute-times")
def distribute_times():
    """**直の開始〜終了を、打った行へ順に割り振る**(v4.30.0。`logic/time_split`)。

        開始行と終了行の時間は一切入力せず、作業者の任意のタイミングで発火させると
        開始行と終了行までの時間を割り当てる(この機能のオンオフは設定、パスワード要)

    数えるのは**この直の全ページ**の、打った欄がある行(ページ順・行順)。いま開いている
    ページは画面の中身(まだ保存していなくても)、ほかのページは保存してある中身を使います。
    `dry_run` なら何も書かずに、何行・どの時刻で割り振るかだけ返します(画面が確かめに使う)。
    停止の分を先に渡した残りは、**梱包数(枚数 × 包数)の比**で分けます(v4.34.0。梱包数が
    どの行にも無ければ均等)。

    ほかのページはここで書き(画面の外から書いた印を付ける)、いまのページは画面へ返して、
    画面がいつもどおり保存します。入っている開始・終了の時刻は書き換えます。
    """
    return _distribute(lot=False)


@bp.post("/api/entry/distribute-lot")
def distribute_lot():
    """**LOTで時間を割り振る**(v4.43.0・v4.43.1)── 選んでいる行のロットの行だけを割り振る。

        1ロット目であれば直開始からLOTで時間を割り振るを押したタイミングまでの時間で割り振り
        2ロット目以降は前ロットの続きからLOTで時間を割り振るを押したタイミングまでの時間で割り振り
        停止が入っていた場合・休憩入力がなく休憩時間をまたいだ場合・EX VC交換 は
        時間を割り振る と同じ処理

    割り振るのは**選んでいる(フォーカスのある)行のロット**。選んでいなければ直の最後のロット(v4.43.1。
    ロット№が変わった行から、そのロットの最後の行まで。ロット№が空の行は上の行と同じロット。ページを
    またいでも)。始まりは、直の最初のロットなら直の開始、そうでなければ**前の行(前のロットの最後の行)
    の終了**。終わりは、そのロットの最後の行に**終了が打ってあればそれ**、無ければ**次のロットの開始**、
    最後のロットなら**いまの時刻**(ダブルクリックで入れる時刻と同じ。分の1の位を 0 か 5 に寄せる ──
    `work_time.stamp`)。ほかのロットの行は触らない(`_pick_lot`)。

    停止を先に渡す・梱包数の比・EX・段取り・VC交換・休憩を飛ばす(またぐ行へ休憩「0」)は「時間を割り振る」と
    同じ道(`_distribute`)。区切りは時計の5分刻み。いまが休憩の中なら休憩の始まりまで。過去の直を
    開いているあいだ・いまが直の外のときは断る。
    """
    return _distribute(lot=True)


def _pick_lot(ctx, targets, target_rows, kinds, shift: str, shift_start: int, total: int,
              day_work: bool, focus: Optional[tuple[int, int]] = None) -> dict:
    """LOTで時間を割り振る: どの行を、何時から何時までか(v4.43.0)。断るなら `refuse`。

    **どのロットか**: 選んでいる行(`focus` = (ページ, 行)。最後に入った表の欄の行)のロット。選んでいる行が
    打った行でなければ、直の最後のロット(v4.43.1。前のロットもやり直せるように)。

    **終わり**: そのロットの最後の行に終了の時刻が入っていればその時刻(ダブルクリックや手で入れた終わり)。
    無ければ、次のロットがあればその始まり、最後のロットならいまの時刻(v4.43.1。押し忘れても、あとで
    まとめて押せる)。
    """
    from nippou.logic import time_split, work_time

    if not targets:
        return {"refuse": "割り振る行がありません(ロット№・枚数・停止などを打った行が1つもありません)"}
    starts = [i for i, k in enumerate(kinds) if k.change]
    pick = targets.index(focus) if focus in targets else len(targets) - 1
    first = max((i for i in starts if i <= pick), default=0)
    last = min((i for i in starts if i > pick), default=len(targets)) - 1
    if not kinds[last].lot:
        return {"refuse": "ロット№を打った行がありません。ロット№を打ってから押してください"}
    many = len({n for n, _ in targets}) > 1

    def where(index: int) -> str:
        n, row = targets[index]
        return f"{n}ページ {row}行目" if many else f"{row}行目"

    def clock_of(values, hour_family: str, minute_family: str) -> Optional[int]:
        hour, minute = (str(values.get(f, "") or "").strip() for f in (hour_family, minute_family))
        return time_split.parse_hhmm(f"{hour}:{minute}") if hour and minute else None

    if first == 0:
        begin, began_from = shift_start, "直の開始"
    else:
        begin = clock_of(target_rows[first - 1], "SZ", "SH")
        if begin is None:
            return {"refuse": f"前のロットの最後の行({where(first - 1)})に終了の時刻がありません。"
                              "先にそのロットを割り振るか、終了の時刻を打ってから押してください"}
        began_from = f"前のロットの続き({where(first - 1)}の終了)"

    note = ""
    # LOTで時間を割り振るは休憩を見ない(v4.49.1。休憩は作業者が打つ)── いまが休憩の中でも、いままでで区切る
    breaks: list = []
    finish = clock_of(target_rows[last], "SZ", "SH")
    if finish is not None:
        until = f"{where(last)}の終了"
    elif last < len(targets) - 1 and clock_of(target_rows[last + 1], "KZ", "KH") is not None:
        finish = clock_of(target_rows[last + 1], "KZ", "KH")
        until = f"次のロットの始まり({where(last + 1)}の開始)"
    elif last < len(targets) - 1:
        return {"refuse": f"そのロットの最後の行({where(last)})に終了の時刻がありません。"
                          "終了の時刻を打ってから押してください(最後のロットでなければ、いまの時刻にはしません)"}
    else:
        if ctx.recall.active:
            return {"refuse": "前のページや過去の直を開いているあいだは、終わりをいまの時刻にはできません。"
                              f"{where(last)}に終了の時刻を打ってから押してください"}
        hh, mm = work_time.stamp(_clock_now())
        finish, until = time_split.parse_hhmm(f"{hh}:{mm}"), "いまの時刻"
        at_now = (finish - shift_start) % (24 * 60)
        if at_now > total:
            return {"refuse": f"いま({hh}:{mm})は{shift}の時間の外なので割り振れません。"
                              f"{where(last)}に終了の時刻を打つか、「時間を割り振る」を使ってください"}
        inside = [b for b in breaks if b.at < at_now < b.at + b.length]
        if inside:
            finish = (shift_start + inside[0].at) % (24 * 60)
            b_h, b_m = time_split.clock(finish, 0)
            note = f"いまは休憩の中なので、休憩の始まり {b_h}:{b_m} までを割り振ります"
    at_begin = (begin - shift_start) % (24 * 60)
    at_end = (finish - shift_start) % (24 * 60)
    if at_begin >= total:
        b_h, b_m = time_split.clock(begin, 0)
        return {"refuse": f"前のロットの終わり({b_h}:{b_m})が{shift}の外なので割り振れません"}
    if at_end > total:
        e_h, e_m = time_split.clock(finish, 0)
        return {"refuse": f"{until}({e_h}:{e_m})が{shift}の時間の外なので割り振れません"}
    if at_end <= at_begin:
        b_h, b_m = time_split.clock(begin, 0)
        e_h, e_m = time_split.clock(finish, 0)
        return {"refuse": f"{began_from} {b_h}:{b_m} から{until} {e_h}:{e_m} までに時間がないので割り振れません"}
    s_h, s_m = time_split.clock(begin, 0)
    e_h, e_m = time_split.clock(finish, 0)
    return {"first": first, "last": last, "start": begin % (24 * 60), "total": at_end - at_begin,
            "info": {"lot": kinds[last].lot, "from": began_from, "until": until,
                     "first_row": where(first), "last_row": where(last),
                     "start": f"{s_h}:{s_m}", "end": f"{e_h}:{e_m}", "note": note}}


def _focus_row(payload: dict, page: int) -> Optional[tuple[int, int]]:
    """画面で選んでいる行(最後に入った表の欄の行。いま開いているページ)。無ければ None。"""
    try:
        row = int(payload.get("focus_row") or 0)
    except (TypeError, ValueError):
        return None
    return (page, row) if 1 <= row <= constants.ROW_COUNT else None


class _Spread(NamedTuple):
    """割り振った結果。まだどこにも書いていない。"""

    state: presenter.GridState
    shift: tuple[str, str, str]
    screen_key: Optional[tuple[str, str, str, int]]
    problem: Any
    save: list                      # (ページ, 画面の中身)。いま開いているページは入れない
    summary: dict
    message: str
    extra: str


def _distribute(*, lot: bool):
    """「時間を割り振る」と「LOTで時間を割り振る」の道。開いているページは画面へ返し、ほかのページは保存する。"""
    from nippou.services import page_writer

    payload = request.get_json(silent=True) or {}
    made = _spread(payload, lot=lot)
    if not isinstance(made, _Spread):
        return made
    ctx, (report_date, line, shift) = work_context.get_context(), made.shift
    try:
        for n, state in made.save:
            header, details = presenter.to_records(state, report_date, line, shift, n)
            page_writer.save_page(get_repo(), header, details, by_screen=False)
    except Exception as exc:                      # noqa: BLE001 - 画面に出して継続
        log.exception("時間の割り振りの保存に失敗しました")
        return jsonify(error_body("save_failed", f"ほかのページを保存できませんでした: {exc}")), 500
    # ほかのページを書き換えたので、その直の集計も作り直す(v4.46.3)。開いているページは画面の
    # 保存で書くので、集計CSVはそのときに(書きかけのページを混ぜて書かない)
    _refresh_summary(report_date, line, shift)
    log_button_click("distribute_lot" if lot else "distribute_times", line=line, extra=made.extra)
    body = _view(made.state, ctx, current_calculator(), problem=made.problem, key=made.screen_key)
    body["distributed"] = made.summary
    body["message"] = made.message
    return jsonify(body)


def _spread(payload: dict, *, lot: bool):
    """「時間を割り振る」(直の始めから終わりまで)と「LOTで時間を割り振る」(いまのロットだけ)の道。"""
    told = entry_exe.ask("distribute-lot" if lot else "distribute-times", payload)
    if told is not None and "go" not in told:
        return jsonify(told["body"]), told["status"]
    if told is not None:
        go = told["go"]
        return _Spread(entry_exe.state_from(go["state"]), tuple(go["key"]), tuple(go["screen_key"]) if go["screen_key"] else None, go["problem"],
                       [(part["page"], entry_exe.state_from(part["state"])) for part in go["save"]], go["summary"], go["message"], go["extra"])

    from nippou.logic import time_split
    from nippou.services import shift_check

    # 画面を通さずに呼ばれても、使わない設定のボタンは動かさない(ボタンを出さないのは画面の親切)
    if not time_split_button("lot" if lot else "shift"):
        name = "LOTで時間を割り振る" if lot else "時間を割り振る"
        return jsonify(error_body(
            "time_split_off", f"「{name}」はこの端末では使わない設定です"
                              "(設定・管理者の「この端末と配布」の面の「時間を割り振る」で変えられます。管理者パスワードが要ります)")), 403
    refused = line_refusal()
    if refused:
        return refused
    ctx = work_context.get_context()
    calc = current_calculator()
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        return page_moved_refusal(moved)
    reason = _read_only_reason(ctx, calc)
    if reason:
        return jsonify(error_body("read_only", reason)), 403
    screen_key = _screen_key(ctx, calc, payload)
    report_date, line, shift, page = screen_key or _target(ctx, calc)

    repo = get_repo()
    start_text, end_text = shift_check.bounds_of(repo.get_shift_times(line), shift)
    start = time_split.parse_hhmm(start_text)
    end = time_split.parse_hhmm(end_text)
    if start is None or end is None:
        return jsonify(error_body(
            "no_shift", f"{shift}の開始・終了時刻が分かりません。設定画面で時間マスタを取り込んでください。")), 422
    total = (end - start) % (24 * 60)

    # この直の全ページ。いまのページは画面の中身
    state = presenter.parse_state(payload)
    pages = {n: _load_state(report_date, line, shift, n)
             for n in repo.saved_pages(report_date, line, shift) if n != page}
    pages[page] = state
    targets = [(n, row) for n in sorted(pages) for row in sorted(pages[n].rows)
               if time_split.is_filled(pages[n].rows[row])]
    # ロットの続き(ロット№が空の行は上の行と同じロット)。EX・段取り・VC交換に使う(v4.42.0)
    target_rows = [pages[n].rows[row] for n, row in targets]
    kinds = time_split.lot_runs(target_rows, _last_lot_before(report_date, line, shift))
    day_work = any(p.day_shift for p in pages.values())
    # 割り振る時間(直の始めから何分目・長さ)。LOTで時間を割り振るは、選んでいる行のロットだけを
    # その始まりから終わりまで(終わりの決め方は `_pick_lot`。v4.43.1)
    span_start, span_total, span_texts, lot_info = start, total, (start_text, end_text), None
    # 休憩をもう打ってあるかは**直ぜんぶ**の行で見る(LOTで割り振るときも、ほかのロットの行に打ってあれば
    # その時刻は足さない)ので、ロットの行に絞る前の並びを取っておく
    all_targets, all_rows = list(targets), list(target_rows)
    chosen = range(len(targets))
    if lot:
        focus = _focus_row(payload, page)
        picked = _pick_lot(ctx, targets, target_rows, kinds, shift, start, total, day_work, focus)
        if "refuse" in picked:
            return jsonify(error_body("cannot_split", picked["refuse"])), 422
        chosen = range(picked["first"], picked["last"] + 1)
        part = slice(chosen.start, chosen.stop)
        targets, target_rows, kinds = targets[part], target_rows[part], kinds[part]
        span_start, span_total, lot_info = picked["start"], picked["total"], picked["info"]
        span_texts = (lot_info["start"], lot_info["end"])
    stops = [time_split.row_stop_minutes(values) for values in target_rows]
    # 梱包数(枚数 × 包数)の比で分ける(v4.34.0)。どの行にも無ければ均等、一部だけ無ければ
    # その行は梱包数がある行の平均で数える(`time_split.pack_weights`)
    weights, by_packs = time_split.pack_weights([time_split.row_packs(values) for values in target_rows])
    # EX のロットはすべて長め・ロットの変わり目の1梱包目は段取り・VC が変われば VC交換(v4.42.0)
    weights, adjust_notes = time_split.adjust_weights(weights, target_rows, kinds, time_split_factors(),
                                                      time_split_stop_kinds())
    # 区切りは時計の5分刻み。直の始めから割り振るときはこれまでどおり始めから数える(v4.43.0)
    origin = span_start if lot else 0
    # 休憩(v4.31.0)。**昼稼働(有)の直は飛ばさない**(休憩の確かめと同じ)。
    # **休憩の時刻ごとに、もう打ってあれば足さない・無ければ足す**(`time_split.plan_breaks`)。
    # 打ってある休憩「0」はその行の停止として先に渡し(消さない・動かさない)、その時刻は飛ばさない。
    # 飛ばすのは足す時刻だけなので、休憩を二重に引かない。時刻を書いた休憩の行は、その時刻を
    # またぐように合わせる(`time_split.split_pinned`)。前(v4.38.1〜)は打ってある休憩をまたぐ行へ
    # 移して 60分 1つにまとめていた
    rest_info = None
    breaks_info: dict = {}
    if lot:
        # **LOTで時間を割り振るは休憩を自動で入れない**(v4.49.1)。
        #     ロットで時間を割り振る の停止時間は作業者入力としたいです
        # 休憩・停止は作業者が停止の欄に打ったぶんだけ、その行の停止として先に渡す(`row_stop_minutes`)。
        # 打っていなくても知らせない(直の終わりの休憩の確かめで気づく)。
        #     停止は各自打つ、作業時間がそれを加味して打った時間までで割り振る が理想形です
        # 休憩の時刻(11:30〜12:30 など)まで打ってある行は、その時刻をまたぐように合わせる(作業者が打った
        # とおりに。保存の確かめで「休憩の時刻が行の時間の外」と言われないように)。足すのは何も無い
        if day_work:
            plan = time_split.split(stops, span_total, weights=weights, origin=origin)
        else:
            from nippou.logic import break_time

            bplan = time_split.plan_breaks(all_rows, chosen, shift_start=start, shift_total=total,
                                           span_start=span_start, span_total=span_total, from_start=lot,
                                           shift_window=break_time.shift_window(start_text, end_text))
            plan = time_split.split_pinned(stops, span_total, pins=[pin[:3] for pin in bplan.pins],
                                           rests=[], weights=weights, origin=origin)
    elif day_work:
        plan = time_split.split(stops, span_total, weights=weights, origin=origin)
        if time_split.break_slots(span_start, span_total, from_start=lot):
            rest_info = {"skipped": "昼稼働(有)の直なので、休憩の時間は飛ばしません"}
    else:
        from nippou.logic import break_time

        bplan = time_split.plan_breaks(all_rows, chosen, shift_start=start, shift_total=total,
                                       span_start=span_start, span_total=span_total, from_start=lot,
                                       shift_window=break_time.shift_window(start_text, end_text))
        plan = time_split.split_pinned(stops, span_total, pins=[pin[:3] for pin in bplan.pins],
                                       rests=bplan.skip, weights=weights, origin=origin)
        if plan.ok:
            breaks_info = _add_breaks(bplan, plan, targets, all_targets, pages, span_start)
            if breaks_info.get("refuse"):
                return jsonify(error_body("cannot_split", breaks_info["refuse"])), 422
            rest_info = breaks_info["rest"]
    if not plan.ok:
        return jsonify(error_body("cannot_split", plan.message)), 422

    rows = []
    overwrite = 0
    for (n, row), (a, b) in zip(targets, plan.slots):
        values = pages[n].rows[row]
        if any(str(values.get(f, "") or "").strip() for f in ("KZ", "KH", "SZ", "SH")):
            overwrite += 1
        kz, kh = time_split.clock(span_start, a)
        sz, sh = time_split.clock(span_start, b)
        rows.append({"page": n, "row": row, "start": f"{kz}:{kh}", "end": f"{sz}:{sh}",
                     "values": (kz, kh, sz, sh)})
    summary = {
        "shift": shift, "start": span_texts[0], "end": span_texts[1], "minutes": span_total,
        # LOTで時間を割り振る: どのロットを、どこから(v4.43.0)。直の始めから割り振るときは None
        "lot": lot_info,
        "count": len(rows), "pages": sorted({r["page"] for r in rows}), "step": plan.step,
        "overwrite": overwrite,
        "first": rows[0]["start"], "last": rows[-1]["end"],
        "rows": [{k: r[k] for k in ("page", "row", "start", "end")} for r in rows],
        # 足した最初の休憩(前の版と同じ形。昼稼働なら `{"skipped": ...}`)。足さなければ None
        "rest": rest_info,
        # 休憩の時刻ごと(足したか・もう入っていたか)と、確かめの窓に出す文(文言はここで決める)
        "breaks": breaks_info.get("breaks", []),
        "break_notes": breaks_info.get("notes", []),
        # 確かめの窓に出す、割り振り方の一言(梱包数に合わせたか・均等か)
        "by_packs": by_packs, "weight_note": time_split.WEIGHT_NOTES[by_packs],
        # EX・段取り・VC交換で長めにした所(v4.42.0)。無ければ空
        "adjust_notes": adjust_notes,
    }
    if payload.get("dry_run"):
        return jsonify(summary)

    for r in rows:
        kz, kh, sz, sh = r["values"]
        target = pages[r["page"]]
        target.set(r["row"], "KZ", kz)
        target.set(r["row"], "KH", kh)
        target.set(r["row"], "SZ", sz)
        target.set(r["row"], "SH", sh)
    # 足す休憩の時刻をまたいだ行に休憩(停止の記号「0」)を入れる(`_add_breaks` が決めた欄の
    # 書き換え。休憩の時刻も一緒に)。打ってある休憩の行は触らない
    if breaks_info.get("writes"):
        from nippou.logic import break_time

        for w in breaks_info["writes"]:
            target = pages[w["page"]]
            for family, value in w["set"]:
                target.set(w["row"], family, value)
            target.set(w["row"], break_time.ROW_FAMILY, w["range"])
    problem, save = None, []
    for n in sorted(pages):
        found = _recalculate(pages[n], ctx, calc, shift=shift)
        if n == page:
            problem = found
        elif any(r["page"] == n for r in rows):
            save.append((n, pages[n]))
    if lot_info:
        message = (f"ロット {lot_info['lot']} の {len(rows)}行に {span_texts[0]}〜{span_texts[1]}"
                   f"({span_total}分)を割り振りました")
    else:
        message = (f"{shift} {start_text}〜{end_text}({total}分)を "
                   f"{len(summary['pages'])}ページ {len(rows)}行に割り振りました")
    # 休憩の時刻ごとに、足したか・もう入っていたので足さなかったか(「12:00 の休憩はもう入っているので
    # 足しませんでした」)。昼稼働(有)の直は何も添えない
    if breaks_info.get("toast"):
        message += "(" + "・".join(breaks_info["toast"]) + ")"
    return _Spread(state, (report_date, line, shift), screen_key, problem, save, summary, message,
                   f"{report_date}/{shift} {len(rows)}行 {span_texts[0]}〜{span_texts[1]}")


def _last_lot_before(report_date: str, line: str, shift: str) -> Optional[tuple[str, str]]:
    """前の直の最後のロット№と VC(手元に保存があれば)。無ければ None(v4.42.0)。

    割り振りで、直の最初の行がロットの変わり目かを決めるのに使う。読めなくても割り振りは止めない。
    """
    from nippou.logic.prev_shift import previous_of

    try:
        today = parse_business_date(report_date)
        found = previous_of(shift, today) if today else None
        if found is None:
            return None
        repo = get_repo()
        stamp = format_business_date(found[1])
        lot = vc = ""
        for number in sorted(repo.saved_pages(stamp, line, found[0])):
            loaded = repo.load(stamp, line, found[0], number)
            for d in sorted(loaded[1] if loaded else [], key=lambda d: d.row_no):
                if (d.lot or "").strip():
                    lot, vc = d.lot.strip(), (d.vc or "").strip()
                elif (d.vc or "").strip() and lot:
                    vc = d.vc.strip()
        return (lot, vc) if lot else None
    except Exception:                               # noqa: BLE001 - 分からないとして割り振る
        log.exception("前の直の最後のロットを読めませんでした")
        return None


def _add_breaks(bplan, plan, targets, all_targets, pages, span_start) -> dict:
    """休憩の時刻ごとに、足す・足さないを決めて、足す時刻をまたぐ行へ休憩「0」を入れる。

        休憩がすでに入っている場合は、12:00, 18:00, 02:00 に時間がまたいでいるところに休憩は
        足さないようにしてください。無い場合だけ自動で休憩を追加にしてください

    決めるのは `time_split.plan_breaks`(どの休憩がどの時刻のものか ── `time_split.match_rests`)。ここは
    書き換える欄と、確かめの窓・知らせに出す文:

    - もう入っている時刻 → 何も書かない。「12:00 の休憩はもう入っているので足しません(3行目の休憩「0」60分)」
    - 足す時刻 → またぐ行の空いた停止の欄に「0」と休憩の長さ(60分)、休憩の時刻の欄に「12:00〜13:00」
      (その行に別の休憩の時刻があれば「9:00〜9:10、12:00〜13:00」と並べる)。その行に打ちかけの短い
      「0」(時刻なし。どの時刻にも当てなかったもの)があれば、それを足す休憩の長さにする(同じ行の中だけ。
      ほかの行の休憩は動かさない)。入れる欄が無ければ割り振らずに断る(`refuse`。前は入れずに割り振り、
      その行の作業時間が60分のびていた ── v4.38.2)
    - 時刻を書いた休憩の行を、その時刻をまたぐように合わせたとき・合わせられなかったとき(割り振った
      あとの行の外になる)も一言

    `rest` は足した最初の休憩を前の版と同じ形で(画面・試験が読む)。足さなければ None。
    `toast` は割り振ったあとの知らせに添える一言。
    """
    from nippou.logic import break_time, time_split

    many = len(pages) > 1

    def where(p_no, r_no) -> str:
        return f"{p_no}ページ {r_no}行目" if many else f"{r_no}行目"

    def told(rest) -> str:
        at = all_targets[rest.index]
        text = f"{where(*at)}の休憩「0」{time_split_minutes(rest.minutes)}分"
        return text + (f" {rest.clock.text()}" if rest.clock else "")

    out: dict = {"breaks": [], "notes": [], "toast": [], "writes": [], "rest": None}
    work: dict = {}
    crossing_iter = iter(plan.break_indexes)
    absorbed: set = set()
    for slot in bplan.slots:
        if slot.present:
            out["notes"].append(f"{slot.begin} の休憩はもう入っているので足しません"
                                f"({'・'.join(told(r) for r in slot.present)})")
            out["toast"].append(f"{slot.begin} の休憩はもう入っているので足しませんでした")
            out["breaks"].append({"time": slot.begin, "start": slot.begin, "end": slot.end,
                                  "minutes": slot.length, "added": False})
            continue
        index = next(crossing_iter, None)
        if index is None:
            continue
        page, row = targets[index]
        values = work.setdefault((page, row), dict(pages[page].rows[row]))
        mine = [r for r in bplan.rests if all_targets[r.index] == (page, row)]
        window = break_time.normalize(slot.text())
        resized = ""
        short = [r for r in mine if r.clock is None and not r.slot and r.index not in absorbed]
        if short:
            # 打ちかけの短い「0」(時刻なし)は、足す休憩にまとめる(同じ行の中だけ)
            rests = [(c, m) for c, m in time_split.STOP_SLOTS if time_split.is_rest(values, c)]
            sets = [[f, ""] for c, m in rests for f in (c, m)]
            sets += [[rests[0][0], time_split.REST_CODE], [rests[0][1], str(slot.length)]]
            rng = window
            absorbed.add(short[0].index)
            if short[0].minutes != slot.length:
                resized = (f"その行の休憩「0」({time_split_minutes(short[0].minutes)}分)は"
                           f" {slot.length}分にします")
        else:
            free = time_split.free_slot(values)
            if free is None:
                return {"refuse": f"{where(page, row)}が休憩 {slot.begin}〜{slot.end} をまたぎますが、その行の"
                                  f"停止①〜⑤が埋まっていて休憩「0」{slot.length}分を入れられません。停止をまとめて"
                                  "欄を1つ空けてから押してください"}
            sets = [[free[0], time_split.REST_CODE], [free[1], str(slot.length)]]
            own = break_time.normalize(str(values.get(break_time.ROW_FAMILY, "") or ""))
            if any(r.clock is None for r in mine):
                rng = own           # 時刻を書いていない休憩が同じ行にある(時刻は窓で入れてもらう)
            else:
                rng = f"{own}{break_time.JOINER}{window}" if own else window
        for family, value in sets:
            values[family] = value
        values[break_time.ROW_FAMILY] = rng
        out["writes"].append({"page": page, "row": row, "set": sets, "range": rng})
        line = (f"休憩 {slot.begin}〜{slot.end}({slot.length}分)は飛ばします。{page}ページ {row}行目が"
                f"休憩をまたぎます。その行に休憩(停止の記号「0」{slot.length}分)を入れます。")
        out["notes"].append(line + (f"{resized}。" if resized else ""))
        out["toast"].append(f"{slot.begin} の休憩を足しました({where(page, row)})")
        info = {"start": slot.begin, "end": slot.end, "minutes": slot.length, "page": page, "row": row,
                "slot": [sets[-2][0], sets[-1][0]]}
        out["breaks"].append({**info, "time": slot.begin, "added": True})
        if out["rest"] is None:
            out["rest"] = {**info, "note": resized, "clear": []}

    # 時刻を書いた休憩の行(割り振る行)。その時刻をまたぐように合わせたか・合わせられなかったか
    said: set = set()
    for i, w0, w1, rest in bplan.pins:
        a, b = plan.slots[i]
        page, row = targets[i]
        if a <= w0 and w1 <= b:
            if i in plan.pinned and i not in said:
                said.add(i)
                out["notes"].append(f"{where(page, row)}は、打ってある休憩 {rest.clock.text()} を"
                                    "またぐように割り振ります")
            continue
        a_h, a_m = time_split.clock(span_start, a)
        b_h, b_m = time_split.clock(span_start, b)
        out["notes"].append(f"{where(page, row)}の休憩 {rest.clock.text()} は、割り振ったあとのその行の時間"
                            f"({a_h}:{a_m}〜{b_h}:{b_m})の外になります。割り振ったあとで休憩の時刻を直してください")
    # 休憩の時刻に当てなかった短い休憩(10分休憩・打ちかけの 1分 など)は、そのまま残すと言う
    if bplan.slots:
        in_span = set(targets)
        for rest in bplan.rests:
            if rest.slot or rest.index in absorbed or all_targets[rest.index] not in in_span:
                continue
            out["notes"].append(f"{told(rest)}は短いので、休憩の時刻の休憩には数えません(そのまま残します)")
    return out


def time_split_minutes(value) -> str:
    """分を画面の字に(1 / 2.5)。"""
    from nippou.logic.work_time import minutes_text

    return minutes_text(value)


def _apply_shortcuts(state, payload: dict) -> tuple[dict | None, list[dict]]:
    """「上の行と同じ」と「包数が空なら 1」(`logic/input_shortcuts`)。

    返すのは(写した結果, 自動で入れた欄)。どちらも**押した・離れた**とき
    だけで、黙って先回りはしません。
    """
    from nippou.logic import input_shortcuts

    copied = None
    filled: list[dict] = []
    ask = payload.get("copy_above")
    if isinstance(ask, dict):
        try:
            row = int(ask.get("row"))
        except (TypeError, ValueError):
            row = 0
        result = input_shortcuts.copy_above(state.rows, row)
        if result.ok:
            for family, value in result.values.items():
                state.set(row, family, value)
        copied = result.as_dict()

    row = payload.get("row")
    changed = str(payload.get("changed", ""))
    if isinstance(row, int) and 1 <= row <= constants.ROW_COUNT:
        packs = input_shortcuts.default_packs(state.rows.get(row, {}), changed)
        if packs is not None:
            state.set(row, "TUT", packs)
            filled.append({"row": row, "family": "TUT", "value": packs})
    return copied, filled


def _clock_now() -> datetime:
    """いまの時刻(試験が差し替える口)。"""
    return datetime.now()


#: 「直の終わり」を押したときの `stamp.which`
SHIFT_END_STAMP = "shift_end"


def _stamp_shift_end(state, ctx, calc, row: int) -> dict:
    """「直の終わり」── **開いている直の**終わりの時刻を、終了の時と分へ。

    いまの時刻ではないので、過去の直を開いていても入れます(その直の
    終わりの時刻は、その直のもの)。直の終わりの時刻を打ったのと同じ
    なので、次の行の開始へは写りません(`navigation.same_text`)。
    """
    from nippou.logic import input_shortcuts, work_time

    _, _, shift, _ = _target(ctx, calc)
    found = input_shortcuts.shift_end(shift, _shift_end_times(calc))
    if found is None:
        return {"ok": False, "row": row, "which": SHIFT_END_STAMP,
                "message": f"{shift}の終わりの時刻が分かりません。"
                           f"{row}行目の終了は打ってください。"}
    hour_family, minute_family = work_time.STAMP_FIELDS["end"]
    state.set(row, hour_family, found[0])
    state.set(row, minute_family, found[1])
    return {"ok": True, "row": row, "which": SHIFT_END_STAMP,
            "text": f"{found[0]}:{found[1]}", "message": ""}


def _shift_end_text(calc, shift: str) -> str:
    """その直の終わりの時刻(`15:00` の形)。分からなければ空。"""
    from nippou.logic import input_shortcuts

    found = input_shortcuts.shift_end(shift, _shift_end_times(calc))
    return f"{found[0]}:{found[1]}" if found else ""


def _apply_stamp(state, ctx, stamp, *, calc=None) -> dict | None:
    """開始・終了の時/分をダブルクリックされた。**いまの時刻を2欄へ。**

        開始終了の時間テキストボックスをダブルクリックするとそのタイミングの
        時間を入力するようにしてください 時間 分 両方入れてください

    分の1の位は 0 か 5 に寄せます(1〜4切り捨て・5そのまま・6〜9切り上げ。
    `logic/work_time.stamp`)。**時計はサーバのもの**(画面と同じPC)。

    **前のページや過去の直を開いているあいだは入れません** ── いまの時刻は、そのページの
    時刻ではないので(後から作った前日の1直に、今日の時刻が入ります)。
    そのときは何も変えずに理由を返します。
    """
    from nippou.logic import work_time

    if not isinstance(stamp, dict):
        return None
    which = str(stamp.get("which", ""))
    try:
        row = int(stamp.get("row"))
    except (TypeError, ValueError):
        return None
    if which == SHIFT_END_STAMP and 1 <= row <= constants.ROW_COUNT and calc is not None:
        return _stamp_shift_end(state, ctx, calc, row)
    if which not in work_time.STAMP_FIELDS or not 1 <= row <= constants.ROW_COUNT:
        return None
    label = "開始" if which == "start" else "終了"
    if ctx.recall.active:
        return {"ok": False, "row": row, "which": which,
                "message": (f"前のページや過去の直を開いているあいだは、ダブルクリックでいまの"
                            f"時刻は入れません。{row}行目の{label}は打ってください。")}
    hour, minute = work_time.stamp(_clock_now())
    hour_family, minute_family = work_time.STAMP_FIELDS[which]
    state.set(row, hour_family, hour)
    state.set(row, minute_family, minute)
    return {"ok": True, "row": row, "which": which, "text": f"{hour}:{minute}",
            "message": ""}


def _weight_question(state, payload: dict):
    """「重量を変更しますか？」と聞くべきか。聞くなら中身を返す。

    直した欄(`changed`)が個装単位 枚数か梱包単位 包数で、その行の重量に
    すでに値があり、計算し直すと違う値になるとき**だけ**聞きます
    (`calculations.weight_needs_asking` に、それぞれの理由があります)。
    """
    from nippou.logic import calculations

    row = payload.get("row")
    changed = str(payload.get("changed", ""))
    if not isinstance(row, int) or not (1 <= row <= constants.ROW_COUNT):
        return None
    fresh = calculations.weight_needs_asking(state.rows, row, changed)
    if not fresh:
        return None
    return {
        "row": row,
        "now": (state.rows.get(row, {}).get("WEI") or "").strip(),
        "next": fresh,
        "message": (f"{row}行目の重量を {fresh} に変更しますか？\n"
                    f"(いまは "
                    f"{(state.rows.get(row, {}).get('WEI') or '').strip()})"),
    }


@bp.post("/api/entry/check")
def toggle_check():
    """チェックボックスの排他制御(`HdCh_排他制御` / `CheckBox_排他制御`)。"""
    payload = request.get_json(silent=True) or {}
    told = entry_exe.reply("check", payload)
    if told is not None:
        return told
    name = str(payload.get("name", ""))
    known = set(constants.HDCH_NAMES) | set(constants.DETAIL_CHECKBOX_NAMES)
    if name not in known:
        return jsonify(error_body("bad_check", "そのチェックはありません")), 400

    ctx = work_context.get_context()
    calc = current_calculator()
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        return page_moved_refusal(moved)
    state = presenter.parse_state(payload)
    state = presenter.apply_exclusion(state, name)
    log_button_click(f"exclusion:{name}", line=ctx.line)
    return jsonify(_view(state, ctx, calc, key=_screen_key(ctx, calc, payload)))


class _Passed(NamedTuple):
    """断る理由が無い。このあと保存する中身。"""

    state: presenter.GridState
    key: tuple[str, str, str, int]
    problem: Any
    now: datetime
    current: tuple[str, str]


def _save_gate(payload: dict, *, draft: bool, silent: bool):
    """保存してよいか。だめなら応答、よければ `_Passed`。"""
    told = entry_exe.ask("save", payload)
    if told is not None and "go" not in told:
        return jsonify(told["body"]), told["status"]
    if told is not None:
        go = told["go"]
        return _Passed(entry_exe.state_from(go["state"]), tuple(go["key"]), go["problem"], datetime.now(), tuple(go["current"]))

    ctx = work_context.get_context()
    calc = current_calculator()
    service = build_service(ctx, calc)

    from nippou.logic import shift_boundary

    state = presenter.parse_state(payload)
    _keep_auto_times(state, ctx, calc, payload)
    # **この端末のラインが決まるまで書かない**(v4.3.0)。画面は伏せて
    # ありますが(`needs_line`)、断るのはここです ── 古い画面や別の
    # タブから来たぶんまで止めないと、別のラインの日報が L1 に混ざります。
    # 自動保存・打ちかけは黙って見送ります(誰も押していないので)
    if not work_context.line_known(ctx):
        body = _view(state, ctx, calc)
        body["saved"] = False
        if silent:
            body["skipped"] = "この端末のラインが決まっていないため保存しません"
            return jsonify(body)
        body["message"] = work_context.LINE_GATE_MESSAGE
        return jsonify(body), 409
    # **直がまだ決まっていなければ書かない**(4直・5直と重なる時間。v4.49.0)。
    # 時計の直(1直)へ書いてから「4直でした」では、別の直の紙に残ります
    if shift_pick(ctx, calc):
        body = _view(state, ctx, calc)
        body["saved"] = False
        if silent:
            body["skipped"] = "直がまだ決まっていないため保存しません"
            return jsonify(body)
        body["message"] = body["shift_pick"].get("message", "先に直を選んでください")
        return jsonify(body), 409
    # **画面に出ていないページへは書かない**(v4.24.0 `screen_mismatch`)。
    # 何かを決める前・固定を動かす前に見ます ── 古い画面の送信で、書き先の
    # 直まで動かさないために
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        log.warning("画面のページと書き先が違うので保存しませんでした %s → %s (%s)",
                    moved["opened"], moved["target"],
                    "打ちかけ" if silent else "押した保存")
        return page_moved_refusal(moved, silent=silent)
    # **保存が最初の1手のこともある。** 作業者を打ってそのまま
    # 「保存(確定)」を押されると `settle` を通らないので、ここでも見ます
    # ── 固定は「作業者が決まった最初の1回」だけ働きます
    anchor_on_worker(ctx, calc, state)
    report_date, line, shift, page = _target(ctx, calc)
    now = datetime.now()
    current_shift, current_date = service.current_shift_info(
        now, ctx.force_day_shift())

    # **直を固定してあるなら、またぎの聞き返しは起きません。**
    #
    # 「どちらの直へ入れますか」は、書き先が時計まかせだったから必要
    # でした ── 15:00 をまたいだ瞬間に書き先が動くので、打っている人に
    # 訊くしかなかった。固定してあるなら書き先は動かないので、訊くことが
    # ありません(`logic/shift_anchor.py`)。
    #
    # 比べる相手を「時計の直」から「書き先の直」に替えます。
    if ctx.anchor.filled and ctx.anchor.line == line and not ctx.recall.active:
        current_date, current_shift = report_date, shift

    # --- 開いたままで直の変わり目をまたいでいないか ---
    #
    # **どこへ書くかが決まる前に、ほかの関門を通さない。** LOT重複も
    # 時間の断りも「その直として見て」判定するので、直が決まっていない
    # うちに走らせると、書く先とは違う直の規定時間で行を赤くします。
    #
    # VBA は保存処理の最後で `Unload UFdaily` していたので、フォームが
    # 17:00 をまたぐことがまずありませんでした。開きっぱなしにできる
    # こちらは、ここで確かめるしかありません
    # (`logic/shift_boundary.py` に理由を書いてあります)。
    crossing = _crossing(ctx, payload, report_date, shift, page,
                         current_date, current_shift)
    choice = str(payload.get("shift_choice", ""))
    if crossing.crossed:
        # **打ちかけでも、人が選んだのなら選んだ直へ置く**(v4.24.0)。移る前・
        # 読み直す前の保存は「どちらへ入れるか」を訊いてから、選ばれた答えを
        # 添えて打ちかけのまま置きます ── 確定(7項目の関門)に通すと、直して
        # いない行が1つあるだけで置けず、読み直しで打ちかけが消えていました
        if silent and not (draft and choice in shift_boundary.CHOICES):
            # **自動保存は黙って見送る。** 誰も押していないところに
            # 聞き返しを出しても選べませんし、どちらかへ勝手に書けば
            # それこそ黙って間違った直に入ります。気づかせる役は
            # 1分ごとの見張り(`/api/shift/key`)が持ちます
            key = (crossing.opened.report_date, line,
                   crossing.opened.shift, crossing.opened.page)
            body = _view(state, ctx, calc, key=key,
                         problem=_recalculate(state, ctx, calc,
                                              shift=crossing.opened.shift))
            body["saved"] = False
            body["skipped"] = "直が変わったため自動保存を止めています"
            body["shift_changed"] = crossing.as_dict()
            return jsonify(body)
        chosen = shift_boundary.resolve(crossing, choice)
        if chosen is None:
            # **409。** 形は正しく、業務としても通せるが、どちらへ通すかが
            # まだ決まっていない ── 押した人に選んでもらう。
            # 画面は**開いていた直のまま**返す(勝手に飛ばさない)
            key = (crossing.opened.report_date, line,
                   crossing.opened.shift, crossing.opened.page)
            body = _view(state, ctx, calc, key=key,
                         problem=_recalculate(state, ctx, calc,
                                              shift=crossing.opened.shift))
            body["message"] = crossing.message
            body["shift_changed"] = crossing.as_dict()
            body["saved"] = False
            return jsonify(body), 409
        report_date, shift, page = chosen.report_date, chosen.shift, chosen.page
        if choice == shift_boundary.CHOICE_CURRENT and ctx.recall.active:
            # 今の直を選んだのなら、開いていたページからは離れる。**離さないと
            # 次の保存でまた同じことを訊かれます**
            service.clear_recall_mode()
        # **選ばれた直を、そのまま固定にする。**
        #
        # 選ぶという操作は「ここへ書きます」と言うことです。固定を
        # 置きっぱなしにすると、次の保存で**選んだ先と固定が食い違い、
        # また同じことを訊かれます** ── 選んだ意味がありません。
        from nippou.logic import shift_anchor

        ctx.anchor = shift_anchor.start_key((report_date, line, shift), now)
        log_button_click("shift_changed", line=line,
                         extra=f"{crossing.opened.label()}→{report_date} {shift}"
                               f" / 選んだのは {choice}")

    key = (report_date, line, shift, page)
    problem = _recalculate(state, ctx, calc, shift=shift)

    # 画面の行の印(`_view` の `lot_duplicates`)と**同じ1か所**で数える
    duplicates = [item["lot"] for item in _duplicate_lots(state)["items"]]
    if duplicates:
        # **422 で断る**(形は正しいが業務として通せない)。画面ぜんぶも
        # 一緒に返すので、断られた画面が古いままにならない
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["message"] = "LOTが重複しています: " + ", ".join(sorted(duplicates))
        body["duplicates"] = sorted(duplicates)
        return jsonify(body), 422

    # --- 時間の断りが残っている行があれば、保存させない ---
    #
    # **ここまでは警告を出すだけでした。** 出しても入力は進められるので、
    # 間違ったまま保存され、気づくのは翌日の集計です。打つのは自由な
    # ままにして、**関門は保存(確定)に置きます** ── 直すべき行が
    # そのまま残ることが無くなります。
    #
    # 自動保存(`silent`)は止めません。打ちかけを手元に残すためのもので、
    # ここで止めると**打っている最中に何も残らない**ことになります
    # (共有へ出るのは「共有へ保存」で、そちらは別の関門を通ります)。
    bad = _bad_rows(state, ctx, calc, shift=shift)
    if bad and not silent:
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["message"] = ("直すところがあるので保存できません。\n"
                           + "\n".join(b["message"] for b in bad))
        body["bad_rows"] = bad
        return jsonify(body), 422

    # 他直のデータを上書きしようとしていないか(`CheckShiftGuard` 相当)
    #
    # **またいだぶんは上で片付いています。** ここに残るのは、わざわざ
    # 過去を開いている場合だけ ── そちらは断るのが正しい
    if ctx.recall.active and not ctx.editor and not crossing.crossed \
            and (report_date, shift) != (current_date, current_shift):
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["message"] = "他の直のデータです。管理者モードで開いてください。"
        return jsonify(body), 403

    # **固定した直の時間が過ぎている。**
    #
    # 画面は伏せてありますが(`_is_read_only`)、伏せるのは画面の親切で、
    # 断るのはここです ── 古い画面や別のタブから来たぶんまで止めないと、
    # 「打てるのに保存だけ通る」が残ります。
    #
    # 止めるのは `draft`(見るために置くだけ)以外。自動保存も止めます
    # ── 終わった直へ勝手に書き足すのは、誰も頼んでいません。
    #
    # **例外は、いま人が選んだ1回だけ。** 直の変わり目で「打っていた直へ
    # 入れる」を押したのなら、打ってある12行はその直のものです。ここで
    # 断ると行き先が無くなります ── 終わった直を直す道は管理者モード
    # なので、打った本人には開けません。通すのは押したその1回で、固定は
    # 選ばれた直に替わっているので、**応答が返った時点で画面は閉じます。**
    chose_here = bool(crossing.crossed and choice)
    standing = anchor_standing(ctx, calc, now)
    # **過去を直しに来た人は通します。**(`_fixing_past`)
    # 画面を閉じる側(`_read_only_reason`)と同じ見方にします ── 片方だけ
    # 開けると「打てるのに保存だけ通らない」が残ります
    if standing.expired and not draft and not chose_here and not _fixing_past(ctx):
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["message"] = standing.message
        body["anchor_standing"] = standing.as_dict()
        log.info("終わった直への保存を断りました key=%s", (report_date, shift))
        return jsonify(body), 403

    # --- 自動保存は、書く前に「いま書いてよいか」を訊く ---
    #
    # **`draft` は訊きません。** 移る前に1度だけ呼ばれるもので、間引きに
    # 当たって見送られると、そのまま打ちかけが消えます
    if silent and not draft:
        reason = service.autosave_reason(
            now, SETTINGS.autosave_interval_sec, current_date, current_shift)
        if reason:
            body = _view(state, ctx, calc, key=key, problem=problem)
            body["saved"] = False
            body["skipped"] = reason
            # **200 で返す。** 断りではなく「まだその時ではない」だけ
            return jsonify(body)

    header, details = presenter.to_records(state, report_date, line, shift, page)
    # --- 保存前チェック5項目 (VBA `ExecutePrintProcess`) ---
    #
    # **ここまで、この5つはどこからも呼ばれていませんでした。** 書いて
    # あって、テストも通っていて、「この直をチェック」では並ぶのに、
    # **保存を止めていたのは行ごとの時間の断りだけ**でした。つまり
    # 梱包数が検入枚数を超えていても、マスタに無い停止記号が入っていても、
    # 保存(確定)はそのまま通っていました ── 気づくのは共有へ保存する
    # ときで、直の終わりまで分かりません。
    #
    # **見るのは「保存したあとの直ぜんぶ」**です(`run_for_save`)。梱包数も
    # 作業時間の合計もページをまたいで足すので、いま押したページだけでは
    # 答えが出ません。入れてから確かめるのでは遅いので、DB の他ページへ
    # **このページを差し込んでから**走らせます。
    #
    # 最終時間と休憩の2つはここでは見ません。直が終わっていなければ必ず
    # 足りないので、見たら1行目から保存できなくなります
    # (`logic/save_checks.AT_SHIFT_END`)── そちらは「共有へ保存」が見ます。
    #
    # 自動保存(`silent`)は上の断りと同じく止めません。打ちかけを手元に
    # 残すためのもので、ここで止めると打っている最中に何も残りません。
    if not silent:
        # **前の直の始末が先。** 押し忘れ・打ち間違いのまま次の直が
        # 入力を進めてしまう流れを、ここで1度だけ止めます。通すのは
        # 「共有へ保存」か「直せないまま引き継ぐ」のどちらか1押しで、
        # その直に1ページでも保存があれば二度と止めません
        handed = _handover(ctx, key=(report_date, line, shift))
        if handed.blocked:
            body = _view(state, ctx, calc, key=key, problem=problem)
            body["message"] = handed.message
            body["handover"] = handed.as_dict()
            body.update(error_body("handover_required", handed.message))
            log.info("前の直が片付いていないので保存を止めました key=%s 残=%d",
                     header.key(), len(handed.left))
            return jsonify(body), 422

        from nippou.services import shift_check

        gate = shift_check.run_for_save(
            get_repo(), report_date, line, shift, page, details,
            day_work=header.day_shift == "有", admin=ctx.editor)
        if gate.findings:
            body = _view(state, ctx, calc, key=key, problem=problem)
            body["message"] = ("保存できません。\n" + "\n".join(
                f"{f.where} {f.message}".strip() for f in gate.findings))
            body["check_findings"] = [f.as_dict() for f in gate.findings]
            body["sound"] = gate.sound
            log.info("保存前チェックで止めました key=%s 件数=%d",
                     header.key(), len(gate.findings))
            return jsonify(body), 422

    # **1行も打っていない紙は、作らない。**
    #
    # 作業者を選んだだけで自動保存が走り、**中身の無いページが1枚
    # 書かれていました**。害が無いように見えて、そうではありません:
    #
    #     共有へ未送信 1直ぶん に数えられる
    #     紙の束に空の紙が並ぶ
    #     直が終わると「まだ共有へ渡していません」と全画面が出る
    #     ところが休憩60分が無いので**共有へは出せない** ── 片付かない
    #
    # 誰も何もしていない直が、片付けようのない宿題として残ります。
    #
    # **すでに保存してあるページは、空でも書きます。** 12行を消して
    # 保存し直す(打ち間違いを丸ごと消す)のは正しい操作で、ここで
    # 止めると消せなくなります。
    #
    # 「空」の物差しは片付けと同じ1か所(`logic/empty_pages`)── 1行目の
    # 開始だけ(前のページから写ったもの)の紙も空です(v4.35.2)
    if (not presenter.sheet_has_anything(state)
            and page not in get_repo().saved_pages(report_date, line, shift)):
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["saved"] = False
        if silent:
            # 自動保存。**騒がない** ── 打ち始めれば自然に保存されます
            body["skipped"] = "まだ1行も打っていないので保存していません"
            return jsonify(body)
        body["message"] = ("まだ1行も打っていません。"
                           "1行でも打ってから保存してください")
        body.update(error_body("empty_sheet", body["message"]))
        log.info("空の紙は作りません key=%s", header.key())
        return jsonify(body), 422

    return _Passed(state, key, problem, now, (current_date, current_shift))


@bp.post("/api/entry/save")
def save():
    """保存する(`NippouDB_Save` / `NippouDB_AutoSave` 相当)。

    LOT重複は**保存する前に**断る。重複したまま保存すると後段の集計が
    壊れる。

    `silent=true` は自動保存 ── **保存してよいかはサーバが決める**
    (`NippouService.autosave_reason`)。間引きの間隔も、呼出モード中に
    他の直へ書かないことも、画面には判断できない。応答の `saved` で
    「実際に保存したか」を返す。

    【3つめ: `draft=true` ── 打ちかけを置いて、どこかへ移る】
    ページを切り替える前に呼ばれます。**確定ではありません。**

    保存前チェック(7項目)も、行ごとの時間の断りも通しません ── 通すと
    **1ページ目に間違いがあるだけで1ページ目を見に行けなくなります。**
    直すために開きたいのに、直っていないから開けない。

    間引き(`autosave_reason`)も外します。自動保存と違って、これは
    「移る前に1度だけ」なので、待たされると打ちかけが消えます。

    止めるのは確定のほう ── 「保存(確定)」と「共有へ保存」です。
    """
    payload = request.get_json(silent=True) or {}
    # 打ちかけとして置くだけ。**確定ではないので関門を通さない**
    draft = bool(payload.get("draft"))
    silent = bool(payload.get("silent")) or draft
    ctx = work_context.get_context()
    passed = _save_gate(payload, draft=draft, silent=silent)
    if not isinstance(passed, _Passed):
        return passed
    state, key, problem, now, (current_date, current_shift) = passed
    report_date, line, shift, page = key
    calc = current_calculator()
    service = build_service(ctx, calc)
    header, details = presenter.to_records(state, report_date, line, shift, page)

    # **書く前に**、ほかの端末がこの直を保存していないか見る(自動保存も)。この端末の
    # 知らない行があれば、この応答の帯で「保存すると置き換えます」と言います。止めはしません
    # ── 実際に置き換えるのは控えへ写すとき(`local_backup.flush` が覚える)
    _scan_other_terminal(report_date, line, shift)
    try:
        page_writer.save_page(get_repo(), header, details, by_screen=True)
    except Exception as exc:                      # noqa: BLE001 - 画面に出して継続
        log.exception("保存に失敗しました key=%s", header.key())
        body = _view(state, ctx, calc, key=key, problem=problem)
        body["message"] = f"保存に失敗しました: {exc}"
        body["saved"] = False
        return jsonify(body), 500

    if silent and not draft:
        service.mark_autosaved(now)
    # **画面で打っているページ**。控えから「新しいほう」を戻すときに、打って
    # いる最中のこのページは戻さない(`local_backup.note_editing`)
    from nippou.services import local_backup
    local_backup.note_editing(key)
    factor = _recalculate_factors(state, report_date, line, shift)
    _refresh_summary(report_date, line, shift)
    # テストの直の保存では出さない(本番の CSV は変わらない。テストだけの日に空の CSV を
    # 出力先へ置かない ── `nippou/test_mode`)
    #
    # **呼び出して直している過去の直は、自動保存でも書き直す**(v4.46.3)。過去の直の直しは
    # 「保存(確定)」を押さずに「最新のページに戻る」「呼び出しをやめる」・終了で抜けられる。
    # 押したときだけ書くと、直した中身が集計CSVに出ないまま残ります(「前日分を修正した。印刷は
    # 更新していたが、集計ファイルは更新していない」)。保存のたびに書けば、どう抜けても
    # CSVは最後に保存した中身と同じです。いまの直は今までどおり押したときだけ
    recalled_past = (ctx.recall.active
                     and (ctx.recall.report_date, ctx.recall.line, ctx.recall.shift)
                     == (report_date, line, shift)
                     and not service.is_current_key(report_date, line, shift, ctx.terminal_line,
                                                    current_date, current_shift))
    exported = (_export_daily_csv(report_date, line)
                if (not silent or recalled_past) and not header.test else None)
    # **あとの直の係数も数え直す**(v4.46.8。2直を直すと3直の「前の直から続くロット」が変わる)。
    # この端末のラインだけ ── ほかのラインはそのラインのPCが直しを受け取ったときに数え直す。
    # 書き換わったあとの直は、集計と集計CSVも作り直す
    from nippou.services import day_csv
    if not day_csv.refusal(line) and not header.test:
        try:
            from nippou.services import load_factor as factor_service
            following = factor_service.recalculate_following(get_repo(), report_date, line, shift)
            if following:
                for note in day_csv.settle(get_repo(), set(following), factors=False):
                    log.info("あとの直: %s", note)
        except Exception:                         # noqa: BLE001 - 保存は済んでいる
            log.exception("あとの直の係数を数え直せませんでした key=%s/%s/%s", report_date, line, shift)
    log.info("save ok silent=%s key=%s", silent, header.key())
    # **書いた先をそのまま返す。** `_target` を引き直すと、またいだ直後に
    # 「1直へ書いたのに画面は2直」になります
    body = _view(state, ctx, calc, key=key,
                 message="" if silent else "保存しました", problem=problem)
    body["saved"] = True
    body["saved_at"] = now.strftime("%H:%M:%S")
    body["load_factor"] = factor
    body["export"] = exported
    if not silent:
        # **音の出来事「保存した」**(v4.4.0)。鳴らすかどうかは設定で決まり、
        # 画面は鳴らせる出来事のときだけ鳴らす(`static/js/api.js` → `sound.js`)。
        # 自動保存・打ちかけでは鳴らしません(打っている最中ずっと鳴る)
        from nippou.logic import sound

        body["sound_cue"] = sound.KEY_SAVED
    return jsonify(body)


def _export_daily_csv(report_date: str, line: str) -> Optional[dict]:
    """その日の集計CSVを**確定保存のたびに書き直す**(3本。`csv_export.write_daily_set`)。

    【なぜ保存のたびなのか】
    押して出すボタンは残してありますが、押し忘れると共有のフォルダは
    前の直のままです。**古いCSVは、無いCSVより危ない** ── 開いた人は
    それが最新だと思って読みます。集計を保存のたびに作り直しているのと
    同じ理由で、書き出しも同じ場所に置きます。

    【自動保存では出しません】
    自動保存は欄から焦点が外れるたびに走ります。そのたびに共有の
    フォルダへ4本書くと、**打っている最中ずっと書き続ける**ことに
    なります。人が「保存」を押したときだけです。

    【落ちても保存は成功のまま】
    書き出し先が共有で、そこへ届かないことは普通にあります。CSVが
    出ないことより、打った12行が消えるほうが困ります ── ここで
    握りつぶして、結果だけ画面へ返します。
    """
    from nippou.services import day_csv

    # **ほかのラインの日は書かない**(この端末にはその日の直が全部はない。一部の中身で
    # 出力先の3本を上書きすると、そのラインの端末が書いた直が消える ── `services/day_csv`)
    refused = day_csv.refusal(line)
    if refused:
        log.info("集計CSVを書きませんでした(ほかのライン) key=%s/%s", report_date, line)
        ctx = work_context.get_context()
        if ctx.recall.active:
            # **次にすることも言う**(「共有保存ができませんけどいいんですか？」)
            refused += "。共有へは「直した直を共有へ送る」で送ってください"
        return {"ok": False, "skipped": True, "dir": "", "message": refused}

    # **1つ目だけ。** 2つ目の出力先へは「共有へ保存」で送れたときに出します
    # (`services/second_output` ── 共有にまだ無い中身を先に届けない)
    base = SETTINGS.report_output_dir
    try:
        # 書けなければ覚えて1分ごとに書き直す・書いた先を控えに残す(`day_csv.write_day`。v4.46.11)
        written = day_csv.write_day(get_repo(), report_date, line)
    except Exception as exc:                      # noqa: BLE001 - 保存は済んでいる
        log.exception("集計CSVの自動書き出しに失敗しました key=%s/%s",
                      report_date, line)
        # **黙って諦めません。** 出ていないことは画面に出す
        return {"ok": False, "dir": str(base),
                "message": f"集計CSVは出せませんでした(1分ごとに書き直します): {exc}"}
    message = f"集計CSVを {written.folder} に出しました"
    if written.placed:
        # **黙って置きません。** 年月のフォルダに説明が無かった(初めての月か、
        # 消された)ことに気づく機会は、ここだけです
        names = "・".join(p.name for p in written.placed)
        log.info("年月のフォルダに置きました: %s", ", ".join(map(str, written.placed)))
        message += f"(年月のフォルダに {names} を置きました)"
    return {
        "ok": True,
        "dir": str(written.folder),
        "counts": written.counts(),
        "legend_reissued": written.legend_reissued,
        "message": message,
    }


def _refresh_summary(report_date: str, line: str, shift: str) -> None:
    """その直の集計を**値で残す**(VBA の集計シートに当たるもの)。

    保存のたびに作り直します ── 集計を「直の終わりに1回」にすると、
    途中で見たグラフが最後まで古いままになります。**明細が正**で、
    こちらはそこから何度でも作れます(`services/summary.py`)。

    **ここで落ちても保存は成功している。** 集計が古いことより、打った
    12行が消えるほうが困ります。
    """
    from nippou.services import summary

    try:
        summary.refresh_shift(get_repo(), report_date, line, shift)
    except Exception:                             # noqa: BLE001 - 保存は済んでいる
        log.exception("集計の作り直しに失敗しました key=%s/%s/%s",
                      report_date, line, shift)


def _recalculate_factors(state, report_date: str, line: str, shift: str):
    """負荷係数を直ぶんで計算し直す(VBA `負荷係数反映`〜`Lot数計算`)。

    **機側・NS1・AIM だけ**です。係数(用途コードごとの重み)まで出すのは
    コイル形状の機側・NS1 で、AIM(板)は ﾛｯﾄ数だけ ── `logic/load_factor.py`。

    保存したページだけでなく**直ぜんぶ**を見ます。1つのロットがページをまたぐ
    ことも、前の直から続いていることもあり、そのままでは同じロットを
    2回数えます。

    **ここで落ちても保存は成功している。** 係数が出ないことより、
    打った12行が消えるほうが困ります。
    """
    from nippou.services import load_factor as service

    try:
        applied = service.recalculate(get_repo(), report_date, line, shift)
    except Exception:                             # noqa: BLE001 - 保存は済んでいる
        log.exception("負荷係数の計算に失敗しました key=%s/%s/%s",
                      report_date, line, shift)
        return None
    if not applied.applied:
        return None
    # 画面の合計欄も、計算し直した値に差し替える(係数Lot数は計算したラインだけ)
    state.header["lot_count"] = applied.result.totals.lot_count_text
    if applied.result.coefficient:
        state.header["coefficient_lot_count"] = applied.result.totals.coefficient_text
    return applied.as_dict()


@bp.post("/api/entry/pick-shift")
def pick_shift():
    """**どちらの直かを選ぶ**(4直・5直と重なる時間の直の始まり。v4.49.0)。

    選んだ直に固定します(`logic/shift_anchor`)。作業者はこのあと選びます ──
    選んだ直の紙に入れるため。選べるのは**いまなれる直**だけです(画面を開いた
    ままで時刻が進み、もうなれない直を送ってきたら断る)。
    """
    from nippou.logic import shift_anchor

    payload = request.get_json(silent=True) or {}
    told = entry_exe.reply("pick-shift", payload)
    if told is not None:
        return told
    ctx = work_context.get_context()
    calc = current_calculator()
    now = datetime.now()
    wanted = (str(payload.get("report_date", "")), str(payload.get("shift", "")))
    pick = shift_pick(ctx, calc, now)
    if not pick:
        return jsonify({"message": "直はもう決まっています。画面を読み直してください",
                        "next": "/"}), 409
    for c in pick:
        if (format_business_date(c.business_date), c.shift) == wanted:
            ctx.anchor = shift_anchor.start_key(
                (format_business_date(c.business_date), ctx.line, c.shift), now)
            log_button_click("pick_shift", line=ctx.line, extra=f"{wanted[0]}/{c.label}")
            log.info("直を選んで固定しました: %s %s %s", wanted[0], ctx.line, c.label)
            return jsonify({"message": f"{wanted[0]} {c.label} を始めます。作業者を選んでください",
                            "report_date": wanted[0], "shift": c.shift, "next": "/"})
    return jsonify({**pick_view(pick),
                    "message": f"いまは {' / '.join(c.label for c in pick)} から選んでください"
                               "(時刻が進んで、選べる直が変わりました)"}), 409


@bp.post("/api/entry/start-next")
def start_next_shift():
    """**次の直を始める。** 固定していた直を手放します。

    直の時間が過ぎて見るだけになった画面から押します ── 手放すと、
    書き先はまた時計から決まり、作業者を選んだ時点で新しい直に固定
    されます(`logic/shift_anchor`)。

    **止めっぱなしにしないための出口です。** 閉じるだけで次へ進む道が
    無いと、次に座った人は何を押せばよいのか分かりません。
    """
    told = entry_exe.reply("start-next")
    if told is not None:
        return told
    from nippou.logic.shift_anchor import Anchor

    ctx = work_context.get_context()
    before = ctx.anchor.as_dict()
    ctx.anchor = Anchor()
    # **開いていた過去のページからも離れます。**
    #
    # 手放すのが固定だけだと、呼出中(過去のページを開いている)に押した
    # ときに**何も起きていないように見えます** ── 書き先は呼出の鍵の
    # ままなので、画面は前の直の紙を映したままです。次の直を始めると
    # いう1押しで、次の直の白紙まで行き着くようにします。
    if ctx.recall.active:
        build_service(ctx, current_calculator()).clear_recall_mode()
        ctx.return_to_terminal_line()
    log_button_click("start_next_shift", line=ctx.line,
                     extra=f"{before.get('report_date')}/{before.get('shift')}")
    calc = current_calculator()
    report_date, line, shift = ctx.current_key(calc)
    return jsonify({
        "message": f"{report_date} {shift} を始めます。"
                   "作業者を選んでください",
        "report_date": report_date, "line": line, "shift": shift,
        "next": "/",
    })


@bp.post("/api/entry/handover")
def handover_take():
    """前の直を**直せないまま引き継ぐ**。

    **片付けではありません。** 引き継いだ直は共有へ未送信のままで、
    レールの数にも入力画面の帯にも出続けます ── 消えるのは共有へ
    出たときだけです。ここが記録するのは「誰が・いつ・何を残したまま
    引き継いだか」の3つで、直ったことにはしません。

    中身が綺麗(押し忘れだけ)なら、そもそもこちらは要りません ──
    帯の「過去分を共有へ送る」を押せば済みます(`/api/settings/push` の
    `scope: "previous"`。v4.35.0 から いまの直の途中には引っかかりません)。
    押すことは直すことではないので、誰でも押せます。
    """
    from nippou.logic import handover as handover_logic
    from nippou.services import handover

    ctx = work_context.get_context()
    calc = current_calculator()
    report_date, line, shift = ctx.current_key(calc)
    payload = request.get_json(silent=True) or {}

    # **誰が引き継いだかを残す。** 名前が無ければ断ります ── 記録に
    # 「誰か」が入らないなら、引き継ぎを残す意味がありません
    told = entry_exe.ask("handover", payload)
    if told is not None and "go" not in told:
        return jsonify(told["body"]), told["status"]
    if told is not None:
        worker, count = told["go"]["worker"], told["go"]["count"]
    else:
        saved = _load_state(report_date, line, shift,
                            get_repo().latest_page(report_date, line, shift) or 1)
        worker = handover_logic.worker_of([
            payload.get("worker"), saved.header.get("worker")])
        if not worker:
            return jsonify(error_body(
                "no_worker",
                "先に「作業者を選ぶ」で、この直の作業者を決めてください。\n"
                "引き継ぎには、引き継いだ人の名前が要ります。")), 422

        before = _handover(ctx, key=(report_date, line, shift))
        if not before.any_left:
            return jsonify({"message": "引き継ぐものはありません",
                            "handover": before.as_dict()})
        count = len(before.left)

    after = handover.take_over(get_repo(), current_key=(report_date, line, shift),
                               worker=worker, admin=ctx.editor)
    log_button_click("handover_take", line=line,
                     extra=f"{worker} ← {count}直")
    return jsonify({
        "message": ("前の直を引き継ぎました。入力を始められます。\n"
                    + "\n".join(handover.notes(after.left))),
        "handover": after.as_dict(),
        "next": "/",
    })


@bp.post("/api/entry/prev-shift-ack")
def prev_shift_ack():
    """前の直の警告を「分かりました」で閉じる。

    **覚えるのはサーバ**(プロセス)。画面に覚えさせると、タブを開き
    直すたびにまた出ます ── そうなると読まずに閉じる癖がつき、本当に
    抜けた日にも気づけません。直が変われば忘れます。
    """
    told = entry_exe.reply("prev-shift-ack")
    if told is not None:
        return told
    from nippou.logic import prev_shift

    ctx = work_context.get_context()
    report_date, line, shift = ctx.current_key(current_calculator())
    prev_shift.gate().mark(report_date, line, shift)
    log_button_click("prev_shift_ack", line=line,
                     extra=f"{report_date}/{shift}")
    return jsonify({"acknowledged": True})


@bp.get("/api/shift/key")
def shift_key():
    """いまの (報告日, ライン, 直) と帯。**押さなくても効く見張りの口。**

    画面の1分タイマー(`static/js/shift_end.js`)がここを叩きます。
    **これが無いと、直の変わり目に気づくのが「次に何かを押したとき」に
    なります** ── 17:00 に打つ手を止めて休憩に入り、17:20 に戻って保存を
    押す、という場面で、20分間ずっと「1直」と表示されたままになります。

    ここを通ることで、もう1つ効きます: `before_request` の
    `_roll_over`(`app/__init__.py`)がこの道でも走るので、**誰も触って
    いなくても、変わり目から1分以内に管理者モードが落ちます。**

    `opened` に画面が開いた直を添えると、またいだかどうかまで返します
    ── 見分けはサーバの `logic/shift_boundary.py` が持ち、画面は
    出すだけです(判断を2か所に置かない)。
    """
    from nippou.logic import shift_boundary

    ctx = work_context.get_context()
    calc = current_calculator()
    report_date, line, shift, page = _target(ctx, calc)
    # **ほかの端末がこの直を保存していないか**も1分ごとに見る(`services/other_terminal`)。
    # 打っていない画面にも、保存する前に出せるように
    from nippou.services import other_terminal
    _scan_other_terminal(report_date, line, shift)
    told = entry_exe.reply("key", request.args.to_dict())
    if told is not None:
        return told
    opened = _opened_key({"opened": {
        "report_date": request.args.get("report_date", ""),
        "shift": request.args.get("shift", ""),
        "page": request.args.get("page", "1"),
    }})
    crossing = shift_boundary.check(
        opened, shift_boundary.Key(report_date, shift, page))
    # **固定した直の様子も返す。**
    #
    # 直を固定してからは、時計が進んでも書き先は動きません ── そのぶん
    # 「直が変わりました」は出なくなります。かわりに出すのがこちらで、
    # 「1直の時間は◯分前に終わっています。あと◯分で見るだけになります」。
    # 見るだけになった瞬間は画面を塗り直す合図でもあります
    # (`static/js/shift_end.js`)
    standing = anchor_standing(ctx, calc)
    return jsonify({
        "report_date": report_date, "line": line, "shift": shift, "page": page,
        "recall": ctx.recall.active,
        "admin": ctx.editor,
        "ribbon": ctx.ribbon(calc, page, key=(report_date, line, shift)),
        "shift_changed": crossing.as_dict(),
        "anchor": ctx.anchor.as_dict(),
        "anchor_standing": standing.as_dict(),
        "other_terminal": other_terminal.notice(
            report_date, line, shift, recall=ctx.recall.active, calc=calc),
    })


@bp.post("/api/entry/close")
def close_shift():
    """直の残り5分になったら、打ってあるぶんを確定する。

    **叩くのは画面の1分タイマー**(`static/js/shift_end.js`)。VBA の
    `Application.OnTime` が回していた `CheckPrintReminder` に当たります。
    走らせるかどうかの判断は全部 `services/shift_close.py` 側 ── 画面は
    1分ごとに叩くだけで、早すぎる・もう締めた・呼出中、といった見分けは
    しません(**判断を2か所に置かない**)。

    **紙は刷りません。** チェック → 集計の作り直し → 締めた印、までです。
    紙は「印刷」から、欲しいときだけ出します(綺麗で共有へ送れたときは、手で押したときと同じく
    印刷用HTMLを出力先へ残し、月替わりも書き出します。v4.39.2)。

    走らなかったときも 200 で返します ── ふつうはいつも「まだ早い」で、
    それは失敗ではありません。何が起きたかは `ran` と `reason` に。
    """
    from nippou.services import shift_close

    ctx = work_context.get_context()
    calc = current_calculator()
    # **控えへ写せていない直しを、1分ごとに写し直す**(v4.46.7)。管理者のPCの直しは控えを通って
    # そのラインのPCへ届く(そのPCが集計CSVを書き直す)。前は写せなかったぶんを次の保存か起動まで
    # 待っていたので、共有へは送れているのにラインのPCへ届かず、集計CSVが古いままになり得た
    try:
        from nippou.services import local_backup
        if get_repo().backup_pending():
            from flask import after_this_request

            @after_this_request
            def _retry_backup(response):        # noqa: ANN001, ANN202
                response.call_on_close(local_backup.flush_soon)
                return response
    except Exception:                             # noqa: BLE001 - 締めは続ける
        log.exception("控えへの写し直しを頼めませんでした")
    # **管理者のPCが直したこのラインの日報を、動いているあいだも取り込む**(v4.46.3。5分ごと)。
    # 取り込んだら集計と集計CSVを書き直す(`local_backup.pull_if_due`)。呼出中は触らない
    if not ctx.recall.active and work_context.terminal_line_decided():
        try:
            from nippou.services import local_backup
            local_backup.pull_if_due(get_repo(), ctx.terminal_line)
        except Exception:                         # noqa: BLE001 - 締めは続ける
            log.exception("控えからの取り込み(動いているあいだ)で失敗しました")
        # **管理者のPCが頼んだ全ラインの集計の作り直し**(v4.52.0 `services/rebuild_all`。5分ごとに見る)
        try:
            from nippou.services import rebuild_all
            rebuild_all.run_if_asked(get_repo(), ctx.terminal_line)
        except Exception:                         # noqa: BLE001 - 締めは続ける
            log.exception("頼まれた集計の作り直しで失敗しました")
    # **書けなかった集計CSVを書き直す**(v4.46.11。取り込んだあと共有に届かなかった日など)
    try:
        from nippou.services import day_csv
        for note in day_csv.retry_owed(get_repo()):
            log.info("集計CSV: %s", note)
    except Exception:                             # noqa: BLE001 - 締めは続ける
        log.exception("書けなかった集計CSVの書き直しで失敗しました")
    # **3日以上放置の直(入口の案内表示)を、画面を開き直さなくても書き直す**(v4.54.4)。共有へ送った・
    # 別の画面にいる・ほかのタブを見ているあいだも、直されて送られたら案内が消えるように(2分ごと)
    try:
        from nippou.services import handover as handover_service
        handover_service.refresh_overdue_if_due(get_repo(), ctx.current_key(calc), admin=ctx.editor)
    except Exception:                             # noqa: BLE001 - 締めは続ける
        log.exception("放置の直の書き直しで失敗しました")
    # **集計から除く人の直は、確定・送る前に時間を自動で割り振る**(v4.51.0 `app/auto_time`)。
    # 5分前の自動確定(いまの直)と、終わった直の拾い(このラインの未送信の直)
    if not ctx.recall.active:
        from .. import auto_time
        try:
            # **いまの直は締める間際(残り5分〜)だけ**(毎分書き直すと、打っている画面と取り合う)
            clock = ctx.clock_key(calc)
            near = calc.minutes_until_shift_end(datetime.now(), ctx.force_day_shift()) \
                <= SETTINGS.auto_print_minutes
            due = [(h.report_date, h.line, h.shift) for h in get_repo().pending_sync_headers()
                   if h.line == ctx.line and (near or (h.report_date, h.shift) != tuple(clock))]
            for note in auto_time.fill(due):
                log.info("自動確定: %s", note)
        except Exception:                         # noqa: BLE001 - 締めは続ける
            log.exception("時間の自動割り振りで失敗しました")
    result = shift_close.run(get_repo(), calc,
                             line=ctx.line,
                             force_day_shift=ctx.force_day_shift(),
                             recall_mode=ctx.recall.active)
    if result.ran:
        log_button_click("shift_close", line=ctx.line,
                         extra=f"{result.report_date}/{result.shift}/"
                               f"残り{result.minutes_left}分")

    # **終わったのに締まっていない直も拾う。**
    #
    # 上の `run` が見るのは**いまの直だけ**です。17:05 に開いたときには
    # 「2直の終了まで118分(まだ早い)」しか言わないので、17:00 に終わった
    # 1直は二度と自動確定されませんでした ── 押し忘れたまま直の時間を
    # 過ぎると、そこで止まります。次に誰かが開いたときに拾います。
    swept = shift_close.sweep(get_repo(), calc, line=ctx.line,
                              force_day_shift=ctx.force_day_shift(),
                              recall_mode=ctx.recall.active)
    body = result.as_dict()
    body["swept"] = [r.as_dict() for r in swept]
    if result.ran:
        # **音の出来事「直の残り5分(自動で確定)」**(v4.5.0)。走った回だけ ──
        # 確定済み・打ってあるものが無い・まだ早い、では鳴らさない。タブが
        # 2枚あっても走るのは1回(`shift_close` の見張り)なので、鳴るのも1回。
        # あとから拾った直(`swept`)は「残り5分」ではないので鳴らさない
        from nippou.logic import sound

        body["sound_cue"] = sound.KEY_AUTO_CLOSED
    if swept:
        log_button_click("shift_close_sweep", line=ctx.line,
                         extra="、".join(f"{r.report_date}/{r.shift}"
                                        for r in swept))
        done = "、".join(f"{r.report_date} {r.shift}" for r in swept)
        note = f"終わっていた {done} を確定しました"
        sent = swept[-1].pushed
        if sent:
            note += f"。共有へも送りました({sent}件)"
        elif swept[-1].push_note:
            note += f"。{swept[-1].push_note}"
        if swept[-1].after_note:
            # 拾って送った直の紙・月替わり(v4.39.2。手で押したときと同じ後始末)
            note += f"。{swept[-1].after_note}"
        body["message"] = (f"{body['message']}\n{note}" if result.ran else note)
    return jsonify(body)


@bp.post("/api/entry/verify")
def verify_shift():
    """いまの直をチェックする(VBA `ExecutePrintProcess` の5つの手続き)。

    **保存もしませんし、止めもしません。** 保存済みのこの直の全ページを
    読み直して、「共有へ保存」が断る7項目に当ててみて、結果を返すだけ。

    **押しても止まりません。** ここは「いま何件あるか」を見せるだけで、
    止めるのは共有への保存のとき(`/api/settings/push`)です。直の途中で
    止められても、まだ打っていないだけの行がほとんどなので意味が
    ありません ── 押した人が自分で確かめるための窓口です。

    **画面に出ているページは、画面の中身で見ます**(v4.18.0)。ほかのページは
    保存済みの中身です。以前は保存済みだけを見ていたので、

        入れてるんだけどずっと出てますね(休憩 0分)

    ── 打った休憩が「保存(確定)」を押すまで届かず、過去データを開いている
    あいだは自動保存もしないので、いつまでも 0分 のままでした。まだ保存して
    いない中身で見たときは、結果にそう添えます(共有へ出るのは保存してから)。
    """
    from nippou.services import shift_check

    ctx = work_context.get_context()
    calc = current_calculator()
    payload = request.get_json(silent=True) or {}
    told = entry_exe.reply("verify", payload)
    if told is not None:
        return told
    report_date, line, shift, page = _target(ctx, calc)
    # 呼出モード中は、開いている過去の直を見る(画面と同じものを見せる)
    report_date = str(payload.get("report_date") or report_date)
    shift = str(payload.get("shift") or shift)
    # 画面の中身。**画面が開いたのと同じページのときだけ**(直の変わり目を
    # またいで開いたままの画面の中身を、いまの直のページとして見ない)
    screen = None
    opened = _opened_key(payload)
    if isinstance(payload.get("rows"), dict) and (
            not opened.filled
            or (opened.report_date, opened.shift, opened.page) == (report_date, shift, page)):
        screen = _screen_page(presenter.parse_state(payload), report_date, line, shift, page)

    log_button_click("entry_check", line=line, extra=f"{report_date}/{shift}")
    report = shift_check.run(get_repo(), report_date, line, shift,
                             admin=ctx.editor, screen=screen)
    body = report.as_dict()
    if not report.pages:
        body["message"] = (f"{report_date} {shift} は、まだ1ページも保存されて"
                           "いません。保存してから確かめてください")
    # ------------------------------------------------------------------
    # **見たのが「いまの直」でないなら、そう言う。**
    #
    # 「2026年9月16日 L1 1直: 直すところはありません / いやいやそもそも
    # 今2直だぞ」と言われたところです。過去データを開いていると、この
    # ボタンは**画面に出ているぶん**(開いている直)を見ます ── 画面と
    # 同じものを見るのが正しいのですが、結果の1行だけを読むと
    # 「いまの直を見た」と読めてしまいます。
    #
    # 止めはしません。**どの直を見たのかを添えるだけ**です。
    # ------------------------------------------------------------------
    now = datetime.now()
    clock_shift = calc.time_check(now, ctx.force_day_shift())
    clock_date = format_business_date(
        calc.today_check(now, ctx.force_day_shift()))
    if clock_shift and (clock_date, clock_shift) != (report_date, shift):
        body["other_shift"] = {"report_date": clock_date, "shift": clock_shift}
        body["message"] = (f"{body['message']}\n"
                           f"── これは開いている過去データ"
                           f"({report_date} {shift})のぶんです。"
                           f"いまは {clock_date} {clock_shift} です。")
    return jsonify(body)


@bp.post("/api/entry/lot")
def lookup_lot():
    """ロット番号から行を埋める(VBA `SQLiteLot検索`)。

    辿る道は1本だけです:

        SIKALOT  ﾛｯﾄ番号 → 材・調質 / 寸法 / 検入枚数 / 合紙 / 用途
              ↓ (ﾛｯﾄ番号)
        SIKAHIKI ﾛｯﾄ番号 → 受注番号        ← ここが唯一の橋
              ↓ (受注番号)
        SIKAODR  受注番号 → VC / 単重 / 合紙 / 包装仕様NO / EX
              ↓ (ﾛｯﾄ番号 / 包装仕様NO)
        LS4LOT   コイル縦割・横縦割(機側・NS1 のときだけ)
        注意_包装仕様  その番号に付いている注意 → etc欄

    **引当が複数あるときは選ばせます。** VBA は最初の1件を黙って使って
    いましたが、1つのロットが複数の受注に引き当てられていると、拾った
    受注の VC・単重・合紙が実際の相手と食い違います ── 押した人には
    見分けが付きません。`hiki_no` を添えて呼び直すと、その引当で埋めます。
    """
    payload = request.get_json(silent=True) or {}
    told = entry_exe.lot(payload)
    if told is not None:
        return told
    try:
        row = int(payload.get("row", 0))
    except (TypeError, ValueError):
        row = 0
    if not 1 <= row <= constants.ROW_COUNT:
        return jsonify(error_body("bad_row", "行が分かりません", field="row")), 400

    ctx = work_context.get_context()
    calc = current_calculator()
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        return page_moved_refusal(moved)
    key = _screen_key(ctx, calc, payload)
    state = presenter.parse_state(payload)
    lot_no = state.value(row, "LOT").strip()
    # Gコースの印は**引けたときだけ**付け直す(v4.17.0)。打ち直した・引けなかった・
    # 引当を選ぶ前は、前のロットの印を残さない
    state.set(row, g_course.ROW_FAMILY, "")

    # 7桁そろうまでは**黙って何もしない**(VBA も `Exit Sub` するだけ)。
    # 打っている途中に毎回断られると、打ち終われない
    if lot_fill.check_length(lot_no) is not None:
        body = _view(state, ctx, calc, key=key)
        body["lot"] = {"row": row, "state": lot_fill.REFUSE_SHORT}
        return jsonify(body)

    found = lot_lookup.fetch(lot_no, line=ctx.line,
                             hiki_no=str(payload.get("hiki_no", "")).strip())

    if found.refusal is not None:
        # **入力そのものは受け付ける。** 引けなかったからといって、打った
        # ロット番号を消したり保存を止めたりしない(手で埋められる)
        body = _view(state, ctx, calc, key=key)
        body["lot"] = {"row": row, "state": found.refusal.reason,
                       "message": found.refusal.message}
        return jsonify(body)

    if found.choices:
        # 選ばせる。**まだ何も書き換えない** ── 選ぶ前に書くと、選び直した
        # ときにどこまでが前の引当のものか分からなくなる
        body = _view(state, ctx, calc, key=key)
        body["lot"] = {"row": row, "state": "choose", "lot_no": lot_no,
                       "choices": found.choices,
                       "message": f"引当が{len(found.choices)}件あります。選んでください。"}
        return jsonify(body)

    for family, value in found.fill.values.items():
        state.set(row, family, value)
    state.set(row, "hiki_no", found.fill.hiki_no)
    problem = _recalculate(state, ctx, calc, shift=key[2] if key else "")

    body = _view(state, ctx, calc, problem=problem, key=key)
    body["lot"] = {
        "row": row, "state": "filled", "lot_no": lot_no,
        "order_no": found.fill.order_no, "hiki_no": found.fill.hiki_no,
        "auto_marks": found.fill.auto_marks,
        # 包装仕様の注意。**コイルは画面の前に出す**(VBA の `MsgBox`)。
        # 板は etc 欄へ入るだけ ── VBA も「板***警告なし(検査側で出力)」
        # として出していなかった
        "note": found.note.as_dict(),
        "message": found.message,
        # Gコースのロット(寸法は BOX最終実績)。**引いたときに言う**(v4.17.0)
        "g_course": found.fill.g_course.as_dict() if found.fill.g_course else None,
        # 前の直から続くロット。**検入枚数を残りの枚数にするか訊く**(v4.41.0 `logic/lot_carry`)
        "carry": _lot_carry(ctx, calc, key, row, lot_no, state.value(row, "KEN")),
    }
    log_button_click("lot_lookup", line=ctx.line, extra=lot_no)
    return jsonify(body)


def _lot_carry(ctx, calc, key, row: int, lot_no: str, ken: str) -> Optional[dict]:
    """前の直で同じロットを作業していれば、その枚数と「検入数を変えますか?」(`logic/lot_carry`)。

    **読めなくても引いた値はそのまま返す**(訊かないだけ)。数えるのは手元の作業用DBの保存済みの行。
    """
    from nippou.logic import lot_carry

    try:
        report_date, line, shift, _page = key or _target(ctx, calc)
        today = parse_business_date(report_date)
        if today is None:
            return None
        repo = get_repo()

        def details_of(prev_shift: str, day) -> list:
            stamp = format_business_date(day)
            rows: list = []
            for number in repo.saved_pages(stamp, line, prev_shift):
                loaded = repo.load(stamp, line, prev_shift, number)
                if loaded:
                    rows.extend(loaded[1])
            return rows

        worked = lot_carry.walk_back(shift, today, details_of, lot_no)
        return lot_carry.decide(row=row, lot_no=lot_no, ken=ken, worked=worked, today=today)
    except Exception:                               # noqa: BLE001 - 訊かないだけ
        log.exception("前の直のロットを数えられませんでした: %s", lot_no)
        return None


@bp.post("/api/entry/mark")
def toggle_mark():
    """etc欄の押しボタン(VBA `SPCommand`〜`MICommand`)。

    **値は etc 欄の文字そのもの。** ボタンは書き足す・消すだけで、
    押された状態をどこにも持ちません ── 持たせると、過去データを開いた
    ときやページを移ったときに、ボタンと etc の中身が食い違います
    (VBA も `CommandLook_For` で etc を読み直して塗り直していました)。
    """
    payload = request.get_json(silent=True) or {}
    told = entry_exe.reply("mark", payload)
    if told is not None:
        return told
    key = str(payload.get("key", ""))
    if key not in etc_marks.BY_KEY:
        return jsonify(error_body("bad_mark", "その印はありません",
                                  field="key")), 400
    try:
        row = int(payload.get("row", 0))
    except (TypeError, ValueError):
        row = 0
    if not 1 <= row <= constants.ROW_COUNT:
        return jsonify(error_body("bad_row", "行が分かりません", field="row")), 400

    ctx = work_context.get_context()
    calc = current_calculator()
    moved = screen_mismatch(ctx, calc, payload)
    if moved:
        return page_moved_refusal(moved)
    sheet = _screen_key(ctx, calc, payload)
    state = presenter.parse_state(payload)
    state.set(row, "ET", etc_marks.toggle(state.value(row, "ET"), key))
    problem = _recalculate(state, ctx, calc, shift=sheet[2] if sheet else "")
    return jsonify(_view(state, ctx, calc, problem=problem, key=sheet))


class _Issue(NamedTuple):
    state: presenter.GridState
    key: tuple[str, str, str, int]


def _new_page_gate(payload: dict):
    """いまのページを確定して、次のページを出してよいか。だめなら応答、よければ (画面の中身, 書き先)。"""
    told = entry_exe.ask("newpage", payload)
    if told is not None and "go" not in told:
        return jsonify(told["body"]), told["status"]
    if told is not None:
        return _Issue(entry_exe.state_from(told["go"]["state"]), tuple(told["go"]["key"]))

    refused = line_refusal()
    if refused:
        return refused
    ctx = work_context.get_context()
    calc = current_calculator()
    service = build_service(ctx, calc)

    blocked = service.block_if_recall_mode("新しいページを出す")
    if blocked:
        body = error_body("recall_mode", blocked)
        body["can_return"] = True
        return jsonify(body), 422

    # 直の変わり目をまたいでいたら、**ここでは選ばせず、保存へ送ります。**
    # この道は「いまのページを保存して、次のページを作る」の2つを1度にやるので、
    # 途中でどちらの直かを訊くと、片方だけが済んだ状態になりかねません。
    # 選ぶ場所は1つ(保存)にしておくほうが、何が起きたか読めます
    report_date, line, shift, page = _target(ctx, calc)
    # **画面に出ていないページを「いまのページ」として保存しない**(v4.24.0)。
    # 発行は「画面の12行を書き先へ保存する」入口なので、保存と同じ関門です
    moved = screen_mismatch(ctx, calc, payload,
                            target=(report_date, line, shift, page))
    if moved:
        log.warning("画面のページと書き先が違うので発行しませんでした %s → %s",
                    moved["opened"], moved["target"])
        return page_moved_refusal(moved)
    now = datetime.now()
    current_shift, current_date = service.current_shift_info(
        now, ctx.force_day_shift())
    crossing = _crossing(ctx, payload, report_date, shift, page,
                         current_date, current_shift)
    if crossing.crossed:
        body = error_body(
            "shift_changed",
            f"{crossing.message}\n"
            "先に「保存(確定)」を押して、どちらの直に入れるかを決めてください。")
        body["shift_changed"] = crossing.as_dict()
        return jsonify(body), 409

    state = presenter.parse_state(payload)
    problem = _recalculate(state, ctx, calc, shift=shift)

    # **12行目が終了まで入ってから。** 1行だけ打って押せてしまうので、1行の紙が
    # 何枚も残りました ── 紙は12行の罫線が引かれた用紙で、途中で切り上げて
    # 次の紙へ行くものではありません。v4.8.0 からは12行目の**中身**で見ます
    # (11行目の終了から写っただけの開始時刻で通っていたため。
    # `logic/pages.new_page_check`)
    check = presenter.new_page_check(state)
    if not check.ready:
        body = error_body("page_not_full", check.refusal)
        body["used_rows"] = check.used
        return jsonify(body), 422

    # **赤い行が残っていれば出さない**(v4.9.0)。「保存(確定)」は前から断って
    # いましたが、発行も「いまのページを保存する」入口なのに素通りでした
    bad = _bad_rows(state, ctx, calc, shift=shift)
    if bad:
        body = _view(state, ctx, calc, problem=problem)
        body["message"] = ("直すところがあるので、新しいページを出せません。\n"
                           + "\n".join(b["message"] for b in bad))
        body["bad_rows"] = bad
        body.update(error_body("bad_rows", body["message"]))
        return jsonify(body), 422

    lots = [state.value(r, "LOT") for r in range(1, constants.ROW_COUNT + 1)]
    duplicates = validation.find_duplicate_lots(lots)
    if duplicates:
        body = _view(state, ctx, calc, problem=problem)
        body["message"] = "LOTが重複しています: " + ", ".join(sorted(duplicates))
        body["duplicates"] = sorted(duplicates)
        return jsonify(body), 422

    # いつもより多い・12行目より上に空いた行がある。**聞くだけ**で、はいと
    # 言われたら通す。**聞くのは1回にまとめる**(2つ続けて聞かれると、
    # 1つ目で「はい」を押した勢いで2つ目を読まない)
    questions = [q for q in (check.gap_question(), pages.new_page_warning(page)) if q]
    if questions and not payload.get("confirm"):
        code = "many_pages" if pages.new_page_warning(page) else "page_gaps"
        body = error_body(code, "\n\n".join(questions))
        body["needs_confirm"] = True
        body["page"] = page
        body["gaps"] = list(check.gaps)
        return jsonify(body), 422

    header, details = presenter.to_records(state, report_date, line, shift, page)

    # --- 保存前チェック ── **ここも確定の入口です** ---
    #
    # 「新規発行」は *いまのページを保存してから* 次を作ります。関門を
    # 付けていなかったので、**間違いのあるページがそのまま確定され、
    # 次のページが出ていました** ── 気づくのは直の終わりです。
    #
    # 止まったら1ページ目へ戻って直します。ページの切り替えは
    # 打ちかけのまま置くだけなので(`draft`)、直っていなくても開けます。
    #
    # **前の直の始末も同じ関門を通します。** 発行は保存の入口なので、
    # ここだけ素通りにすると「保存は止まるが発行はできる」になります
    handed = _handover(ctx, key=(report_date, line, shift))
    if handed.blocked:
        body = _view(state, ctx, calc, problem=problem)
        body["message"] = handed.message
        body["handover"] = handed.as_dict()
        body.update(error_body("handover_required", handed.message))
        return jsonify(body), 422

    from nippou.services import shift_check

    gate = shift_check.run_for_save(
        get_repo(), report_date, line, shift, page, details,
        day_work=header.day_shift == "有", admin=ctx.editor)
    if gate.findings:
        body = _view(state, ctx, calc, problem=problem)
        body["message"] = ("直すところがあるので、新しいページを出せません。\n"
                           + "\n".join(f"{f.where} {f.message}".strip()
                                       for f in gate.findings))
        body["check_findings"] = [f.as_dict() for f in gate.findings]
        body["sound"] = gate.sound
        # 表の上の一言も「先に直すところを」へ(v4.9.0)
        body["page_guide"] = presenter.guide_after_findings(
            body["page_guide"], len(gate.findings))
        log.info("新規発行を止めました key=%s 件数=%d",
                 header.key(), len(gate.findings))
        return jsonify(body), 422

    return _Issue(state, (report_date, line, shift, page))


@bp.post("/api/entry/newpage")
def new_page():
    """新しいページを出す(VBA の「新規発行」に当たる)。

    **紙は12行しかありません。** VBA は使い切ると `印刷用シート(2)`
    `(3)` を新規発行して続きを打っていました(`UFdaily.Note` の
    「分無し　新規発行してください」)。Web版にはその入口が無く、
    12行目まで打つと**続きを打つ手立てがありませんでした。**

    ここがやることは2つだけです:

        1. いま画面にある12行を、いまのページとして保存する
        2. 次のページを空で作る(以後 `_target` がそちらを開く)

    **保存が先です。** 先にページを進めると、いま打った12行は
    どこにも書かれないまま画面から消えます。

    断るのは2つ:

        呼出モード中  … 過去のページを直している最中に新しいページを作ると、
                        どの直に足したのか押した人には分からない
        いまのページが空  … 押し間違いで空のページが積み上がる。
                        `page_count` は MAX([ページ]) なので、空のページを作ると
                        ページ数だけが増える

    【4ページ目からは一声かける ── **止めはしない**】
    VBA は印刷用シートが3枚しか無く、そこが天井でした(12行×3ページ=36行)。
    20年間それで足りていたので、4ページ目に来た時点でたいていは誤操作です。
    それでも**打てなくはしません** ── 直の途中で「もう打てません」に
    なるのが、日報ツールとして一番まずい止まり方だからです
    (`logic/pages.new_page_warning`)。

    聞き返しは 422 + `needs_confirm` で返し、画面が「はい」を取ってから
    `{"confirm": true}` で通します。**判断はここではなくロックの外**に
    置くので、他の道から呼んでも同じところを通ります。
    """
    payload = request.get_json(silent=True) or {}
    passed = _new_page_gate(payload)
    if not isinstance(passed, _Issue):
        return passed
    state, (report_date, line, shift, page) = passed
    header, details = presenter.to_records(state, report_date, line, shift, page)

    try:
        page_writer.save_page(get_repo(), header, details, by_screen=True)
        # 次のページを空で作る。**作らないと `latest_page` が動かない**ので、
        # 画面はいまのページを開いたままになる
        next_page = get_repo().latest_page(report_date, line, shift) + 1
        empty_header, empty_details = presenter.to_records(
            presenter.empty_state(), report_date, line, shift, next_page)
        # 作業者と昼稼働は引き継ぐ。**同じ直の続き**なので、選び直させない
        empty_header.worker = header.worker
        empty_header.day_shift = header.day_shift
        page_writer.save_page(get_repo(), empty_header, empty_details, by_screen=True)
    except Exception as exc:                      # noqa: BLE001 - 画面に出して継続
        log.exception("新しいページを作れませんでした key=%s", header.key())
        return jsonify(error_body(
            "save_failed", f"新しいページを作れませんでした: {exc}")), 500

    # ページが増えたので、直ぶんの負荷係数も数え直す(同じロットがページを
    # またいでも1回だけ数える ── `logic/load_factor.count`)
    _recalculate_factors(state, report_date, line, shift)
    _refresh_summary(report_date, line, shift)
    # 押して保存したのと同じ(いまのページを確定した)ので、その日の集計CSVも書き直す(v4.46.3)
    if not header.test:
        _export_daily_csv(report_date, line)

    log_button_click("new_page", line=line, extra=str(next_page))
    log.info("new page key=%s -> ページ%s", header.key(), next_page)
    return jsonify({
        "page": next_page,
        # **戻り方も一緒に言う**(「また戻って直したい際の案内」)。出した直後が
        # いちばん前のページの間違いに気づきやすい
        # 戻り方は、新しいページの表の上に一行で出ます(`page_guide` の issued)
        "message": f"第{page}ページを保存し、第{next_page}ページを出しました",
    })


@bp.post("/api/entry/line")
def change_line():
    """ラインを変える(`Line_AutoSelection` 相当)。**管理者モード専用。**

    【なぜ日報入力から外したか】
    この端末はどのラインの端末か、が決まっているものです。**毎直
    選び直すものではありません** ── それが入力画面の1番目に並んでいると、
    「まず選ぶもの」に見えて、押し間違えたまま打ち始められます。
    ラインが違えば保存先のキーごと変わるので、気づくのは翌日の集計です。

    据え付けのときに1度決めるもの、として設定画面へ移しました。日々の
    入力からは触れません。
    """
    payload = request.get_json(silent=True) or {}
    line = str(payload.get("line", ""))
    if line not in constants.LINE_NAMES:
        return jsonify(error_body("bad_line", "そのラインはありません")), 400

    ctx = work_context.get_context()
    if not ctx.admin:
        return jsonify(error_body(
            "not_admin",
            "ラインを変えるには管理者モードが要ります"
            "(設定・管理者の「この端末のライン」)")), 403
    # 丸徳以外は設備番号を持たない(残しておくと帯に嘘が出る)。
    # **この端末に覚えます** ── 覚えないと、起動し直すたびに L1 に戻ります
    remembered = ctx.set_terminal_line(line, str(payload.get("maru_sub", "")))
    log_button_click("line_select", line=line)

    calc = current_calculator()
    report_date, _, shift, page = _target(ctx, calc)
    state = _load_state(report_date, line, shift, page)
    message = (f"{_label(line)} に切り替えました(この端末に覚えました。"
               "起動し直しても変わりません)" if remembered else
               f"{_label(line)} に切り替えましたが、この端末に覚えられませんでした ── "
               "起動し直すと元に戻ります。設定ファイルに書けるか確かめてください"
               + _why_not_remembered())
    body = _view(state, ctx, calc, message=message)
    body["ribbon"] = ctx.ribbon(calc, page)
    body["maru_sub"] = ctx.maru_sub
    body["remembered"] = remembered
    return jsonify(body)
