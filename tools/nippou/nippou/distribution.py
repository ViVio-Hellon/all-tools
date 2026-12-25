"""配布設定 ── 1台で決めた設定を、配った先の端末でそのまま使う

    一度起動して配布先設定をする
    配布先フォルダが作られ配下に必要データセット
    起動時に配布先フォルダがある場合は配布先フォルダ内部を読み込む
    既存データがある場合はそちらが優先とする
    配布先フォルダは起動batと同じ階層に作ってください
    ViVio-Hellon/python-web-tools に配布設定の項目があるのでしっかりまねてください

【なぜ要るのか】
設定(共有の日報データ・参照用マスタ・出力先・音・管理者パスワード)は
端末ごとの `%LOCALAPPDATA%\\NippouTool\\runtime\\user_config.json` に入ります。
**ツールのフォルダをコピーしても付いて行きません。** 配った先で1台ずつ
打ち直すのは手間で、打ち間違えると**別のファイルを読み書きする**端末が
できます ── 共有の日報データの既定は「その端末の中」なので、
共有へ保存がその端末の中へ書かれ、共有には何も届きません。

【流れ】(python-web-tools の `packaging_tool/distribution.py` と同じ)
    1. 1台で起動して設定し、設定画面の「配布設定」で書き出す
    2. **起動用の Start.vbs / start.bat と同じフォルダ**に `配布設定\\` が
       でき、配るものが全部そこに入る
    3. フォルダごと配る(`scripts\\make_dist.bat` を使うと手元の物が紛れない)
    4. 配った先は起動したとき `配布設定\\` を見つけて読み込む

【`配布設定\\` の中身】**配布先に関わるものはここだけ**に置きます。

    配布設定\\
      設定.json          置き場所・出力先・音の名前・管理者パスワード(撹拌した値)・
                         この端末のライン(選んだときだけ)
      音\\*.wav           音声ファイル(選んだときだけ)
      はじめに読む.txt   何が入っているか・配った先で何が起きるか

【読み込むときの決まり】**その端末にすでにあるものは読み込みません。**

    設定       … その端末で値が入っている項目はそのまま。無い項目だけ埋める
                 (空の値は「無い」と数えます ── 下の【空の値】)
    音声ファイル … その端末で音の置き場所を決めてあればそのまま。無ければ
                 端末の中(`%LOCALAPPDATA%\\NippouTool\\data\\音声`)へ写して使う

音声ファイルを**端末の中へ写す**のは、あとで `配布設定\\` を片付けても
鳴るようにするためです(v3.73 はツールのフォルダの中を指していたので、
フォルダを消すと鳴らなくなりました)。

起動のたびに見に行きますが、埋まった項目は次から「すでにある」ので、
端末で直した値が戻されることはありません。狙って揃えたいときは、
設定画面の「配布設定を読み込み直す」(管理者パスワード)で上書きします。

【配り直したとき】配布設定から読み込んだ値は、**この端末で決めた値ではありません。**
読み込んだ値は `distribution_values` に覚えておき、端末の値がそのままなら、
配り直した配布設定の新しい値で置き換えます(読み込んだあとに端末で直した値は残す)。
前は読み込んだ値も「すでにある」と数えたので、参照先を変えて配り直しても、
一度読み込んだ端末は前の値のまま動いていました(現場:「違うPCでやってみたが
参照設定が初期値(前の値)になっていた」)。覚える前の版で読み込んだ端末は
見分けが付かないので、1度だけ「配布設定を読み込み直す」で揃えてください。

【空の値】python-web-tools は「鍵があれば既存」と数えますが、こちらは
**空の値も「無い」と数えます。** この端末の設定ファイルには「既定に戻す」で
空の値が入ることがあり、それを既存と数えると、共有の日報データの置き場所が
**その端末の中のまま**残ります(配ったのに共有へ届かない)。

【パスワード】書き出す・消す・読み込み直すには管理者パスワードが要ります
(面の鍵を開けてあれば、もう一度は聞きません)。起動時の読み込みには
要りません ── `配布設定\\` を置いたのは、フォルダを配った管理者本人だからです。

【前の版の置き場所】v3.73 の `配布先\\`、v3.71〜3.72 の `config\\site.json` は、
`配布設定\\` が無いときだけ読みます(書き出すと `配布設定\\` が勝ちます)。
"""
from __future__ import annotations

import json
import os
import platform
import shutil
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path
from typing import Any, Optional

from . import app_config, config
from .logging_setup import get_logger
from .logic.sound import SOUND_KEYS

log = get_logger("distribution")

#: `配布設定\\` の名前。**起動用の Start.vbs / start.bat と同じフォルダ**に置く
DIR_NAME = "配布設定"
SETTINGS_NAME = "設定.json"
SOUNDS_DIRNAME = "音"
README_NAME = "はじめに読む.txt"
#: 起動用のファイル。`配布設定\\` はこれと同じ階層に作る
LAUNCHERS: tuple[str, ...] = ("Start.vbs", "start.bat")

FORMAT = 1

#: この端末が最後に読み込んだとき(設定画面に出すだけ)
KEY_APPLIED = "distribution_applied"
#: 配布設定から読み込んで**この端末に書いた値**({鍵: 値})。この端末で決めた値と見分ける。
#: 値がこれと同じままなら、配り直した配布設定の新しい値で置き換える(`_decided_here`)
KEY_FROM_DIST = "distribution_values"

#: 前の版の置き場所(`配布設定\\` が無いときだけ読む)
LEGACY_DIR_NAME = "配布先"          # v3.73
LEGACY_FILE = ("config", "site.json")  # v3.71〜3.72

REFUSE_NEED_PASSWORD = "need_password"
REFUSE_BAD_INPUT = "bad_input"
REFUSE_FAILED = "failed"
#: 書き出せる設定が無い(この端末で変えていない = 既定のまま)。配った先も既定で動くので要らない。
#: 日報複合ツールの大設定(まとめて書き出す)が、失敗と分けて「要りません」と出すのに使う
REFUSE_NOTHING = "nothing"
#: この端末の設定ファイルを読めない(一時的なことが多い)。**「既定のまま」「この端末に無い」と
#: 取り違えない** ── 以前は読めないと空とみなし、書き出しは「要りません」、読み込みは全部を
#: 配布設定の値で埋めていた
REFUSE_UNREADABLE = "settings_unreadable"

#: 音声ファイルの名前の鍵(`sound_file_<音>`)。**音の並びは `logic/sound` から**
SOUND_NAME_KEYS: tuple[str, ...] = tuple(config.sound_file_key(key)
                                         for key in SOUND_KEYS)


@dataclass(frozen=True)
class Item:
    """配布設定に入れられる項目1つ。

    `keys` は `user_config.json` の鍵そのもの。**1つの項目で鍵が複数**の
    ものがあります(音の名前は出来事ごと・ラインと丸徳の設備番号)。
    """

    key: str
    label: str
    default: bool
    keys: tuple[str, ...] = ()

    @property
    def setting_keys(self) -> tuple[str, ...]:
        return self.keys or (self.key,)


ITEM_SOUND_NAMES = "sound_names"
ITEM_LINE = "terminal_line"

#: 入れられるもの。**並びは参照設定の面と同じ**(読みに行く先 → 書き出す先)。
#: **この端末のラインだけは既定で外す**(端末ごとに違う ── 入れたまま配ると
#: 全端末が同じラインになります)
ITEMS: tuple[Item, ...] = (
    Item(config.KEY_REFERENCE_DIR, "参照用マスタの参照パス", True),
    Item(config.KEY_WIP_DIR, "仕掛ロット・引当・受注の置き場所(第1パス)", True),
    Item(config.KEY_COIL_DIR, "コイル割り数の置き場所(第1パス)", True),
    Item(config.KEY_COIL_FILE, "コイル割り数のファイル名(第1パス)", True),
    Item(config.KEY_WIP_DIR2, "仕掛の置き場所(第2パス)", True),
    Item(config.KEY_WIP2_LOT_FILE, "仕掛ロットのファイル名(2つ目)", True),
    Item(config.KEY_WIP2_HIKI_FILE, "仕掛引当のファイル名(2つ目)", True),
    Item(config.KEY_WIP2_ORDER_FILE, "仕掛受注のファイル名(2つ目)", True),
    Item(config.KEY_WIP2_COIL_FILE, "コイル割り数のファイル名(2つ目)", True),
    Item(config.KEY_MATERIAL_DIR, "梱包資材マスタの置き場所", True),
    Item(config.KEY_TRANSMISSION_DIR, "伝送用ファイルの置き場所", True),
    Item(config.KEY_LINE_TARGET_FILE, "ライン毎目標の置き場所", True),
    Item(config.KEY_STOP_REASON_FILE, "停止内訳の置き場所", True),
    Item(config.KEY_VC_MASTER_DIR, "VC計算マスタの置き場所", True),
    Item(config.KEY_ACCESS_DIR, "共有の日報管理のパス", True),
    Item(config.KEY_ACCESS_DB_FILE, "日報データのファイル名", True),
    Item(config.KEY_MONTHLY_DIR, "月別書き出しの出力パス", True),
    Item(config.KEY_REPORT_OUT_DIR, "集計CSV・印刷用HTMLの出力パス", True),
    Item(config.KEY_REPORT_OUT_DIR2, "集計CSVの出力パス(2つ目)", True),
    Item(config.KEY_STANDARD_TIME_OUT_DIR, "標準作業時間CSVの出力パス", True),
    # 共有のフォルダを配れば、**どの端末のエラーも1か所で見られます**
    Item(config.KEY_LOG_DIR, "ログの出力パス", True),
    # 控え(LocalBackup)は**全端末で同じ所**でないと、管理者が別のPCから直せない
    Item(config.KEY_BACKUP_DIR, "日報入力データの控えの置き場所", True),
    # ライン速報(v4.54.0)は全ラインが同じ所へ書かないと、事務所のモニターが全ラインを読めない(v4.54.5)
    Item(config.KEY_FLASH_DIR, "ライン速報の置き場所", True),
    Item(config.KEY_SOUND_DIR, "音声ファイルの参照パス", True),
    Item(ITEM_SOUND_NAMES, "音声ファイルの名前", True, SOUND_NAME_KEYS),
    Item(config.KEY_ADMIN_PASSWORD, "管理者パスワード", True),
    # 日報入力の2つのボタンを使うか(設定・管理者でそれぞれ入り切り)。配った先も同じボタンが出る。
    # この端末で書いていなければ、前の版の1つの入り切りの値を入れる(`user_settings.terminal_value`)
    Item(config.KEY_TIME_SPLIT_SHIFT, "「時間を割り振る」を使う", True),
    Item(config.KEY_TIME_SPLIT_LOT, "「LOTで時間を割り振る」を使う", True),
    Item(ITEM_LINE, "この端末のライン(端末ごとに違う)", False,
         (config.KEY_TERMINAL_LINE, config.KEY_TERMINAL_MARU)),
)
ITEM_KEYS = frozenset(item.key for item in ITEMS)
ITEM_BY_KEY = {item.key: item for item in ITEMS}
#: 大設定の「4ツールの分もまとめて書き出す」で、**前に入れていれば値のまま残す**項目
#: (既定では入らないが、設定画面で選んで入れていたもの。音声ファイルも残す ── `export(keep_previous=True)`)
KEEP_ON_COMBINED: tuple[str, ...] = (ITEM_LINE,)
#: 残したときの結果の一言の名前
CARRIED_NAMES = {ITEM_LINE: "ライン"}
#: 設定.json に書いてよい鍵(知らない鍵は読まない)
SETTING_KEYS = frozenset(k for item in ITEMS for k in item.setting_keys)

#: 一緒に配るファイル: (鍵, 画面の名前)。python-web-tools の「配置図」に当たる
FILE_SOUNDS = "sounds"
FILES: tuple[tuple[str, str], ...] = (
    (FILE_SOUNDS, "音声ファイル(「音声ファイルの参照パス」のフォルダの音を写して一緒に配る)"),
)
FILE_KEYS = frozenset(key for key, _ in FILES)
FILE_LABELS = dict(FILES)


# ------------------------------------------------------------------
# 置き場所
# ------------------------------------------------------------------
def launch_dir() -> Path:
    """起動用の Start.vbs / start.bat があるフォルダ(ツールのフォルダ)。"""
    return app_config.APP_ROOT


def folder() -> Path:
    """`配布設定\\`。**起動用のファイルと同じ階層。**

    検証用に `NIPPOU_DIST_DIR` で差し替えられます(テストが本物の
    `配布設定\\` を読み書きしないように)。
    """
    override = os.environ.get("NIPPOU_DIST_DIR", "").strip()
    if override:
        return Path(override)
    return launch_dir() / DIR_NAME


def settings_path(base: Optional[Path] = None) -> Path:
    return (base or folder()) / SETTINGS_NAME


def sounds_dir(base: Optional[Path] = None) -> Path:
    return (base or folder()) / SOUNDS_DIRNAME


def _legacy_dirs() -> list[Path]:
    """前の版の置き場所。差し替えているとき(検証)は見ない。"""
    if os.environ.get("NIPPOU_DIST_DIR", "").strip():
        return []
    return [launch_dir() / LEGACY_DIR_NAME]


def _legacy_files() -> list[Path]:
    if os.environ.get("NIPPOU_DIST_DIR", "").strip():
        return []
    return [launch_dir().joinpath(*LEGACY_FILE)]


def integrated_where(folder) -> str:
    """日報複合ツールの一式の中(`<一式>\\tools\\<ツール>\\配布設定`)なら、置き場所と配り方の一言。違えば空。

    日報複合ツールでは、各ツールの配布設定は**そのツールのフォルダの中**にできます(一式の直下ではない)。
    単品のころの「起動用のファイルと同じフォルダ」と書くと、一式の直下を探して見つからない。
    """
    from pathlib import Path as _Path

    folder = _Path(folder)
    tool_dir = folder.parent
    root = tool_dir.parent.parent
    if tool_dir.parent.name != "tools" or not (root / "config" / "tools.json").is_file():
        return ""
    return (f"日報複合ツールの一式の中の「tools\\{tool_dir.name}\\{folder.name}」に入っています({folder})。"
            "配るときは一式の scripts\\make_dist.bat を実行してください"
            "(大設定と各ツールの配布設定がまとめて入ります。大設定の「配布設定」に一覧があります)。")


def terminal_sound_dir() -> Path:
    """配られた音声ファイルを写す、**この端末の中**の置き場所。"""
    return app_config.local_dir("data") / "音声"


# ------------------------------------------------------------------
# 読む
# ------------------------------------------------------------------
@dataclass
class Bundle:
    """置いてある配布設定の中身。"""

    settings: dict[str, Any]
    sounds: list[Path] = field(default_factory=list)
    created_at: str = ""
    created_on: str = ""
    #: 読んだ所(`配布設定\\` か、前の版の置き場所)。音声ファイルはいつもここ(`音\\`)
    source: Optional[Path] = None
    #: 前の版の置き場所から読んだ
    legacy: bool = False
    #: 日報複合ツールの大設定がまとめたファイル(`<一式>\\配布設定\\日報複合ツール.json`)から読んだ
    integrated: bool = False
    #: 設定を読んだファイル
    file: Optional[Path] = None


def _is_set(value: Any) -> bool:
    if value is None:
        return False
    return not (isinstance(value, str) and not value.strip())


def _read_json(path: Path, *, strict: bool = False) -> tuple[Optional[dict[str, Any]], str]:
    """(中身, 読めなかった理由)。無ければ (None, "")。**例外にしない。**

    ``strict`` なら、**あるのに開けない**(ロック中・権限)ときは `OSError` のまま上げる
    (書き出し直すとき、前の中身を「無い」と取り違えて消さないため)。中身が壊れているのは
    これまでどおり理由を返す。
    """
    try:
        data = json.loads(path.read_text(encoding="utf-8-sig"))
    except FileNotFoundError:
        return None, ""
    except OSError as exc:
        if strict:
            raise
        return None, f"配布設定を読めません({path}): {exc}"
    except ValueError as exc:
        return None, f"配布設定を読めません({path}): {exc}"
    if not isinstance(data, dict):
        return None, f"配布設定の形が違います({path}): 中身が {{ }} で囲まれていません"
    return data, ""


def _clean(raw: Any) -> dict[str, Any]:
    """知らない鍵と空の値を捨てる。"""
    if not isinstance(raw, dict):
        return {}
    return {k: v for k, v in raw.items() if k in SETTING_KEYS and _is_set(v)}


def _sound_files(base: Path, *, strict: bool = False) -> list[Path]:
    """`音\\` の音声ファイル。無ければ空。``strict`` なら、あるのに開けないとき `OSError`。"""
    try:
        return sorted(p for p in sounds_dir(base).iterdir() if p.is_file())
    except FileNotFoundError:
        return []
    except OSError:
        if strict:
            raise
        return []


# ------------------------------------------------------------------
# 日報複合ツールの大設定がまとめたファイル
# ------------------------------------------------------------------
#: 大設定の「4ツールの分もまとめて書き出す」が、4ツールの分も入れる1つのファイル
#: (一式の直下の `配布設定\\日報複合ツール.json` の `tools` → `nippou`)
INTEGRATED_FILE = "日報複合ツール.json"
TOOL_ID = "nippou"


def integrated_path() -> Optional[Path]:
    """まとめたファイルの場所。日報複合ツールの一式の中(`<一式>\\tools\\nippou`)でなければ None。

    `ALLTOOLS_DISTRIBUTION_DIR`(大設定と同じ差し替え)があればそこ。日報だけの差し替え
    (`NIPPOU_DIST_DIR`。試験)のときは見ない ── 本物の一式の配布設定を読まないように。
    """
    custom = os.environ.get("ALLTOOLS_DISTRIBUTION_DIR", "").strip()
    if custom:
        return Path(custom) / INTEGRATED_FILE
    if os.environ.get("NIPPOU_DIST_DIR", "").strip():
        return None
    tool_dir = launch_dir()
    root = tool_dir.parent.parent
    if tool_dir.parent.name != "tools" or not (root / "config" / "tools.json").is_file():
        return None
    return root / DIR_NAME / INTEGRATED_FILE


def stamp(text: Any) -> str:
    """作った時刻を比べられる形に(数字だけ・14桁)。`2026-10-26 08:57` と `2026/10/26 08:57:11` を並べる。"""
    digits = "".join(ch for ch in str(text or "") if ch.isdigit())
    return digits[:14].ljust(14, "0") if len(digits) >= 8 else ""


def _read_integrated() -> tuple[Optional[Bundle], str]:
    """まとめたファイルの日報の分。無い・日報の分が無いなら (None, "")。"""
    path = integrated_path()
    if path is None:
        return None, ""
    data, error = _read_json(path)
    if error or data is None:
        return None, error
    entry = (data.get("tools") or {}).get(TOOL_ID) if isinstance(data.get("tools"), dict) else None
    if not isinstance(entry, dict):
        return None, ""
    if entry.get("format") != FORMAT:
        return None, (f"配布設定の形が違うため読みません({path} の日報の分): "
                      f"format={entry.get('format')!r}")
    settings = _clean(entry.get("settings"))
    if not settings:
        return None, ""
    return Bundle(settings=settings, created_at=str(entry.get("created_at", "")),
                  created_on=str(entry.get("created_on", "")), source=folder(),
                  integrated=True, file=path), ""


def _read() -> tuple[Optional[Bundle], str]:
    """置いてある配布設定と、読めなかった理由。

    【まとめたファイルと日報のフォルダの両方にあるとき】**作った時刻が新しいほう**を丸ごと使う
    (同じ時刻なら日報のフォルダのほう ── まとめて書き出すと両方に同じものが入る)。項目ごとに
    混ぜない。音声ファイルは、まとめたファイルには入らないので、いつも日報のフォルダの `音\\`。
    """
    own, own_error = _read_own()
    whole, whole_error = _read_integrated()
    if whole is None:
        if whole_error and own is None:
            return None, whole_error
        return own, own_error
    if own is not None and not own.legacy and stamp(own.created_at) >= stamp(whole.created_at):
        return own, own_error
    whole.sounds = _sound_files(folder())
    return whole, ""


def _read_own() -> tuple[Optional[Bundle], str]:
    """日報のフォルダ(または前の版の置き場所)の配布設定と、読めなかった理由。"""
    base = folder()
    if base.is_dir():
        data, error = _read_json(settings_path(base))
        if error:
            return None, error
        meta: dict[str, Any] = {}
        settings: dict[str, Any] = {}
        if data is not None:
            if data.get("format") != FORMAT:
                return None, (f"配布設定の形が違うため読みません({settings_path(base)}): "
                              f"format={data.get('format')!r}")
            settings = _clean(data.get("settings"))
            meta = data
        sounds = _sound_files(base)
        if not settings and not sounds:
            return None, ""
        return Bundle(settings=settings, sounds=sounds,
                      created_at=str(meta.get("created_at", "")),
                      created_on=str(meta.get("created_on", "")),
                      source=base, file=settings_path(base)), ""
    # 前の版(平らな { 鍵: 値 } の形)
    for old in _legacy_dirs():
        data, error = _read_json(old / SETTINGS_NAME)
        if error:
            return None, error
        if data is not None:
            return Bundle(settings=_clean(data), source=old, legacy=True), ""
    for old in _legacy_files():
        data, error = _read_json(old)
        if error:
            return None, error
        if data is not None:
            return Bundle(settings=_clean(data), source=old, legacy=True), ""
    return None, ""


def read() -> Optional[Bundle]:
    """置いてある配布設定。無い・読めない・形が違うなら None。"""
    bundle, error = _read()
    if error:
        log.warning("%s(無いものとして続行)", error)
    return bundle


def read_error() -> str:
    """置いてあるのに読めない理由。無い・読めるなら空。

    **壊れていても起動は止めません**(無いものとして動く)。代わりに
    設定画面とログでこれを言います ── 黙って既定で動くと、配ったはずの
    設定が効いていないことに誰も気づきません。
    """
    return _read()[1]


def value(key: str) -> Optional[Any]:
    """配布設定にあるその鍵の値。無ければ None。

    `user_settings.get` が、この端末で空の項目に使います(起動時の読み込みを
    待たずに同じ値で動くように ── 書き込めなかったときも)。

    音声ファイルを配っていて音の置き場所が入っていなければ、`配布設定\\音`
    を返します(端末の中へ写す前でも鳴るように)。
    """
    bundle = read()
    if bundle is None:
        return None
    found = bundle.settings.get(key)
    if _is_set(found):
        return found
    if key == config.KEY_SOUND_DIR and bundle.sounds:
        return str(sounds_dir(bundle.source))
    return None


# ------------------------------------------------------------------
# 画面に出す
# ------------------------------------------------------------------
def _item_of(key: str) -> Optional[Item]:
    for item in ITEMS:
        if key in item.setting_keys:
            return item
    return None


def _show(key: str, value: Any) -> str:
    if key == config.KEY_ADMIN_PASSWORD:
        return "(設定済み)"
    if isinstance(value, bool):
        return "する" if value else "しない"
    text = str(value)
    return text if text else "(既定)"


def contents(bundle: Bundle) -> list[dict[str, str]]:
    """中身を項目ごとに。**パスワードの値は出さない。**"""
    out: list[dict[str, str]] = []
    for item in ITEMS:
        values = [(k, bundle.settings[k]) for k in item.setting_keys
                  if k in bundle.settings]
        if not values:
            continue
        if item.key == ITEM_SOUND_NAMES:
            shown = "・".join(str(v) for _k, v in values)
        elif item.key == ITEM_LINE:
            shown = " ".join(str(v) for _k, v in values)
        else:
            shown = _show(item.key, values[0][1])
        out.append({"label": item.label, "value": shown})
    if bundle.sounds:
        out.append({"label": "音声ファイル",
                    "value": f"{SOUNDS_DIRNAME}\\ に{len(bundle.sounds)}件("
                             + "・".join(p.name for p in bundle.sounds) + ")"})
    return out


def applied_at() -> str:
    from . import user_settings

    found = user_settings.load_all().get(KEY_APPLIED)
    return str(found.get("at", "")) if isinstance(found, dict) else ""


def summary() -> dict[str, Any]:
    """設定画面に出す、配布設定のいま。**パスワードの値は出さない。**"""
    bundle, error = _read()
    out: dict[str, Any] = {
        "exists": bundle is not None,
        "path": str(folder()),
        # 日報複合ツールの一式の中なら、置き場所と配り方(make_dist.bat)の一言
        "where": integrated_where(folder()),
        "launch_dir": str(launch_dir()),
        "launchers": list(LAUNCHERS),
        "items": [{"key": i.key, "label": i.label, "default": i.default}
                  for i in ITEMS],
        "files": [{"key": k, "label": label} for k, label in FILES],
        "applied_at": applied_at(),
        "contents": [],
        "created_at": "",
        "created_on": "",
        "legacy": False,
        "integrated": False,
        "source": "",
        "error": error,
        "reading": {"applied": [], "kept": []},
        "settings": {},
    }
    if bundle is None:
        return out
    out.update(contents=contents(bundle), created_at=bundle.created_at,
               created_on=bundle.created_on, legacy=bundle.legacy,
               source=str(bundle.file or bundle.source or ""),
               # 日報複合ツールの大設定がまとめたファイルから読んでいる(日報のフォルダのものより新しい)
               integrated=bundle.integrated,
               reading=reading(bundle),
               # 困りごとの札を出すため(パスワードは撹拌した値なので出しても
               # 平文にはならないが、画面には要らないので外す)
               settings={k: v for k, v in bundle.settings.items()
                         if k != config.KEY_ADMIN_PASSWORD})
    out["has_password"] = config.KEY_ADMIN_PASSWORD in bundle.settings
    return out


def reading(bundle: Bundle) -> dict[str, list[str]]:
    """**この端末が**配布設定をどう使っているか。

        applied … 配布設定と同じ値で動いている項目
        kept    … 配布設定にもあるが、この端末にすでにあった値が勝っている項目
    """
    from . import user_settings

    stored = user_settings.load_all()
    came = _from_distribution(stored)
    applied: list[str] = []
    kept: list[str] = []
    for item in ITEMS:
        keys = [k for k in item.setting_keys if k in bundle.settings]
        if not keys:
            continue
        mine = {k: _mine(stored, k) for k in keys}
        if all(not _is_set(v) or v == bundle.settings[k] for k, v in mine.items()) \
                or not _decided_here(mine, came):
            applied.append(item.label)      # 配布設定の値(読み込んでいない分は次の起動で読む)
        else:
            kept.append(item.label)
    if bundle.sounds:
        (applied if _sounds_in_use(bundle) else kept).append("音声ファイル")
    return {"applied": applied, "kept": kept}


def _sounds_in_use(bundle: Bundle) -> bool:
    from . import user_settings

    mine = user_settings.load_all().get(config.KEY_SOUND_DIR)
    return (not _is_set(mine)) or str(mine) == str(terminal_sound_dir())


# ------------------------------------------------------------------
# 書き出す(配る側)
# ------------------------------------------------------------------
@dataclass
class Result:
    ok: bool = True
    message: str = ""
    reason: str = ""
    applied: list[str] = field(default_factory=list)
    kept: list[str] = field(default_factory=list)   # すでにあったので読まなかったもの
    #: 書き出すとき、前の配布設定から**そのまま残したもの**(「音声ファイル 3 個」「ライン(L-1)」。
    #: 大設定の「まとめて書き出す」= ``keep_previous``)
    carried: list[str] = field(default_factory=list)
    #: 読まなかったものの、この端末の値(ログに出す。パスワードは伏せる)
    kept_values: dict[str, str] = field(default_factory=dict)
    error: str = ""

    def as_text(self) -> str:
        """ログの1行。"""
        if self.error:
            return self.error
        if not self.applied and not self.kept:
            return "配布設定から読み込むものはありませんでした"
        parts = []
        if self.applied:
            parts.append(f"読み込み {len(self.applied)}件({'・'.join(self.applied)})")
        if self.kept:
            parts.append(f"既存を優先 {len(self.kept)}件("
                         + "・".join(f"{k}={self.kept_values[k]}" if k in self.kept_values else k
                                     for k in self.kept)
                         + " ── この端末で決めた値なので読みません。揃えるときは設定画面の"
                           "「配布設定を読み込み直す」)")
        return "配布設定: " + " / ".join(parts)


def _refusal(password: str, admin: bool, what: str) -> Optional[Result]:
    """管理者パスワードの関門。通ってよければ None、駄目なら断りの `Result`。

    **この端末の設定ファイルを読めなければ通さない**(読めないのを「パスワードを変えて
    いない」とみなすと、既定の値で通ってしまう)。
    """
    from . import admin_password, user_settings

    if admin:
        return None
    try:
        if admin_password.verify(str(password or "")):
            return None
    except user_settings.SettingsUnreadable as exc:
        log.warning("%sを断りました(設定ファイルを読めない): %s", what, exc)
        return Result(False, admin_password.unreadable_message(exc), REFUSE_UNREADABLE)
    return Result(False, f"{what}には管理者パスワードが要ります。", REFUSE_NEED_PASSWORD)


def _unreadable_terminal(exc: Exception, what: str) -> Result:
    log.warning("%s(この端末の設定ファイルを読めない): %s", what, exc)
    return Result(False, f"この端末の設定ファイルを読めなかったので、{what}"
                         f"。少し待ってからもう一度押してください({exc})。", REFUSE_UNREADABLE)


def _now() -> str:
    return datetime.now().strftime("%Y-%m-%d %H:%M")


def export(password: str, items: list[str], files: list[str], *,
           admin: bool = False, keep_previous: bool = False) -> Result:
    """**この端末のいまの設定**を `配布設定\\` に書き出す(前の中身は置き換える)。

    この端末で一度も変えていない項目は入れない ── 配った先も同じ既定で
    動くので要らない(空で上書きしないためにも入れない)。

    音声ファイルを入れるときは、この端末で鳴らしている音(名前もこの端末の
    もの)を `音\\` へ写し、**音の置き場所の項目は入れません**(配った先は
    写した音を使う ── 共有の音の置き場所と2つあると、どちらで鳴るのか
    分からなくなるので)。

    ``keep_previous`` は大設定の「4ツールの分もまとめて書き出す」(`export_distribution.py`)。
    項目は既定の選び方のまま書き直すが、**前に設定画面で入れていたもののうち既定では入らないもの**
    (`KEEP_ON_COMBINED` のライン・`音\\` の音声ファイル)は消さずに残す:

        まとめて書き出したら、設定画面で入れていた音声ファイルとラインが消えた
        →「音声ファイルとラインは残して書き出す」

    ラインは前の 設定.json の値のまま(この端末のいまのラインではない)。音声ファイルは前の
    `音\\` のものをそのまま(この端末の音で入れ替えない)。音を入れて書き出したときと同じく、
    音の名前は前のもの・音の置き場所の項目は入れない。設定画面から書き出すとき(``False``)は
    選んだとおり(外せば消える)。
    """
    refused = _refusal(password, admin, "配布設定を書き出す")
    if refused is not None:
        return refused
    unknown = [k for k in list(items) + list(files)
               if k not in ITEM_KEYS and k not in FILE_KEYS]
    if unknown:
        return Result(False, f"知らない項目です: {', '.join(unknown)}",
                      REFUSE_BAD_INPUT)
    if not items and not files:
        return Result(False, "入れる項目を1つ以上選んでください。", REFUSE_BAD_INPUT)

    from . import user_settings

    # **読めないのを「この端末で変えていない(既定のまま・要りません)」と取り違えない。**
    # 読めなければ書き出さない ── 書き出すと、配った先の全部の端末に効く
    try:
        current = user_settings.load_checked()
    except user_settings.SettingsUnreadable as exc:
        return _unreadable_terminal(exc, "配布設定を書き出しませんでした")
    with_sounds = FILE_SOUNDS in files
    # まとめて書き出すとき: 前の配布設定(このフォルダの 設定.json・音\\)から残すもの。
    # **開けないのを「前の中身が無い」と取り違えない**(そのまま書き出すと前のラインと音が消える)
    try:
        before, kept_sounds = (_previous() if keep_previous else ({}, []))
    except OSError as exc:
        log.warning("配布設定を書き出しません(いまの配布設定を開けない): %s", exc)
        return Result(False, f"いまの配布設定を開けなかったので、書き出しませんでした(書き出すと、"
                             f"前に入れていたラインや音声ファイルが消えます): {exc}", REFUSE_FAILED)
    if with_sounds:
        kept_sounds = []                               # 音を選んだ = この端末の音で入れ替える
    chosen = [ITEM_BY_KEY[k] for k in items]
    if (with_sounds or kept_sounds) and ITEM_BY_KEY[ITEM_SOUND_NAMES] not in chosen:
        chosen.append(ITEM_BY_KEY[ITEM_SOUND_NAMES])   # 写した音と名前を揃える
    settings: dict[str, Any] = {}
    defaults: list[str] = []
    for item in chosen:
        if (with_sounds or kept_sounds) and item.key == config.KEY_SOUND_DIR:
            continue                                   # 写した音を使う
        if kept_sounds and item.key == ITEM_SOUND_NAMES and any(k in before for k in item.setting_keys):
            # 残した音と名前を揃える(前の名前のまま)
            settings.update({k: before[k] for k in item.setting_keys if k in before})
            continue
        found = {k: _mine(current, k) for k in item.setting_keys if _is_set(_mine(current, k))}
        if found:
            settings.update(found)
        elif item.key != ITEM_SOUND_NAMES:
            defaults.append(item.label)
    carried: list[str] = []
    if kept_sounds:
        carried.append(f"音声ファイル {len(kept_sounds)} 個")
    for key in KEEP_ON_COMBINED:
        item = ITEM_BY_KEY[key]
        found = {k: before[k] for k in item.setting_keys if k in before}
        if item not in chosen and found:
            chosen.append(item)
            settings.update(found)
            carried.append(f"{CARRIED_NAMES.get(key, item.label)}({' '.join(str(v) for v in found.values())})")

    sound_sources: list[Path] = list(kept_sounds)
    missing: list[str] = []
    if with_sounds:
        sound_sources, missing = _terminal_sounds()
        if not sound_sources:
            return Result(False, "この端末の音声ファイルが見つからないので、"
                                 f"音を入れられません({config.SETTINGS.sound_dir})。",
                          REFUSE_BAD_INPUT)
    if not settings and not sound_sources:
        return Result(False, "書き出せる設定がありません(" + "・".join(defaults)
                      + " はこの端末で変えていないため既定のままです)。",
                      REFUSE_NOTHING)

    # **作ってから入れ替える。** 途中で失敗して、半分だけ新しい配布設定を
    # 残さない(配った先がそれを読んでしまう)
    target = folder()
    staging = target.with_name(target.name + ".作成中")
    meta = {"format": FORMAT, "created_at": _now(),
            "created_on": platform.node(), "version": app_config.version(),
            # 日報複合ツールの大設定が中身を一覧に出すときの項目の名前(読むときは使わない)
            "labels": {k: i.label for i in ITEMS for k in i.setting_keys if k in settings},
            "settings": settings}
    try:
        shutil.rmtree(staging, ignore_errors=True)
        staging.mkdir(parents=True)
        settings_path(staging).write_text(
            json.dumps(meta, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
        if sound_sources:
            sounds_dir(staging).mkdir()
            for src in sound_sources:
                shutil.copyfile(src, sounds_dir(staging) / src.name)
        (staging / README_NAME).write_text(
            _readme(meta, [p.name for p in sound_sources]), encoding="utf-8-sig")
        if target.exists():
            shutil.rmtree(target)
        staging.rename(target)
    except OSError as exc:
        shutil.rmtree(staging, ignore_errors=True)
        return Result(False, f"{target} に書けませんでした: {exc}", REFUSE_FAILED)

    names = [i.label for i in chosen
             if any(k in settings for k in i.setting_keys)]
    if sound_sources:
        names.append(f"音声ファイル{len(sound_sources)}件")
    message = (f"配布設定を書き出しました({len(names)}項目)。"
               + (f"前に入れていた{'・'.join(carried)}はそのまま残しました。" if carried else "")
               + (integrated_where(target)
                  or (f"起動用の Start.vbs と同じフォルダの「{target.name}」に入っています({target})。"
                      "配るときは scripts\\make_dist.bat で配布用フォルダを作ってください"
                      "(このフォルダも入ります)。")))
    if defaults:
        message += (" 既定のままなので入れていないもの(配った先も既定で動きます): "
                    + "・".join(defaults) + "。")
    if missing:
        message += (" この端末に無かった音: " + "・".join(missing)
                    + "(配った先では文言だけ出ます)。")
    log.info("配布設定を書き出しました: %s%s", ", ".join(names),
             f"(そのまま残したもの: {'・'.join(carried)})" if carried else "")
    return Result(True, message, applied=names, carried=carried)


def _previous() -> tuple[dict[str, Any], list[Path]]:
    """いまの `配布設定\\` の中身(設定 = 知らない鍵と空を捨てたもの, 音声ファイル)。無ければ空。

    まとめて書き出すとき(`export(keep_previous=True)`)に、前に設定画面で入れていたものを残すため。
    中身が壊れている・形が違う 設定.json は「無い」と数える(残すものが無いだけで、書き出しは止めない)。
    **あるのに開けない**(ロック中・権限)ときは `OSError` ── 「無い」と取り違えて、前に入れていた
    ものを消して書き出さない。
    """
    base = folder()
    data, error = _read_json(settings_path(base), strict=True)
    if error or data is None or data.get("format") != FORMAT:
        settings: dict[str, Any] = {}
    else:
        settings = _clean(data.get("settings"))
    return settings, _sound_files(base, strict=True)


def _terminal_sounds() -> tuple[list[Path], list[str]]:
    """この端末で鳴らしている音声ファイル(あるもの, 無い名前)。"""
    from .logic.sound import SOUNDS

    found: list[Path] = []
    missing: list[str] = []
    seen: set[str] = set()
    for spec in SOUNDS:
        path = config.SETTINGS.sound_path(spec.key)
        if path is None or path.name in seen:
            continue
        seen.add(path.name)
        if path.is_file():
            found.append(path)
        else:
            missing.append(path.name)
    return found, missing


def _readme(meta: dict[str, Any], sounds: list[str]) -> str:
    lines = [
        "日報管理ツール 配布設定",
        "",
        f"作成: {meta['created_at']}({meta['created_on']})",
        "",
        "このフォルダに入っているもの",
    ]
    bundle = Bundle(settings=meta["settings"])
    for row in contents(bundle):
        lines.append(f"  {row['label']}: {row['value']}")
    if sounds:
        lines.append(f"  音声ファイル: {SOUNDS_DIRNAME}\\ に{len(sounds)}件"
                     f"({'・'.join(sounds)})")
    lines += [
        "",
        "置き場所",
        "  起動用の Start.vbs / start.bat と同じフォルダに置いたままにしてください。",
        "",
        "配った先で起きること",
        "  起動したときにこのフォルダを読み込みます。",
        "  その端末にすでにある設定は、読み込みません(上書きしない)。",
        "  音声ファイルは、音の置き場所を決めていない端末だけ、その端末の中へ写して使います。",
        "  揃えたいときは、設定画面の「この端末と配布」→「配布設定を読み込み直す」。",
        "  この端末のラインは、入れていなければ配った先で1度だけ決めてください",
        "  (決めるまでは日報入力の画面に知らせが出ます)。",
        "",
        "消してよいか",
        "  読み込んだあとの端末は、このフォルダが無くても同じ設定で動きます。",
        "  あとから配る端末のために、配るもとのフォルダには残してください。",
        "",
    ]
    return "\n".join(lines)


def remove(password: str, *, admin: bool = False) -> Result:
    refused = _refusal(password, admin, "配布設定を消す")
    if refused is not None:
        return refused
    target = folder()
    try:
        if target.exists():
            shutil.rmtree(target)
    except OSError as exc:
        return Result(False, f"消せませんでした: {exc}", REFUSE_FAILED)
    log.info("配布設定を消しました")
    return Result(True, "配布設定を消しました。この端末の設定はそのままです。")


# ------------------------------------------------------------------
# 読み込む(配られた側)
# ------------------------------------------------------------------
def _mark_applied() -> None:
    from . import user_settings

    user_settings.save(KEY_APPLIED, {"at": _now()})


def _from_distribution(current: dict[str, Any]) -> dict[str, Any]:
    """前に配布設定から読み込んで、この端末に書いた値(`KEY_FROM_DIST`)。"""
    found = current.get(KEY_FROM_DIST)
    return dict(found) if isinstance(found, dict) else {}


def _mine(current: dict[str, Any], key: str) -> Any:
    """この端末の値(`user_settings.terminal_value` ── 書いていなければ前の版の鍵の値)。"""
    from . import user_settings

    return user_settings.terminal_value(key, current)


def _decided_here(mine: dict[str, Any], came: dict[str, Any]) -> bool:
    """この端末の値は**この端末で決めた**ものか。

    配布設定から読み込んだ値のまま(`came` と同じ)なら、この端末で決めたのではない
    ── 配り直した配布設定の新しい値で置き換えてよい。読み込んだあとにこの端末で
    直した値・配布設定と関わりなく決めた値は、決めた値として残す(いまの決まり)。
    """
    return any(_is_set(v) and not (k in came and came[k] == v) for k, v in mine.items())


def _apply(bundle: Bundle, *, overwrite: bool) -> Result:
    from . import user_settings

    result = Result()
    # **この端末の設定を読めなければ読み込まない。** 以前は読めないと「この端末に無い」と
    # みなして全部を配布設定の値で埋め、この端末で決めた値を上書きしていた
    try:
        current = user_settings.load_checked()
    except user_settings.SettingsUnreadable as exc:
        log.warning("配布設定を読み込みませんでした(この端末の設定ファイルを読めない): %s", exc)
        result.error = (f"この端末の設定ファイルを読めなかったので、配布設定を読み込みませんでした"
                        f"(次の起動、または「配布設定を読み込み直す」でもう一度読みます): {exc}")
        return result
    came = _from_distribution(current)
    to_write: dict[str, Any] = {}
    for item in ITEMS:
        keys = [k for k in item.setting_keys if k in bundle.settings]
        if not keys:
            continue
        mine = {k: _mine(current, k) for k in keys}
        if not overwrite and _decided_here(mine, came):
            if any(_is_set(v) and v != bundle.settings[k] for k, v in mine.items()):
                result.kept.append(item.label)      # すでにある(この端末で決めた違う値)
                result.kept_values[item.label] = (
                    "(伏せます)" if item.key == config.KEY_ADMIN_PASSWORD
                    else " ".join(str(v) for v in mine.values() if _is_set(v)))
            continue
        if all(mine[k] == bundle.settings[k] for k in keys):
            continue                                # もう同じ
        for k in keys:
            to_write[k] = bundle.settings[k]
        if item.key == ITEM_LINE and config.KEY_TERMINAL_MARU not in keys:
            to_write[config.KEY_TERMINAL_MARU] = ""   # 丸徳でなければ設備番号は無し
        result.applied.append(item.label)

    if bundle.sounds:
        mine = current.get(config.KEY_SOUND_DIR)
        own = str(terminal_sound_dir())
        if overwrite or not _is_set(mine):
            copied = _copy_sounds(bundle)
            if copied:
                to_write[config.KEY_SOUND_DIR] = own
                result.applied.append(f"音声ファイル{copied}件")
        elif str(mine) != own:
            result.kept.append("音声ファイル")      # 音の置き場所を決めてある

    # **配布設定から書いた値を覚えておく。** 次に配り直した配布設定が来たとき、
    # 「この端末で決めた値」と見分けるため(`_decided_here`)。この端末で直した値は外す
    final = {**current, **to_write}
    remembered = {k: v for k, v in came.items() if final.get(k) == v}
    remembered.update({k: v for k, v in to_write.items() if k in SETTING_KEYS})
    if remembered != came:
        to_write[KEY_FROM_DIST] = remembered
    if to_write and not user_settings.save_many(to_write):
        reason = user_settings.last_problem()
        result.error = ("配布設定を、この端末の設定ファイルに書けませんでした"
                        + (f"({reason})" if reason else ""))
        result.applied = []
        return result
    if result.applied:
        _mark_applied()
    return result


def _copy_sounds(bundle: Bundle) -> int:
    """配られた音声ファイルを、この端末の中へ写す。写した数。"""
    dest = terminal_sound_dir()
    try:
        dest.mkdir(parents=True, exist_ok=True)
        for src in bundle.sounds:
            shutil.copyfile(src, dest / src.name)
    except OSError as exc:
        log.warning("音声ファイルを端末へ写せませんでした: %s", exc)
        return 0
    return len(bundle.sounds)


def apply_on_start() -> Result:
    """起動時に呼ぶ。`配布設定\\` があれば、**その端末に無いものだけ**読む。"""
    bundle, error = _read()
    if error:
        return Result(True, "", error=error)
    if bundle is None:
        return Result(True, "")
    result = _apply(bundle, overwrite=False)
    if result.applied:
        log.info("配布設定を読み込みました: %s(すでにあったので読まなかったもの: %s)",
                 ", ".join(result.applied), ", ".join(result.kept) or "なし")
        result.message = "配布設定を読み込みました"
    return result


def reapply(password: str, *, admin: bool = False) -> Result:
    """設定画面から。**すでにあるものも上書きして**読み込み直す。

    照合するのは**この端末の**パスワードです(まだ読み込んでいなければ既定)。
    """
    refused = _refusal(password, admin, "配布設定を読み込み直す")
    if refused is not None:
        return refused
    bundle, error = _read()
    if error:
        return Result(False, error, REFUSE_BAD_INPUT)
    if bundle is None:
        return Result(False, "配布設定が置かれていません。", REFUSE_BAD_INPUT)
    result = _apply(bundle, overwrite=True)
    if result.error:
        return Result(False, result.error, REFUSE_FAILED)
    if result.applied:
        result.message = (f"配布設定を読み込みました({len(result.applied)}項目: "
                          + "・".join(result.applied) + ")")
    else:
        result.message = "この端末はもう配布設定のとおりです。"
    return result


def describe() -> str:
    """ログの1行。**起動のたびに、何を読んでいるかを残す。**"""
    bundle, error = _read()
    if error:
        return error
    if bundle is None:
        return f"配布設定はありません({folder()})"
    note = ("(前の版の置き場所)" if bundle.legacy
            else "(日報複合ツールの大設定がまとめたファイル)" if bundle.integrated else "")
    return (f"配布設定を読みます: {bundle.file or bundle.source}{note} "
            f"(設定 {len(bundle.settings)}件・音 {len(bundle.sounds)}件)")
