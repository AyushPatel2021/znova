//! The outbound HTTP client's settings, `ZN_EGRESS_*`: every field of [`zn_egress::Settings`] with
//! its documented default and range (CLAUDE.md rule 18; docs/decisions.md 7.2 "Shared bounds").
//! zn-egress owns the ranges (`Settings::check`, `ZN-G819`); this file names the variables, reads
//! them and reports a refusal as `ZN-H430` naming the variable. An empty value reads as unset.
//!
//! An unset share takes its default capped by the setting it sits under (and `ZN_EGRESS_RESOLVE_HOLD_MS`
//! raised to `ZN_EGRESS_RESOLVE_TIMEOUT_MS`), so lowering a total never forces the operator to set
//! every share below it; a share that is set and does not fit is refused, never moved.

use std::time::Duration;

use zn_egress::{EgressError, Settings};

use super::{ConfigError, err};

/// How a variable's whole number is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Count,
    Millis,
    Bytes,
}

impl Unit {
    fn what(self) -> &'static str {
        match self {
            Self::Count => "a whole number",
            Self::Millis => "a whole number of milliseconds",
            Self::Bytes => "a whole number of bytes",
        }
    }
}

/// One `ZN_EGRESS_*` variable and the [`Settings`] field it sets.
struct Var {
    name: &'static str,
    /// The field's name, as `Settings::check` names it in a refusal.
    field: &'static str,
    unit: Unit,
    set: fn(&mut Settings, u64),
    /// Brings the default inside the bound the settings above it give, when the variable is unset.
    fit: fn(&mut Settings),
}

/// A count past `u32` is past every range `Settings::check` allows, so it saturates and is refused
/// there, naming the variable.
fn count32(n: u64) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn count(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn keep(_: &mut Settings) {}

/// Every variable, a share after the setting it sits under (the fits run in this order).
const VARS: [Var; 21] = [
    Var {
        name: "ZN_EGRESS_RESOLVER_SLOTS",
        field: "resolver_slots",
        unit: Unit::Count,
        set: |s, n| s.resolver_slots = count32(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_RESOLVER_PER_TENANT",
        field: "resolver_per_tenant",
        unit: Unit::Count,
        set: |s, n| s.resolver_per_tenant = count32(n),
        fit: |s| s.resolver_per_tenant = s.resolver_per_tenant.min(s.resolver_slots),
    },
    Var {
        name: "ZN_EGRESS_RESOLVER_WAIT_MS",
        field: "resolver_wait",
        unit: Unit::Millis,
        set: |s, n| s.resolver_wait = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_RESOLVE_TIMEOUT_MS",
        field: "resolve_timeout",
        unit: Unit::Millis,
        set: |s, n| s.resolve_timeout = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_RESOLVE_HOLD_MS",
        field: "resolve_hold",
        unit: Unit::Millis,
        set: |s, n| s.resolve_hold = Duration::from_millis(n),
        fit: |s| s.resolve_hold = s.resolve_hold.max(s.resolve_timeout),
    },
    Var {
        name: "ZN_EGRESS_NEGATIVE_TTL_MS",
        field: "negative_ttl",
        unit: Unit::Millis,
        set: |s, n| s.negative_ttl = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_NEGATIVE_ENTRIES",
        field: "negative_entries",
        unit: Unit::Count,
        set: |s, n| s.negative_entries = count(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_REQUESTS",
        field: "requests",
        unit: Unit::Count,
        set: |s, n| s.requests = count32(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_REQUESTS_PER_TENANT",
        field: "requests_per_tenant",
        unit: Unit::Count,
        set: |s, n| s.requests_per_tenant = count32(n),
        fit: |s| s.requests_per_tenant = s.requests_per_tenant.min(s.requests),
    },
    Var {
        name: "ZN_EGRESS_REQUESTS_PER_ORIGIN",
        field: "requests_per_origin",
        unit: Unit::Count,
        set: |s, n| s.requests_per_origin = count32(n),
        fit: |s| s.requests_per_origin = s.requests_per_origin.min(s.requests),
    },
    Var {
        name: "ZN_EGRESS_REQUESTS_PER_TENANT_ORIGIN",
        field: "requests_per_tenant_origin",
        unit: Unit::Count,
        set: |s, n| s.requests_per_tenant_origin = count32(n),
        fit: |s| {
            s.requests_per_tenant_origin = s.requests_per_tenant_origin.min(s.requests_per_origin);
        },
    },
    Var {
        name: "ZN_EGRESS_ORIGIN_OPERATOR_RESERVE",
        field: "origin_operator_reserve",
        unit: Unit::Count,
        set: |s, n| s.origin_operator_reserve = count32(n),
        fit: |s| {
            s.origin_operator_reserve = s
                .origin_operator_reserve
                .min(s.requests_per_origin.saturating_sub(1));
        },
    },
    Var {
        name: "ZN_EGRESS_REQUEST_WAIT_MS",
        field: "request_wait",
        unit: Unit::Millis,
        set: |s, n| s.request_wait = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BODY_BYTES",
        field: "body_bytes",
        unit: Unit::Bytes,
        set: |s, n| s.body_bytes = n,
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BODY_BYTES_PER_TENANT",
        field: "body_bytes_per_tenant",
        unit: Unit::Bytes,
        set: |s, n| s.body_bytes_per_tenant = n,
        fit: |s| s.body_bytes_per_tenant = s.body_bytes_per_tenant.min(s.body_bytes),
    },
    Var {
        name: "ZN_EGRESS_BODY_WAIT_MS",
        field: "body_wait",
        unit: Unit::Millis,
        set: |s, n| s.body_wait = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BREAKER_FAILURES",
        field: "breaker_failures",
        unit: Unit::Count,
        set: |s, n| s.breaker_failures = count32(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BREAKER_CONNECT_FLOOR_MS",
        field: "breaker_connect_floor",
        unit: Unit::Millis,
        set: |s, n| s.breaker_connect_floor = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BREAKER_COOLDOWN_MS",
        field: "breaker_cooldown",
        unit: Unit::Millis,
        set: |s, n| s.breaker_cooldown = Duration::from_millis(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_BREAKER_ENTRIES",
        field: "breaker_entries",
        unit: Unit::Count,
        set: |s, n| s.breaker_entries = count(n),
        fit: keep,
    },
    Var {
        name: "ZN_EGRESS_STREAM_WINDOW_BYTES",
        field: "stream_window",
        unit: Unit::Bytes,
        set: |s, n| s.stream_window = n,
        fit: |s| s.stream_window = s.stream_window.min(s.body_bytes_per_tenant / 2),
    },
];

/// Named in a refusal whose field this file does not know (none today; a test proves every field
/// of `Settings::check` is in [`VARS`]).
const UNKNOWN: &str = "ZN_EGRESS_*";

/// The outbound client's settings from `ZN_EGRESS_*`, checked.
///
/// # Errors
/// `ZN-H430` naming the variable, with `ZN-G819` and the range in the variables' names.
pub(super) fn egress(get: &impl Fn(&str) -> Option<String>) -> Result<Settings, ConfigError> {
    let mut s = Settings::default();
    let mut given = [false; VARS.len()];
    for (v, given) in VARS.iter().zip(&mut given) {
        let Some(text) = get(v.name).filter(|t| !t.trim().is_empty()) else {
            continue;
        };
        let n = text
            .trim()
            .parse::<u64>()
            .map_err(|_| err(v.name, format!("ZN-G819: expected {}", v.unit.what())))?;
        (v.set)(&mut s, n);
        *given = true;
    }
    for (v, given) in VARS.iter().zip(given) {
        if !given {
            (v.fit)(&mut s);
        }
    }
    s.check().map_err(|e| refused(&e)).map(|()| s)
}

/// `Settings::check`'s refusal, named by its variable, its field names written as variables.
fn refused(e: &EgressError) -> ConfigError {
    let EgressError::Limits(what) = *e else {
        return err(UNKNOWN, e.to_string());
    };
    let var = |word: &str| VARS.iter().find(|v| v.field == word).map(|v| v.name);
    let name = what.split(' ').next().and_then(var).unwrap_or(UNKNOWN);
    let text: Vec<&str> = what.split(' ').map(|w| var(w).unwrap_or(w)).collect();
    err(name, format!("ZN-G819: {}", text.join(" ")))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;

    fn read(pairs: &[(&str, &str)]) -> Result<Settings, String> {
        let vars: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        egress(&|k: &str| vars.get(k).cloned()).map_err(|e| e.to_string())
    }

    fn ok(pairs: &[(&str, &str)]) -> Settings {
        match read(pairs) {
            Ok(s) => s,
            Err(e) => panic!("{pairs:?}: {e}"),
        }
    }

    /// Refused as `ZN-H430` naming `var`, with `ZN-G819`.
    fn refused_naming(pairs: &[(&str, &str)], var: &str) -> String {
        match read(pairs) {
            Ok(s) => panic!("{pairs:?} passed: {s:?}"),
            Err(e) => {
                assert!(
                    e.starts_with(&format!("ZN-H430: {var}: ZN-G819: ")),
                    "{pairs:?}: {e}"
                );
                e
            }
        }
    }

    #[test]
    fn unset_is_the_documented_default() {
        assert_eq!(ok(&[]), Settings::default());
        let s = ok(&[]);
        assert_eq!((s.resolver_slots, s.resolver_per_tenant), (32, 8));
        assert_eq!(s.resolver_wait, Duration::from_millis(100));
        assert_eq!(
            (s.resolve_timeout, s.resolve_hold),
            (Duration::from_secs(5), Duration::from_secs(30))
        );
        assert_eq!(
            (s.negative_ttl, s.negative_entries),
            (Duration::from_secs(60), 4096)
        );
        assert_eq!(
            (s.requests, s.requests_per_tenant, s.requests_per_origin),
            (256, 32, 64)
        );
        assert_eq!(
            (s.requests_per_tenant_origin, s.origin_operator_reserve),
            (16, 8)
        );
        assert_eq!(s.request_wait, Duration::from_secs(1));
        assert_eq!(
            (s.body_bytes, s.body_bytes_per_tenant, s.body_wait),
            (512 * MIB, 256 * MIB, Duration::from_secs(2))
        );
        assert_eq!(
            (s.breaker_failures, s.breaker_connect_floor),
            (5, Duration::from_secs(1))
        );
        assert_eq!(
            (s.breaker_cooldown, s.breaker_entries),
            (Duration::from_secs(30), 4096)
        );
        assert_eq!(s.stream_window, 256 * KIB);
    }

    #[test]
    fn an_empty_or_blank_value_reads_as_unset() {
        for blank in ["", " ", "\t"] {
            let pairs: Vec<(&str, &str)> = VARS.iter().map(|v| (v.name, blank)).collect();
            assert_eq!(read(&pairs), Ok(Settings::default()), "{blank:?}");
        }
    }

    /// Every variable sets its own field: all set at once to values unlike the defaults, the whole
    /// struct is compared, so a variable wired to the wrong field (or a field without one) fails.
    #[test]
    fn every_variable_sets_its_field() {
        let s = ok(&[
            ("ZN_EGRESS_RESOLVER_SLOTS", "100"),
            ("ZN_EGRESS_RESOLVER_PER_TENANT", "11"),
            ("ZN_EGRESS_RESOLVER_WAIT_MS", "222"),
            ("ZN_EGRESS_RESOLVE_TIMEOUT_MS", "3333"),
            ("ZN_EGRESS_RESOLVE_HOLD_MS", "44444"),
            ("ZN_EGRESS_NEGATIVE_TTL_MS", "55555"),
            ("ZN_EGRESS_NEGATIVE_ENTRIES", "666"),
            ("ZN_EGRESS_REQUESTS", "777"),
            ("ZN_EGRESS_REQUESTS_PER_TENANT", "88"),
            ("ZN_EGRESS_REQUESTS_PER_ORIGIN", "99"),
            ("ZN_EGRESS_REQUESTS_PER_TENANT_ORIGIN", "12"),
            ("ZN_EGRESS_ORIGIN_OPERATOR_RESERVE", "13"),
            ("ZN_EGRESS_REQUEST_WAIT_MS", "1414"),
            ("ZN_EGRESS_BODY_BYTES", "1073741824"),
            ("ZN_EGRESS_BODY_BYTES_PER_TENANT", "16777216"),
            ("ZN_EGRESS_BODY_WAIT_MS", "1515"),
            ("ZN_EGRESS_BREAKER_FAILURES", "16"),
            ("ZN_EGRESS_BREAKER_CONNECT_FLOOR_MS", "1717"),
            ("ZN_EGRESS_BREAKER_COOLDOWN_MS", "18181"),
            ("ZN_EGRESS_BREAKER_ENTRIES", "1919"),
            ("ZN_EGRESS_STREAM_WINDOW_BYTES", "131072"),
        ]);
        let ms = Duration::from_millis;
        assert_eq!(
            s,
            Settings {
                resolver_slots: 100,
                resolver_per_tenant: 11,
                resolver_wait: ms(222),
                resolve_timeout: ms(3333),
                resolve_hold: ms(44_444),
                negative_ttl: ms(55_555),
                negative_entries: 666,
                requests: 777,
                requests_per_tenant: 88,
                requests_per_origin: 99,
                requests_per_tenant_origin: 12,
                origin_operator_reserve: 13,
                request_wait: ms(1414),
                body_bytes: GIB,
                body_bytes_per_tenant: 16 * MIB,
                body_wait: ms(1515),
                breaker_failures: 16,
                breaker_connect_floor: ms(1717),
                breaker_cooldown: ms(18_181),
                breaker_entries: 1919,
                stream_window: 128 * KIB,
            }
        );
    }

    #[test]
    fn the_table_names_each_field_once() {
        for (i, v) in VARS.iter().enumerate() {
            assert!(v.name.starts_with("ZN_EGRESS_"), "{}", v.name);
            for w in &VARS[i + 1..] {
                assert_ne!(v.name, w.name);
                assert_ne!(v.field, w.field);
            }
        }
    }

    /// One limit of a variable: the variable, the others it needs, the edge and one past it.
    type Edge<'a> = (&'a str, &'a [(&'a str, &'a str)], &'a str, &'a str);

    /// Each limit of each variable: the edge passes, one past it is refused naming the variable.
    /// `with` holds the other variables an edge needs (a share's bound, or room under it).
    #[test]
    fn every_variable_at_its_limits_and_one_past() {
        let cases: &[Edge<'_>] = &[
            ("ZN_EGRESS_RESOLVER_SLOTS", &[], "1024", "1025"),
            ("ZN_EGRESS_RESOLVER_SLOTS", &[], "1", "0"),
            ("ZN_EGRESS_RESOLVER_PER_TENANT", &[], "32", "33"),
            ("ZN_EGRESS_RESOLVER_PER_TENANT", &[], "1", "0"),
            ("ZN_EGRESS_RESOLVER_WAIT_MS", &[], "10000", "10001"),
            ("ZN_EGRESS_RESOLVER_WAIT_MS", &[], "1", "0"),
            (
                "ZN_EGRESS_RESOLVE_TIMEOUT_MS",
                &[("ZN_EGRESS_RESOLVE_HOLD_MS", "600000")],
                "60000",
                "60001",
            ),
            ("ZN_EGRESS_RESOLVE_TIMEOUT_MS", &[], "1", "0"),
            ("ZN_EGRESS_RESOLVE_HOLD_MS", &[], "600000", "600001"),
            // At least the caller's wait: equal passes, one less is refused.
            ("ZN_EGRESS_RESOLVE_HOLD_MS", &[], "5000", "4999"),
            ("ZN_EGRESS_NEGATIVE_TTL_MS", &[], "3600000", "3600001"),
            ("ZN_EGRESS_NEGATIVE_TTL_MS", &[], "1", "0"),
            ("ZN_EGRESS_NEGATIVE_ENTRIES", &[], "1000000", "1000001"),
            ("ZN_EGRESS_NEGATIVE_ENTRIES", &[], "1", "0"),
            ("ZN_EGRESS_REQUESTS", &[], "65536", "65537"),
            ("ZN_EGRESS_REQUESTS", &[], "1", "0"),
            ("ZN_EGRESS_REQUESTS_PER_TENANT", &[], "256", "257"),
            ("ZN_EGRESS_REQUESTS_PER_TENANT", &[], "1", "0"),
            ("ZN_EGRESS_REQUESTS_PER_ORIGIN", &[], "256", "257"),
            (
                "ZN_EGRESS_REQUESTS_PER_ORIGIN",
                &[("ZN_EGRESS_ORIGIN_OPERATOR_RESERVE", "0")],
                "1",
                "0",
            ),
            ("ZN_EGRESS_REQUESTS_PER_TENANT_ORIGIN", &[], "64", "65"),
            ("ZN_EGRESS_REQUESTS_PER_TENANT_ORIGIN", &[], "1", "0"),
            ("ZN_EGRESS_ORIGIN_OPERATOR_RESERVE", &[], "63", "64"),
            ("ZN_EGRESS_ORIGIN_OPERATOR_RESERVE", &[], "0", "4294967296"),
            ("ZN_EGRESS_REQUEST_WAIT_MS", &[], "60000", "60001"),
            ("ZN_EGRESS_REQUEST_WAIT_MS", &[], "1", "0"),
            ("ZN_EGRESS_BODY_BYTES", &[], "68719476736", "68719476737"),
            ("ZN_EGRESS_BODY_BYTES", &[], "1048576", "1048575"),
            (
                "ZN_EGRESS_BODY_BYTES_PER_TENANT",
                &[],
                "536870912",
                "536870913",
            ),
            ("ZN_EGRESS_BODY_BYTES_PER_TENANT", &[], "1048576", "1048575"),
            ("ZN_EGRESS_BODY_WAIT_MS", &[], "60000", "60001"),
            ("ZN_EGRESS_BODY_WAIT_MS", &[], "1", "0"),
            ("ZN_EGRESS_BREAKER_FAILURES", &[], "1000", "1001"),
            ("ZN_EGRESS_BREAKER_FAILURES", &[], "1", "0"),
            ("ZN_EGRESS_BREAKER_CONNECT_FLOOR_MS", &[], "60000", "60001"),
            ("ZN_EGRESS_BREAKER_CONNECT_FLOOR_MS", &[], "1", "0"),
            ("ZN_EGRESS_BREAKER_COOLDOWN_MS", &[], "3600000", "3600001"),
            ("ZN_EGRESS_BREAKER_COOLDOWN_MS", &[], "1", "0"),
            ("ZN_EGRESS_BREAKER_ENTRIES", &[], "1000000", "1000001"),
            ("ZN_EGRESS_BREAKER_ENTRIES", &[], "1", "0"),
            ("ZN_EGRESS_STREAM_WINDOW_BYTES", &[], "65536", "65535"),
            ("ZN_EGRESS_STREAM_WINDOW_BYTES", &[], "16777216", "16777217"),
            // At most half a tenant's share of the body budget.
            (
                "ZN_EGRESS_STREAM_WINDOW_BYTES",
                &[("ZN_EGRESS_BODY_BYTES_PER_TENANT", "1048576")],
                "524288",
                "524289",
            ),
        ];
        for (var, with, edge, past) in cases {
            let mut pairs = with.to_vec();
            pairs.push((*var, *edge));
            ok(&pairs);
            let mut pairs = with.to_vec();
            pairs.push((*var, *past));
            refused_naming(&pairs, var);
        }
    }

    #[test]
    fn a_refusal_writes_the_range_in_variables() {
        let e = refused_naming(
            &[
                ("ZN_EGRESS_REQUESTS", "16"),
                ("ZN_EGRESS_REQUESTS_PER_TENANT", "17"),
            ],
            "ZN_EGRESS_REQUESTS_PER_TENANT",
        );
        assert!(
            e.ends_with("ZN_EGRESS_REQUESTS_PER_TENANT must be 1 to ZN_EGRESS_REQUESTS"),
            "{e}"
        );
        let e = refused_naming(
            &[("ZN_EGRESS_RESOLVER_WAIT_MS", "0")],
            "ZN_EGRESS_RESOLVER_WAIT_MS",
        );
        assert!(e.ends_with("must be 1 ms to 10 s"), "{e}");
    }

    #[test]
    fn a_malformed_or_oversized_value_is_refused_naming_it() {
        for (var, bad, what) in [
            ("ZN_EGRESS_REQUESTS", "x", "a whole number"),
            ("ZN_EGRESS_REQUESTS", "-1", "a whole number"),
            ("ZN_EGRESS_REQUESTS", "1.5", "a whole number"),
            (
                "ZN_EGRESS_REQUESTS",
                "18446744073709551616",
                "a whole number",
            ),
            (
                "ZN_EGRESS_BODY_WAIT_MS",
                "2s",
                "a whole number of milliseconds",
            ),
            ("ZN_EGRESS_BODY_BYTES", "1e9", "a whole number of bytes"),
        ] {
            let e = refused_naming(&[(var, bad)], var);
            assert!(e.ends_with(&format!("expected {what}")), "{e}");
        }
        // Past `u32` and `usize` they saturate, and the range refuses them.
        for var in [
            "ZN_EGRESS_RESOLVER_SLOTS",
            "ZN_EGRESS_REQUESTS",
            "ZN_EGRESS_BREAKER_FAILURES",
            "ZN_EGRESS_NEGATIVE_ENTRIES",
            "ZN_EGRESS_BREAKER_ENTRIES",
        ] {
            let e = refused_naming(&[(var, "4294967296")], var);
            assert!(e.contains(" must be "), "{e}");
        }
        assert_eq!(
            read(&[("ZN_EGRESS_REQUESTS", " 300 ")]).map(|s| s.requests),
            Ok(300),
            "surrounding blanks are trimmed"
        );
    }

    /// A lower total brings its unset shares down with it; a share that is set and does not fit is
    /// refused, never moved.
    #[test]
    fn an_unset_share_fits_under_its_total() {
        let s = ok(&[("ZN_EGRESS_RESOLVER_SLOTS", "4")]);
        assert_eq!((s.resolver_slots, s.resolver_per_tenant), (4, 4));
        let s = ok(&[("ZN_EGRESS_REQUESTS", "16")]);
        assert_eq!(
            (
                s.requests_per_tenant,
                s.requests_per_origin,
                s.requests_per_tenant_origin,
                s.origin_operator_reserve
            ),
            (16, 16, 16, 8)
        );
        let s = ok(&[("ZN_EGRESS_REQUESTS", "1")]);
        assert_eq!(
            (
                s.requests_per_tenant,
                s.requests_per_origin,
                s.requests_per_tenant_origin,
                s.origin_operator_reserve
            ),
            (1, 1, 1, 0)
        );
        let s = ok(&[("ZN_EGRESS_REQUESTS_PER_ORIGIN", "4")]);
        assert_eq!(
            (s.requests_per_tenant_origin, s.origin_operator_reserve),
            (4, 3)
        );
        let s = ok(&[("ZN_EGRESS_RESOLVE_TIMEOUT_MS", "60000")]);
        assert_eq!(s.resolve_hold, Duration::from_secs(60));
        let s = ok(&[("ZN_EGRESS_BODY_BYTES", "1048576")]);
        assert_eq!((s.body_bytes_per_tenant, s.stream_window), (MIB, 256 * KIB));
        refused_naming(
            &[
                ("ZN_EGRESS_REQUESTS", "16"),
                ("ZN_EGRESS_ORIGIN_OPERATOR_RESERVE", "16"),
            ],
            "ZN_EGRESS_ORIGIN_OPERATOR_RESERVE",
        );
        refused_naming(
            &[
                ("ZN_EGRESS_RESOLVE_TIMEOUT_MS", "40000"),
                ("ZN_EGRESS_RESOLVE_HOLD_MS", "30000"),
            ],
            "ZN_EGRESS_RESOLVE_HOLD_MS",
        );
    }

    /// Every refusal `Settings::check` can give names a variable of [`VARS`], never [`UNKNOWN`]:
    /// each field set out of range on its own.
    #[test]
    fn every_check_refusal_names_a_variable() {
        let breaks: [fn(&mut Settings); 21] = [
            |s| s.resolver_slots = 0,
            |s| s.resolver_per_tenant = 0,
            |s| s.resolver_wait = Duration::ZERO,
            |s| s.resolve_timeout = Duration::ZERO,
            |s| s.resolve_hold = Duration::ZERO,
            |s| s.negative_ttl = Duration::ZERO,
            |s| s.negative_entries = 0,
            |s| s.requests = 0,
            |s| s.requests_per_tenant = 0,
            |s| s.requests_per_origin = 0,
            |s| s.requests_per_tenant_origin = 0,
            |s| s.origin_operator_reserve = u32::MAX,
            |s| s.request_wait = Duration::ZERO,
            |s| s.body_bytes = 0,
            |s| s.body_bytes_per_tenant = 0,
            |s| s.body_wait = Duration::ZERO,
            |s| s.breaker_failures = 0,
            |s| s.breaker_connect_floor = Duration::ZERO,
            |s| s.breaker_cooldown = Duration::ZERO,
            |s| s.breaker_entries = 0,
            |s| s.stream_window = 0,
        ];
        let mut named = Vec::new();
        for b in breaks {
            let mut s = Settings::default();
            b(&mut s);
            let Err(e) = s.check() else {
                panic!("{s:?} passed");
            };
            let e = refused(&e);
            assert_ne!(e.var, UNKNOWN, "{e}");
            assert!(!e.reason.contains(UNKNOWN), "{e}");
            named.push(e.var);
        }
        let all: Vec<&str> = VARS.iter().map(|v| v.name).collect();
        assert_eq!(named, all, "each field's refusal names its own variable");
        let other = refused(&EgressError::TlsSetup("x".to_owned()));
        assert_eq!(other.var, UNKNOWN);
    }

    /// The server's settings carry them: `Config::from_vars` reads them with the rest, and refuses
    /// the start naming the variable.
    #[test]
    fn the_server_settings_read_them() {
        let base = [
            ("ZN_DATABASE_URL", "host=h user=zn_app"),
            ("ZN_CONTROL_DATABASE_URL", "host=h user=zn_control"),
            ("ZN_MODULE_PATH", "/srv/modules"),
            ("ZN_BREACHED_FILE", "off"),
        ];
        let config = |extra: &[(&str, &str)]| {
            let vars: HashMap<String, String> = base
                .iter()
                .chain(extra)
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect();
            super::super::Config::from_vars(|k| vars.get(k).cloned()).map_err(|e| e.to_string())
        };
        assert_eq!(config(&[]).map(|c| c.egress), Ok(Settings::default()));
        assert_eq!(
            config(&[("ZN_EGRESS_REQUESTS", "300")]).map(|c| c.egress.requests),
            Ok(300)
        );
        let refused = config(&[("ZN_EGRESS_REQUESTS", "0")]).map(|c| c.egress);
        assert!(
            refused
                .as_ref()
                .is_err_and(|e| e.starts_with("ZN-H430: ZN_EGRESS_REQUESTS: ZN-G819: ")),
            "{refused:?}"
        );
    }
}
