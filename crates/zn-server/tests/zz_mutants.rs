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
        "single-op-not-judged",
        "immutable",
        "a_locked_record_refuses_update_and_delete",
    ),
    (
        "run-not-judged",
        "immutable",
        "a_run_with_one_locked_record_answers_the_first_failing_op",
    ),
    (
        "create-not-own",
        "immutable",
        "later_ops_of_the_posting_set_pass",
    ),
    (
        "write-not-own",
        "immutable",
        "runs_over_records_the_set_locked_stay_runs",
    ),
    (
        "own-negated",
        "immutable",
        "runs_over_records_the_set_locked_stay_runs",
    ),
    (
        "update-not-settled",
        "immutable",
        "a_condition_on_a_stored_compute_reads_the_settled_value",
    ),
    (
        "run-not-settled",
        "immutable",
        "a_condition_on_a_stored_compute_reads_the_settled_value",
    ),
    (
        "updates-always-together",
        "immutable",
        "updates_that_change_what_their_lock_reads_go_op_by_op",
    ),
    (
        "filled-dates-forgotten",
        "immutable",
        "a_date_a_numbering_fills_counts_as_written_by_its_run",
    ),
    (
        "deletes-always-together",
        "immutable",
        "deletes_that_change_what_their_lock_reads_go_op_by_op",
    ),
    (
        "refusal-ignores-read",
        "immutable",
        "a_locked_record_out_of_reach_answers_like_a_missing_one",
    ),
    (
        "refusal-ignores-scope",
        "immutable",
        "a_locked_record_out_of_reach_answers_like_a_missing_one",
    ),
    (
        "allowing-polarity",
        "immutable",
        "a_role_run_is_refused_on_a_condition_naming_the_user_or_company",
    ),
    (
        "schedule-gives-up",
        "immutable",
        "a_page_record_locked_meanwhile_is_retried_and_then_left_out",
    ),
    (
        "own-compute-counts",
        "",
        "records::locked::tests::updates_change_another_records_lock_only_through_a_relation_of_its_compute",
    ),
    (
        "own-compute-never-counts",
        "",
        "records::locked::tests::updates_change_another_records_lock_only_through_a_relation_of_its_compute",
    ),
    (
        "own-chain-not-followed",
        "",
        "records::locked::tests::updates_change_another_records_lock_only_through_a_relation_of_its_compute",
    ),
    (
        "a-read-reference-counts",
        "immutable",
        "updates_of_the_reference_a_locks_compute_reads_are_one_run",
    ),
    (
        "not-judged",
        "immutable",
        "a_delete_that_would_take_a_locked_record_is_refused",
    ),
    (
        "first-walk-only",
        "immutable",
        "a_walk_made_again_judges_what_it_reaches_again",
    ),
    (
        "first-page-only",
        "immutable",
        "a_locked_record_on_a_later_page_holds_the_delete",
    ),
    (
        "roots-judged",
        "immutable",
        "a_locked_record_below_one_of_its_own_model_holds_the_delete",
    ),
    (
        "own-judged",
        "immutable",
        "a_record_the_set_wrote_does_not_hold_its_delete",
    ),
    (
        "judged-not-locked",
        "immutable",
        "a_posting_that_commits_while_the_delete_waits_holds_it",
    ),
    (
        "reached-not-settled",
        "immutable",
        "a_reached_records_stored_compute_is_settled_first",
    ),
    (
        "never-apart",
        "immutable",
        "deletes_are_judged_together_only_when_none_changes_what_another_reads",
    ),
    (
        "twice-forgotten",
        "immutable",
        "a_reference_an_earlier_delete_empties_is_judged_as_it_is_left",
    ),
    (
        "unsettled-together",
        "immutable",
        "deletes_are_judged_together_only_when_none_changes_what_another_reads",
    ),
];
