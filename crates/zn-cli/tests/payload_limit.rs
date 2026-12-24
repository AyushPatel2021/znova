//! `ZN_JOBS_PAYLOAD_BYTES` is applied to a `zn` command's process (docs/decisions.md 2.3 "Size
//! bounds", #472). The limit is set once per process, so this test has a binary of its own.

use std::collections::BTreeMap;
use std::path::PathBuf;

use zn_cli::{Env, database};

fn env(bytes: &str) -> Env {
    let vars = [
        ("ZN_DATABASE_URL", "postgres://zn_app@localhost/zn"),
        (
            "ZN_CONTROL_DATABASE_URL",
            "postgres://zn_control@localhost/zn",
        ),
        ("ZN_MODULE_PATH", "."),
        ("ZN_BREACHED_FILE", "off"),
        ("ZN_JOBS_PAYLOAD_BYTES", bytes),
    ];
    let vars: BTreeMap<String, String> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    Env::new(PathBuf::from("."), vars)
}

/// The first command's setting is in force: the same value again is fine, another is refused.
#[test]
fn a_command_applies_the_job_payload_limit() {
    if let Err(e) = database::config(&env("2048")) {
        panic!("{e}");
    }
    assert!(database::config(&env("2048")).is_ok());
    let Err(refused) = database::config(&env("4096")) else {
        panic!("a second payload limit was accepted");
    };
    assert!(refused.to_string().contains("ZN-J731"), "{refused}");
}
