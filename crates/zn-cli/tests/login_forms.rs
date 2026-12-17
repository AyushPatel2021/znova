//! Module `base`'s login check (`login_sign_in_form`, SDK-12) agrees with sign-in over every Unicode
//! scalar: the committed bundle runs in the logic engine (`QuickJS`, as in production) and its verdict
//! is compared with `zn_auth::normalize_login` (Rust's `str::trim` and `str::to_lowercase`). A login
//! the check passes is exactly what sign-in makes of it, and a refusal that names the form to use
//! names sign-in's form. So the unique index on the stored login stays case-insensitive for sign-in
//! even when the engine's Unicode tables and Rust's differ (a character the engine does not know is
//! refused); a toolchain or engine bump that breaks this fails here.

use std::time::Duration;

use serde_json::json;
use zn_runtime::{
    Batch, Call, Column, Expect, Limits, LogicEngine, LogicInstance, Output, QuickJs, Source,
    Values,
};

/// The bundle `pnpm build:modules` committed.
const BUNDLE: &str = include_str!("../../../modules/base/dist/logic.js");
const CHECK: &str = "base$user$check$login_sign_in_form";
const ROWS: u32 = 1 << 12;
const WRITE_AS: &str = "Write the login as ";
const WRITE_AS_END: &str = ": logins are lower case, without spaces at either end";

/// What the check answered for one login.
#[derive(Debug, PartialEq)]
enum Verdict {
    Passed,
    /// Refused, naming the form to write it in.
    WriteAs(String),
    /// Refused for a control character, a character the engine does not know, or being empty.
    Refused(String),
}

fn limits() -> Limits {
    Limits {
        cpu: Duration::from_secs(60),
        max_cpu: Duration::from_secs(60),
        load_cpu: Duration::from_secs(20),
        memory_bytes: 256 << 20,
        output_bytes: 64 << 20,
        ..Limits::default()
    }
}

/// The check's verdict on each of `logins`, in order.
fn verdicts<I: LogicInstance>(logic: &mut I, logins: Vec<String>) -> Vec<Verdict> {
    let mut out: Vec<Verdict> = logins.iter().map(|_| Verdict::Passed).collect();
    let batch = Batch::new(logins.len())
        .with("login", Column::new(Values::Str(logins)))
        .unwrap_or_else(|e| panic!("{e}"));
    let now = 1_700_000_000_000_i64;
    let call = Call::new(CHECK, batch, Expect::Violations).params(json!({
        "now": now, "today": now / 86_400_000, "tz": "UTC",
        "user": null, "company": null, "companies": []
    }));
    let Output::Violations(found) = logic.call(&call).unwrap_or_else(|e| panic!("{CHECK}: {e}"))
    else {
        panic!("{CHECK} answers violations")
    };
    for v in found {
        let verdict = match v
            .message
            .strip_prefix(WRITE_AS)
            .and_then(|m| m.strip_suffix(WRITE_AS_END))
        {
            Some(quoted) => Verdict::WriteAs(
                serde_json::from_str(quoted).unwrap_or_else(|e| panic!("{quoted}: {e}")),
            ),
            None => Verdict::Refused(v.message),
        };
        let row = v.row;
        *out.get_mut(row).unwrap_or_else(|| panic!("row {row}")) = verdict;
    }
    out
}

/// Every scalar value, in pages of `ROWS`.
fn pages() -> impl Iterator<Item = Vec<char>> {
    (0..=0x10_FFFF_u32).step_by(ROWS as usize).map(|from| {
        (from..from.saturating_add(ROWS))
            .filter_map(char::from_u32)
            .collect()
    })
}

/// The check and sign-in agree on `login`: a pass is sign-in's own form, a "write as" names it.
fn agrees(login: &str, verdict: &Verdict) -> Result<(), String> {
    let signed = zn_auth::normalize_login(login);
    match verdict {
        Verdict::Passed if signed.as_deref() == Ok(login) => Ok(()),
        Verdict::WriteAs(form) if signed.as_deref() == Ok(form.as_str()) => Ok(()),
        Verdict::Refused(_) => Ok(()),
        other => Err(format!(
            "{login:?} (U+{:04X}...): the check says {other:?}, sign-in makes {signed:?}",
            login.chars().find(|c| !c.is_ascii()).map_or(0, u32::from)
        )),
    }
}

/// Inside a login (`a<c>b`, so trimming plays no part) the check passes exactly the scalars whose
/// lower case is themselves in Rust too, and names Rust's lower case for the others; at the start
/// (`<c>a`) it trims exactly what sign-in trims. Every scalar but the surrogates, in both places.
#[test]
fn the_login_check_agrees_with_sign_in_over_every_scalar() {
    let engine = QuickJs;
    let mut logic = engine
        .load(&Source::new("dist/logic.js", BUNDLE), &limits())
        .unwrap_or_else(|e| panic!("the base bundle loads: {e}"));
    let mut wrong = Vec::new();
    let (mut passed, mut refused) = (0_u32, 0_u32);
    for page in pages() {
        for shape in [|c: char| format!("a{c}b"), |c: char| format!("{c}a")] {
            let logins: Vec<String> = page.iter().map(|&c| shape(c)).collect();
            let found = verdicts(&mut logic, logins.clone());
            for (login, verdict) in logins.iter().zip(&found) {
                match verdict {
                    Verdict::Passed => passed += 1,
                    Verdict::Refused(_) => refused += 1,
                    Verdict::WriteAs(_) => {}
                }
                if let Err(e) = agrees(login, verdict) {
                    wrong.push(e);
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} disagreements, first: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(20)]
    );
    // The happy path ran: most assigned scalars pass, and the unassigned ones are refused.
    assert!(
        passed > 200_000 && refused > 100_000,
        "{passed} passed, {refused} refused"
    );
}

/// The 20 scalars Rust's tables lower-case and the engine's did not know when this was written
/// (Unicode 18 against 17) are refused, never passed.
#[test]
fn scalars_newer_than_the_engine_are_refused() {
    let engine = QuickJs;
    let mut logic = engine
        .load(&Source::new("dist/logic.js", BUNDLE), &limits())
        .unwrap_or_else(|e| panic!("the base bundle loads: {e}"));
    let newer: Vec<char> = [
        0xA7DD, 0xA7E2, 0xAB6C, 0xAB6D, 0x1DF40, 0x1DF48, 0x1DF4A, 0x1DF4D, 0x1DF51, 0x1DF68,
        0x1DF6A, 0x1DF6C, 0x1DF6E, 0x1DF72, 0x1DF74, 0x1DF76, 0x1DF78, 0x1DF7A, 0x1DF7C, 0x1DF7E,
    ]
    .into_iter()
    .filter_map(char::from_u32)
    .collect();
    let logins: Vec<String> = newer.iter().map(|c| format!("a{c}b")).collect();
    for (login, verdict) in logins.iter().zip(verdicts(&mut logic, logins.clone())) {
        assert_ne!(verdict, Verdict::Passed, "{login:?}");
        agrees(login, &verdict).unwrap_or_else(|e| panic!("{e}"));
    }
}
