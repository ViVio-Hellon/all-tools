//! 作業停止の分類と、停止内訳(記号 → 名前)
//!
//! 分類は**記号の字の種類**で決まります(数字 = 管理ロス / カタカナ = 突発 / 英字 = ハンドリング)。
//! `99` だけは数字でも「その他停止」です。名前は、停止内訳 CSV に行がある分類は CSV、無い分類は
//! 呼ぶ側が渡した表から引きます(重ねない)。

use std::collections::{BTreeMap, HashMap};

use crate::text::{float, fold, strip};

/// 管理ロスに数えない数字の記号
const OTHER_CODE: &str = "99";

/// 停止の分類。並びは CSV に出す順
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Management,
    Sudden,
    Handling,
    /// その他停止(99)。止まっていた時間には入る
    Other,
    /// どれにも分けられない記号。**停止合計に入らない**
    Uncounted,
}

impl Kind {
    /// 溜めるときの名前
    pub fn name(self) -> &'static str {
        match self {
            Kind::Management => "管理ロス停止",
            Kind::Sudden => "突発停止",
            Kind::Handling => "ハンドリング停止",
            Kind::Other => "その他停止",
            Kind::Uncounted => "その他",
        }
    }

    /// 溜めた名前から戻す。知らない名前は `None`
    pub fn from_name(name: &str) -> Option<Kind> {
        [
            Kind::Management,
            Kind::Sudden,
            Kind::Handling,
            Kind::Other,
            Kind::Uncounted,
        ]
        .into_iter()
        .find(|kind| kind.name() == name)
    }

    /// CSV と画面に出す名前
    pub fn label(self) -> &'static str {
        match self {
            Kind::Management => "管理ロス設備停止",
            Kind::Sudden => "段取り・突発停止",
            other => other.name(),
        }
    }
}

/// 記号 → 分類。**分け方はここ1か所**
pub fn classify(code: &str) -> Kind {
    match by_letters(code) {
        Kind::Management if fold(code) == OTHER_CODE => Kind::Other,
        kind => kind,
    }
}

fn by_letters(code: &str) -> Kind {
    let code = strip(code);
    let katakana =
        |ch| ('\u{30a0}'..='\u{30ff}').contains(&ch) || ('\u{ff61}'..='\u{ff9f}').contains(&ch);
    if code.is_empty() {
        Kind::Uncounted
    } else if float(code).is_some() {
        Kind::Management
    } else if code.chars().all(katakana) {
        Kind::Sudden
    } else if code.chars().all(|ch| ch.is_ascii_alphabetic()) {
        Kind::Handling
    } else {
        Kind::Uncounted
    }
}

/// 休憩の記号「0」か。全角や間の空白も同じに見る
pub(crate) fn is_rest(code: &str) -> bool {
    strip(&fold(code).replace([' ', '\u{3000}'], "")) == "0"
}

// ------------------------------------------------------------------
// 停止内訳
// ------------------------------------------------------------------
/// 停止内訳の分類(`作業停止時間内訳_1` / `_2` / `_3`)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Equipment,
    Idle,
    Handling,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Equipment, Category::Idle, Category::Handling];

    /// 日報の画面の分類名
    pub fn name(self) -> &'static str {
        match self {
            Category::Equipment => "設備停止",
            Category::Idle => "不稼働",
            Category::Handling => "ハンドリング",
        }
    }

    /// 人の呼び名
    fn call(self) -> &'static str {
        match self {
            Category::Equipment => "管理ロス",
            Category::Idle => "突発・待ち",
            Category::Handling => "ハンドリング",
        }
    }

    /// この分類の記号が当たるはずの種類と、その字の言い方
    fn letters(self) -> (Kind, &'static str) {
        match self {
            Category::Equipment => (Kind::Management, "数字"),
            Category::Idle => (Kind::Sudden, "片仮名"),
            Category::Handling => (Kind::Handling, "英字"),
        }
    }

    /// CSV の分類の欄 → 分類。番号でも呼び名でもよい
    fn read(text: &str) -> Option<Category> {
        let text = squeeze(text);
        let names: [&[&str]; 3] = [
            &["設備停止", "管理ロス", "管理ロス停止", "管理ロス設備停止"],
            &[
                "不稼働",
                "突発・待ち",
                "突発",
                "突発停止",
                "待ち",
                "段取り・突発停止",
            ],
            &["ハンドリング", "ハンドリング停止"],
        ];
        (1..)
            .zip(Category::ALL)
            .zip(names)
            .find_map(|((no, category), names)| {
                let numbered = ["", "_", "内訳", "内訳_", "作業停止時間内訳_"]
                    .iter()
                    .any(|head| text == format!("{head}{no}"));
                (numbered || names.contains(&text.as_str())).then_some(category)
            })
    }
}

/// 見比べる形。全角半角・大文字小文字・空白を吸収する
fn squeeze(text: &str) -> String {
    fold(text)
        .chars()
        .filter(|ch| !crate::text::is_space(*ch))
        .collect::<String>()
        .to_lowercase()
}

/// 名前が空でもよいのは、設備停止の 99 だけ
fn blank_ok(category: Option<Category>, code: &str) -> bool {
    category == Some(Category::Equipment) && squeeze(code) == OTHER_CODE
}

/// 停止理由1つ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    /// 記号(内訳番号)。書いたとおり
    pub code: String,
    /// 名前(内訳)
    pub label: String,
}

/// 停止内訳 CSV の、直すところ
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CsvProblem {
    pub line: usize,
    /// その行に書いてあったこと(前後の空白は落とす)
    pub text: String,
    /// その行を使わない(`true`)か、使うが知らせる(`false`)か
    pub skipped: bool,
    pub reason: String,
}

/// 分類ごとの一覧。並びは [`Category::ALL`]
pub type Reasons = [Vec<Reason>; 3];

/// 読んだ停止内訳 CSV
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReasonCsv {
    pub reasons: Reasons,
    /// `reasons` と同じ並びの、備考の欄
    pub notes: [Vec<String>; 3],
    pub problems: Vec<CsvProblem>,
}

/// メモ帳・Excel で保存した CSV を字にする。UTF-8(BOM 付きも)→ Shift_JIS
fn decode(raw: &[u8]) -> String {
    let body = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(raw);
    match std::str::from_utf8(body) {
        Ok(text) => text.to_string(),
        Err(_) => {
            match encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(raw) {
                Some(text) => text.into_owned(),
                None => String::from_utf8_lossy(raw).into_owned(),
            }
        }
    }
}

/// 1行を欄に分ける。「,」が無くタブがあれば、タブで
fn cells(line: &str) -> Vec<String> {
    let mark = if line.contains(',') || !line.contains('\t') {
        ','
    } else {
        '\t'
    };
    let mut out = vec![String::new()];
    let mut chars = line.chars().peekable();
    let mut quoted = false;
    let mut fresh = true;
    while let Some(ch) = chars.next() {
        let cell = out.last_mut().expect("1つはある");
        if quoted {
            match ch {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    cell.push('"');
                }
                '"' => quoted = false,
                _ => cell.push(ch),
            }
        } else if ch == mark {
            out.push(String::new());
            fresh = true;
            continue;
        } else if ch == '"' && fresh {
            quoted = true;
        } else if ch == '\r' {
            // 欄の途中に復帰だけがある、おかしな行。引用符を読まずに分ける(日報と同じ)
            return line
                .split(mark)
                .map(|cell| strip(cell).to_string())
                .collect();
        } else {
            cell.push(ch);
        }
        fresh = false;
    }
    out.iter().map(|cell| strip(cell).to_string()).collect()
}

/// 停止内訳 CSV(`分類,内訳番号,内訳,備考`。行頭 `#` は覚え書き)を読む。
///
/// 読めない行は [`ReasonCsv::problems`] に入ります。空(0バイト)のファイルは、ほかの人が書いている
/// 最中かもしれないので、渡す前に断ってください。
pub fn parse_csv(raw: &[u8]) -> ReasonCsv {
    let mut found = ReasonCsv::default();
    let mut seen: HashMap<String, (usize, Category)> = HashMap::new();
    for (line, text) in (1..).zip(decode(raw).split('\n')) {
        let text = text.trim_end_matches('\r').trim_start_matches('\u{feff}');
        let start = strip(text);
        if start.is_empty() || ["#", "//", "'"].iter().any(|mark| start.starts_with(mark)) {
            continue;
        }
        let mut cells = cells(text);
        if ["分類", "表"].contains(&squeeze(&cells[0]).as_str())
            || cells.iter().all(String::is_empty)
        {
            continue;
        }
        let mut say = |skipped, reason: String| {
            found.problems.push(CsvProblem {
                line,
                text: start.to_string(),
                skipped,
                reason,
            })
        };
        let category = Category::read(&cells[0]);
        if cells.len() == 2 && blank_ok(category, &cells[1]) {
            cells.push(String::new());
        }
        let [first, code, label, ..] = cells.as_slice() else {
            say(
                true,
                "欄が足りません(分類,内訳番号,内訳 の3つが要ります)".into(),
            );
            continue;
        };
        let Some(category) = category else {
            say(
                true,
                format!("分類「{first}」が分かりません(1 / 2 / 3 のどれかにしてください)"),
            );
            continue;
        };
        if code.is_empty() {
            say(
                true,
                "内訳番号(記号)がありません。記号の無い理由は選べません".into(),
            );
            continue;
        }
        if label.is_empty() && !blank_ok(Some(category), code) {
            say(true, "内訳(理由の名前)がありません".into());
            continue;
        }
        if let Some((before, other)) = seen.get(code) {
            say(
                true,
                format!(
                    "記号「{code}」は {before}行目({})と同じです。\
                     記号は分類をまたいで1つずつにしてください(この行は使いません)",
                    other.call()
                ),
            );
            continue;
        }
        seen.insert(code.clone(), (line, category));
        let (expected, letters) = category.letters();
        let actual = by_letters(code);
        if actual != expected {
            let counted = if classify(code) == Kind::Other {
                Kind::Other.name()
            } else {
                Category::ALL
                    .into_iter()
                    .find(|one| one.letters().0 == actual)
                    .map_or("その他(どの停止にも入らない)", Category::call)
            };
            say(
                false,
                format!(
                    "{}の記号は{letters}です。「{code}」は集計で{counted}に数えられます",
                    category.call()
                ),
            );
        }
        found.notes[category as usize].push(cells.get(3).cloned().unwrap_or_default());
        found.reasons[category as usize].push(Reason {
            code: code.clone(),
            label: label.clone(),
        });
    }
    found
}

/// 表(伝送用ファイルの `作業停止時間内訳_1〜3`)から読んだ行を、使える形にする。名前の無い行は落とす
pub fn from_master(rows: Reasons) -> Reasons {
    let mut out = rows;
    for (category, rows) in Category::ALL.into_iter().zip(&mut out) {
        for row in rows.iter_mut() {
            row.code = strip(&row.code).to_string();
            row.label = strip(&row.label).to_string();
        }
        rows.retain(|row| !row.label.is_empty() || blank_ok(Some(category), &row.code));
    }
    out
}

/// 一覧の出どころ
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    Csv,
    Master,
    Nowhere,
}

/// 実際に使う停止内訳
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    pub reasons: Reasons,
    pub origins: [Origin; 3],
}

impl Picked {
    /// 記号 → 名前。集計に渡すもの
    pub fn labels(&self) -> Labels {
        let rows = self
            .reasons
            .iter()
            .flatten()
            .filter(|row| !row.code.is_empty());
        rows.map(|row| (row.code.clone(), row.label.clone()))
            .collect()
    }
}

/// 記号 → 名前
pub type Labels = BTreeMap<String, String>;

/// **分類ごとに、CSV に行があれば CSV、無ければ表。** 重ねると、CSV から消した理由が表から戻ってくる
pub fn pick(csv: Reasons, master: Reasons) -> Picked {
    let mut origins = [Origin::Nowhere; 3];
    let mut reasons = Reasons::default();
    for (at, (csv, master)) in csv.into_iter().zip(from_master(master)).enumerate() {
        let from_csv = !csv.is_empty();
        reasons[at] = if from_csv { csv } else { master };
        origins[at] = match (from_csv, reasons[at].is_empty()) {
            (true, _) => Origin::Csv,
            (false, false) => Origin::Master,
            (false, true) => Origin::Nowhere,
        };
    }
    Picked { reasons, origins }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 記号を分ける() {
        for (code, want) in [
            ("0", Kind::Management),
            ("1.5", Kind::Management),
            ("99", Kind::Other),
            (" ９９ ", Kind::Other),
            ("099", Kind::Management),
            ("99.0", Kind::Management),
            ("ｱ", Kind::Sudden),
            ("ー", Kind::Sudden),
            ("G", Kind::Handling),
            ("Ｇ", Kind::Uncounted),
            ("A1", Kind::Uncounted),
            ("", Kind::Uncounted),
        ] {
            assert_eq!(classify(code), want, "{code}");
        }
    }

    #[test]
    fn 休憩の記号() {
        for code in ["0", "０", " 0 ", "\u{3000}０"] {
            assert!(is_rest(code), "{code}");
        }
        for code in ["", "00", "0.0", "O", "1"] {
            assert!(!is_rest(code), "{code}");
        }
    }

    #[test]
    fn 欄の分け方() {
        assert_eq!(cells(r#"1, "a",b"#), ["1", r#""a""#, "b"]);
        assert_eq!(cells(r#""a,""b""",c"#), [r#"a,"b""#, "c"]);
        assert_eq!(cells("\"a\"x,\"b"), ["ax", "b"]);
        assert_eq!(cells("1\tb\tc"), ["1", "b", "c"]);
        assert_eq!(cells("1\tb,c"), ["1\tb", "c"]);
    }

    #[test]
    fn 備考と_直す行の中身も返す() {
        let found = parse_csv("1,0,休憩,\"a,b\"\n 9,x,y \n2,タ,待ち\n".as_bytes());
        assert_eq!(found.notes, [vec!["a,b".to_string()], vec![String::new()], vec![]]);
        assert_eq!((found.problems[0].line, found.problems[0].text.as_str()), (2, "9,x,y"));
    }

    #[test]
    fn 重ねずに分類ごとに選ぶ() {
        let csv = parse_csv("分類,内訳番号,内訳\r\n1,0,休憩\r\n1,99\r\n".as_bytes());
        assert_eq!(csv.problems, []);
        let one = |code: &str, label: &str| Reason {
            code: code.into(),
            label: label.into(),
        };
        let found = pick(
            csv.reasons,
            [
                vec![one("1", "使わない")],
                vec![one("タ", "段取り"), one("ツ", " ")],
                vec![],
            ],
        );
        assert_eq!(
            found.origins,
            [Origin::Csv, Origin::Master, Origin::Nowhere]
        );
        let labels: Vec<_> = found.labels().into_iter().collect();
        let want = [("0", "休憩"), ("99", ""), ("タ", "段取り")];
        assert_eq!(labels, want.map(|(a, b)| (a.to_string(), b.to_string())));
    }
}
