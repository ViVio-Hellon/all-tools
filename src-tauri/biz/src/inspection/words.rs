//! Excel・Word の処理で使う言葉(断りの文・段階の名前・エラー番号の意味)と、点検表の種類。
//! 元: `excel_service.py` の `ERROR_MESSAGES` ほか

use std::path::Path;

use crate::pynum::strip;
use crate::pypath::splitext;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Excel,
    Word,
}

impl Kind {
    pub fn key(self) -> &'static str {
        if self == Kind::Word { "word" } else { "excel" }
    }
}

/// その点検表を開くアプリ(一覧に載せるかは設定の `extensions`。ここは「どちらで開くか」だけ)
pub fn kind_of(path: &str) -> Kind {
    let ext = splitext(file_of(path)).1.to_lowercase();
    if matches!(ext.as_str(), ".doc" | ".docx" | ".docm") { Kind::Word } else { Kind::Excel }
}

/// 道の最後の名前
pub fn file_of(path: &str) -> &str {
    path.rsplit(if cfg!(windows) { &['\\', '/', ':'][..] } else { &['/'][..] }).next().unwrap_or(path)
}

/// 点検表の種類 → 画面・記録に出すアプリの名前
pub fn app_label(kinds: impl IntoIterator<Item = Kind>) -> &'static str {
    let (mut word, mut excel) = (false, false);
    for k in kinds {
        if k == Kind::Word { word = true } else { excel = true }
    }
    match (word, excel) {
        (true, true) => "Excel・Word",
        (true, false) => "Word",
        _ => "Excel",
    }
}

/// 利用者に出す文。Word の点検表のときは Word の言い方にする(Excel を探させない)
pub fn message_for(code: &str, kind: Option<Kind>) -> &'static str {
    if kind == Some(Kind::Word) {
        match code {
            "WORKER_FAILED" => return "Word処理プログラム（VBScript）の実行に失敗しました。",
            "JOB_READ_FAILED" => return "Word処理プログラム（VBScript）が処理の指示を読み込めませんでした。",
            "UNSUPPORTED" => return "この環境ではWordを操作できません（Windows専用の機能です）。",
            "RANGE_FAILED" => return "Word の1ページ目を取得できませんでした。",
            "TIMEOUT" => return "Wordが応答しませんでした。パスワード付きの文書や、確認メッセージが表示される文書の可能性があります。",
            _ => {}
        }
    }
    match code {
        "FILE_NOT_FOUND" => "対象の点検表ファイルが見つかりません。",
        "OPEN_FAILED" => "点検表を開けませんでした。",
        "EXCEL_BUSY" => "Excelが使用中です。しばらく待ってから再度お試しください。",
        "EXCEL_CREATE_FAILED" => "Excelを起動できませんでした。Excelがインストールされているか確認してください。",
        "WORD_BUSY" => "Wordが使用中です。しばらく待ってから再度お試しください。",
        "WORD_CREATE_FAILED" => "Wordを起動できませんでした。Wordがインストールされているか確認してください。",
        "NO_VISIBLE_SHEET" => "表示できるシートがありません。",
        "RANGE_FAILED" => "印刷範囲の取得に失敗しました。",
        "COPY_FAILED" | "PREVIEW_FAILED" => "プレビュー画像を取得できませんでした。",
        "PRINT_FAILED" => "印刷に失敗しました。",
        "TIMEOUT" => "Excel・Wordが応答しませんでした。パスワード付きのファイルや、確認メッセージが表示されるファイルの可能性があります。",
        "WORKER_FAILED" => "Excel処理プログラム（VBScript）の実行に失敗しました。",
        "JOB_READ_FAILED" => "Excel処理プログラム（VBScript）が処理の指示を読み込めませんでした。",
        "STOPPED" => "中止したため印刷していません。",
        "UNSUPPORTED" => "この環境ではExcelを操作できません（Windows専用の機能です）。",
        "CLIPBOARD_BUSY" => "ほかのアプリがクリップボードを使っていたため、プレビューを作れませんでした。もう一度プレビューしてください。",
        "SUPERSEDED" => "次の要求に切り替えたため、この要求は取りやめました。",
        "APP_UPDATED" => "アプリが新しい版に入れ替えられました。いったん「終了」して、起動し直してください。",
        "WORD_GONE" => "Word が途中で終わりました。この PC で Word を開いているなら閉じてから、もう一度押してください。",
        _ => "Excel・Wordの処理でエラーが発生しました。",
    }
}

/// 印刷の途中で Word が終わったとき。紙に出ているかもしれないので、やり直していない
pub const WORD_GONE_PRINTING: &str = "Word が印刷の途中で終わりました。プリンターに出ていないか確かめてから、もう一度押してください。この PC で Word を開いているなら閉じてください。";

/// 処理プログラムの段階(`STAGE <name>`)→ 画面・記録に出す言葉
pub fn stage_label(stage: &str) -> &str {
    match stage {
        "excel.create" => "Excel を起動する所",
        "excel.open" => "Excel で点検表を開く所(Workbooks.Open)",
        "excel.copy" => "Excel で範囲を画像にする所(CopyPicture)",
        "excel.export" => "Excel のグラフ機能で画像を書き出す所",
        "excel.print" => "Excel で印刷する所(PrintOut)",
        "word.pid" => "起動した Word を探す所(WMI)",
        "word.create" => "Word を起動する所(CreateObject)",
        "word.setup" => "起動した Word の設定",
        "word.open" => "Word で文書を開く所(Documents.Open)",
        "word.pdf" => "Word の文書を PDF にする所(ExportAsFixedFormat)",
        "word.page" => "Word の1ページ目を絵にする所(EnhMetaFileBits)",
        "word.copy" => "Word の1ページ目をコピーする所",
        "word.print" => "Word で印刷する所(PrintOut)",
        "word.quit" => "Word を終える所(Quit)",
        "word.close" => "この PC で開いたままの同じ文書を閉じる所",
        "excel.close" => "この PC で開いたままの同じブックを閉じる所",
        other => other,
    }
}

/// `0x800A1520` → `0x800A1520 = Word 5408: …`。分からない番号はそのまま
pub fn explain_errno(text: &str) -> String {
    let text = strip(text);
    let digits = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")).unwrap_or(text);
    let Ok(number) = u64::from_str_radix(digits, 16) else {
        return text.into();
    };
    let number = number as u32;
    // VBScript 自身のエラーは番号だけで届く(0x1CE = 462)
    match errno_hint(number).or_else(|| (number < 0x10000).then(|| errno_hint(0x800A_0000 | number)).flatten()) {
        Some(hint) => format!("{text} = {hint}"),
        None => text.into(),
    }
}

fn errno_hint(number: u32) -> Option<&'static str> {
    Some(match number {
        0x800A_01CE => "VBScript 462: リモート サーバー マシンが存在しないか、利用できない ── つかんでいた Word / Excel が途中で終わった(落ちた・閉じられた・止められた)",
        0x800A_01AD => "ActiveX コンポーネントを作成できない ── この PC に Word・Excel が入っていない・登録が壊れている",
        0x800A_01A8 => "オブジェクトが無い ── 処理プログラムの不具合の可能性",
        0x800A_1520 => "Word 5408: パスワードが正しくない ── パスワード付きの文書",
        0x800A_1436 => "Word 5174: ファイルが見つからない・開けない(パス・権限)",
        0x800A_16A0 => "Word 5792: ファイルが壊れている可能性",
        0x800A_1066 => "Word 4198: 命令が失敗した(印刷ではプリンター・ドライバーの問題が多い)",
        0x800A_11FD => "Word 4605: この状態では使えない命令(文書の窓が無いなど)",
        0x800A_1735 => "Word 5941: 指定したもの(ページ・窓)が無い",
        0x8008_0005 => "サーバーの実行に失敗 ── 止まった WINWORD.EXE / EXCEL.EXE が残っている可能性",
        0x8007_06BA => "RPC サーバーを利用できない ── Word / Excel が途中で終わった",
        0x8001_0108 => "呼び出し先が切断された ── Word / Excel が途中で終わった",
        0x8007_06BE => "リモート プロシージャ コールに失敗 ── Word / Excel が命令の途中で落ちた",
        0x8001_0105 => "呼び出し先が例外を出した ── Word / Excel が命令の途中で落ちた可能性",
        0x8001_0001 => "呼び出しが拒否された ── Word / Excel が忙しい",
        0x8001_010A => "呼び出し先が忙しい ── Word / Excel が別の処理中",
        0x8007_0005 => "アクセスが拒否された(権限)",
        _ => return None,
    })
}

/// 日本語 Windows の文字(CP932)を読む。読めない字があれば None
fn ansi(raw: &[u8]) -> Option<String> {
    let (text, _, bad) = encoding_rs::SHIFT_JIS.decode(raw);
    (!bad).then(|| text.into_owned())
}

/// 処理プログラムの標準エラー(その PC の文字)
pub fn console_text(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(t) => t.into(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(raw).0.into_owned(),
    }
}

fn printable(text: &str) -> Option<String> {
    let text = strip(text.trim_matches(['\0', ' ']));
    (!text.is_empty() && !text.chars().any(|c| c.is_control() || (crate::pynum::is_space(c) && c != ' '))).then(|| text.into())
}

/// 所有者ファイル(`~$…`)の中身 → 開いている人の名前(Office のユーザー名)。
///
/// 先頭1バイトが名前の長さ、続けて ANSI の名前。54 バイト目のあたりに同じ名前の
/// UTF-16 がある(Word・Excel で位置が1つ前後する)
pub fn owner_name(data: &[u8]) -> Option<String> {
    let size = *data.first()? as usize;
    if data.len() < 2 || size == 0 {
        return None;
    }
    for at in 53..57 {
        let end = at + 2 + size * 2;
        if data.len() < end || data[at] as usize != size {
            continue;
        }
        let units: Vec<u16> = data[at + 2..end].chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        if let Some(name) = String::from_utf16(&units).ok().and_then(|t| printable(&t)) {
            return Some(name);
        }
    }
    printable(&ansi(&data[1..data.len().min(1 + size)])?)
}

/// ほかの人(ほかの PC)が開いている点検表なら、その人の名前。開かれていなければ空。
///
/// Word・Excel は開いた文書の隣に所有者ファイルを作る(Word は名前の先頭1・2文字を「~$」に
/// 置き換えることがある)。**読むだけで、消さない**
pub fn owner_of(path: &str) -> String {
    use std::io::Read;
    let name = file_of(path);
    let Some(folder) = Path::new(path).parent().filter(|_| !name.is_empty()) else {
        return String::new();
    };
    let letters: Vec<char> = name.chars().collect();
    let mut tries = vec![format!("~${name}")];
    tries.extend((1..3).filter(|cut| letters.len() > cut + 1).map(|cut| format!("~${}", letters[cut..].iter().collect::<String>())));
    for name in tries {
        let mut data = Vec::new();
        let read = std::fs::File::open(folder.join(name)).and_then(|f| f.take(512).read_to_end(&mut data));
        if let Some(who) = read.ok().and_then(|_| owner_name(&data)) {
            return who;
        }
    }
    String::new()
}
