//! 音の種類と、鳴らす出番(元: `logic/sound.py`)

use std::collections::HashSet;
use std::sync::Mutex;

use crate::log;
use crate::pynum::strip;
use crate::pypath::splitext;

pub const SOUND_OFF: &str = "鳴らさない";
pub const SUFFIXES: [&str; 6] = [".wav", ".mp3", ".ogg", ".m4a", ".aac", ".flac"];

pub struct Spec {
    pub key: &'static str,
    label: &'static str,
    pub default_file: &'static str,
    pub message: &'static str,
    when: &'static str,
    /// 音が無くても、文は出す
    pub tell_without_sound: bool,
}

const fn of(key: &'static str, label: &'static str, default_file: &'static str, message: &'static str, when: &'static str) -> Spec {
    Spec { key, label, default_file, message, when, tell_without_sound: false }
}

pub const SOUNDS: [Spec; 11] = [
    Spec {
        tell_without_sound: true,
        ..of("print_reminder", "直の残り{warn}分(終わりの催促)", "印刷忘れにご注意.wav", "直が終わります。日報の入力をお確かめください", "直の残りが{warn}分を切ったとき、まだ確定していなければ(直に1回)")
    },
    of("auto_closed", "直の残り{auto}分(自動で確定)", "", "直の終わりが近いので、打ってあるぶんを確定しました",
       "直の残りが{auto}分を切って、打ってあるぶんを自動で確定したとき(直に1回。もう確定してあれば鳴りません)"),
    of("daily_result", "本日の梱包結果", "本日の梱包結果なのだ.wav", "本日の梱包結果を確認してください", "直の終わりの全画面確認(実績のグラフ)を開いたとき(直に1回)"),
    of("negative_time", "作業時間がマイナス", "作業時間がマイナスです.wav", "作業時間がマイナスです", "打った行の作業時間がマイナスになったとき"),
    of("pack_over", "梱包数が検入枚数より多い", "梱包数が多い.wav", "梱包数が検入枚数を超えています", "保存の前のチェックで、梱包数が検入枚数より多い行があったとき"),
    of("unknown_stop", "停止内訳にない記号", "登録に存在しない停止.wav", "停止内訳にない記号があります", "保存の前のチェックで、停止内訳にない記号があったとき"),
    of("saved", "保存した", "", "保存しました", "日報を「保存(確定)」したとき(自動保存では鳴らしません)"),
    of("pushed", "共有へ保存した", "", "共有へ保存しました", "「共有へ保存」が済んだとき(送れなかったページがあれば鳴らしません)"),
    of("shift_started", "直が始まった", "", "直が変わりました", "開いているあいだに、時計の直が次の直へ進んだとき(直に1回)"),
    of("refused", "断られた", "", "断られました", "押した操作が断られたとき(打ち間違い・関門など)。上の決まった音(梱包数・停止記号)があるときはそちらを鳴らします"),
    of("error", "エラーが起きた", "", "エラーが起きました", "思わぬエラーが起きたとき(エラー番号が出るもの・保存に失敗したとき)"),
];

pub fn spec(key: &str) -> Option<&'static Spec> {
    SOUNDS.iter().find(|s| s.key == key)
}

impl Spec {
    /// 名前と、いつ鳴るか
    pub fn texts(&self, warn: i64, auto: i64) -> (String, String) {
        let fill = |t: &str| t.replace("{warn}", &warn.to_string()).replace("{auto}", &auto.to_string());
        (fill(self.label), fill(self.when))
    }
}

pub fn known_suffix(name: &str) -> bool {
    SUFFIXES.contains(&splitext(name).1.to_lowercase().as_str())
}
/// 音声フォルダの中の名前として受けてよいか
pub fn is_audio(name: &str) -> bool {
    let t = strip(name);
    !t.is_empty() && !t.contains(['/', '\\']) && known_suffix(t)
}

/// 直に1回だけ鳴らすための覚え
#[derive(Default)]
pub struct Gate(Mutex<HashSet<String>>);

impl Gate {
    pub fn take(&self, key: &str) -> bool {
        let first = self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(key.into());
        if first {
            log::info("nippou.sound", &format!("音を鳴らします: {key}"));
        }
        first
    }
}

/// 時計の直が進んだか
#[derive(Default)]
pub struct ShiftWatch(Mutex<Option<(String, String)>>);

impl ShiftWatch {
    pub fn changed(&self, key: (String, String)) -> bool {
        let before = self.0.lock().unwrap_or_else(|e| e.into_inner()).replace(key.clone());
        before.is_some_and(|b| b != key)
    }
}
