//! Throwaway, never merged: runs each switched mutant against the test that must fail under it.
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output};

fn say(line: &str) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "ZZ {line}").unwrap();
    out.flush().unwrap();
}

/// The test binary of this package that holds `test`: `build/<package>/<hash>/out/<name>-<hash>`, as this
/// one. `target` empty: the unit tests.
fn binary(target: &str, test: &str) -> PathBuf {
    let here = std::env::current_exe().unwrap();
    let name = if target.is_empty() {
        env!("CARGO_PKG_NAME").replace('-', "_")
    } else {
        target.to_owned()
    };
    let mut roots = vec![here.parent().unwrap().to_path_buf()];
    if let Some(above) = here.ancestors().nth(3) {
        roots.extend(
            std::fs::read_dir(above)
                .unwrap()
                .flatten()
                .map(|e| e.path().join("out")),
        );
    }
    roots
        .iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_none())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .and_then(|n| n.rsplit_once('-'))
                .is_some_and(|(n, _)| n == name)
        })
        .find(|p| {
            let listed = Command::new("timeout")
                .arg("10")
                .arg(p)
                .args(["--list", "--format", "terse"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&listed.stdout)
                .lines()
                .any(|l| l == format!("{test}: test"))
        })
        .unwrap_or_else(|| panic!("no binary {name} with {test}"))
}

fn run(target: &str, test: &str, mutant: Option<&str>) -> Output {
    let mut command = Command::new("timeout");
    command
        .arg("300")
        .arg(binary(target, test))
        .args(["--exact", test]);
    if let Some(mutant) = mutant {
        command.env("ZZ_MUT", mutant);
    }
    command.output().unwrap()
}

#[test]
fn mutants() {
    let mut alive = Vec::new();
    for (mutant, target, test) in MUTANTS {
        let calm = run(target, test, None);
        let green =
            calm.status.success() && String::from_utf8_lossy(&calm.stdout).contains(" 1 passed;");
        let sick = run(target, test, Some(mutant));
        let text = String::from_utf8_lossy(&sick.stdout).into_owned();
        let red = text.contains(&format!("test {test} ... FAILED"));
        say(&format!(
            "mutant {mutant}: {} ({test}; without it {})",
            if red { "killed" } else { "LIVED" },
            if green { "green" } else { "RED" }
        ));
        let mut why = text
            .lines()
            .skip_while(|l| !l.contains("panicked at") && !l.starts_with("Error:"));
        say(&format!(
            "    {} {}",
            why.next().unwrap_or(""),
            why.next().unwrap_or("")
        ));
        if !(red && green) {
            alive.push(*mutant);
        }
    }
    assert!(alive.is_empty(), "{alive:?}");
}
const MUTANTS: &[(&str, &str, &str)] = &[
    (
        "gate-of-the-walk",
        "reach",
        "judged_rows_past_the_cap_leave_the_walks_own_locks",
    ),
    (
        "counted-without-judged",
        "reach",
        "judged_rows_past_the_cap_leave_the_walks_own_locks",
    ),
    (
        "no-judged-tags",
        "reach",
        "judged_rows_past_the_cap_leave_the_walks_own_locks",
    ),
];
