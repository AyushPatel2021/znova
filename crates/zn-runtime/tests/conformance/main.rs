//! The conformance suite every logic engine adapter must pass (docs/decisions.md section 2.1). The cases
//! are generic over [`zn_runtime::LogicEngine`]; a new adapter adds one `adapter!` line.
#![allow(
    clippy::expect_used,
    reason = "the cases are test bodies called from #[test] wrappers; clippy.toml allows expect in tests"
)]

mod advisories;
mod compute;
mod faults;
mod hostile;
mod realm;
mod support;

macro_rules! adapter {
    ($name:ident, $engine:expr) => {
        mod $name {
            use crate::{advisories, compute, faults, hostile, realm};

            macro_rules! case {
                ($module:ident :: $case:ident) => {
                    #[test]
                    fn $case() {
                        $module::$case(&$engine);
                    }
                };
            }

            case!(compute::batch_sum);
            case!(compute::nulls);
            case!(compute::strings_and_bools);
            case!(compute::one_to_many);
            case!(compute::constraint_violations);
            case!(compute::action_write_set);
            case!(compute::contract_breaches);
            case!(compute::columns_are_copies);
            case!(compute::host_side_checks);
            case!(compute::spec_example_bundle);
            case!(faults::spec_frames_map_to_sources);
            case!(faults::thrown_error_position);
            case!(faults::typed_positions);
            case!(faults::syntax_error);
            case!(faults::timeout_loop);
            case!(faults::memory_exhaustion);
            case!(faults::stack_overflow);
            case!(faults::forbidden_globals);
            case!(faults::no_module_loader);
            case!(faults::no_intl);
            case!(hostile::hostile_getters);
            case!(hostile::prototype_setters);
            case!(hostile::odd_results);
            case!(hostile::prototype_named_fields);
            case!(hostile::output_budget);
            case!(hostile::out_of_memory_is_not_catchable);
            case!(hostile::deadline_is_clamped);
            case!(hostile::long_error_text);
            case!(realm::residues_change_nothing);
            case!(realm::unguarded_patch_fails_the_load);
            case!(realm::nothing_reachable_is_open);
            case!(realm::ordinary_code_works);
            case!(advisories::map_set_clear_with_pinned_records);
            case!(advisories::no_finalization_registry);
            case!(advisories::string_too_long_retires_the_runtime);
            case!(advisories::regexp_out_of_memory_retires_the_runtime);
            case!(faults::stack_overflow_at_the_maximum_limit);
            case!(realm::internal_error_stays_unreachable);
            case!(faults::native_recursion_ends_catchable);
            case!(faults::regexp_backtracking_times_out);
        }
    };
}

adapter!(quickjs, zn_runtime::QuickJs);

/// The SDK refuses a module file that binds a global logic sees, or assigns one by name (ZN-M136), from its own list
/// (`packages/sdk/src/runtime-globals.json`): that list is exactly [`zn_runtime::GLOBALS`], which
/// `faults::forbidden_globals` proves every engine exposes, so a global an engine gains fails one of the two.
#[test]
fn the_sdk_knows_every_global() {
    let listed: Vec<String> = serde_json::from_str(include_str!(
        "../../../../packages/sdk/src/runtime-globals.json"
    ))
    .expect("the SDK's list of runtime globals is a JSON list of names");
    assert_eq!(listed, zn_runtime::GLOBALS);
}
