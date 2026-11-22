//! The conformance suite every logic engine adapter must pass (docs/decisions.md section 2.1). The cases
//! are generic over [`zn_runtime::LogicEngine`]; a new adapter adds one `adapter!` line.
#![allow(
    clippy::expect_used,
    reason = "the cases are test bodies called from #[test] wrappers; clippy.toml allows expect in tests"
)]

mod compute;
mod faults;
mod hostile;
mod support;

macro_rules! adapter {
    ($name:ident, $engine:expr) => {
        mod $name {
            use crate::{compute, faults, hostile};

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
            case!(hostile::caught_out_of_memory);
            case!(hostile::deadline_is_clamped);
            case!(hostile::long_error_text);
        }
    };
}

adapter!(quickjs, zn_runtime::QuickJs);
