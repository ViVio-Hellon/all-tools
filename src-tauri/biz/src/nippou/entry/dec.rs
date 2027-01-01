//! Python の `Decimal`(有効数字 28 桁・半分は偶数の側)にあたる10進の数。時間の割り振りだけが使う
//!
//! 桁の数え方まで同じにするのは、割り算の端数で 5分刻みの寄せ方が変わるため

use std::cmp::Ordering;
use std::iter::Sum;
use std::ops::{Add, Div, Mul, Sub};

use num_bigint::BigInt;
use num_traits::{Signed, ToPrimitive, Zero};

use crate::pynum::repr;

const DIGITS: usize = 28;

/// 整数にするときの丸め方
#[derive(Clone, Copy, PartialEq)]
pub enum To {
    /// 半分は 0 から遠い側へ
    Nearest,
    Floor,
    Ceiling,
}

/// `digits × 10^exp`
#[derive(Clone, Debug)]
pub struct Dec {
    digits: BigInt,
    exp: i32,
}

fn ten(n: usize) -> BigInt {
    BigInt::from(10).pow(n as u32)
}

/// 正の数を割って、半分は偶数の側へ寄せる
fn half_even(top: &BigInt, bottom: &BigInt) -> BigInt {
    let (q, r): (BigInt, BigInt) = (top / bottom, top % bottom);
    match (r * 2u8).cmp(bottom) {
        Ordering::Greater => q + 1,
        Ordering::Equal if (&q % 2) != BigInt::zero() => q + 1,
        _ => q,
    }
}

impl Dec {
    /// 読めない・無限大は `None`
    pub fn parse(text: &str) -> Option<Self> {
        let (body, power) = match text.find(['e', 'E']) {
            Some(at) => (&text[..at], text[at + 1..].parse::<i32>().ok()?),
            None => (text, 0),
        };
        let (negative, body) = match body.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, body.strip_prefix('+').unwrap_or(body)),
        };
        let (whole, part) = body.split_once('.').unwrap_or((body, ""));
        let digits = format!("{whole}{part}");
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let digits: BigInt = digits.parse().ok()?;
        Some(Self { digits: if negative { -digits } else { digits }, exp: power - part.len() as i32 })
    }
    /// `Decimal(repr(v))`
    pub fn of(v: f64) -> Option<Self> {
        Self::parse(&repr(v))
    }
    fn count(&self) -> usize {
        if self.digits.is_zero() { 1 } else { self.digits.abs().to_string().len() }
    }
    /// 28 桁に丸める
    fn fit(self) -> Self {
        let over = self.count().saturating_sub(DIGITS);
        if over == 0 {
            return self;
        }
        let rounded = half_even(&self.digits.abs(), &ten(over));
        Self { digits: if self.digits.is_negative() { -rounded } else { rounded }, exp: self.exp + over as i32 }.fit()
    }
    fn at(&self, exp: i32) -> BigInt {
        &self.digits * ten((self.exp - exp) as usize)
    }
    pub fn positive(&self) -> bool {
        self.digits.is_positive()
    }
    pub fn negative(&self) -> bool {
        self.digits.is_negative()
    }
    pub fn whole(&self, to: To) -> i64 {
        if self.exp >= 0 {
            return self.at(0).to_i64().unwrap_or(i64::MAX);
        }
        let unit = ten(-self.exp as usize);
        let (q, r): (BigInt, BigInt) = (&self.digits / &unit, &self.digits % &unit);
        let sign = if self.digits.is_negative() { -1i64 } else { 1 };
        let more = match to {
            To::Nearest => r.abs() * 2 >= unit,
            To::Floor => r.is_negative(),
            To::Ceiling => r.is_positive(),
        };
        (q + if more { sign } else { 0 }).to_i64().unwrap_or(i64::MAX)
    }
    /// 終わりの 0 を落とす
    pub fn plain(&self) -> Self {
        let mut out = self.clone().fit();
        if out.digits.is_zero() {
            out.exp = 0;
        }
        while !out.digits.is_zero() && (&out.digits % 10) == BigInt::zero() {
            out.digits /= 10;
            out.exp += 1;
        }
        out
    }
    /// 小数2桁に四捨五入して、終わりの 0 を落とす
    pub fn cents(&self) -> Self {
        let n = (self * &Self { digits: 100.into(), exp: 0 }).whole(To::Nearest);
        Self { digits: n.into(), exp: -2 }.plain()
    }
    /// 指数を使わない書き方(`format(v, "f")`)
    pub fn fixed(&self) -> String {
        if self.exp >= 0 {
            return self.at(0).to_string();
        }
        let n = -self.exp as usize;
        let text = format!("{:0>1$}", self.digits.abs().to_string(), n + 1);
        format!("{}{}.{}", if self.digits.is_negative() { "-" } else { "" }, &text[..text.len() - n], &text[text.len() - n..])
    }
    pub fn float(&self) -> f64 {
        format!("{}e{}", self.digits, self.exp).parse().unwrap_or(0.0)
    }
}

/// `str(Decimal)`
impl std::fmt::Display for Dec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digits = self.digits.abs().to_string();
        let lead = self.exp + digits.len() as i32 - 1;
        if self.exp <= 0 && lead >= -6 {
            return f.write_str(&self.fixed());
        }
        let dot = if digits.len() > 1 { "." } else { "" };
        write!(f, "{}{}{dot}{}E{lead:+}", if self.digits.is_negative() { "-" } else { "" }, &digits[..1], &digits[1..])
    }
}

impl From<i64> for Dec {
    fn from(n: i64) -> Self {
        Self { digits: n.into(), exp: 0 }
    }
}

impl Add for &Dec {
    type Output = Dec;
    fn add(self, other: &Dec) -> Dec {
        let exp = self.exp.min(other.exp);
        Dec { digits: self.at(exp) + other.at(exp), exp }.fit()
    }
}

impl Sub for &Dec {
    type Output = Dec;
    fn sub(self, other: &Dec) -> Dec {
        self + &Dec { digits: -&other.digits, exp: other.exp }
    }
}

impl Mul for &Dec {
    type Output = Dec;
    fn mul(self, other: &Dec) -> Dec {
        Dec { digits: &self.digits * &other.digits, exp: self.exp + other.exp }.fit()
    }
}

/// 割る数は 0 でないこと
impl Div for &Dec {
    type Output = Dec;
    fn div(self, other: &Dec) -> Dec {
        let ideal = self.exp - other.exp;
        if self.digits.is_zero() {
            return Dec { digits: BigInt::zero(), exp: ideal };
        }
        let shift = (other.count() + DIGITS + 1).saturating_sub(self.count());
        let (top, bottom) = (self.digits.abs() * ten(shift), other.digits.abs());
        let (mut q, r) = (&top / &bottom, &top % &bottom);
        let mut exp = ideal - shift as i32;
        if r.is_zero() {
            while exp < ideal && (&q % 10) == BigInt::zero() {
                q /= 10;
                exp += 1;
            }
        } else if (&q % 5) == BigInt::zero() {
            q += 1;                                       // ちょうど半分に見えないようにする
        }
        Dec { digits: if self.digits.is_negative() != other.digits.is_negative() { -q } else { q }, exp }.fit()
    }
}

impl<'a> Sum<&'a Dec> for Dec {
    fn sum<I: Iterator<Item = &'a Dec>>(all: I) -> Dec {
        all.fold(Dec::from(0), |sum, v| &sum + v)
    }
}

impl PartialEq for Dec {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Dec {}

impl PartialOrd for Dec {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Dec {
    fn cmp(&self, other: &Self) -> Ordering {
        let exp = self.exp.min(other.exp);
        self.at(exp).cmp(&other.at(exp))
    }
}
