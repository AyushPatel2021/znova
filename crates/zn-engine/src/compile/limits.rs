//! What callers send: JSON filters parsed with pointers, and size caps so one request cannot build an
//! unbounded statement.

use super::{CompileError, MAX_FILTER_NODES, MAX_FILTER_VALUES, MAX_LIST_VALUES};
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

#[derive(Default)]
struct Count {
    nodes: usize,
    values: usize,
    errors: Vec<CompileError>,
}

/// Every cap `filter` breaks: too many nodes (`ZN-F214`), a list or the whole filter holding too many
/// values (`ZN-F215`).
pub(crate) fn check(filter: &Filter) -> Vec<CompileError> {
    let mut count = Count::default();
    walk(filter, "", &mut count);
    if count.nodes > MAX_FILTER_NODES {
        count.errors.push(CompileError {
            code: code::FILTER_SIZE,
            pointer: String::new(),
            message: format!(
                "the filter has {} groups and conditions, more than {MAX_FILTER_NODES}",
                count.nodes
            ),
            fix: Some(
                "simplify the filter, e.g. merge conditions on one field into an in list".into(),
            ),
        });
    }
    if count.values > MAX_FILTER_VALUES {
        count.errors.push(CompileError {
            code: code::LIST_SIZE,
            pointer: String::new(),
            message: format!(
                "the filter's lists hold {} values, more than {MAX_FILTER_VALUES}",
                count.values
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
                if items.len() > MAX_LIST_VALUES {
                    count.errors.push(CompileError {
                        code: code::LIST_SIZE,
                        pointer: format!("{at}/2"),
                        message: format!(
                            "the list holds {} values, more than {MAX_LIST_VALUES}",
                            items.len()
                        ),
                        fix: Some("split the request into smaller ones".into()),
                    });
                }
            }
        }
    }
}
