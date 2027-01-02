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
        "plain-read",
        "delete_walk",
        "a_line_moved_while_it_is_deleted_leaves_the_new_order_right",
    ),
    (
        "weaker-lock",
        "delete_walk",
        "a_link_added_to_a_deleted_row_during_the_delete_is_noted",
    ),
    (
        "one-read",
        "delete_walk",
        "a_moved_line_is_judged_by_a_rule_on_its_new_order",
    ),
    (
        "no-page-lock",
        "delete_walk",
        "a_line_that_changes_its_product_while_its_order_is_deleted_leaves_the_new_product_right",
    ),
    (
        "no-owner-tags",
        "delete_walk",
        "a_line_that_changes_its_order_while_its_shelf_is_deleted_leaves_the_new_order_right",
    ),
    (
        "judge-first",
        "immutable",
        "a_posting_that_commits_while_the_delete_waits_holds_it",
    ),
    (
        "no-judged-tags",
        "immutable",
        "a_posting_that_commits_while_the_delete_waits_holds_it",
    ),
    (
        "no-leaving",
        "cascade",
        "a_computed_reference_that_moves_leaves_the_old_parent_right",
    ),
];

#[test]
fn zz_measure() {
    let _one = ONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for round in 1..=3 {
        for (name, cap, mutant) in [
            ("page lock", "10000", ""),
            ("no page lock", "10000", "no-page-lock"),
            ("within a cap of 1,000,000", "1000000", ""),
        ] {
            let env = [("ZZ_CAP", cap.to_owned()), ("ZZ_MUT", mutant.to_owned())];
            let out = run(
                "delete_walk",
                &["--exact", "zz_measure_a_large_delete", "--nocapture"],
                &env,
            );
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let line = text.lines().find(|l| l.contains("ZZ ")).unwrap_or("FAILED");
            say(&format!("round {round}, {name}: {line}"));
            if line == "FAILED" {
                say(&format!("{text} {}", String::from_utf8_lossy(&out.stderr)));
            }
        }
    }
}
