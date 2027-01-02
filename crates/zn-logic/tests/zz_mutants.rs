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
        "children-read-by-name",
        "zn_logic",
        "a_field_is_read_through_a_reference_when_the_last_step_names_its_row",
    ),
    (
        "one-step-only",
        "zn_logic",
        "a_create_takes_alone_the_records_it_names_that_its_settle_will",
    ),
];
