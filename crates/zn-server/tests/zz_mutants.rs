//! Throwaway: runs the switched mutants and the measurement.
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output};

/// One test of this file at a time: the measurement runs alone.
static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "ZZ {line}").unwrap();
    out.flush().unwrap();
}

/// The newest test binary `name` of this package: `build/<package>/<hash>/out/<name>-<hash>`, as this one.
fn binary(name: &str) -> PathBuf {
    let here = std::env::current_exe().unwrap();
    let mut found: Vec<_> = std::fs::read_dir(here.ancestors().nth(3).unwrap())
        .unwrap()
        .flatten()
        .filter_map(|e| std::fs::read_dir(e.path().join("out")).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_none()
                && p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .rsplit_once('-')
                    .is_some_and(|(n, _)| n == name)
        })
        .collect();
    found.sort_by_key(|p| std::fs::metadata(p).unwrap().modified().unwrap());
    found.pop().unwrap_or_else(|| panic!("no binary {name}"))
}

fn run(name: &str, args: &[&str], env: &[(&str, String)]) -> Output {
    Command::new("timeout")
        .arg("300")
        .arg(binary(name))
        .args(args)
        .envs(env.iter().map(|(k, v)| (*k, v.clone())))
        .output()
        .unwrap()
}

#[test]
fn mutants() {
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut alive = Vec::new();
    for (mutant, target, test) in MUTANTS {
        let calm = run(target, &[test], &[]);
        let text = String::from_utf8_lossy(&calm.stdout).into_owned();
        let green = calm.status.success() && text.contains(" 1 passed;");
        let sick = run(target, &[test], &[("ZZ_MUT", (*mutant).to_owned())]);
        let text = String::from_utf8_lossy(&sick.stdout).into_owned();
        let red = text
            .lines()
            .any(|l| l.starts_with("test ") && l.contains(test) && l.ends_with("FAILED"));
        say(&format!(
            "mutant {mutant}: {} ({test}; without it {})",
            if red { "caught" } else { "ALIVE" },
            if green { "green" } else { "RED" }
        ));
        let why = text
            .lines()
            .find(|l| l.contains("panicked at") || l.starts_with("Error:"))
            .unwrap_or("");
        let next = text
            .lines()
            .skip_while(|l| !l.contains("panicked at"))
            .nth(1)
            .unwrap_or("");
        say(&format!("    {why} {next}"));
        if !(red && green) {
            alive.push(*mutant);
        }
    }
    assert!(alive.is_empty(), "{alive:?}");
}
const MUTANTS: &[(&str, &str, &str)] = &[
    (
        "weak-update",
        "value_races",
        "a_line_created_beside_a_price_change_costs_the_new_price",
    ),
    (
        "weak-run",
        "value_races",
        "a_line_created_beside_a_run_of_price_changes_costs_the_new_price",
    ),
    (
        "step-over-unlocked",
        "value_races",
        "a_line_created_beside_a_rate_change_two_references_away_is_right",
    ),
    (
        "step-children-unlocked",
        "value_races",
        "a_line_written_while_its_order_moves_to_another_customer_leaves_both_right",
    ),
    (
        "no-emptied-tags",
        "value_races",
        "a_line_created_while_the_category_of_its_product_is_deleted_is_right",
    ),
    (
        "unlocked-create",
        "value_races",
        "a_line_created_beside_a_price_change_costs_the_new_price",
    ),
    (
        "no-id-read",
        "value_races",
        "an_order_created_beside_a_new_person_of_its_customer_counts_them",
    ),
    (
        "no-first-lock",
        "value_races",
        "two_creates_under_one_record_both_end",
    ),
    (
        "weak-action",
        "value_races",
        "an_action_holding_an_order_beside_a_new_line_of_it_does_not_deadlock",
    ),
    (
        "no-filled-date",
        "value_races",
        "a_line_created_beside_a_confirm_that_fills_its_orders_date_has_that_date",
    ),
    (
        "no-filled-date-action",
        "value_races",
        "a_line_created_beside_a_confirm_that_fills_its_orders_date_has_that_date",
    ),
];

#[test]
fn zz_measure() {
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for round in 1..=3 {
        for writers in ["4", "50"] {
            for (name, key) in [
                ("alone", ""),
                ("price changes", "ZZ_CHANGING"),
                ("one order", "ZZ_INVOICE"),
            ] {
                for code in ["before", ""] {
                    let env = [
                        ("ZZ_WRITERS", writers.to_owned()),
                        ("ZZ_MUT", code.to_owned()),
                        (if key.is_empty() { "ZZ_NONE" } else { key }, "1".to_owned()),
                    ];
                    let out = run(
                        "value_races",
                        &[
                            "--exact",
                            "zz_measure_creates_beside_price_changes",
                            "--nocapture",
                        ],
                        &env,
                    );
                    let text = String::from_utf8_lossy(&out.stdout).into_owned();
                    let line = text.lines().find(|l| l.contains("ZZ ")).unwrap_or("FAILED");
                    say(&format!(
                        "round {round}, {writers} writers, {name}, {}: {line}",
                        if code.is_empty() { "branch" } else { "before" }
                    ));
                }
            }
        }
    }
}
