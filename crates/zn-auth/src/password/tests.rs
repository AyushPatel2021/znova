use super::*;

const GOOD: &str = "correct horse battery staple";
const T: TenantId = TenantId(1);

fn hasher() -> Hasher {
    Hasher::new(HashParams::FLOOR, 2, 2, Duration::from_secs(30))
        .expect("floor parameters are valid")
}

/// A password of `n` code points from a fixed alphabet without runs or repeats.
fn varied(n: usize, alphabet: &[char]) -> String {
    (0..n)
        .map(|i| {
            alphabet
                .get((i * 7) % alphabet.len())
                .copied()
                .unwrap_or('x')
        })
        .collect()
}

const CONTEXT: Context<'static> = Context {
    login: "ada@example.org",
    host: Some("acme.example.test"),
};

#[test]
fn length_rules_follow_nist() {
    let check = |p: &str, second| check_new(p, second, &CONTEXT);
    let short = |min| Err(AuthError::WeakPassword(PasswordRule::TooShort { min }));
    let latin: Vec<char> = "qwertyuiopzxcvbnm1234567890".chars().collect();
    assert_eq!(check(&varied(15, &latin), false), Ok(()));
    assert_eq!(check(&varied(14, &latin), false), short(15));
    assert_eq!(check(&varied(8, &latin), true), Ok(()));
    assert_eq!(check(&varied(7, &latin), true), short(8));
    // Code points, not bytes: 14 four-byte characters are too few, 256 two-byte ones are fine.
    let keys: Vec<char> = ('\u{1f511}'..='\u{1f520}').collect();
    assert_eq!(check(&varied(14, &keys), false), short(15));
    let accents: Vec<char> = "\u{e9}\u{e8}\u{ea}\u{f1}\u{f6}\u{fc}\u{e5}\u{e6}\u{f8}\u{df}\u{e7}"
        .chars()
        .collect();
    assert_eq!(check(&varied(256, &accents), false), Ok(()));
    assert_eq!(
        check(&varied(257, &accents), false),
        Err(AuthError::WeakPassword(PasswordRule::TooLong { max: 256 }))
    );
    // Length first, then strength: a long run is refused by the strength rules.
    assert_eq!(
        check(&"a".repeat(15), false),
        Err(AuthError::GuessablePassword(crate::StrengthRule::Runs))
    );
    assert_eq!(check(&"a".repeat(14), false), short(15));
    assert_eq!(
        check("acme-ada@example.org", false),
        Err(AuthError::GuessablePassword(
            crate::StrengthRule::ContextWord
        ))
    );
}

#[test]
fn params_below_the_floor_or_absurd_are_refused() {
    assert_eq!(HashParams::FLOOR.validate(), Ok(HashParams::FLOOR));
    let cases = [
        (19_455, 2, 1, "hash memory_kib"),
        (MAX_KIB + 1, 2, 1, "hash memory_kib"),
        (19_456, 1, 1, "hash iterations"),
        (19_456, 65, 1, "hash iterations"),
        (19_456, 2, 0, "hash parallelism"),
        (19_456, 2, 17, "hash parallelism"),
    ];
    for (memory_kib, iterations, parallelism, what) in cases {
        let p = HashParams {
            memory_kib,
            iterations,
            parallelism,
        };
        assert!(
            matches!(p.validate(), Err(AuthError::Config(w)) if w == what),
            "{p:?}"
        );
    }
    assert!(matches!(
        Hasher::new(HashParams::FLOOR, 0, 1, Duration::from_secs(1)),
        Err(AuthError::Config("hash concurrency"))
    ));
}

#[test]
fn calibrate_never_goes_below_the_floor() {
    assert_eq!(HashParams::calibrate(Duration::ZERO), Ok(HashParams::FLOOR));
}

#[test]
fn calibrate_raises_memory_then_iterations_and_stops() {
    // Time grows with memory times iterations: 1 ms per MiB-iteration.
    let cost = |p: HashParams| {
        Ok(Duration::from_millis(u64::from(
            p.memory_kib / 1024 * p.iterations,
        )))
    };
    let p = HashParams::calibrate_with(Duration::from_millis(60), cost);
    assert_eq!(
        p,
        Ok(HashParams {
            memory_kib: 38_912,
            ..HashParams::FLOOR
        })
    );
    let p = HashParams::calibrate_with(Duration::from_millis(1024), cost);
    assert_eq!(
        p,
        Ok(HashParams {
            memory_kib: CALIBRATE_MAX_KIB,
            iterations: 4,
            parallelism: 1
        })
    );
    // Unreachable target: ends at the maximum instead of looping.
    let p = HashParams::calibrate_with(Duration::MAX, cost);
    assert_eq!(
        p,
        Ok(HashParams {
            memory_kib: CALIBRATE_MAX_KIB,
            iterations: MAX_ITERATIONS,
            parallelism: 1
        })
    );
    // A failing measurement stops calibration.
    let failed = HashParams::calibrate_with(Duration::MAX, |_| Err(AuthError::Random));
    assert_eq!(failed, Err(AuthError::Random));
}

#[test]
fn hash_verify_and_rehash() -> Result<(), AuthError> {
    zn_sql::block_on(async {
        let h = hasher();
        assert!(format!("{h:?}").contains("Hasher"));
        let stored = h.hash(T, GOOD).await?;
        assert!(
            stored.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{stored}"
        );
        let ok = h.verify(T, GOOD, Some(&stored)).await?;
        assert_eq!(
            ok,
            Verdict {
                matches: true,
                rehash: false
            }
        );
        let wrong = h
            .verify(T, "not the password at all", Some(&stored))
            .await?;
        assert_eq!(
            wrong,
            Verdict {
                matches: false,
                rehash: false
            }
        );
        // Unknown login: the dummy hash runs and never matches.
        let unknown = h.verify(T, GOOD, None).await?;
        assert_eq!(
            unknown,
            Verdict {
                matches: false,
                rehash: false
            }
        );
        // Longer than any accepted password: never matches, even when it is the stored one.
        let long = "x".repeat(MAX_CHARS + 1);
        let long_hash = hash_with(HashParams::FLOOR, &long)?;
        assert!(!h.verify(T, &long, Some(&long_hash)).await?.matches);
        // A stored hash asking for more than the accepted maximum is refused before any work.
        for (from, to) in [("m=19456", "m=2000000"), ("t=2", "t=65"), ("p=1", "p=17")] {
            let tampered = stored.replace(from, to);
            assert!(
                matches!(
                    h.verify(T, GOOD, Some(&tampered)).await,
                    Err(AuthError::Hash(_))
                ),
                "{tampered}"
            );
        }
        // A garbage stored value is an error, not a mismatch.
        assert!(matches!(
            h.verify(T, GOOD, Some("not a phc string")).await,
            Err(AuthError::Hash(_))
        ));

        // Stronger current parameters: a match on the old hash asks for a rehash.
        let stronger = Hasher::new(
            HashParams {
                memory_kib: 19_456,
                iterations: 3,
                parallelism: 1,
            },
            1,
            1,
            Duration::from_secs(30),
        )?;
        assert_eq!(stronger.params().iterations, 3);
        let v = stronger.verify(T, GOOD, Some(&stored)).await?;
        assert_eq!(
            v,
            Verdict {
                matches: true,
                rehash: true
            }
        );
        let v = stronger
            .verify(T, "wrong password here", Some(&stored))
            .await?;
        assert_eq!(
            v,
            Verdict {
                matches: false,
                rehash: false
            }
        );
        Ok(())
    })
    .map_err(AuthError::Database)?
}

#[test]
fn needs_rehash_reads_the_phc_string() -> Result<(), AuthError> {
    let h = hasher();
    let current = hash_with(HashParams::FLOOR, GOOD)?;
    assert!(!h.needs_rehash(&current));
    let more_memory = hash_with(
        HashParams {
            memory_kib: 20_000,
            ..HashParams::FLOOR
        },
        GOOD,
    )?;
    assert!(
        !h.needs_rehash(&more_memory),
        "stronger than current is fine"
    );
    let two_lanes = hash_with(
        HashParams {
            parallelism: 2,
            ..HashParams::FLOOR
        },
        GOOD,
    )?;
    assert!(h.needs_rehash(&two_lanes));
    let weak = current.replace("m=19456", "m=8192");
    assert!(h.needs_rehash(&weak));
    assert!(h.needs_rehash(&current.replace("t=2", "t=1")));
    assert!(h.needs_rehash(&current.replace("$argon2id$", "$argon2i$")));
    assert!(h.needs_rehash(&current.replace("v=19", "v=16")));
    assert!(h.needs_rehash("garbage"));
    assert!(h.needs_rehash(&current.replace("m=19456,t=2,p=1", "x=1")));
    Ok(())
}

#[test]
fn a_full_queue_answers_busy() -> Result<(), AuthError> {
    zn_sql::block_on(async {
        let h = Hasher::new(HashParams::FLOOR, 1, 1, Duration::from_millis(1))?;
        // Another tenant holds the only slot: every slot is busy.
        let held = h.permits.try_acquire(&TenantId(2), 1);
        assert!(held.is_ok());
        assert!(matches!(h.hash(T, GOOD).await, Err(AuthError::Busy)));
        assert!(matches!(
            h.verify(T, GOOD, None).await,
            Err(AuthError::Busy)
        ));
        assert!(matches!(h.admit(T).await, Err(AuthError::Busy)));
        drop(held);
        assert!(h.hash(T, GOOD).await.is_ok());
        assert_eq!(h.admit(T).await, Ok(()));
        assert_eq!(h.stats().in_use, 0, "admit gives its slot back at once");
        Ok(())
    })
    .map_err(AuthError::Database)?
}

#[test]
fn a_tenant_at_its_share_waits_while_another_tenant_hashes() -> Result<(), AuthError> {
    zn_sql::block_on(async {
        // Four slots, a tenant at most two of them.
        let h = Hasher::new(HashParams::FLOOR, 4, 2, Duration::from_millis(20))?;
        // At the limit: tenant 1 holds its two.
        let first = h.permits.try_acquire(&T, 1);
        let second = h.permits.try_acquire(&T, 1);
        assert!(first.is_ok() && second.is_ok());
        // One above: refused with the tenant's own code, never a wait without bound.
        assert!(matches!(
            h.verify(T, GOOD, None).await,
            Err(AuthError::TenantBusy)
        ));
        assert!(matches!(h.admit(T).await, Err(AuthError::TenantBusy)));
        // A canary passphrase refused on the share never reaches the error or its Debug form.
        let canary = "canary passphrase 5d1e9a7c";
        let refused = h.verify(T, canary, None).await;
        let shown = format!(
            "{refused:?} {:?}",
            refused.as_ref().map_err(ToString::to_string)
        );
        assert!(refused.is_err() && !shown.contains(canary), "{shown}");
        // Nor does one that reached the hashing path and failed there (`ZN-A513`, a stored hash
        // this crate cannot read).
        let failed = h
            .verify(TenantId(2), canary, Some("$argon2id$v=19$m=1,t=1,p=1$bad"))
            .await;
        let shown = format!(
            "{failed:?} {:?}",
            failed.as_ref().map_err(ToString::to_string)
        );
        assert!(
            matches!(failed, Err(AuthError::Hash(_))) && !shown.contains(canary),
            "{shown}"
        );
        // Tenant 2 still hashes while tenant 1 is at its share.
        assert!(!h.verify(TenantId(2), GOOD, None).await?.matches);
        let stats = h.stats();
        assert_eq!(
            (stats.total, stats.per_key, stats.in_use, stats.busy_key),
            (4, 2, 2, 3),
            "{stats:?}"
        );
        drop((first, second));
        assert!(h.hash(T, GOOD).await.is_ok());
        Ok(())
    })
    .map_err(AuthError::Database)?
}

#[test]
fn the_share_per_tenant_is_checked() {
    for (concurrency, per_tenant, ok) in [(2, 0, false), (2, 1, true), (2, 2, true), (2, 3, false)]
    {
        let built = Hasher::new(
            HashParams::FLOOR,
            concurrency,
            per_tenant,
            Duration::from_secs(1),
        );
        match built {
            Ok(_) => assert!(ok, "{per_tenant}"),
            Err(e) => {
                assert!(!ok, "{per_tenant}");
                assert_eq!(e, AuthError::Config("hash per tenant"));
            }
        }
    }
}

#[test]
fn a_panicking_task_is_an_error() {
    let result = zn_sql::block_on(async {
        let h = hasher();
        h.run(T, || -> Result<(), AuthError> { panic!("boom") })
            .await
    });
    assert!(matches!(result, Ok(Err(AuthError::Hash(_)))));
}
