"""VC計算と GW計算の試験のための作り物(`tests/test_exe_nippou.py` が別のプロセスで動かす)

    python tests/_nippou_desk.py <2つ目の出力先(使わない)>

仕掛ロット・引当・受注(1つ目と2つ目)と、資材と VC の重さのマスタ。取引先は作り物の名前。
VC計算マスタは置かない(初めて開いたときに作る)。管理者パスワードは、試験だけのもの。
"""
from __future__ import annotations

import sqlite3
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OLD = Path(os.environ.get("ALLTOOLS_TEST_OLD_ROOT", "").strip() or ROOT)           # 前の版の Python で、前の版のデータを作る
sys.path[:0] = [str(ROOT), str(OLD / "tools" / "nippou")]
KEY = "ためしのかぎ-1"


def table(path: Path, name: str, rows: list[dict]) -> None:
    conn = sqlite3.connect(path)
    with conn:
        conn.execute(f'CREATE TABLE "{name}" ({", ".join(chr(34) + c + chr(34) for c in rows[0])})')
        conn.executemany(f'INSERT INTO "{name}" VALUES ({",".join("?" * len(rows[0]))})', [list(r.values()) for r in rows])
    conn.close()


def wip(place: Path) -> None:
    """仕掛ロット・引当・受注。"""
    from nippou import user_settings
    from nippou.config import KEY_WIP_DIR2, SETTINGS

    second = place / "二つ目の仕掛"
    second.mkdir()
    user_settings.save(KEY_WIP_DIR2, str(second))

    def lot(number: str, **more) -> dict:
        return {"ﾛｯﾄ番号": number, "ｵｰﾀﾞｰ番号": "J1", "検査番号": "", "製造材質": "A5052P", "製造調質": "H34", "製造板厚": 1.5, "製造板幅": 1000, "製造板丈": 2000, "用途ｺｰﾄﾞ": "H176", "設計_設備ｺｰｽ": "GCT-1", "取引先名": "得意1", "納入先名": "納入1", "送り先名": "",
                "用途名": "", "梱包_合紙": "", "鋳造番号": "", "製品単重": 8.1, "BOX最終実績_板厚": 1.5, "BOX最終実績_板幅": 1000, "BOX最終実績_板丈": 2000, "BOX最終実績_枚本数": 100, "BOX実績_板厚": None, "BOX実績_板幅": None, "BOX実績_板丈": None, "BOX実績_枚本数": None,
                "BOX設計_板厚": None, "BOX設計_板幅": None, "BOX設計_板丈": None, "BOX設計_枚本数": None, **more}

    def order(number: str, **more) -> dict:
        return {"受注番号": number, "VC_表": "V1", "VC_裏": "", "合紙": "1", "製品単重": 8.1, "取引先名称": "得意1", "納入先名称": "納入1", "送り先名称": "", "包装仕様NO": "7P0106", "EX_輸出区分": "", **more}

    def piece(number: str, to: str) -> dict:
        return {"ﾛｯﾄ番号": number, "受注番号": to, "引当番号": "1", "引当数量": 10, "引当調整NO": ""}

    lots, allocations, orders = SETTINGS.gw_lot_master_path, SETTINGS.gw_hiki_master_path, SETTINGS.gw_order_master_path
    name = SETTINGS.gw_shared_table_name
    table(lots, name, [lot("A000001"), lot("A000002")])
    table(allocations, name, [piece("A000001", "J1"), piece("A000002", "J1"), piece("A000002", "J2")])
    table(orders, name, [order("J1"), order("J2", VC_表="", 包装仕様NO="1P0001")])
    table(second / lots.name, name, [lot("B000001", BOX最終実績_板幅=None)])


def main() -> int:
    from nippou import admin_password, user_settings
    from nippou.config import KEY_ADMIN_PASSWORD, KEY_REPORT_OUT_DIR, KEY_TERMINAL_LINE, SETTINGS

    place = Path(sys.argv[1]).parent
    user_settings.save(KEY_TERMINAL_LINE, "HVC")
    user_settings.save(KEY_REPORT_OUT_DIR, str(place / "一つ目"))
    user_settings.save(KEY_ADMIN_PASSWORD, admin_password.hashed(KEY))
    wip(place)
    SETTINGS.gw_material_master_path.unlink(missing_ok=True)
    table(SETTINGS.gw_material_master_path, SETTINGS.gw_material_master_table,
          [{"番号": n, "梱包資材名": m, "単位質量": 0.5, "係数": 1.05} for n, m in enumerate(("ダンプレート", "外装紙", "合紙", "帯鉄シール無", "帯鉄シール有", "PETバンド", "ポリシート", "縦バンドアングル", "ハードボード"))])
    table(SETTINGS.gw_material_master_path, SETTINGS.gw_vc_master_table, [{"品名": "V1", "単位質量": 0.06, "係数": 1}])
    print(SETTINGS.sqlite_path)
    return 0


if __name__ == "__main__":
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8")
    raise SystemExit(main())
