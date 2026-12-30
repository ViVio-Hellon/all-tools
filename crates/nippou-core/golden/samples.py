"""作り物の見本 ── 名前も納入先もロットも、全部この場で作った字です

実物のブックは作業者名・納入先が入っているので、リポジトリには入れません。同じ座標に
同じ形の値を置いたブックをここで組み立てて `cases/<名前>/input/` に置きます。
`tests/test_golden.py` が「置いてあるブック = ここの定義」を確かめるので、**実物が紛れると落ちます。**

セルの値の書き方:
    "文字"            共有文字列(Excel がふつうに保存する形)
    N("1188.9")       数のセル(文字列は xlsx に入っている字そのまま)
    Inline("字")      セルに直に入った文字列
    Formula("字")     式の結果の文字
    Error("#REF!")    エラー値
    Raw(' t="s"/>')   セルの書き方そのもの(壊れたセル)
`ruby={"E2": "ヨミ"}` でふりがなが付きます。
"""
from __future__ import annotations

import io
import re
import zipfile
from dataclasses import dataclass, field
from xml.sax.saxutils import escape

_MAIN = "http://schemas.openxmlformats.org/spreadsheetml/2006/main"
_REL = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
_PKG = "http://schemas.openxmlformats.org/package/2006/relationships"
_HEAD = '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>\n'


class N(str):
    """数のセル。"""


class Inline(str):
    """セルに直に入った文字列。"""


class Formula(str):
    """式の結果の文字。"""


class Error(str):
    """エラー値。"""


class Raw(str):
    """`<c r="…"` の続きをそのまま(壊れたセルなど)。"""


@dataclass
class Sheet:
    name: str
    cells: dict
    ruby: dict = field(default_factory=dict)


def _order(ref: str) -> tuple:
    letters, digits = re.fullmatch(r"([A-Z]+)(\d+)", ref).groups()
    return int(digits), len(letters), letters


def book_parts(sheets: list[Sheet]) -> dict[str, bytes]:
    """xlsx の中身(道 → バイト列)。"""
    strings: list[str] = []
    parts: dict[str, bytes] = {}
    for index, sheet in enumerate(sheets, start=1):
        rows: dict[int, list[str]] = {}
        for ref in sorted(sheet.cells, key=_order):
            value = sheet.cells[ref]
            text = f'<t xml:space="preserve">{escape(value)}</t>'
            if ref in sheet.ruby:
                text += f'<rPh sb="0" eb="{len(value)}"><t>{escape(sheet.ruby[ref])}</t></rPh><phoneticPr fontId="1"/>'
            if isinstance(value, N):
                cell = f'<c r="{ref}"><v>{value}</v></c>'
            elif isinstance(value, Raw):
                cell = f'<c r="{ref}"{value}'
            elif isinstance(value, Inline):
                cell = f'<c r="{ref}" t="inlineStr"><is>{text}</is></c>'
            elif isinstance(value, Formula):
                cell = f'<c r="{ref}" t="str"><f>A1</f><v>{escape(value)}</v></c>'
            elif isinstance(value, Error):
                cell = f'<c r="{ref}" t="e"><v>{escape(value)}</v></c>'
            else:
                strings.append(f"<si>{text}</si>")
                cell = f'<c r="{ref}" t="s"><v>{len(strings) - 1}</v></c>'
            rows.setdefault(_order(ref)[0], []).append(cell)
        body = "".join(f'<row r="{n}">{"".join(rows[n])}</row>' for n in sorted(rows))
        # 番号と並び順を逆にして、関係ファイルからたどらないと1枚目を取り違えるようにする
        parts[f"xl/worksheets/sheet{len(sheets) - index + 1}.xml"] = (
            f'{_HEAD}<worksheet xmlns="{_MAIN}"><sheetData>{body}</sheetData></worksheet>').encode()
    parts["xl/workbook.xml"] = (
        f'{_HEAD}<workbook xmlns="{_MAIN}" xmlns:r="{_REL}"><sheets>'
        + "".join(f'<sheet name="{escape(s.name)}" sheetId="{i}" r:id="rId{i}"/>'
                  for i, s in enumerate(sheets, start=1)) + "</sheets></workbook>").encode()
    parts["xl/_rels/workbook.xml.rels"] = (
        f'{_HEAD}<Relationships xmlns="{_PKG}">'
        + "".join(f'<Relationship Id="rId{i}" Type="{_REL}/worksheet" '
                  f'Target="worksheets/sheet{len(sheets) - i + 1}.xml"/>' for i in range(1, len(sheets) + 1))
        + f'<Relationship Id="rId{len(sheets) + 1}" Type="{_REL}/sharedStrings" Target="sharedStrings.xml"/>'
        + "</Relationships>").encode()
    if strings:                                   # 文字が1つも無いブックには、置き場所ごと無い
        parts["xl/sharedStrings.xml"] = f'{_HEAD}<sst xmlns="{_MAIN}">{"".join(strings)}</sst>'.encode()
    parts["[Content_Types].xml"] = (
        f'{_HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.'
        'spreadsheetml.sheet.main+xml"/></Types>').encode()
    parts["_rels/.rels"] = (
        f'{_HEAD}<Relationships xmlns="{_PKG}"><Relationship Id="rId1" Type="{_REL}/officeDocument" '
        'Target="xl/workbook.xml"/></Relationships>').encode()
    return parts


def book_bytes(sheets: list[Sheet]) -> bytes:
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as book:
        for name, data in book_parts(sheets).items():
            book.writestr(zipfile.ZipInfo(name, (2026, 1, 1, 0, 0, 0)), data, zipfile.ZIP_DEFLATED)
    return out.getvalue()


# ------------------------------------------------------------------
# 1日ぶんのシート
# ------------------------------------------------------------------
def row(number: int, lot: str, start: str, end: str, count="10", weight="1000", *,
        stops: tuple = (), **more) -> dict:
    """1行。`stops` は ((記号, 分), …)。`more` は列名 → 値(同じ列なら上書き)。"""
    kz, kh = start.split(":") if start else ("", "")
    sz, sh = end.split(":") if end else ("", "")
    cells = {"D": lot, "E": "52S- O", "F": "1.500×195.0×ｺｲﾙ", "I": N("12"), "J": kz, "K": kh,
             "L": sz, "M": sh, "N": N("1"), "P": N("10"), "Q": N("1"),
             "Y": N(count), "Z": N(weight), "AC": N("60"), "AD": N("100")}
    for (code, minutes), (code_at, minutes_at) in zip(stops, (("AJ", "AK"), ("AL", "AM"), ("AN", "AO"))):
        cells[code_at], cells[minutes_at] = code, minutes
    cells.update(more)
    return {f"{column}{number}": value for column, value in cells.items() if value != ""}


def day(date: str, line: str, *rows: dict, workers=("作業者1", "作業者2", "作業者3"), **more) -> dict:
    cells = {"E1": date, "E2": line, "E3": "班長1"}
    for ref, worker in zip(("AA8", "AA56", "AA104"), workers):
        if worker:
            cells[ref] = worker
    for one in rows:
        cells.update(one)
    cells.update(more)
    return cells


STOP_CSV = ("分類,内訳番号,内訳,備考\r\n1,0,休憩食事,\r\n1,1,点検,\r\n1,99,,\r\n"
            "2,タ,段取り,\r\n2,ヲ,材料待ち,\r\n3,G,クレーン待ち,\r\n3,E,反転,\r\n")

D = "2026年8月26日"


def _basic(date: str = D, line: str = "HVC", **more) -> dict:
    return day(date, line,
               row(8, "A000001", "07:00", "08:00", "10", "1000", stops=(("0", N("30")),)),
               row(9, "A000002", "08:00", "09:00", "20", "2000", O="有", R="両面", AE="H197", AF="用途1",
                   AG="納入先1", AH="1P0001", AI="反転", AP="メモ1"),
               row(56, "B000001", "15:00", "16:00", "5", "500.5", stops=(("タ", N("20")),)),
               row(104, "C000001", "23:00", "23:50", "7", "700", stops=(("G", N("10")),)),
               AA3=N("42"), AB3=N("4200.5"), **more)


@dataclass
class Case:
    title: str
    #: ファイル名 → シートの並び(バイト列なら、そのまま置く)
    books: dict
    stop_csv: str | None = STOP_CSV
    stop_csv_encoding: str = "utf-8-sig"
    #: 部品へ渡すもの(line・shift_starts・stop_master・exclude_worker_of)
    option: dict = field(default_factory=dict)


CASES: dict[str, Case] = {
    "01_basic": Case("3直・停止3種類", {"1.xlsx": [Sheet(f"{D}_HVC", _basic())]}),
    "02_ruby": Case(
        "ふりがな付き・機側・コイルの欄・いろいろな種類のセル",
        {"1.xlsx": [Sheet(f"{D}_機側", {
            **day(D, "機側",
                  row(8, "A000001", "07:00", "08:00", AF=Inline("用途1"), AG="納入先1", AQ=N("2"), AR=N("6"),
                      B=N("1"), stops=(("0", N("30")),)),
                  row(9, "A000002", "08:00", "09:00", AF=Formula("式の用途"), AG=Error("#REF!"), AQ="  2 ",
                      AR="", B=N("0.5"))),
            "A1": "集計"},
            ruby={"A1": "シュウケイ", "E2": "キガワ", "AA8": "サギョウシャ", "AF8": "ヨウト", "AG8": "ノウニュウサキ"})]}),
    "03_next_shift": Case(
        "区画の終わりの行を次の直へ移す(22:50 以降に始まる行・またぐ行)",
        {"1.xlsx": [Sheet("a", day(
            D, "HVC", row(8, "A000001", "07:00", "08:00"), row(56, "B000001", "15:00", "16:00"),
            row(57, "B000002", "22:50", "23:30", "3", "300"), row(104, "C000001", "23:30", "23:50")))],
         "2.xlsx": [Sheet("b", day(
             "2026年8月27日", "HVC", row(56, "B000001", "15:00", "16:00"),
             row(57, "B000002", "22:25", "23:30", "3", "300"), row(104, "", "23:30", "23:50", "4", "400"),
             workers=("", "作業者2", "")))],
         "3.xlsx": [Sheet("c", day(
             "2026年8月28日", "HVC", row(54, "A000009", "14:30", "15:30"),
             row(56, "B000001", "15:30", "16:00")))]}),
    "04_pages": Case(
        "12行を超えて2ページ目・3ページ目へ",
        {"1.xlsx": [Sheet("a", day(D, "LVC", *[
            row(8 + i, f"A{i:06d}", f"{7 + i // 4:02d}:{i % 4 * 15:02d}", f"{7 + (i + 1) // 4:02d}:{(i + 1) % 4 * 15:02d}",
                str(i + 1), f"{(i + 1) * 100.25}", stops=((("0", "タ", "G", "E", "ヲ")[i % 5], N(str(i))),))
            for i in range(27)]))]}),
    "05_stop_codes": Case(
        "99 と名前の無い理由・分けられない記号・同じ記号が2つ・表から引く分類",
        {"1.xlsx": [Sheet("a", day(
            D, "HVC",
            row(8, "A000001", "07:00", "08:00", stops=(("99", N("15")), ("0", N("30")), ("0", N("5")))),
            row(9, "A000002", "08:00", "09:00", stops=(("９９", N("3")), ("Ｂ", N("7")), ("アA", N("2")))),
            row(10, "A000003", "09:00", "10:00", stops=(("ﾀ", N("4")), ("X", ""), ("", N("9")))),
            row(56, "B000001", "15:00", "16:00", stops=(("Z9", N("6")), ("g", N("5.5"))))))]},
        stop_csv="分類,内訳番号,内訳\n# 書き置き\n1,0,休憩食事\n1,99\n1,5,\n9,1,不明\n1,0,二度目\n1,ア,字が違う\n1\n\"1\",\"7\",\"休憩,食事\"\n",
        option={"stop_master": {"設備停止": [["0", "使われない"]], "不稼働": [["タ", "表の段取り"], ["", "番号なし"]],
                                "ハンドリング": [["G", "表のクレーン"], ["X", ""]]}}),
    "06_numbers": Case(
        "丸め・長い小数・数でない字",
        {"1.xlsx": [Sheet("a", day(
            D, "HVC",
            row(8, "A000001", "07:00", "08:00", "0.5", "1188.9000000000001", stops=(("0", N("0.5")), ("E", N("2.5")))),
            row(9, "A000002", "08:00", "09:00", "2.5", "250.04313999999999", stops=(("0", N("1")), ("E", N("1.5")))),
            row(10, "A000003", "09:00", "10:00", "1E-5", "5", I="１２", P="1,000", Q="abc", N="+3", AD=" 4.5 "),
            row(11, "A000004", "9.0:5.0", "10:0", "-1", "-4.995", AC="1_0"),
            row(56, "B000001", "15:00", "16:00", "3", "12345678.005", stops=(("0", N("1440")),)),
            row(104, "C000001", "23:00", "23:50", "1", "0", stops=(("1", N("1500")),)),
            AA3=N("1"), AB3=N("1")))]}),
    "07_blank": Case(
        "開始だけのページ・空の直・作業者なし・停止内訳がどこにも無い",
        {"1.xlsx": [Sheet("a", day(
            D, "HVC", {"J8": "07", "K8": "00"}, row(56, "B000001", "", "", "5", "500", stops=(("0", N("30")),)),
            workers=("", "", "")))]}, stop_csv=None),
    "08_exclude": Case(
        "除く人がいる日(1直は連名で全部外れる・2直は残る)",
        {"1.xlsx": [Sheet("a", {**_basic(), "AA8": "作業者1 作業者4"})]},
        option={"exclude_worker_of": ["1直"]}),
    "09_overwrite": Case(
        "同じ日の2冊目が勝つ(ページごと)・2枚目のシートは日報には使わない",
        {"1.xlsx": [Sheet("a", day(D, "HVC", *[row(8 + i, f"A{i:06d}", "07:00", "08:00") for i in range(14)]))],
         "2.xlsx": [Sheet("b", day(D, "HVC", row(8, "A999999", "07:00", "08:00", "99", "9900"),
                                   row(56, "B000001", "15:00", "16:00"))),
                    Sheet("c", day("2026年8月27日", "LVC", row(8, "X000001", "07:00", "08:00")))]}),
    "10_refuse": Case(
        "読めないもの(xlsx でない・日付が違う形・ラインが決まらない)と、読めた1冊",
        {"1.xlsx": b"not a zip", "2.xlsx": [Sheet("a", day("2026/8/26", "HVC", row(8, "A000001", "07:00", "08:00")))],
         "3.xlsx": [Sheet("a", day(D, "知らないライン", row(8, "A000001", "07:00", "08:00")))],
         "4.xlsx": [Sheet("a", _basic())]}),
    "11_quote": Case(
        "CSV の引用符・欄の中の改行・Shift_JIS の停止内訳",
        {"1.xlsx": [Sheet("a", day(
            D, "HVC", row(8, 'A,"1"', "07:00", "08:00", AF="用途\n2行目", AG="納入先,1", AI=" 前後に空白 ",
                          AP="引用\"符", E="<&>", stops=(("0", N("30")),)),
            workers=("作業者1,作業者2", "", "")))]},
        stop_csv='分類,内訳番号,内訳\r\n1,0,"休憩,食事"\r\n', stop_csv_encoding="cp932"),
    "12_starts": Case(
        "直の始まりを渡す(16:00・23:30)・ラインを人が選ぶ・使えない字の入ったライン名",
        {"1.xlsx": [Sheet("a", day(
            D, "機側", row(54, "A000001", "15:30", "16:00"), row(53, "A000000", "15:00", "15:30"),
            row(56, "B000001", "16:00", "17:00"), row(57, "B000002", "22:50", "23:20"),
            row(58, "B000003", "23:30", "23:50"), row(104, "C000001", "23:50", "23:59")))]},
        option={"line": "A/B:1", "shift_starts": {"1直": 420, "2直": 960, "3直": 1410}}),
    "13_lines": Case(
        "ライン名の当て方と、月・ラインをまたぐ置き場所",
        {f"{i:02d}.xlsx": [Sheet("a", day(date, line, row(8, "A000001", "07:00", "08:00")))]
         for i, (date, line) in enumerate((
             (D, "ﾄｯﾄ"), (D, "LS"), (D, "L1"), (D, "ﾊﾞﾗﾝｻｰ"), (D, "ＨＶＣ"), (D, "中板"),
             ("2026年9月1日", "HVC"), ("2025年12月31日", "HVC")), start=1)}),
    "14_odd_cells": Case(
        "壊れた参照・真偽のセル・指数の字・シートの無いブック・文字の置き場所が無いブック・作業日が空",
        {"1.xlsx": [Sheet("a", {
            **day(D, "HVC", row(8, "A000001", "07:00", "08:00", "1.5e3", "1500.0", I=N("0.1.2"), AD=N("4.0"))),
            "AF8": Raw(' t="s"><v>9999</v></c>'), "AG8": Raw(' t="s"><v>x</v></c>'), "O8": Raw(' t="b"><v>1</v></c>'),
            "AH8": Raw("/>"), "E8": Inline("")})],
         "2.xlsx": [],
         "3.xlsx": [Sheet("a", {ref: Inline(v) if not isinstance(v, N) else v for ref, v in day(
             "2026年8月27日", "HVC", row(8, "A000002", "07:00", "08:00")).items()})],
         "4.xlsx": [Sheet("a", {"E2": "HVC", **row(8, "A000001", "07:00", "08:00")})]}),
    "15_over_midnight": Case(
        "日をまたぐ行・続きではない1行目・タブ区切りの停止内訳と空の行・班で除く",
        {"1.xlsx": [Sheet("a", day(D, "HVC", row(56, "B000001", "15:00", "16:00"),
                                   row(57, "B000002", "22:25", "0:10"), row(104, "", "0:10", "1:00")))],
         "2.xlsx": [Sheet("a", day("2026年8月27日", "HVC", row(56, "B000001", "15:00", "16:00"),
                                   row(57, "B000002", "22:25", "23:30"), row(104, "C000001", "23:30", "23:50"),
                                   workers=("", "作業者5", "作業者3")))]},
        stop_csv="分類\t内訳番号\t内訳\n1\t0\t休憩食事\n\t\t\n1\t\t番号なし\n3\t9\t数字\n2\t99\t名前あり\n",
        option={"exclude_team_of": ["3直"]}),
    "16_starts_reversed": Case(
        "直の始まりが逆順のときは行を動かさない",
        {"1.xlsx": [Sheet("a", day(D, "HVC", row(56, "B000001", "15:00", "16:00"),
                                   row(57, "B000002", "22:50", "23:30"), row(104, "C000001", "23:30", "23:50")))]},
        option={"shift_starts": {"1直": 900, "2直": 420, "3直": 60}}),
    "17_month": Case(
        "月をまたぐ3直・日の順と違う順に入る・止まりの無い月・1日も無い月・ページ1枚だけの月",
        {"1.xlsx": [Sheet("a", day("2026年8月31日", "HVC", row(8, "A000001", "07:00", "08:00", stops=(("0", N("30")), ("タ", N("5")))),
                                   row(104, "C000001", "23:30", "0:40", stops=(("G", N("12")),))))],
         "2.xlsx": [Sheet("a", day("2026年8月3日", "HVC", row(56, "B000001", "15:00", "16:00", stops=(("99", N("8")), ("0", N("30"))))))],
         "3.xlsx": [Sheet("a", day("2026年9月1日", "HVC", row(8, "A000002", "07:00", "08:00")))],
         "4.xlsx": [Sheet("a", day("2026年8月10日", "LVC", row(8, "A000003", "07:00", "08:00", stops=(("E", N("3")),))))]},
        option={"months": [[2026, 10, "HVC"], [2026, 2, "A/B:1"]]}),
    "18_month_exclude": Case(
        "月の書き出しにも除く人のページは出ない(1直の日がぜんぶ消える日・残る日)",
        {"1.xlsx": [Sheet("a", day("2026年8月4日", "HVC", row(8, "A000001", "07:00", "08:00", stops=(("0", N("30")),)),
                                   workers=("作業者9", "", "")))],
         "2.xlsx": [Sheet("a", day("2026年8月5日", "HVC", row(56, "B000001", "15:00", "16:00", stops=(("0", N("20")),))))]},
        option={"exclude_worker_of": ["1直"]}),
}
