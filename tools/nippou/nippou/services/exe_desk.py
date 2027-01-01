"""VC長さ計算と、梱包資材の重さ(GW)を、日報複合ツールの exe(Rust)に頼む(``docs/Rust移行台帳.md`` の 日4)

    exe    … 計算・早見表・マスタの作成と書き込み・ロットと受注を引く・計算の記録(CSV)・印刷画面
    ここ   … 読む場所と書く場所を設定から決める。管理者パスワードを確かめる(呼ぶ側)。画面の HTML を作る

頼まない・答えが無いときは None(呼んだ側が Python で計算する)。**マスタを書く頼みだけは、答えが無くても
Python で書き直さない**(exe が書いたあとかもしれない)。ただし GW の記録は、答えが無ければ Python がもう一度残す
(計算を2回したので2行になる。抜けるより良い)。
"""
from __future__ import annotations

from dataclasses import asdict
from typing import Any, Optional

from .. import follower, source_db
from ..config import SETTINGS
from ..logic import gw_autoselect

#: GW の答えを待つ上限。Access の資材マスタは cscript で2回読む(1回の上限が60秒)
GW_LIMIT_SEC = 150.0


def vc(what: str, body: dict[str, Any], *, write: bool = False) -> Optional[dict[str, Any]]:
    """VC の画面の頼みごと1つ。答えは ``status`` と ``body``。書く頼みが終わらなければ ``follower.ExeFailed``。"""
    from ..vc import db, masters

    if not follower.wanted():
        return None
    given = {"act": what, "body": body, "path": str(masters.master_path()), "copies": str(source_db.copy_dir()), "caches": follower.homes(masters.cache_path()),
             "who": list(db.who()), "edits": masters.edits()}
    if not write:
        return follower.ask("vc", **given)
    with db.writing_by_exe():
        return follower.order("vc", **given)


def _record(line: str, stamp: str) -> dict[str, Any]:
    from . import gw_record

    shared, who = gw_record.shared_folder(line), gw_record.who(line)
    return {"local": follower.homes(gw_record.local_folder()), "shared": str(shared) if shared else "", **who,
            "versions": gw_record.versions(stamp), "format": gw_record.record_format()}


def gw(what: str, body: dict[str, Any], *, line: str = "", stamp: str = "") -> Optional[dict[str, Any]]:
    """GW の画面の頼みごと1つ。答えは ``status`` と ``body``。``stamp`` は画面のファイルの印(計算の記録に残す)。"""
    from ..access_bridge import gw_master
    from . import gw_record

    if not follower.wanted() or not isinstance(body, dict):
        return None
    given: dict[str, Any] = {"act": what, "body": body, "copies": str(source_db.copy_dir()), "wait": gw_master.READ_RETRY_WAIT_SEC}
    if what in ("lot", "order"):
        given.update(lots=_texts(SETTINGS.gw_lot_master_paths), allocations=_texts(SETTINGS.gw_hiki_master_paths), orders=_texts(SETTINGS.gw_order_master_paths), table=SETTINGS.gw_shared_table_name)
        # 取引先の名前が入る表なので、exe には書かずに、いつもここから渡す
        given.update(rules=[asdict(r) for r in gw_autoselect.EXPORT_RULES], pet_customers=list(gw_autoselect.PET_CUSTOMERS), pet_specs=list(gw_autoselect.PET_PACK_SPECS))
    elif what != "records":
        material = SETTINGS.gw_material_master_path
        if SETTINGS.access_backend == "odbc" and material.suffix.lower() not in source_db.SUFFIXES:
            return None                                  # 社内で ODBC に切り替えた PC は、いままでどおり Python が読む
        given.update(material=str(material), material_table=SETTINGS.gw_material_master_table, vc_table=SETTINGS.gw_vc_master_table)
    if what in ("calculate", "print", "records"):
        given["record"] = _record(line, stamp)
    got = follower.ask("gw", wait_sec=GW_LIMIT_SEC, **given)
    if got is not None and "problems" in got:
        gw_record.take_problems(got["problems"])
    return got


def _texts(paths) -> list[str]:
    return [str(p) for p in paths]
