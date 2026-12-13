"""GW計算フォーム(梱包資材重量計算)用のマスタ参照。

VBAの ``寸法表示``（LotNo検索、標準モジュール~7868行）/ ``VC選択``
（~8868行）/ ``合紙選択``（~8959行）は、Excelブックにキャッシュした
"LOT一覧"/"VC一覧" シートと Access "SIKAHIKI.accdb"（引当）を
突き合わせていた。ここではそのキャッシュ役を SQLite ではなく
毎回 Access への直接問い合わせ（``access_bridge.importer``）に置き換え、
"LOT一覧" = ``SIKALOT.accdb``、"VC一覧" = ``SIKAODR.accdb`` の
「仕掛」テーブルを直接検索する。

いずれも参照専用（読み取りのみ）で、③反映(Push)の対象には含まれない。

資材重量マスタ・VC重量マスタ（``梱包資材マスタ.accdb``）は提出データで
実カラム構成を確認済み: 資材重量=[管理番号/梱包資材名/単位質量/係数/単位/
単位量/備考]、VC重量=[管理番号/品名/単位質量/係数/単位/単位量/更新日]。
``GetUnitMassAndCoefficient`` と同じ「単位質量×係数」の考え方をVC重量側
にも適用している（詳細は :func:`lookup_vc_rate`）。同ファイルには
班員名簿テーブルも同居しており、人員フォームの ``access_bridge.staff_master``
から参照する。
"""
from __future__ import annotations

import re
from dataclasses import dataclass
from datetime import datetime
from pathlib import Path
import time
from typing import Optional

from .. import source_db
from ..config import SETTINGS
from ..logging_setup import get_logger
from ..logic import g_course
from ..logic.gw_calculation import ZERO_RATE, MaterialRate
from . import script_gen
from .importer import import_table
from .runner import ScriptRunner

_logger = get_logger("access_bridge.gw_master")


def _to_float(value: Optional[str]) -> float:
    try:
        return float((value or "").strip())
    except ValueError:
        return 0.0


@dataclass
class LotInfo:
    """port of ``寸法表示`` が LOT一覧(=SIKALOT の「仕掛」)から拾う項目。

    日報入力の ``SQLiteLot検索`` も同じ表を読みますが、拾う列が少し多い
    (用途名・BOX最終実績_枚本数と寸法・梱包_合紙・鋳造番号)。**同じ表を2か所から
    別々に読まない**ので、ここに足しています ── 足りない列は空で返る
    だけなので、GW計算側の呼び出しは変わりません。
    """

    lot_no: str
    order_no: str
    inspection_no: str
    material: str  # 製造材質
    temper: str  # 製造調質
    thickness_mm: float  # 製造板厚
    width_mm: float  # 製造板幅
    length_mm: float  # 製造板丈
    usage_code: str  # 用途ｺｰﾄﾞ
    course: str  # 設計_設備ｺｰｽ
    customer: str  # 取引先名
    delivery: str  # 納入先名
    sender: str  # 送り先名
    # --- 日報入力(`SQLiteLot検索`)が使う分 -------------------------
    usage_name: str = ""       # 用途名
    #: 検入枚数(KEN)。**BOX最終実績_枚本数**(そのロットの最終工程の実績 ── v4.16.0)。
    #: 空・0 なら BOX実績_枚本数(`_box_final`)
    box_sheets: str = ""
    interleaf_flag: str = ""   # 梱包_合紙("1" なら有)
    cast_no: str = ""          # 鋳造番号
    #: BOX最終実績_板厚・板幅・板丈(v4.16.0)。BOXコースの寸法(`size_for_report`)
    box_thickness_mm: float = 0.0
    box_width_mm: float = 0.0
    box_length_mm: float = 0.0
    #: BOX の寸法をどこから取ったか(画面の一言に出す)。既定は BOX最終実績。
    #: 1つ目の SIKALOT に BOX最終実績が無く、**2つ目の SIKALOT の BOX設計**を使ったら
    #: `BOX_DESIGN_SECOND`(v4.25.0)
    box_source: str = ""
    #: SIKALOT の製品単重。**SIKAHIKI に引当が無いときだけ**単重に使う(受注が分からないので
    #: SIKAODR の製品単重を引けない ── `services/lot_lookup`)
    unit_weight: str = ""

    @property
    def box_course(self) -> str:
        """設計_設備ｺｰｽ に含まれる Gコース(GCT / GFS / GSS)。無ければ空。"""
        return g_course.find_course(self.course)

    @property
    def is_box(self) -> bool:
        return bool(self.box_course)

    def product_size(self) -> tuple[float, float, float]:
        """製品の寸法(厚・幅・丈)。**Gコースなら BOX最終実績の寸法**(v4.16.0)。

            設計_設備ｺｰｽに GCT / GFS / GSS のどれかが含まれていた場合
            BOX最終実績_板厚、BOX最終実績_板幅、BOX最終実績_板丈 が寸法になるように
            GWも同様にしてください(v4.17.0)

        日報の製品寸法・GW計算・包装仕様の注意が同じ寸法を見ます。BOX最終実績が
        3つとも 0 なら製造の寸法のまま(`logic/g_course`)。
        """
        return g_course.product_size(self)


@dataclass
class Allocation:
    """引当1件(SIKAHIKI の「仕掛」)。

    **ロット番号から受注番号を知る道はここしかありません。** VBA
    `SQLiteLot検索` は同じロット番号で最初に見つかった1件だけを黙って
    使っていましたが、実際には1つのロットに複数の引当が付きます
    (別の受注へ分けて出す)。どれを使うかで VC も単重も合紙も変わるので、
    複数あるときは選ばせます(`logic/lot_fill` の説明)。
    """

    lot_no: str
    order_no: str        # 受注番号
    hiki_no: str = ""    # 引当番号(8桁。数値にすると指数表記になるので文字列)
    quantity: str = ""   # 引当数量
    adjust_no: str = ""  # 引当調整NO

    @property
    def label(self) -> str:
        """選ぶときに出す1行。**番号だけでは選べない**ので数量も並べる。"""
        amount = self.adjust_no or self.quantity or "全量"
        return f"引当 {self.hiki_no} / 受注 {self.order_no} / {amount}"


@dataclass
class OrderInfo:
    """port of ``VC選択``/``合紙選択``/``寸法表示`` が VC一覧
    (=SIKAODR の「仕掛」)から拾う項目。"""

    order_no: str
    vc_front: str  # VC_表
    vc_back: str  # VC_裏
    has_interleaf: bool  # 合紙 (VBAでは "1" のとき True)
    unit_weight_kg: float  # 製品単重
    customer: str  # 取引先名称
    delivery: str  # 納入先名称
    sender: str  # 送り先名称
    # 包装仕様NO。``バンド選択`` が "7P0106" を PETバンド+縦1本に、
    # ``CommandButton2_Click`` が同じ番号をEX2方向チェックの例外にする。
    # **どちらもこの1列で決まる**ので、取れないと自動選択が効かなくなる
    pack_spec_no: str = ""
    # 合紙の生値("1" なら使う)。判定は `logic/gw_autoselect.select_interleaf`
    interleaf_flag: str = ""
    # EX_輸出区分。**輸出かどうかがここで決まる**ので、日報の etc 欄の
    # 「EX」を自動で立てるのに使う(`logic/etc_marks`)
    export_flag: str = ""


#: BOX最終実績の寸法に切り替える設計_設備ｺｰｽ(部分一致)。**決めているのは
#: `logic/g_course.COURSES`**(外注の印・python-web-tools と同じ3つ)
BOX_COURSES: tuple[str, ...] = g_course.COURSES


#: BOX の寸法を2つ目の SIKALOT の BOX設計から取った印(`LotInfo.box_source`)
BOX_DESIGN_SECOND = "BOX設計(2つ目)"
BOX_DIMENSIONS: tuple[str, ...] = ("板厚", "板幅", "板丈")


def _box_dims(row: dict, prefix: str) -> Optional[tuple[str, str, str]]:
    """{prefix}_板厚・板幅・板丈。**3つとも空・0 なら None**(データが無い)。"""
    values = tuple(str(row.get(f"{prefix}_{name}", "") or "").strip() for name in BOX_DIMENSIONS)
    return values if any(_to_float(v) != 0 for v in values) else None  # type: ignore[return-value]


def _box_final(row: dict, name: str) -> str:
    """BOX最終実績_{name}。空・0(列が無い古い写し・最終工程がまだ無い)なら BOX実績_{name}。

    1件検索が読むのはロットの先頭行で、BOX実績_* はたいてい1工程目(鋳塊1本の「1」)。
    **最終実績**がそのロットの本当の枚数・寸法です(python-web-tools と同じ読み方)。
    """
    final = str(row.get(f"BOX最終実績_{name}", "") or "").strip()
    if final and _to_float(final) != 0:
        return final
    return str(row.get(f"BOX実績_{name}", "") or "").strip()


#: 第1パスが**一時的に**読めない(アクセス拒否・届かない・使用中)ときに読み直す回数と間(v4.54.1)
#:     第1パスが読めない時の判定は? すぐ第2パスに行くことは問題と考えている → 案A
READ_RETRY = 3
READ_RETRY_WAIT_SEC = 0.5

import contextvars as _cv
from contextlib import contextmanager as _contextmanager

#: 第1パスを読めずに第2パスの値を使ったときの一言(`collect_fallbacks` の中だけ集める)
_FALLBACKS: "_cv.ContextVar[Optional[list[str]]]" = _cv.ContextVar("wip_fallbacks", default=None)


@_contextmanager
def collect_fallbacks():
    """この中で引いたもののうち、**第1パスを読めずに第2パスの値を使った**ものの一言を集める。"""
    notes: list[str] = []
    token = _FALLBACKS.set(notes)
    try:
        yield notes
    finally:
        _FALLBACKS.reset(token)


def _note_fallback(text: str) -> None:
    notes = _FALLBACKS.get()
    if notes is not None and text not in notes:
        notes.append(text)


def _confirmed_missing(path: Path) -> bool:
    """そのファイルが**確かめたうえで無い**か(届かない・読めないは False)。"""
    from ..db.connection import file_state

    try:
        return not file_state(path)
    except Exception:                             # noqa: BLE001 - 確かめられない = 無いとは言わない
        return False


def _read_once(path: Path, sql_filter: str, runner, tables):
    names = tables or (SETTINGS.gw_shared_table_name,)
    result = None
    for n, table in enumerate(names):
        last = n + 1 >= len(names)
        extra = {} if last else {"missing_ok": True}
        result = import_table(path, table, sql_filter=sql_filter, runner=runner, **extra)
        if result.success or last or not _no_such_table(result.error):
            break
    return result


def _search_wip(paths: list[Path], sql_filter: str, runner: Optional[ScriptRunner],
                label: str, keep=None) -> list[dict]:
    """`_search_wip_at` の行だけ。"""
    return _search_wip_at(paths, sql_filter, runner, label, keep)[0]


def _search_wip_at(paths: list[Path], sql_filter: str, runner: Optional[ScriptRunner],
                   label: str, keep=None, first_no: int = 1,
                   tables: Optional[tuple[str, ...]] = None) -> tuple[list[dict], int]:
    """仕掛のファイルを**1つ目 → 2つ目**の順に引く(v4.23.0)。最初に見つかった行を返す。

    次へ進むのは:
      - ファイルが無い・読めない
      - ファイルはあるが、探すもの(ロット・引当・受注)が無い
    2つ目を決めていなければ1つ目だけ(これまでどおり)。`keep` は使える行だけに絞る
    (引当なら受注番号のある行)。絞って空なら「無い」とみなして次へ。

    「読めない」には、無い・壊れている・0 バイト・中に「仕掛」の表が無い、が入る(どれも
    読む側が失敗を返す)。中身が空(表はあるが行が無い)は「無い」と同じで次へ。
    返すのは (行, 何番目の置き場所で見つけたか)。見つからなければ ([], -1)。

    **sqlite3 だけを読みます**(`config._pick_wip_source`)。渡された名前が Access(.accdb)でも
    同じ名前の .sqlite3 を読み、Access の道へは行きません。

    **どの置き場所も読めなかったら `WipUnreadable`**(「SIKALOT.sqlite3 がありません」など)。
    前は、ファイルが無い・届かないのを「読めた、ロットが無い」と数えていたので、日報入力が
    「SIKALOT に ロット … がありません」と言っていました。1つでも読めた置き場所があれば、
    これまでどおり「無い」(第2パスは1つ目に無いときの控えなので)。
    """
    from ..config import _pick_wip_source

    problems: list[str] = []
    answered = False
    for index, path in enumerate(paths):
        if path.suffix.lower() not in source_db.SUFFIXES:
            path = _pick_wip_source(path.parent, path.name)
        # **2つ目以降があるときは、読めなくてもすぐ次へ行かない**(v4.54.1)。一瞬のアクセス拒否・
        # 届かない・使用中で古い控えに切り替わらないよう、少し待って読み直す。
        # 「確かめたうえで無い」ファイルと「表が無い」は読み直しても同じなので待たない
        tries = READ_RETRY if index + 1 < len(paths) else 1
        result = None
        error: object = None
        for attempt in range(1, tries + 1):
            try:
                result = _read_once(path, sql_filter, runner, tables)
                error = None if result.success else result.error
            except Exception as exc:              # noqa: BLE001 - 読み直す・次の置き場所を見る
                result, error = None, exc
            if error is None or _no_such_table(error) or attempt == tries or _confirmed_missing(path):
                break
            _logger.warning("%s: %dつ目 %s を読めませんでした(%d回目)。%.1f秒おいて読み直します: %s",
                            label, index + first_no, path, attempt, READ_RETRY_WAIT_SEC, error)
            time.sleep(READ_RETRY_WAIT_SEC)
        if error is not None:
            _logger.warning("%sで読めませんでした(%dつ目 %s): %s", label, index + first_no, path, error)
            problems.append(_unread_text(path, error))
            continue
        answered = True
        rows = keep(result.rows) if keep else list(result.rows)
        if rows:
            if index > 0:
                _logger.info("%s: 1つ目に無かったので %dつ目で見つけました(%s)",
                             label, index + 1, path)
                if problems:
                    # **第1パスを読めずに第2パスの値を使った**(案A)。画面に出す・記録に残す
                    note = (f"第1パスの {paths[0].name} を読めなかったので、第2パス({path})の値です"
                            f"(古いかもしれません): {problems[0]}")
                    _logger.warning("%s: %s", label, note)
                    _note_fallback(note)
            return rows, index
    if problems and not answered:
        # どの置き場所でも読めなかった。**「無い」とは言わない**(呼ぶ側が「読めません」と出す)
        raise WipUnreadable(" / ".join(problems))
    return [], -1


def _no_such_table(error: object) -> bool:
    """取り込みの失敗が「その表が無い」か(sqlite3 の no such table)。"""
    text = str(getattr(error, "message", "") or error or "")
    return "no such table" in text.lower()


#: コイル割り数を読む表。**「仕掛」が無ければ「実績」**(v4.45.x。実績_LS4.sqlite3 は表が「実績」で、
#: 「no such table: 仕掛」で読めなかった ── なぜなぜ E1104-1404-C7X)
COIL_TABLES: tuple[str, ...] = ("仕掛", "実績")


class WipUnreadable(RuntimeError):
    """仕掛のファイル(sqlite3)を**どの置き場所でも読めなかった**。「ロットが無い」とは別。"""


def _unread_text(path: Path, error: object) -> str:
    """「SIKALOT.sqlite3 がありません(道)」/「SIKALOT.sqlite3 を読めません: 理由」。"""
    detail = str(getattr(error, "message", "") or error or "")
    if "見つかりません" in detail:
        # **「無い」は、置き場所に届いて一覧が取れ、そこに無いときだけ**(`file_state`)。
        # Windows は届かない共有も「見つかりません」になるので、ここで確かめ分ける
        from ..db.connection import SharedUnreadable, file_state

        try:
            if not file_state(path):
                return f"{path.name} がありません({path})"
        except SharedUnreadable as exc:
            return f"{path.name} を読めません: {exc}"
    return f"{path.name} を読めません({path}): {detail}"


def _paths(master_path: Optional[Path], default: list[Path]) -> list[Path]:
    """渡されたファイルがあればそれだけ、無ければ設定の順(1つ目 → 2つ目)。"""
    return [master_path] if master_path else list(default)


def search_lot(
    lot_no: str,
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
) -> Optional[LotInfo]:
    """port of ``寸法表示()`` のロット検索部分。該当なしなら ``None``
    （VBAの ``fL = False`` → "Text.データなし　手入力よろしく" 警告に相当、
    警告表示自体は呼び出し元のUI層が行う）。"""
    sql_filter = f"[ﾛｯﾄ番号]={script_gen.sql_literal(lot_no, 'TEXT')}"
    paths = _paths(master_path, SETTINGS.gw_lot_master_paths)
    rows, found_at = _search_wip_at(paths, sql_filter, runner, f"LotNo検索 lot_no={lot_no}")
    if not rows:
        return None

    row = rows[0]
    box, box_source = _box_size(row, found_at, paths, sql_filter, runner, lot_no)
    return LotInfo(
        lot_no=row.get("ﾛｯﾄ番号", ""),
        order_no=row.get("ｵｰﾀﾞｰ番号", ""),
        inspection_no=row.get("検査番号", ""),
        material=row.get("製造材質", ""),
        temper=row.get("製造調質", ""),
        thickness_mm=_to_float(row.get("製造板厚")),
        width_mm=_to_float(row.get("製造板幅")),
        length_mm=_to_float(row.get("製造板丈")),
        usage_code=row.get("用途ｺｰﾄﾞ", ""),
        course=row.get("設計_設備ｺｰｽ", ""),
        customer=row.get("取引先名", ""),
        delivery=row.get("納入先名", ""),
        sender=row.get("送り先名", ""),
        usage_name=row.get("用途名", ""),
        box_sheets=_box_final(row, "枚本数"),
        interleaf_flag=row.get("梱包_合紙", ""),
        cast_no=row.get("鋳造番号", ""),
        box_thickness_mm=_to_float(box[0]),
        box_width_mm=_to_float(box[1]),
        box_length_mm=_to_float(box[2]),
        box_source=box_source,
        unit_weight=str(row.get("製品単重", "") or "").strip(),
    )


def _box_size(row: dict, found_at: int, paths: list[Path], sql_filter: str,
              runner: Optional[ScriptRunner], lot_no: str) -> tuple[tuple[str, str, str], str]:
    """BOX の寸法(厚・幅・丈)と、どこから取ったか(v4.25.0)。

        1つ目のSIKALOT でBOX最終実績_板厚・板幅・板丈のデータがなかった場合
        2つ目で見るSIKALOTのBOX最終実績のかわりに BOX設計_板厚・板幅・板丈 をみる

    1. 1つ目で見つけた行に BOX最終実績(3つのどれか)があれば、それ
    2. 無ければ(1つ目に行が無かったときも)、**2つ目の SIKALOT の BOX設計**
       (2つ目で見つけた行ならその行、1つ目で見つけたなら2つ目を同じロットで引く)
    3. それも無ければ、見つけた行の BOX最終実績 → BOX実績(これまでどおり `_box_final`)
    2つ目を決めていなければ 1 と 3 だけ(これまでどおり)。
    """
    if found_at == 0:
        final = _box_dims(row, "BOX最終実績")
        if final is not None:
            return final, ""
    design_row: Optional[dict] = None
    if found_at > 0:
        design_row = row
    elif len(paths) > 1:
        try:
            second, _ = _search_wip_at(paths[1:], sql_filter, runner,
                                       f"BOX設計の検索 lot_no={lot_no}", first_no=2)
        except Exception as exc:                  # noqa: BLE001 - 寸法の補いが無いだけ
            _logger.warning("2つ目の SIKALOT を読めませんでした(BOX設計) lot_no=%s: %s", lot_no, exc)
            second = []
        design_row = second[0] if second else None
    if design_row is not None:
        design = _box_dims(design_row, "BOX設計")
        if design is not None:
            _logger.info("BOX最終実績が無いので、2つ目の SIKALOT の BOX設計の寸法を使います lot_no=%s",
                         lot_no)
            return design, BOX_DESIGN_SECOND
    return tuple(_box_final(row, name) for name in BOX_DIMENSIONS), ""  # type: ignore[return-value]


def search_allocations(
    lot_no: str,
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
) -> list[Allocation]:
    """そのロットの引当を**全部**返す(SIKAHIKI の「仕掛」)。

    VBA `SQLiteLot検索` は `SQLiteFindRow` で**最初の1件**しか見ずに
    受注番号を決めていました。1つのロットが複数の受注に引き当てられて
    いると、そこで拾った受注の VC・単重・合紙が、実際に梱包する相手と
    食い違います ── 押した人には見分けが付きません。

    ここは全部返し、**どれを使うかは呼び出し側(画面)が決めます。**
    1件しか無ければ選ばせる意味も無いので、そのまま使います。

    並びは引当番号の昇順。全件8桁固定なので、文字列のままでも数値順と
    一致します(python-web-tools `lot_service._load_hiki` と同じ理由)。
    """
    sql_filter = f"[ﾛｯﾄ番号]={script_gen.sql_literal(lot_no, 'TEXT')}"
    # 受注番号の無い行は選ばせても意味が無い(そこから先へ進めない)。**そういう行しか
    # 無ければ「引当が無い」とみなして2つ目を見る**
    rows = _search_wip(_paths(master_path, SETTINGS.gw_hiki_master_paths), sql_filter,
                       runner, f"引当の検索 lot_no={lot_no}",
                       keep=lambda rows: [r for r in rows if (r.get("受注番号", "") or "").strip()])

    found = [
        Allocation(
            lot_no=row.get("ﾛｯﾄ番号", ""),
            order_no=(row.get("受注番号", "") or "").strip(),
            hiki_no=(row.get("引当番号", "") or "").strip(),
            quantity=(row.get("引当数量", "") or "").strip(),
            adjust_no=(row.get("引当調整NO", "") or "").strip(),
        )
        for row in rows
    ]
    return sorted(found, key=lambda a: a.hiki_no)


def search_order(
    order_no: str,
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
) -> Optional[OrderInfo]:
    """port of ``VC選択``/``合紙選択``/``寸法表示`` のオーダー検索部分。"""
    sql_filter = f"[受注番号]={script_gen.sql_literal(order_no, 'TEXT')}"
    rows = _search_wip(_paths(master_path, SETTINGS.gw_order_master_paths), sql_filter,
                       runner, f"オーダーNo検索 order_no={order_no}")
    if not rows:
        return None

    row = rows[0]
    return OrderInfo(
        order_no=row.get("受注番号", ""),
        vc_front=row.get("VC_表", ""),
        vc_back=row.get("VC_裏", ""),
        has_interleaf=row.get("合紙", "").strip() == "1",
        unit_weight_kg=_to_float(row.get("製品単重")),
        customer=row.get("取引先名称", ""),
        delivery=row.get("納入先名称", ""),
        sender=row.get("送り先名称", ""),
        pack_spec_no=row.get("包装仕様NO", ""),
        interleaf_flag=row.get("合紙", ""),
        export_flag=row.get("EX_輸出区分", ""),
    )


@dataclass
class CoilSplit:
    """コイルの割り数。名前が LS4LOT なら `当工程設計_縦割数` / `横割数`、そうでなければ
    `BOX設計_縦割数` / `横割数`(今の年月の行。`search_coil_split`)。

    紙の印刷範囲のさらに外(AR列・AS列)に出る2つです。VBA も
    `OthersT` の5番目・6番目としてここから入れていました。
    """

    lot_no: str = ""
    vertical: str = ""      # 当工程設計_縦割数(BOX設計_縦割数)→ コイル縦割(others5)
    horizontal: str = ""    # 当工程設計_横割数(BOX設計_横割数)→ コイル横縦割(others6)


def search_coil_split(
    lot_no: str,
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
    now: Optional[datetime] = None,
) -> Optional[CoilSplit]:
    """port of ``SQLiteLot検索`` のコイル縦横。該当なしなら ``None``。

    **機側・NS1 のときだけ呼びます**(コイル形状。VBA は AIM も入れていたが
    v4.21.0 で外した ── `logic/lot_fill.COIL_SPLIT_LINES`)。ほかのラインは
    コイルを扱わないので、引く意味がありません。

    **読むファイルの名前で、見る列を変えます**(v4.40.1。`docs/仕掛ファイルとカラム.md`):

        名前が LS4LOT        ﾛｯﾄ番号 で引き、当工程設計_縦割数 / 当工程設計_横割数
        名前が LS4LOT でない  ﾛｯﾄ番号 で引き、BOX実績_作業開始_日付 が**今の年月**
                             (2026-10-21 00:01:56 なら 2026-10)の行だけを拾い、
                             BOX設計_縦割数(= 当工程設計_縦割数)/ BOX設計_横割数(= 当工程設計_横割数)

    置き場所ごとに名前を見ます(第1パス → 第2パス → 前の置き場所。どこかで見つかればそこで終わり)。
    今の年月の行が無いファイルは「無い」とみなして次を見ます。

    VBA はこのファイルだけ `SimpleArr`(=Access のまま)で読んでいました
    が、ほかの参照と同じく **sqlite3 として扱います**(Access の名前なら手元へ写してから)。

    **読めなくても例外にしません。** 縦横が空になるだけで、日報の入力
    そのものは続けられます(VBA も `GoTo skipCoilErr` で続けていました)。
    """
    sql_filter = f"[ﾛｯﾄ番号]={script_gen.sql_literal(lot_no, 'TEXT')}"
    paths = _paths(master_path, SETTINGS.gw_coil_master_paths)
    month = (now or datetime.now()).strftime("%Y-%m")
    for index, path in enumerate(paths):
        named_ls4lot = is_ls4lot_name(path)
        keep = None if named_ls4lot else (
            lambda rows: [r for r in rows if year_month(r.get(COIL_DATE_COLUMN)) == month])
        try:
            rows, _ = _search_wip_at([path], sql_filter, runner, f"コイル縦横 lot_no={lot_no}",
                                     keep=keep, first_no=index + 1, tables=COIL_TABLES)
        except Exception:                         # noqa: BLE001 - 入力は止めない・次を見る
            _logger.exception("コイル割り数を読めませんでした(%dつ目 %s) lot_no=%s",
                              index + 1, path, lot_no)
            continue
        if not rows:
            continue
        if named_ls4lot:
            # VBA は**最後にあたった行**を採っていた(ループで上書き)。実データでは1ロット1行
            row = rows[-1]
            vertical, horizontal = COIL_COLUMNS_LS4LOT
        else:
            # 今の年月の行が複数なら、作業開始がいちばん新しい行
            row = max(rows, key=lambda r: _sortable_date(r.get(COIL_DATE_COLUMN)))
            vertical, horizontal = COIL_COLUMNS_OTHER
        return CoilSplit(
            lot_no=row.get("ﾛｯﾄ番号", ""),
            vertical=str(row.get(vertical, "") or "").strip(),
            horizontal=str(row.get(horizontal, "") or "").strip())
    # VBA も `DebugLog("LS4LOTヒットなし")` を残して続けていた
    _logger.info("コイル割り数にヒットなし lot_no=%s(今の年月 %s)", lot_no, month)
    return None


#: 名前が LS4LOT のファイルで読む列(縦割・横割)
COIL_COLUMNS_LS4LOT: tuple[str, str] = ("当工程設計_縦割数", "当工程設計_横割数")
#: 名前が LS4LOT でないファイルで読む列(縦割・横割)。BOX設計_縦割数 = 当工程設計_縦割数、
#: BOX設計_横割数 = 当工程設計_横割数
COIL_COLUMNS_OTHER: tuple[str, str] = ("BOX設計_縦割数", "BOX設計_横割数")
#: 名前が LS4LOT でないとき、今の年月の行だけに絞る列(`2026-10-21 00:01:56` の形)
COIL_DATE_COLUMN = "BOX実績_作業開始_日付"
#: 「名前が LS4LOT」の名前(拡張子を除く。大文字小文字は見ない)
COIL_LS4LOT_STEM = "LS4LOT"


def is_ls4lot_name(path: Path) -> bool:
    """そのファイルの名前が LS4LOT か(`LS4LOT.sqlite3` / `LS4LOT.accdb` など)。"""
    return Path(path).stem.casefold() == COIL_LS4LOT_STEM.casefold()


_YEAR_MONTH = re.compile(r"^\s*(\d{4})[-/.](\d{1,2})")


def year_month(value: object) -> str:
    """`2026-10-21 00:01:56` → `2026-10`。`2026/10/21` も同じ。読めなければ空。"""
    found = _YEAR_MONTH.match(str(value or ""))
    return f"{found.group(1)}-{int(found.group(2)):02d}" if found else ""


def _sortable_date(value: object) -> str:
    """並べるための日時の字(`/` を `-` に、月日を2桁に)。"""
    text = str(value or "").strip().replace("/", "-")
    found = re.match(r"^(\d{4})-(\d{1,2})-(\d{1,2})(.*)$", text)
    if not found:
        return text
    return f"{found.group(1)}-{int(found.group(2)):02d}-{int(found.group(3)):02d}{found.group(4)}"


def lookup_material_rate(rows: list[dict], material_name: str) -> MaterialRate:
    """port of ``GetUnitMassAndCoefficient``: 資材重量マスタの行一覧から
    ``梱包資材名`` が一致する行の単位質量・係数を返す。一致しなければ
    :data:`ZERO_RATE`（VBAの ``Array("", "")`` に相当、未登録として扱う）。"""
    for row in rows:
        if row.get("梱包資材名") == material_name:
            return MaterialRate(unit_mass=_to_float(row.get("単位質量")), coefficient=_to_float(row.get("係数")))
    return ZERO_RATE


def load_material_rate_rows(
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
) -> list[dict]:
    """資材重量マスタの全行を取得する。件数は少ない想定のためフィルタなし。"""
    master_path = master_path or SETTINGS.gw_material_master_path
    result = import_table(master_path, SETTINGS.gw_material_master_table, runner=runner)
    if not result.success:
        _logger.warning("資材重量マスタの取得に失敗しました error=%s", result.error)
        return []
    return result.rows


def lookup_vc_rate(rows: list[dict], product_name: str) -> MaterialRate:
    """VC重量マスタから品名一致行の単位質量・係数を返す
    （``資材重量`` マスタと同じ列構成: 品名/単位質量/係数）。"""
    for row in rows:
        if row.get("品名") == product_name:
            return MaterialRate(unit_mass=_to_float(row.get("単位質量")), coefficient=_to_float(row.get("係数")))
    return ZERO_RATE


def load_vc_rate_rows(
    master_path: Optional[Path] = None,
    runner: Optional[ScriptRunner] = None,
) -> list[dict]:
    master_path = master_path or SETTINGS.gw_material_master_path
    result = import_table(master_path, SETTINGS.gw_vc_master_table, runner=runner)
    if not result.success:
        _logger.warning("VC重量マスタの取得に失敗しました error=%s", result.error)
        return []
    return result.rows


def list_vc_product_names(rows: list[dict]) -> list[str]:
    """port of ``VCCombo設定``: ComboBox1/2 に積む品名一覧。"""
    names = [row.get("品名", "") for row in rows]
    return [n for n in names if n]
