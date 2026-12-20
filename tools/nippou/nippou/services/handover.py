"""直の引き継ぎ ── **事実を集めて、`logic/handover` に判断させる**

判断そのものは `logic/handover.py` が持ちます(純ロジック)。ここは
DBを読んで、あちらが要る事実だけを渡します:

    ・共有へ未送信の直は何か(`pending_sync_headers`)
    ・その直に直すところがあるか(`shift_check.run` = 8項目ぜんぶ)
    ・もう引き継がれているか(`shift_handover`)
    ・**いまの直**にもう保存があるか(打ち始めていれば止めない)

【「前の直」ではなく「いまの直ではない未送信ぜんぶ」を見ます】
止めたいのは「前の直の忘れ物」ですが、**忘れ物は1直ぶんとは限りません。**
3直が忘れ、1直も忘れ、2直が来た ── という積み方が実際に起きています。
1つ前だけを見ると、その手前が永久に隠れます。

いっぽうで**いまの直だけは外します。** 打っている最中の直を「共有へ
出ていません」と言うのは筋が違います(まだ終わっていないので)。
"""
from __future__ import annotations

from datetime import date
from datetime import date as _real_date

from typing import Optional

from ..db.repository import NippouRepository
from ..logging_setup import get_logger
from ..logic import handover as logic
from ..logic.handover import Gate, Left

log = get_logger("services.handover")


def _problems(report) -> list[str]:
    """チェックの結果を、画面に出す1行ずつの文にする。"""
    return [f"{f.where} {f.message}".strip() for f in report.findings]


def left_behind(repo: NippouRepository, *, current_key: tuple[str, str, str],
                admin: bool = False) -> list[Left]:
    """**いまの直ではない**、共有へ未送信の直。新しい順ではなく直順。

    直すところがあるかは `shift_check.run`(8項目ぜんぶ)で見ます ──
    共有へ出すときに通る関門と**同じもの**でなければ、「押せば済む」と
    言っておいて押したら断られる、が起きます。
    """
    from . import shift_check

    keys: list[tuple[str, str, str]] = []
    for header in repo.pending_sync_headers():
        key = (header.report_date, header.line, header.shift)
        if key == current_key or key in keys:
            continue
        keys.append(key)
    if not keys:
        return []

    # マスタは直の数だけ読み直さない(共有へ何度も取りに行くことになる)
    codes = list(shift_check.known_stop_codes())
    found: list[Left] = []
    for key in keys:
        report = shift_check.run(repo, *key, admin=admin, codes=codes)
        taken = repo.handover_of(*key) or {}
        found.append(Left(
            report_date=key[0], line=key[1], shift=key[2],
            pages=report.pages, problems=_problems(report),
            taken_by=taken.get("taken_by", ""),
            taken_at=taken.get("taken_at", ""),
            push_failed=_push_failed(repo, *key),
            workers=_workers(repo, *key)))
    return found


def _workers(repo: NippouRepository, report_date: str, line: str, shift: str) -> list[str]:
    """その直のページの作業者(重ならないよう・出てきた順)。読めなければ空。"""
    out: list[str] = []
    try:
        for page in repo.saved_pages(report_date, line, shift):
            loaded = repo.load(report_date, line, shift, page)
            text = str(getattr(loaded[0], "worker", "") or "") if loaded else ""
            for name in text.replace("\u3000", " ").split():
                if name not in out:
                    out.append(name)
    except Exception:                             # noqa: BLE001 - 名前が出ないだけ
        log.exception("前の直の作業者を読めませんでした %s/%s/%s", report_date, line, shift)
    return out


def _push_failed(repo: NippouRepository, report_date: str, line: str,
                 shift: str) -> bool:
    """その直を最後に送ろうとしたとき**届かなかった**か(共有保存の履歴から)。

    手で押したときだけでなく、**自動で送ろうとしたとき**(残り5分の自動確定・
    次の直の画面の拾い)の行も数えます(v4.34.2 から履歴に残る)。

    読めなければ False(これまでどおり「押すだけ」の出口)。
    """
    from . import push_history

    try:
        found = repo.conn.execute(
            "SELECT result FROM push_history WHERE report_date=? AND line=? AND shift=?"
            " AND result IN (?, ?, ?) ORDER BY pressed_at DESC, rowid DESC LIMIT 1",
            (report_date, line, shift, push_history.SENT, push_history.PARTIAL,
             push_history.FAILED)).fetchone()
    except Exception:                 # noqa: BLE001 - 関門は出す
        log.exception("共有保存の履歴を読めませんでした key=%s", (report_date, line, shift))
        return False
    return bool(found) and found["result"] in (push_history.PARTIAL, push_history.FAILED)


def gate(repo: NippouRepository, *, current_key: tuple[str, str, str],
         admin: bool = False, read_only: bool = False) -> Gate:
    """いまの画面に関門を立てるか。**判断は `logic/handover.decide`。**

    `started` は「いまの直にもう保存があるか」です ── 打ち始めた人を
    途中で止めないための唯一の条件で、ここで数えます。
    """
    left = left_behind(repo, current_key=current_key, admin=admin)
    write_overdue(left)
    if not left:
        return Gate()
    started = bool(repo.saved_pages(*current_key))
    return logic.decide(left, started=started, read_only=read_only)


def take_over(repo: NippouRepository, *, current_key: tuple[str, str, str],
              worker: str, admin: bool = False) -> Gate:
    """残っている直を**引き継いだことにする**。断りは片付きません。

    引き継ぐのは「直せないまま次へ進む」宣言です。記録するのは
    **誰が・いつ・何を残したまま**の3つで、直ったことにはしません
    (`daily_header.dirty` は立ったままなので、数にも帯にも出続けます)。
    """
    left = left_behind(repo, current_key=current_key, admin=admin)
    taken = []
    for item in left:
        if item.taken_by == worker and item.taken:
            continue                  # 押し直し。同じ人なら書き換えない
        try:
            repo.record_handover(
                item.report_date, item.line, item.shift,
                taken_by=worker, findings=logic.summarize(item.problems))
            taken.append(item)
        except Exception:             # noqa: BLE001 - 入力は始めさせる
            # **書けなくても通します。** 記録は大事ですが、記録できない
            # ことを理由にラインを止めるほうが重い
            log.exception("引き継ぎを残せませんでした key=%s", item.key_text)
    _keep_in_history(repo, current_key=current_key, worker=worker, taken=taken)
    log.info("引き継ぎました: %s ← %s",
             "、".join(i.key_text for i in left), worker or "(名前なし)")
    return gate(repo, current_key=current_key, admin=admin)


def _keep_in_history(repo: NippouRepository, *, current_key: tuple[str, str, str],
                     worker: str, taken: list[Left]) -> None:
    """共有保存の履歴にも1行ずつ残す(**あとから表で見られるように**)。

    共有の T_共有保存履歴 へは、次に「共有へ保存」を押したときに写ります
    (まだ写していない行と同じ扱い)。書けなくても入力は始めさせます。
    """
    if not taken:
        return
    from . import push_history

    try:
        pressed = push_history.Pressed.now(repo, current_key, by=worker)
        push_history.record_handover(repo, pressed, taken)
    except Exception:                 # noqa: BLE001 - 履歴が書けないだけ
        log.exception("引き継ぎを共有保存の履歴に残せませんでした")


def notes(left) -> list[str]:
    """引き継ぎ済みのものを1行ずつ。**共有へ出るまで出し続ける帯。**"""
    found = [logic.taken_note(item) for item in left]
    return [text for text in found if text]


def refusal(gate_result: Optional[Gate]) -> str:
    """止めるなら断りの文、通してよければ空。**保存の関門が使います。**"""
    if gate_result is None or not gate_result.blocked:
        return ""
    return gate_result.message


#: 直すところを残したまま、この日数たった直は**入口の案内表示**で担当者に知らせる(v4.54.3)
#:     3日以上のエラー放置があった場合、案内表示での案内に切り替えてください
#:     (エラー内容ではなく、担当者に修正依頼を促す内容で良い)
OVERDUE_DAYS = 3
OVERDUE_FILE = "overdue_errors.json"


def overdue_path():
    from ..config import USER_CONFIG_PATH

    return USER_CONFIG_PATH.parent / OVERDUE_FILE


def overdue(left, today=None) -> list[dict]:
    """直すところがあり、報告日から `OVERDUE_DAYS` 日以上たった直。"""
    import re

    today = today or date.today()           # 時計はモジュールの `date`(試験の時計が効くように)
    out = []
    for item in left:
        if item.clean:
            continue
        m = re.search(r"(\d{4})\D+(\d{1,2})\D+(\d{1,2})", item.report_date)
        if not m:
            continue
        days = (today - _real_date(int(m.group(1)), int(m.group(2)), int(m.group(3)))).days
        if days >= OVERDUE_DAYS:
            out.append({"report_date": item.report_date, "line": item.line, "shift": item.shift,
                        "key_text": item.key_text, "workers": list(item.workers), "days": days})
    return out


def write_overdue(left, today=None) -> None:
    """入口(案内表示)が読む「放置の直」を書く(同じ PC の手元)。**何が起きても画面は止めない。**"""
    import json

    try:
        items = overdue(left, today)
        path = overdue_path()
        path.parent.mkdir(parents=True, exist_ok=True)
        body = json.dumps({"days": OVERDUE_DAYS, "items": items}, ensure_ascii=False, indent=1)
        if path.is_file() and path.read_text(encoding="utf-8") == body:
            return
        tmp = path.with_name(path.name + ".tmp")
        tmp.write_text(body, encoding="utf-8")
        tmp.replace(path)
    except Exception:                             # noqa: BLE001 - 案内が出ないだけ
        log.exception("放置の直を入口へ書けませんでした")


#: 1分の見張りから放置の直を書き直す間(秒)
OVERDUE_EVERY_SEC = 120.0
_overdue_at = 0.0


def refresh_overdue_if_due(repo, current_key, *, admin: bool = False, force: bool = False) -> None:
    """いまの直ではない未送信の直を数え直し、放置の直のファイルを書き直す(2分に1回)。"""
    import time

    from .. import work_context

    global _overdue_at
    now = time.monotonic()
    if not force and _overdue_at and now - _overdue_at < OVERDUE_EVERY_SEC:
        return
    _overdue_at = now
    if not work_context.terminal_line_decided():
        return
    write_overdue(left_behind(repo, current_key=current_key, admin=admin))
