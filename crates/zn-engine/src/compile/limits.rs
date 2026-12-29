//! What callers send: JSON filters parsed with pointers, and size caps so one request cannot build an
//! unbounded statement.

use super::{CompileError, FilterLimits};
use crate::check::code;
use crate::filter::{Filter, FilterValue};

/// Parse a caller's JSON filter.
///
/// # Errors
/// `ZN-F200` with the parser's pointer.
pub(crate) fn parse(json: &serde_json::Value) -> Result<Filter, Vec<CompileError>> {
    Filter::from_json(json).map_err(|e| {
        vec![CompileError {
            code: code::FILTER_SYNTAX,
            pointer: e.pointer,
            message: e.message,
            fix: Some(
                "write a group {\"and\": [...]}, {\"or\": [...]}, {\"not\": ...} or a condition \
                 [path, op, value]"
                    .to_owned(),
            ),
        }]
    })
}

struct Count {
    nodes: usize,
    values: usize,
    list_max: usize,
    errors: Vec<CompileError>,
}

/// Every limit of `limits` that `filter` breaks: too many nodes (`ZN-F214`), a list or the whole
/// filter holding too many values (`ZN-F215`).
pub(crate) fn check(filter: &Filter, limits: &FilterLimits) -> Vec<CompileError> {
    let mut count = Count {
        nodes: 0,
        values: 0,
        list_max: limits.list_values,
        errors: Vec::new(),
    };
    walk(filter, "", &mut count);
    if count.nodes > limits.nodes {
        count.errors.push(CompileError {
            code: code::FILTER_SIZE,
            pointer: String::new(),
            message: format!(
                "the filter has {} groups and conditions, more than {}",
                count.nodes, limits.nodes
            ),
            fix: Some(
                "simplify the filter, e.g. merge conditions on one field into an in list".into(),
            ),
        });
    }
    if count.values > limits.values {
        count.errors.push(CompileError {
            code: code::LIST_SIZE,
            pointer: String::new(),
            message: format!(
                "the filter's lists hold {} values, more than {}",
                count.values, limits.values
            ),
            fix: Some("split the request into smaller ones".into()),
        });
    }
    count.errors
}

fn walk(filter: &Filter, at: &str, count: &mut Count) {
    count.nodes += 1;
    match filter {
        Filter::And(items) | Filter::Or(items) => {
            let key = if matches!(filter, Filter::And(_)) {
                "and"
            } else {
                "or"
            };
            for (i, item) in items.iter().enumerate() {
                walk(item, &format!("{at}/{key}/{i}"), count);
            }
        }
        Filter::Not(inner) => walk(inner, &format!("{at}/not"), count),
        Filter::Cond(c) => {
            if let FilterValue::List(items) = &c.value {
                count.values += items.len();
                if items.len() > count.list_max {
                    count.errors.push(CompileError {
                        code: code::LIST_SIZE,
                        pointer: format!("{at}/2"),
                        message: format!(
                            "the list holds {} values, more than {}",
                            items.len(),
                            count.list_max
                        ),
                        fix: Some("split the request into smaller ones".into()),
                    });
                }
            }
        }
        // One node, holding no list: its four parts are strings the body limit bounds.
        Filter::Window(_) => {}
    }
}
