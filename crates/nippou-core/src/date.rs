//! 作業日「2026年8月26日」

use crate::text::{digit, strip};

/// 日付。並べ替えできる
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub year: u32,
    pub month: u32,
    pub day: u32,
}

impl Date {
    /// 「2026年8月26日」だけを読む。`2026/8/26` や、暦に無い日は `None`
    pub fn parse(text: &str) -> Option<Date> {
        let (year, rest) = strip(text).split_once('年')?;
        let (month, rest) = rest.split_once('月')?;
        let day = rest.strip_suffix('日')?;
        let (year, month, day) = (number(year)?, number(month)?, number(day)?);
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let last = match month {
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            1..=12 => 31,
            _ => return None,
        };
        ((1..=9999).contains(&year) && (1..=last).contains(&day)).then_some(Date {
            year,
            month,
            day,
        })
    }

    /// `2026-08-26`
    pub fn iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

fn number(text: &str) -> Option<u32> {
    if text.is_empty() {
        return None;
    }
    text.chars().try_fold(0u32, |total, ch| {
        total.checked_mul(10)?.checked_add(digit(ch)?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 作業日を読む() {
        let want = Some(Date {
            year: 2026,
            month: 8,
            day: 3,
        });
        for text in ["2026年8月3日", " 2026年08月03日 ", "２０２６年８月３日"] {
            assert_eq!(Date::parse(text), want, "{text}");
        }
        for text in [
            "",
            "2026/8/3",
            "2026年2月29日",
            "2026年13月1日",
            "0年1月1日",
            "2026年8月3日x",
            "年月日",
        ] {
            assert_eq!(Date::parse(text), None, "{text}");
        }
        assert!(Date::parse("2024年2月29日").is_some());
        assert_eq!(
            Date::parse("2026年8月3日").map(|d| d.iso()).as_deref(),
            Some("2026-08-03")
        );
    }
}
