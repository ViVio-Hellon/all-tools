//! 日本の祝日(元: `calendar_app/holiday.py`。さらに元は VBA の modHoliday / ktHolidayName)
//!
//! 元の計算の出典と著作権の表示(原文のまま)
//!
//! ```text
//! '_/  --- VB / VBA 版 ( Update: 2018/12/8 ) ---
//! '_/  CopyRight(C) K.Tsunoda(AddinBox) 2001 All Rights Reserved.
//! '_/  ( AddinBox  http://addinbox.sakura.ne.jp/index.htm )
//! '_/  この祝日マクロは『kt関数アドイン』で使用しているものです。
//! '_/  (*1)このマクロを引用するに当たっては、必ずこのコメントも
//! '_/      一緒に引用する事とします。
//! '_/  (*2)他サイト上で本マクロを直接引用する事は、ご遠慮願います。
//! '_/      【 http://addinbox.sakura.ne.jp/holiday_logic.htm 】
//! '_/      へのリンクによる紹介で対応して下さい。
//! ```

use chrono::{Datelike, Days, NaiveDate, Weekday};

/// 第何の何曜か
fn is_nth(d: NaiveDate, nth: u32, week: Weekday) -> bool {
    d.day0() / 7 + 1 == nth && d.weekday() == week
}

/// 春分・秋分の日の略算(『新こよみ便利帳』の式)。範囲の外は 99
fn equinox(year: i32, old: f64, now: f64, late: f64) -> u32 {
    let (base, from) = match year {
        ..=1947 | 2151.. => return 99,
        1948..=1979 => (old, 1983),
        1980..=2099 => (now, 1980),
        _ => (late, 1980),
    };
    // 引く数は 0 の方向へ切り捨て(VBA の Fix)
    (base + 0.242194 * f64::from(year - 1980) - f64::from((year - from) / 4)) as u32
}

fn on(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).expect("決まった日付")
}

/// 振替休日を見ない、その日だけの祝日
fn base(d: NaiveDate) -> &'static str {
    use Weekday::{Mon, Sun, Tue, Wed};
    if d < on(1948, 7, 20) {
        return "";
    }
    let (y, m, day, week) = (d.year(), d.month(), d.day(), d.weekday());
    let when = |yes: bool, name: &'static str| if yes { name } else { "" };
    match m {
        1 if day == 1 => "元日",
        1 => when(if y >= 2000 { is_nth(d, 2, Mon) } else { day == 15 }, "成人の日"),
        2 => match day {
            11 => when(y >= 1967, "建国記念の日"),
            23 => when(y >= 2020, "天皇誕生日"),
            24 => when(y == 1989, "昭和天皇の大喪の礼"),
            _ => "",
        },
        3 => when(day == equinox(y, 20.8357, 20.8431, 21.8510), "春分の日"),
        4 => match (day, y) {
            (29, 2007..) => "昭和の日",
            (29, 1989..) => "みどりの日",
            (29, _) => "天皇誕生日",
            (30, 2019) => "国民の休日",
            (10, 1959) => "皇太子明仁親王の結婚の儀",
            _ => "",
        },
        5 => match day {
            3 => "憲法記念日",
            4 if y >= 2007 => "みどりの日",
            // 日曜は「只の日曜」、月曜は「憲法記念日の振替休日」(2006年まで)
            4 => when(y >= 1986 && !matches!(week, Sun | Mon), "国民の休日"),
            5 => "こどもの日",
            // 5/3・5/4 が日曜のときだけ、ここで決める
            6 => when(y >= 2007 && matches!(week, Tue | Wed), "振替休日"),
            1 => when(y == 2019, "即位の日"),
            2 => when(y == 2019, "国民の休日"),
            _ => "",
        },
        6 => when((y, day) == (1993, 9), "皇太子徳仁親王の結婚の儀"),
        7 => match (y, day) {
            // 2020・2021 は五輪の特別な決まり
            (2021, 22) | (2020, 23) => "海の日",
            (2021, 23) | (2020, 24) => "スポーツの日",
            (2020 | 2021, _) => "",
            (2003.., _) => when(is_nth(d, 3, Mon), "海の日"),
            (1996.., 20) => "海の日",
            _ => "",
        },
        8 => match (y, day) {
            (2021, 8) | (2020, 10) => "山の日",
            (2020 | 2021, _) => "",
            (2016.., 11) => "山の日",
            _ => "",
        },
        9 => {
            let autumn = equinox(y, 23.2588, 23.2488, 24.2488);
            if day == autumn {
                "秋分の日"
            } else if y >= 2003 {
                if is_nth(d, 3, Mon) { "敬老の日" } else { when(week == Tue && day + 1 == autumn, "国民の休日") }
            } else {
                when(y >= 1966 && day == 15, "敬老の日")
            }
        }
        10 => match y {
            2020 | 2021 => "",
            2022.. => when(is_nth(d, 2, Mon), "スポーツの日"),
            2000.. if is_nth(d, 2, Mon) => "体育の日",
            2000.. => when((y, day) == (2019, 22), "即位礼正殿の儀"),
            1966.. => when(day == 10, "体育の日"),
            _ => "",
        },
        11 => match (day, y) {
            (3, _) => "文化の日",
            (23, _) => "勤労感謝の日",
            (12, 1990) => "即位礼正殿の儀",
            _ => "",
        },
        12 => when(day == 23 && (1989..=2018).contains(&y), "天皇誕生日"),
        _ => "",
    }
}

/// 祝日の名前。祝日でなければ空
pub fn holiday_name(d: NaiveDate) -> &'static str {
    let name = base(d);
    if !name.is_empty() {
        return name;
    }
    let sunday = d.checked_sub_days(Days::new(1));
    if d.weekday() == Weekday::Mon && d >= on(1973, 4, 12) && sunday.is_some_and(|s| !base(s).is_empty()) {
        return "振替休日";
    }
    ""
}
