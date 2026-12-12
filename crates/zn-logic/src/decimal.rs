//! Exact decimals for formula computes (docs/decisions.md 4 "Module authoring", the formula
//! specification `spec/vectors/formula.json`): a [`Dec`] is an integer count of `10^-scale` units, the
//! form `@znova/sdk/decimal` and Postgres `numeric` use, so all three give the same digits.
//!
//! - [`Big`] is the count: a sign and base-10^9 limbs (decimal limbs make text and powers of ten
//!   cheap). Add, subtract, schoolbook multiply, divide with remainder (Knuth's algorithm D), compare.
//! - [`Dec`] adds the scale: exact `add`, `sub` (the larger scale), `mul` (the sum of the scales),
//!   and the two cuts to a scale, [`Dec::div`] and [`Dec::round`], by a [`Rounding`] mode, applied
//!   once to the exact value. Text in and out is the canonical form `-?(0|[1-9][0-9]*)(\.[0-9]+)?`,
//!   exactly `scale` decimals, a `-` only for a non-zero value (zero is never negative).
//! - The range is Postgres `numeric`'s: at most [`MAX_INTEGER_DIGITS`] digits before the point and
//!   [`MAX_SCALE`] after it. A result past either is an [`Overflow`] (Postgres raises `22003` past the
//!   first; past the second it would round a product, which a formula that passed `zn check` never
//!   reaches: formula scales are at most 255).
//!
//! Own code, no dependency (decisions 10): `rust_decimal` holds 28 digits, while `numeric` and
//! JavaScript's `BigInt` are unbounded.

use std::cmp::Ordering;
use std::fmt::{self, Write as _};
use std::str::FromStr;

pub use zn_engine::manifest::Rounding;

/// One limb holds nine decimal digits.
const BASE: u64 = 1_000_000_000;
const LIMB_DIGITS: usize = 9;

/// Most digits before the point: Postgres `numeric`'s limit (larger values raise `22003` there).
pub const MAX_INTEGER_DIGITS: usize = 131_072;

/// Most digits after the point: Postgres `numeric`'s display scale limit.
pub const MAX_SCALE: u16 = 16_383;

/// A result outside what a formula may store: the write path answers `ZN-H409` for every evaluator
/// (SQL raises `22003`, mapped the same way).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overflow {
    /// More than [`MAX_INTEGER_DIGITS`] digits before the point or [`MAX_SCALE`] after it.
    Range,
    /// The value has more integer digits than the target `decimal(precision, scale)` keeps.
    Precision { precision: u8, scale: u8 },
    /// The value has more decimals than the target keeps (a formula `zn check` refuses, `ZN-E270`:
    /// the database would round it silently, so it is never stored).
    Scale { scale: u8 },
}

impl Overflow {
    /// The code the write path answers with.
    #[must_use]
    pub const fn code(self) -> &'static str {
        "ZN-H409"
    }
}

impl fmt::Display for Overflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Range => write!(
                f,
                "{}: the value is beyond {MAX_INTEGER_DIGITS} digits before the point or {MAX_SCALE} after it",
                self.code()
            ),
            Self::Precision { precision, scale } => write!(
                f,
                "{}: the value does not fit decimal({precision}, {scale})",
                self.code()
            ),
            Self::Scale { scale } => write!(
                f,
                "{}: the value has more than {scale} decimals",
                self.code()
            ),
        }
    }
}

impl std::error::Error for Overflow {}

/// Text that is not a canonical decimal `-?(0|[1-9][0-9]*)(\.[0-9]+)?`, or one past the range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotDecimal;

impl NotDecimal {
    /// The code a value that does not fit its field answers with.
    #[must_use]
    pub const fn code(self) -> &'static str {
        "ZN-H409"
    }
}

impl fmt::Display for NotDecimal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: not a decimal such as \"-12.50\" within {MAX_INTEGER_DIGITS} digits before the point and {MAX_SCALE} after it",
            self.code()
        )
    }
}

impl std::error::Error for NotDecimal {}

// ── Big: a sign and base-10^9 limbs ──

/// An integer of any size: base-10^9 limbs, least significant first, no zero limb at the top (zero
/// has no limbs and is never negative).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Big {
    neg: bool,
    limbs: Vec<u32>,
}

impl Big {
    /// Zero.
    #[must_use]
    pub fn zero() -> Self {
        Self::default()
    }

    fn from_parts(neg: bool, mut limbs: Vec<u32>) -> Self {
        trim(&mut limbs);
        Self {
            neg: neg && !limbs.is_empty(),
            limbs,
        }
    }

    /// `n` as a `Big`.
    #[must_use]
    pub fn from_u64(n: u64) -> Self {
        let mut limbs = Vec::new();
        let mut rest = n;
        while rest > 0 {
            limbs.push(limb(rest % BASE));
            rest /= BASE;
        }
        Self { neg: false, limbs }
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    #[must_use]
    pub fn is_negative(&self) -> bool {
        self.neg
    }

    /// -1, 0 or 1.
    #[must_use]
    pub fn signum(&self) -> i8 {
        match (self.is_zero(), self.neg) {
            (true, _) => 0,
            (false, true) => -1,
            (false, false) => 1,
        }
    }

    #[must_use]
    pub fn negated(&self) -> Self {
        Self::from_parts(!self.neg, self.limbs.clone())
    }

    #[must_use]
    pub fn abs(&self) -> Self {
        Self::from_parts(false, self.limbs.clone())
    }

    /// How many decimal digits the magnitude has (0 for zero).
    #[must_use]
    pub fn digits(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(&top) => (self.limbs.len() - 1) * LIMB_DIGITS + decimal_len(top),
        }
    }

    #[must_use]
    pub fn add(&self, other: &Self) -> Self {
        if self.neg == other.neg {
            return Self::from_parts(self.neg, add_mag(&self.limbs, &other.limbs));
        }
        match cmp_mag(&self.limbs, &other.limbs) {
            Ordering::Equal => Self::zero(),
            Ordering::Greater => Self::from_parts(self.neg, sub_mag(&self.limbs, &other.limbs)),
            Ordering::Less => Self::from_parts(other.neg, sub_mag(&other.limbs, &self.limbs)),
        }
    }

    #[must_use]
    pub fn sub(&self, other: &Self) -> Self {
        self.add(&other.negated())
    }

    #[must_use]
    pub fn mul(&self, other: &Self) -> Self {
        Self::from_parts(self.neg != other.neg, mul_mag(&self.limbs, &other.limbs))
    }

    /// The quotient truncated toward zero and the remainder (the sign of `self`), or `None` when
    /// `divisor` is zero.
    #[must_use]
    pub fn div_rem(&self, divisor: &Self) -> Option<(Self, Self)> {
        let (q, r) = divmod_mag(&self.limbs, &divisor.limbs)?;
        Some((
            Self::from_parts(self.neg != divisor.neg, q),
            Self::from_parts(self.neg, r),
        ))
    }

    /// `self * 10^n`.
    #[must_use]
    pub fn shifted(&self, n: usize) -> Self {
        if self.is_zero() || n == 0 {
            return self.clone();
        }
        let mut limbs = vec![0; n / LIMB_DIGITS];
        limbs.extend(mul_small(&self.limbs, pow10_small(n % LIMB_DIGITS)));
        Self::from_parts(self.neg, limbs)
    }

    /// `10^n`.
    #[must_use]
    pub fn pow10(n: usize) -> Self {
        Self::from_u64(1).shifted(n)
    }

    /// Compares by value.
    #[must_use]
    pub fn compare(&self, other: &Self) -> Ordering {
        match (self.neg, other.neg) {
            (false, true) => Ordering::Greater,
            (true, false) => Ordering::Less,
            (false, false) => cmp_mag(&self.limbs, &other.limbs),
            (true, true) => cmp_mag(&other.limbs, &self.limbs),
        }
    }

    /// The magnitude's decimal digits, without sign or leading zeros (`"0"` for zero).
    fn magnitude_text(&self) -> String {
        let Some((top, rest)) = self.limbs.split_last() else {
            return "0".to_owned();
        };
        let mut out = top.to_string();
        for l in rest.iter().rev() {
            // Nine digits per limb below the top; writing to a String cannot fail.
            let _ = write!(out, "{l:09}");
        }
        out
    }

    /// Decimal digits (ASCII, no sign) to a magnitude; `None` when any byte is not a digit.
    fn from_digits(neg: bool, digits: &[u8]) -> Option<Self> {
        let mut limbs = Vec::with_capacity(digits.len() / LIMB_DIGITS + 1);
        for chunk in digits.rchunks(LIMB_DIGITS) {
            let mut v: u32 = 0;
            for &b in chunk {
                if !b.is_ascii_digit() {
                    return None;
                }
                v = v * 10 + u32::from(b - b'0');
            }
            limbs.push(v);
        }
        Some(Self::from_parts(neg, limbs))
    }
}

impl fmt::Display for Big {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.neg {
            f.write_str("-")?;
        }
        f.write_str(&self.magnitude_text())
    }
}

/// A value below [`BASE`] as a limb (every caller reduces it first).
fn limb(v: u64) -> u32 {
    u32::try_from(v % BASE).unwrap_or(0)
}

fn trim(limbs: &mut Vec<u32>) {
    while limbs.last() == Some(&0) {
        limbs.pop();
    }
}

fn decimal_len(mut v: u32) -> usize {
    let mut n = 0;
    while v > 0 {
        n += 1;
        v /= 10;
    }
    n
}

fn pow10_small(n: usize) -> u32 {
    [
        1,
        10,
        100,
        1_000,
        10_000,
        100_000,
        1_000_000,
        10_000_000,
        100_000_000,
    ]
    .get(n)
    .copied()
    .unwrap_or(1)
}

fn cmp_mag(a: &[u32], b: &[u32]) -> Ordering {
    a.len()
        .cmp(&b.len())
        .then_with(|| a.iter().rev().cmp(b.iter().rev()))
}

fn add_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (long, short) = if a.len() >= b.len() { (a, b) } else { (b, a) };
    let mut out = Vec::with_capacity(long.len() + 1);
    let mut carry = 0u64;
    for (i, &x) in long.iter().enumerate() {
        let sum = u64::from(x) + u64::from(short.get(i).copied().unwrap_or(0)) + carry;
        out.push(limb(sum));
        carry = sum / BASE;
    }
    if carry > 0 {
        out.push(limb(carry));
    }
    out
}

/// `a - b` for `a >= b`.
fn sub_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len());
    let mut borrow = 0u64;
    for (i, &x) in a.iter().enumerate() {
        let take = u64::from(b.get(i).copied().unwrap_or(0)) + borrow;
        let have = u64::from(x);
        if have >= take {
            out.push(limb(have - take));
            borrow = 0;
        } else {
            out.push(limb(have + BASE - take));
            borrow = 1;
        }
    }
    trim(&mut out);
    out
}

fn mul_small(a: &[u32], m: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + 1);
    let mut carry = 0u64;
    for &x in a {
        let p = u64::from(x) * u64::from(m) + carry;
        out.push(limb(p));
        carry = p / BASE;
    }
    if carry > 0 {
        out.push(limb(carry));
    }
    out
}

/// Schoolbook product. Each step adds at most `(BASE - 1)^2 + 2 (BASE - 1) < 2^64`.
fn mul_mag(a: &[u32], b: &[u32]) -> Vec<u32> {
    if a.is_empty() || b.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u64; a.len() + b.len()];
    for (i, &x) in a.iter().enumerate() {
        let mut carry = 0u64;
        for (j, &y) in b.iter().enumerate() {
            let at = i + j;
            let cur = out[at] + u64::from(x) * u64::from(y) + carry;
            out[at] = cur % BASE;
            carry = cur / BASE;
        }
        let mut at = i + b.len();
        while carry > 0 {
            let cur = out[at] + carry;
            out[at] = cur % BASE;
            carry = cur / BASE;
            at += 1;
        }
    }
    let mut limbs: Vec<u32> = out.into_iter().map(limb).collect();
    trim(&mut limbs);
    limbs
}

/// `a / m` and `a % m` for a one-limb divisor `m > 0`.
fn divmod_small(a: &[u32], m: u32) -> (Vec<u32>, u32) {
    let mut q = vec![0u32; a.len()];
    let mut rem = 0u64;
    for i in (0..a.len()).rev() {
        let cur = rem * BASE + u64::from(a[i]);
        q[i] = limb(cur / u64::from(m));
        rem = cur % u64::from(m);
    }
    trim(&mut q);
    (q, limb(rem))
}

/// How often algorithm D added the divisor back (step D6), so a test can show the rare path ran.
#[cfg(test)]
static ADD_BACKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Quotient and remainder of magnitudes (Knuth, TAOCP vol. 2, 4.3.1, algorithm D, in base 10^9);
/// `None` for a zero divisor.
fn divmod_mag(num: &[u32], den: &[u32]) -> Option<(Vec<u32>, Vec<u32>)> {
    match den {
        [] => return None,
        [single] => {
            let (quot, rem) = divmod_small(num, *single);
            let mut rem = vec![rem];
            trim(&mut rem);
            return Some((quot, rem));
        }
        _ => {}
    }
    if cmp_mag(num, den) == Ordering::Less {
        return Some((Vec::new(), num.to_vec()));
    }
    let len = den.len();
    let steps = num.len() - len;
    // D1: normalise so the divisor's top limb is at least BASE / 2.
    let top = den.last().copied().unwrap_or(1);
    let norm = limb(BASE / (u64::from(top) + 1));
    let div = mul_small(den, norm);
    let mut rem = mul_small(num, norm);
    rem.resize(num.len() + 1, 0);
    let div_top = u64::from(div[len - 1]);
    let div_next = u64::from(div[len - 2]);
    let mut quot = vec![0u32; steps + 1];
    for j in (0..=steps).rev() {
        // D3: estimate the quotient limb from the top two limbs, then correct it at most twice.
        let head = u64::from(rem[j + len]) * BASE + u64::from(rem[j + len - 1]);
        let mut qhat = head / div_top;
        let mut rhat = head % div_top;
        while qhat >= BASE || qhat * div_next > rhat * BASE + u64::from(rem[j + len - 2]) {
            qhat -= 1;
            rhat += div_top;
            if rhat >= BASE {
                break;
            }
        }
        // D4: multiply and subtract.
        let mut borrow: i64 = 0;
        let mut carry: u64 = 0;
        for (i, &limb_of_div) in div.iter().enumerate() {
            let product = qhat * u64::from(limb_of_div) + carry;
            carry = product / BASE;
            let diff = i64::from(rem[i + j]) - i64::try_from(product % BASE).unwrap_or(0) + borrow;
            if diff < 0 {
                rem[i + j] = limb(u64::try_from(diff + i64::from(limb(BASE - 1)) + 1).unwrap_or(0));
                borrow = -1;
            } else {
                rem[i + j] = limb(u64::try_from(diff).unwrap_or(0));
                borrow = 0;
            }
        }
        let diff = i64::from(rem[j + len]) - i64::try_from(carry).unwrap_or(0) + borrow;
        if diff < 0 {
            // D6: the estimate was one too large; add the divisor back.
            #[cfg(test)]
            ADD_BACKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            rem[j + len] = limb(u64::try_from(diff + i64::from(limb(BASE - 1)) + 1).unwrap_or(0));
            qhat -= 1;
            let mut back = 0u64;
            for (i, &limb_of_div) in div.iter().enumerate() {
                let sum = u64::from(rem[i + j]) + u64::from(limb_of_div) + back;
                rem[i + j] = limb(sum);
                back = sum / BASE;
            }
            rem[j + len] = limb(u64::from(rem[j + len]) + back);
        } else {
            rem[j + len] = limb(u64::try_from(diff).unwrap_or(0));
        }
        quot[j] = limb(qhat);
    }
    // D8: the remainder is the low part, divided by the normalising factor.
    rem.truncate(len);
    trim(&mut rem);
    let (rem, _) = divmod_small(&rem, norm);
    trim(&mut quot);
    Some((quot, rem))
}

// ── Dec ──

/// An exact decimal: `units * 10^-scale`. Two are equal when their text is (`1.50` is not `1.5`;
/// [`Dec::compare`] compares by value).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dec {
    units: Big,
    scale: u16,
}

impl Dec {
    /// `units * 10^-scale`, checked against the range.
    ///
    /// # Errors
    /// [`Overflow::Range`] past [`MAX_INTEGER_DIGITS`] or [`MAX_SCALE`].
    pub fn new(units: Big, scale: u16) -> Result<Self, Overflow> {
        let d = Self { units, scale };
        if scale > MAX_SCALE || d.integer_digits() > MAX_INTEGER_DIGITS {
            return Err(Overflow::Range);
        }
        Ok(d)
    }

    /// Zero at scale 0: a `sum` over no rows.
    #[must_use]
    pub fn zero() -> Self {
        Self {
            units: Big::zero(),
            scale: 0,
        }
    }

    /// The count of `10^-scale` units.
    #[must_use]
    pub fn units(&self) -> &Big {
        &self.units
    }

    #[must_use]
    pub fn scale(&self) -> u16 {
        self.scale
    }

    #[must_use]
    pub fn is_zero(&self) -> bool {
        self.units.is_zero()
    }

    /// Digits before the point (0 for a value below 1 in magnitude).
    #[must_use]
    pub fn integer_digits(&self) -> usize {
        self.units.digits().saturating_sub(usize::from(self.scale))
    }

    /// Both counts at the larger scale.
    fn aligned(&self, other: &Self) -> (Big, Big, u16) {
        let scale = self.scale.max(other.scale);
        (
            self.units.shifted(usize::from(scale - self.scale)),
            other.units.shifted(usize::from(scale - other.scale)),
            scale,
        )
    }

    /// The exact sum, at the larger scale.
    ///
    /// # Errors
    /// [`Overflow::Range`] past the range.
    pub fn add(&self, other: &Self) -> Result<Self, Overflow> {
        let (a, b, scale) = self.aligned(other);
        Self::new(a.add(&b), scale)
    }

    /// The exact difference, at the larger scale.
    ///
    /// # Errors
    /// [`Overflow::Range`] past the range.
    pub fn sub(&self, other: &Self) -> Result<Self, Overflow> {
        let (a, b, scale) = self.aligned(other);
        Self::new(a.sub(&b), scale)
    }

    /// The exact product, at the sum of the scales.
    ///
    /// # Errors
    /// [`Overflow::Range`] past the range.
    pub fn mul(&self, other: &Self) -> Result<Self, Overflow> {
        let scale = u32::from(self.scale) + u32::from(other.scale);
        let scale = u16::try_from(scale).map_err(|_| Overflow::Range)?;
        Self::new(self.units.mul(&other.units), scale)
    }

    /// The exact quotient cut to `scale` by `mode`; `None` when `other` is zero.
    ///
    /// # Errors
    /// [`Overflow::Range`] past the range.
    pub fn div(&self, other: &Self, scale: u16, mode: Rounding) -> Result<Option<Self>, Overflow> {
        if other.is_zero() {
            return Ok(None);
        }
        if scale > MAX_SCALE {
            return Err(Overflow::Range);
        }
        // self / other = (a / 10^sa) / (b / 10^sb); in units of 10^-scale:
        // a * 10^(scale + sb) / (b * 10^sa).
        let n = self
            .units
            .shifted(usize::from(scale) + usize::from(other.scale));
        let d = other.units.shifted(usize::from(self.scale));
        Self::new(cut(&n, &d, mode), scale).map(Some)
    }

    /// The value with exactly `scale` decimals: zero-padded, or cut by `mode`.
    ///
    /// # Errors
    /// [`Overflow::Range`] past the range.
    pub fn round(&self, scale: u16, mode: Rounding) -> Result<Self, Overflow> {
        if scale >= self.scale {
            return Self::new(self.units.shifted(usize::from(scale - self.scale)), scale);
        }
        let d = Big::pow10(usize::from(self.scale - scale));
        Self::new(cut(&self.units, &d, mode), scale)
    }

    /// Compares by value (`1.50` equals `1.5`).
    #[must_use]
    pub fn compare(&self, other: &Self) -> Ordering {
        let (a, b, _) = self.aligned(other);
        a.compare(&b)
    }

    /// The value as the target `decimal(precision, scale)` stores it, refused when it does not fit:
    /// more integer digits than `precision - scale` ([`Overflow::Precision`], as Postgres raises
    /// `22003`), or more decimals than `scale` ([`Overflow::Scale`]: never rounded on store). The
    /// value keeps its own scale (the column pads it).
    ///
    /// # Errors
    /// As above.
    pub fn fits(&self, precision: u8, scale: u8) -> Result<(), Overflow> {
        if self.scale > u16::from(scale) {
            return Err(Overflow::Scale { scale });
        }
        if self.integer_digits() > usize::from(precision.saturating_sub(scale)) {
            return Err(Overflow::Precision { precision, scale });
        }
        Ok(())
    }
}

/// `n / d` (`d` not zero) cut to an integer by `mode`: the quotient truncated toward zero, then one
/// step away from zero where the mode and the remainder say so.
fn cut(n: &Big, d: &Big, mode: Rounding) -> Big {
    let Some((q, r)) = n.div_rem(d) else {
        return Big::zero();
    };
    if r.is_zero() {
        return q;
    }
    let away = n.signum() * d.signum();
    let twice = r.abs().add(&r.abs());
    let half = twice.compare(&d.abs());
    let step = match mode {
        Rounding::Down => false,
        Rounding::Up => true,
        Rounding::Floor => away < 0,
        Rounding::Ceiling => away > 0,
        Rounding::HalfUp => half != Ordering::Less,
        Rounding::HalfEven => {
            half == Ordering::Greater
                || (half == Ordering::Equal && q.limbs.first().is_some_and(|l| l % 2 == 1))
        }
    };
    if !step {
        return q;
    }
    let one = Big::from_u64(1);
    if away < 0 { q.sub(&one) } else { q.add(&one) }
}

impl FromStr for Dec {
    type Err = NotDecimal;

    /// The canonical text `-?(0|[1-9][0-9]*)(\.[0-9]+)?`; `-0` reads as zero.
    fn from_str(s: &str) -> Result<Self, NotDecimal> {
        let (neg, digits) = match s.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, s),
        };
        let (whole, fraction) = match digits.split_once('.') {
            Some((w, f)) if !f.is_empty() => (w, f),
            Some(_) => return Err(NotDecimal),
            None => (digits, ""),
        };
        let whole_ok = whole == "0"
            || (!whole.is_empty()
                && !whole.starts_with('0')
                && whole.bytes().all(|b| b.is_ascii_digit()));
        if !whole_ok || !fraction.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NotDecimal);
        }
        let scale = u16::try_from(fraction.len()).map_err(|_| NotDecimal)?;
        let mut all = Vec::with_capacity(whole.len() + fraction.len());
        all.extend_from_slice(whole.as_bytes());
        all.extend_from_slice(fraction.as_bytes());
        let units = Big::from_digits(neg, &all).ok_or(NotDecimal)?;
        Self::new(units, scale).map_err(|_| NotDecimal)
    }
}

impl fmt::Display for Dec {
    /// The canonical text: exactly `scale` decimals, `-` only for a non-zero value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let digits = self.units.magnitude_text();
        let scale = usize::from(self.scale);
        let padded = if digits.len() <= scale {
            format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
        } else {
            digits
        };
        if self.units.is_negative() {
            f.write_str("-")?;
        }
        let (whole, fraction) = padded.split_at(padded.len() - scale);
        f.write_str(whole)?;
        if scale > 0 {
            f.write_str(".")?;
            f.write_str(fraction)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
