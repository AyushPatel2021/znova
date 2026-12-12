#![allow(clippy::unwrap_used)]

use std::cmp::Ordering;

use super::*;

fn d(s: &str) -> Dec {
    s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn big(s: &str) -> Big {
    let (neg, digits) = s.strip_prefix('-').map_or((false, s), |r| (true, r));
    Big::from_digits(neg, digits.as_bytes()).unwrap()
}

const MODES: [Rounding; 6] = [
    Rounding::HalfUp,
    Rounding::HalfEven,
    Rounding::Down,
    Rounding::Up,
    Rounding::Floor,
    Rounding::Ceiling,
];

#[test]
fn text_round_trips_in_canonical_form() {
    for s in [
        "0",
        "1",
        "-1",
        "0.5",
        "-0.05",
        "12.50",
        "0.000",
        "999999999",
        "1000000000",
        "-1000000000.000000001",
        "123456789012345678901234567890.1234567890",
    ] {
        assert_eq!(d(s).to_string(), s);
    }
    assert_eq!(d("-0").to_string(), "0", "zero is never negative");
    assert_eq!(d("-0.00").to_string(), "0.00");
    assert_eq!(d("12.50").scale(), 2);
    assert_eq!(d("0.05").integer_digits(), 0);
    assert_eq!(d("-123.4").integer_digits(), 3);
}

#[test]
fn malformed_text_is_refused() {
    for s in [
        "", "-", "01", "1.", ".5", "1e3", "--1", "1,5", " 1", "+1", "1.-5", "0x10", "NaN",
        "Infinity", "1.2.3",
    ] {
        assert_eq!(s.parse::<Dec>().err(), Some(NotDecimal), "{s:?}");
    }
    assert_eq!(NotDecimal.code(), "ZN-H409");
    assert!(NotDecimal.to_string().starts_with("ZN-H409"));
}

#[test]
fn the_range_is_postgres_numeric_at_the_limit_and_one_above() {
    let at = "9".repeat(MAX_INTEGER_DIGITS);
    assert_eq!(d(&at).integer_digits(), MAX_INTEGER_DIGITS);
    let above = format!("1{}", "0".repeat(MAX_INTEGER_DIGITS));
    assert_eq!(above.parse::<Dec>().err(), Some(NotDecimal));
    assert_eq!(d(&at).add(&d("1")).err(), Some(Overflow::Range));
    let scale_at = format!("0.{}", "1".repeat(usize::from(MAX_SCALE)));
    assert_eq!(d(&scale_at).scale(), MAX_SCALE);
    let scale_above = format!("0.{}", "1".repeat(usize::from(MAX_SCALE) + 1));
    assert_eq!(scale_above.parse::<Dec>().err(), Some(NotDecimal));
    assert_eq!(
        d("0.5").round(MAX_SCALE + 1, Rounding::HalfUp).err(),
        Some(Overflow::Range)
    );
    assert_eq!(
        d("1").div(&d("3"), MAX_SCALE + 1, Rounding::Down).err(),
        Some(Overflow::Range)
    );
    assert!(d("1").div(&d("3"), MAX_SCALE, Rounding::Down).is_ok());
    let wide = Dec::new(Big::from_u64(1), MAX_SCALE).unwrap();
    assert_eq!(wide.mul(&d("0.1")).err(), Some(Overflow::Range));
}

#[test]
fn add_sub_and_mul_are_exact() {
    assert_eq!(d("1.50").add(&d("-1.5")).unwrap().to_string(), "0.00");
    assert_eq!(d("0.1").add(&d("0.02")).unwrap().to_string(), "0.12");
    assert_eq!(d("-5").sub(&d("-7.25")).unwrap().to_string(), "2.25");
    assert_eq!(d("3").sub(&d("5")).unwrap().to_string(), "-2");
    assert_eq!(
        d("999999999").add(&d("1")).unwrap().to_string(),
        "1000000000"
    );
    assert_eq!(
        d("1000000000").sub(&d("1")).unwrap().to_string(),
        "999999999"
    );
    assert_eq!(d("-2.5").mul(&d("0.4")).unwrap().to_string(), "-1.00");
    assert_eq!(d("0.00").mul(&d("-3")).unwrap().to_string(), "0.00");
    assert_eq!(
        d("10000000000000000000000000000000000000007")
            .mul(&d("100000000000000000000000000000000003"))
            .unwrap()
            .to_string(),
        "1000000000000000000000000000000000030000700000000000000000000000000000000021"
    );
}

#[test]
fn big_division_is_exact_with_the_remainder_sign_of_the_dividend() {
    let x = big("123456789012345678901234567890123456789");
    let y = big("98765432109876543210987");
    let (q, r) = x.div_rem(&y).unwrap();
    assert_eq!(q.to_string(), "1249999988609375");
    assert_eq!(r.to_string(), "14063317902772253664");
    let (q, r) = x.negated().div_rem(&y).unwrap();
    assert_eq!(q.to_string(), "-1249999988609375", "toward zero");
    assert_eq!(r.to_string(), "-14063317902772253664");
    let (q, r) = big("5").div_rem(&big("-1000000000000")).unwrap();
    assert!(q.is_zero() && r.to_string() == "5");
    assert!(x.div_rem(&Big::zero()).is_none());
}

/// A small deterministic generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// Limbs that stress algorithm D: zeros, ones, halves of the base, the base minus one, random.
    fn big(&mut self, max_limbs: u64) -> Big {
        let n = 1 + self.below(max_limbs);
        let limbs = (0..n)
            .map(|_| match self.below(6) {
                0 => 0,
                1 => 1,
                2 => 499_999_999,
                3 => 500_000_000,
                4 => 999_999_999,
                _ => limb(self.below(BASE)),
            })
            .collect();
        Big::from_parts(self.below(2) == 0, limbs)
    }
}

#[test]
fn division_meets_its_identity_on_random_and_extreme_limbs() {
    let mut rng = Rng(0x5EED);
    let before = ADD_BACKS.load(std::sync::atomic::Ordering::Relaxed);
    for _ in 0..20_000 {
        let n = rng.big(8);
        let m = rng.big(5);
        let Some((q, r)) = n.div_rem(&m) else {
            assert!(m.is_zero());
            continue;
        };
        assert_eq!(q.mul(&m).add(&r), n, "q * d + r = n for {n} / {m}");
        assert_eq!(r.abs().compare(&m.abs()), Ordering::Less, "|r| < |d|");
        assert!(r.is_zero() || r.is_negative() == n.is_negative());
    }
    let after = ADD_BACKS.load(std::sync::atomic::Ordering::Relaxed);
    assert!(after > before, "the add-back step (D6) ran");
}

#[test]
fn every_mode_cuts_ties_and_signs_as_specified() {
    // value, then half_up, half_even, down, up, floor, ceiling at scale 0
    let table = [
        ("2.5", ["3", "2", "2", "3", "2", "3"]),
        ("3.5", ["4", "4", "3", "4", "3", "4"]),
        ("-2.5", ["-3", "-2", "-2", "-3", "-3", "-2"]),
        ("-3.5", ["-4", "-4", "-3", "-4", "-4", "-3"]),
        ("2.4", ["2", "2", "2", "3", "2", "3"]),
        ("2.6", ["3", "3", "2", "3", "2", "3"]),
        ("-0.4", ["0", "0", "0", "-1", "-1", "0"]),
        ("0.0", ["0", "0", "0", "0", "0", "0"]),
        ("7", ["7", "7", "7", "7", "7", "7"]),
    ];
    for (value, expect) in table {
        for (mode, want) in MODES.iter().zip(expect) {
            assert_eq!(
                d(value).round(0, *mode).unwrap().to_string(),
                want,
                "{value} {mode:?}"
            );
        }
    }
    assert_eq!(
        d("1.5").round(3, Rounding::Down).unwrap().to_string(),
        "1.500"
    );
    assert_eq!(
        d("-0.001").round(2, Rounding::HalfUp).unwrap().to_string(),
        "0.00"
    );
}

#[test]
fn division_cuts_once_to_the_scale() {
    let div = |a: &str, b: &str, s: u16, m: Rounding| {
        d(a).div(&d(b), s, m).unwrap().map(|v| v.to_string())
    };
    assert_eq!(div("1", "3", 2, Rounding::HalfUp).as_deref(), Some("0.33"));
    assert_eq!(div("2", "3", 2, Rounding::HalfUp).as_deref(), Some("0.67"));
    assert_eq!(div("-2", "3", 0, Rounding::Floor).as_deref(), Some("-1"));
    assert_eq!(div("-2", "3", 0, Rounding::Ceiling).as_deref(), Some("0"));
    assert_eq!(
        div("1000", "0.3", 0, Rounding::Down).as_deref(),
        Some("3333")
    );
    assert_eq!(
        div("1", "8", 2, Rounding::HalfEven).as_deref(),
        Some("0.12")
    );
    assert_eq!(
        div("3", "8", 2, Rounding::HalfEven).as_deref(),
        Some("0.38")
    );
    assert_eq!(
        div("1", "-8", 2, Rounding::HalfUp).as_deref(),
        Some("-0.13")
    );
    assert_eq!(div("0", "-7", 3, Rounding::Up).as_deref(), Some("0.000"));
    assert_eq!(div("5", "0.00", 2, Rounding::HalfUp), None, "zero divisor");
}

#[test]
fn compare_and_fits_go_by_value() {
    assert_eq!(d("1.50").compare(&d("1.5")), Ordering::Equal);
    assert_eq!(d("-2").compare(&d("1")), Ordering::Less);
    assert_eq!(d("-2").compare(&d("-3")), Ordering::Greater);
    assert_eq!(d("10").compare(&d("9.99")), Ordering::Greater);
    assert!(d("99.99").fits(4, 2).is_ok());
    assert!(d("-99.9").fits(4, 2).is_ok());
    assert!(d("0.5").fits(1, 1).is_ok());
    assert_eq!(
        d("100.00").fits(4, 2),
        Err(Overflow::Precision {
            precision: 4,
            scale: 2
        })
    );
    assert_eq!(d("1.234").fits(10, 2), Err(Overflow::Scale { scale: 2 }));
    let all = [
        Overflow::Range,
        Overflow::Precision {
            precision: 4,
            scale: 2,
        },
        Overflow::Scale { scale: 2 },
    ];
    for o in all {
        assert_eq!(o.code(), "ZN-H409");
        assert!(o.to_string().starts_with("ZN-H409: "), "{o}");
    }
}

#[test]
fn big_helpers() {
    assert_eq!(Big::pow10(0).to_string(), "1");
    assert_eq!(Big::pow10(18).to_string(), "1000000000000000000");
    assert_eq!(big("-12").shifted(10).to_string(), "-120000000000");
    assert_eq!(Big::zero().shifted(5), Big::zero());
    assert_eq!(big("-7").signum(), -1);
    assert_eq!(Big::zero().signum(), 0);
    assert_eq!(big("7").abs(), big("-7").abs());
    assert_eq!(big("1000000000").digits(), 10);
    assert_eq!(Big::zero().digits(), 0);
    assert_eq!(Big::from_u64(u64::MAX).to_string(), u64::MAX.to_string());
    assert_eq!(Dec::zero().to_string(), "0");
    assert_eq!(d("-1.25").units().to_string(), "-125");
}
