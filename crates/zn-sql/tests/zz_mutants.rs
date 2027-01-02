//! Throwaway, never merged: runs the other test binaries of this build once per mutant and always fails with the table.
use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

const RUNS: &[(&str, &str, &str)] = &[
    ("none", "control", "the_reviewed"),
    ("language", "control", "the_reviewed"),
    ("oldcheck", "zz_start_measure", ""),
    ("none", "zz_start_measure", ""),
    ("oldcheck", "zz_start_measure", ""),
    ("none", "zz_start_measure", ""),
];

fn binary(name: &str) -> PathBuf {
    // `build/<package>/<hash>/out/<name>-<hash>`
    let me = std::env::current_exe().unwrap();
    let start = format!("{name}-");
    std::fs::read_dir(me.ancestors().nth(3).unwrap())
        .unwrap()
        .filter_map(|e| std::fs::read_dir(e.unwrap().path().join("out")).ok())
        .flatten()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_none())
        .filter(|p| p.file_name().unwrap().to_str().unwrap().starts_with(&start))
        .max_by_key(|p| p.metadata().unwrap().modified().unwrap())
        .unwrap_or_else(|| panic!("no binary {name}"))
}

#[test]
fn every_mutant_against_its_tests() {
    let mut out = String::new();
    for (mutant, bin, filter) in RUNS {
        let mut cmd = Command::new(binary(bin));
        cmd.env("MUTANT", mutant);
        if !filter.is_empty() {
            cmd.arg(filter);
        }
        let done = cmd.output().unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        write!(
            out,
            "\nRUN {mutant} {bin} {filter} status={:?}",
            done.status.code()
        )
        .unwrap();
        for line in text.lines() {
            if line.contains("median")
                || line.starts_with("test result")
                || (line.starts_with("test ") && line.contains("FAILED"))
            {
                write!(out, "\n    {line}").unwrap();
            }
        }
    }
    panic!("{out}\nEND-OF-RUNS");
}
