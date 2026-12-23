//! Strength rules for new passwords beyond length, our own code (docs/decisions.md 7.9 "Strength,
//! our own code"). Two refusals, both `ZN-A621` naming the rule, never the password:
//!
//! - *Context words*: the normalised login, its part before `@`, the first label of the tenant's
//!   host and `znova`, each when at least 4 code points, are removed from the lowercased password
//!   (longest first, every occurrence); what remains must still meet the minimum length.
//! - *Runs*: in the lowercased password, a code point equal to the one before it, or one more or
//!   one less continuing the step of the pair before it, does not count, and a password that is a
//!   shorter unit repeated counts as that unit; what counts must be at least half the minimum,
//!   rounded up (8 of 15, 4 of 8).
//!
//! Linear in the length, which the length rules already bound to 256 code points.

use crate::error::{AuthError, StrengthRule};
use crate::password::Context;

/// The shortest context word that is removed.
const WORD_MIN: usize = 4;

/// The word every tenant shares.
const PRODUCT: &str = "znova";

/// Checks `password` (already within the length rules, at least `min` code points) against the
/// strength rules in `context`.
///
/// # Errors
/// `ZN-A621` naming the rule broken first: context words, then runs.
pub(crate) fn check(password: &str, min: usize, context: &Context<'_>) -> Result<(), AuthError> {
    let lower = password.to_lowercase();
    if without_words(&lower, context) < min {
        return Err(AuthError::GuessablePassword(StrengthRule::ContextWord));
    }
    let chars: Vec<char> = lower.chars().collect();
    if counted(&chars) < min.div_ceil(2) {
        return Err(AuthError::GuessablePassword(StrengthRule::Runs));
    }
    Ok(())
}

/// The context words of `context`, lowercased, at least [`WORD_MIN`] code points, longest first.
fn words(context: &Context<'_>) -> Vec<String> {
    let login = context.login.trim().to_lowercase();
    let local = login.split('@').next().unwrap_or_default().to_owned();
    let label = context
        .host
        .and_then(|h| h.trim().split('.').next())
        .map_or_else(String::new, str::to_lowercase);
    let mut words: Vec<String> = [login, local, label, PRODUCT.to_owned()]
        .into_iter()
        .filter(|w| w.chars().count() >= WORD_MIN)
        .collect();
    words.sort_by(|a, b| b.chars().count().cmp(&a.chars().count()).then(a.cmp(b)));
    words.dedup();
    words
}

/// Code points of `lower` left once every context word is removed.
fn without_words(lower: &str, context: &Context<'_>) -> usize {
    let mut left = lower.to_owned();
    for word in words(context) {
        if left.contains(&word) {
            left = left.replace(&word, "");
        }
    }
    left.chars().count()
}

/// The length of the shortest unit `chars` repeats (its own length when it repeats none), from
/// the failure function of its prefixes.
fn unit(chars: &[char]) -> usize {
    let n = chars.len();
    let mut fail = vec![0_usize; n];
    let mut k = 0;
    for i in 1..n {
        while k > 0 && chars.get(i) != chars.get(k) {
            k = fail.get(k - 1).copied().unwrap_or(0);
        }
        if chars.get(i) == chars.get(k) {
            k += 1;
        }
        if let Some(f) = fail.get_mut(i) {
            *f = k;
        }
    }
    let period = n - fail.last().copied().unwrap_or(0);
    if period < n && n.is_multiple_of(period) {
        period
    } else {
        n
    }
}

/// The code points of `chars` that count: of its shortest repeated unit, those that neither
/// repeat the one before nor continue a step of one up or down.
fn counted(chars: &[char]) -> usize {
    let unit = chars.get(..unit(chars)).unwrap_or(chars);
    let code = |i: usize| unit.get(i).map_or(0, |&c| i64::from(u32::from(c)));
    (0..unit.len())
        .filter(|&i| {
            if i == 0 {
                return true;
            }
            let step = code(i) - code(i - 1);
            if step == 0 {
                return false;
            }
            let run = i >= 2 && step.abs() == 1 && step == code(i - 1) - code(i - 2);
            !run
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_HOST: Context<'static> = Context {
        login: "ada@example.org",
        host: None,
    };

    fn ok(password: &str, min: usize, context: &Context<'_>) -> Result<(), AuthError> {
        check(password, min, context)
    }

    #[test]
    fn the_design_examples() {
        let runs = Err(AuthError::GuessablePassword(StrengthRule::Runs));
        assert_eq!(ok("aaaaaaaaaaaaaaaa", 15, &NO_HOST), runs);
        assert_eq!(ok("abcdefghijklmnop", 15, &NO_HOST), runs);
        assert_eq!(ok("correctcorrectcorrect", 15, &NO_HOST), runs);
        assert_eq!(ok("maple orbit lantern seven", 15, &NO_HOST), Ok(()));
        // Down runs and case do not hide a run.
        assert_eq!(ok("PONMLKJIHGFEDCBA", 15, &NO_HOST), runs);
        assert_eq!(ok("aAaAaAaAaAaAaAaA", 15, &NO_HOST), runs);
    }

    #[test]
    fn runs_count_at_half_the_minimum() {
        // "abab..." is the unit "ab": 2 count.
        assert_eq!(counted(&"abababababababab".chars().collect::<Vec<_>>()), 2);
        // A step continued only by the same step: "acegi" counts every one (step 2).
        assert_eq!(counted(&"acegikmo".chars().collect::<Vec<_>>()), 8);
        // A run of 3 up then a jump: a, b count, c does not, x counts, y counts, z does not.
        assert_eq!(counted(&"abcxyz".chars().collect::<Vec<_>>()), 4);
        // Exactly 8 that count passes at a minimum of 15, 7 does not.
        let eight = "q7w!m2zppppppppp";
        assert_eq!(counted(&eight.chars().collect::<Vec<_>>()), 8);
        assert_eq!(ok(eight, 15, &NO_HOST), Ok(()));
        let seven = "q7w!m2zzzzzzzzz";
        assert_eq!(counted(&seven.chars().collect::<Vec<_>>()), 7);
        assert_eq!(
            ok(seven, 15, &NO_HOST),
            Err(AuthError::GuessablePassword(StrengthRule::Runs))
        );
        // With a second factor the minimum is 8, so 4 count.
        assert_eq!(ok("q7w!aaaa", 8, &NO_HOST), Ok(()));
        assert_eq!(
            ok("q7aaaaaa", 8, &NO_HOST),
            Err(AuthError::GuessablePassword(StrengthRule::Runs))
        );
        // The empty and single inputs are bounded too.
        assert_eq!(counted(&[]), 0);
        assert_eq!(unit(&[]), 0);
        assert_eq!(unit(&['x']), 1);
        assert_eq!(
            unit(&"abcab".chars().collect::<Vec<_>>()),
            5,
            "no whole repeat"
        );
    }

    #[test]
    fn context_words_are_removed_before_the_length_counts() {
        let word = Err(AuthError::GuessablePassword(StrengthRule::ContextWord));
        let at = Context {
            login: "  Grace.Hopper@Example.ORG ",
            host: Some("Acme.example.test"),
        };
        // The login's local part (12 code points) plus 3: 3 left.
        assert_eq!(ok("grace.hopper!#1", 15, &at), word);
        // Case does not hide it, and every occurrence goes.
        assert_eq!(ok("GRACE.HOPPERgrace.hopper", 15, &at), word);
        // The whole login, the host's first label and the product name.
        assert_eq!(ok("grace.hopper@example.org!", 15, &at), word);
        assert_eq!(ok("acmeacme-x7q2-z9", 15, &at), word);
        assert_eq!(ok("znova-znova-qx7!", 15, &at), word);
        // Enough left after removal passes.
        assert_eq!(ok("acme maple orbit lantern", 15, &at), Ok(()));
        // Words under 4 code points are not removed: "ada" stays.
        assert_eq!(ok("ada maple orbit seven", 15, &NO_HOST), Ok(()));
        let short = Context {
            login: "bo@example.org",
            host: Some("io.example.test"),
        };
        assert_eq!(words(&short), vec!["bo@example.org", "znova"]);
    }

    #[test]
    fn words_are_longest_first_without_repeats() {
        let c = Context {
            login: "acme",
            host: Some("acme"),
        };
        assert_eq!(words(&c), vec!["znova", "acme"]);
        let none = Context {
            login: "",
            host: Some(""),
        };
        assert_eq!(words(&none), vec!["znova"]);
    }
}
