//! Declared paths no planned index serves (CLAUDE.md rule 18): `ZN-E330` for a path ending at a
//! column the planner cannot index, `ZN-E331` for a substring match. Both are warnings: the
//! installation works, but every read by the path scans the rows. What a declared path is, and which
//! index covers it, comes from [`crate::paths`], which the schema planner reads too.

use super::{Finding, code};
use crate::manifest::Manifest;
use crate::paths::{Cover, needs, orders};

pub(super) fn check(manifests: &[Manifest], findings: &mut Vec<Finding>) {
    for need in needs(manifests) {
        match need.cover {
            Cover::Planned | Cover::Derived => {}
            Cover::Unindexable(kind) => findings.push(
                Finding::warning(
                    code::UNINDEXED_PATH,
                    &need.module,
                    &need.pointer,
                    format!(
                        "{} {:?}{} ends at {}, {kind} of {:?}, which no planned index covers",
                        need.used,
                        need.path,
                        if need.desc { " descending" } else { "" },
                        need.leaf_name(),
                        need.model_id
                    ),
                )
                .fix(if need.desc {
                    "sort by a field the planner indexes (a string with max at most 600, a \
                     number, date, datetime, enum, bool or reference): index: true builds an \
                     ascending index, which a descending order does not use"
                } else {
                    "use a field the planner indexes (a string with max at most 600, a number, \
                     date, datetime, enum, bool or reference), or set index: true on the field \
                     when its values are always short"
                }),
            ),
            Cover::Substring(op) => findings.push(
                Finding::warning(
                    code::SUBSTRING_PATH,
                    &need.module,
                    &need.pointer,
                    format!(
                        "{} matches {:?} with {}, which no index serves: every run reads the \
                         rows the other conditions leave",
                        need.used,
                        need.path,
                        op.as_str()
                    ),
                )
                .fix("match whole values with = or in; substring search belongs to text search"),
            ),
        }
    }
    wide_order_terms(manifests, findings);
}

/// A default order's index keeps a term whose column the planner never indexes on its own, when
/// the author's `index: true` or a unique constraint covers it (`paths::Order::wide`): kept for
/// speed, but its entry is wider than the field's own index, so it is warned like an uncovered one.
fn wide_order_terms(manifests: &[Manifest], findings: &mut Vec<Finding>) {
    for order in orders(manifests) {
        for wide in &order.wide {
            findings.push(
                Finding::warning(
                    code::UNINDEXED_PATH,
                    &order.module,
                    &wide.pointer,
                    format!(
                        "the default order of {:?} keeps {}, {}, in its index ({}), whose entry \
                         is wider than the field's own index: a long value could make an insert fail",
                        order.model_id, wide.field, wide.kind, wide.index
                    ),
                )
                .fix(
                    "sort by a field the planner indexes (a string with max at most 600, a number, \
                     date, datetime, enum, bool or reference), or keep it when its values are \
                     always short",
                ),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::check::Severity;
    use crate::paths::Use;

    fn manifest() -> Manifest {
        let src = json!({
            "format": 1,
            "module": {"name": "demo", "version": "0.1.0", "framework": "^0.1", "label": "D",
                       "summary": "S"},
            "models": [{"id": "demo:item", "stable_id": 1, "label": "Item", "help": "H",
                        "order": [{"field": "body"}],
                        "fields": [
                            {"name": "body", "stable_id": 1, "label": "B", "help": "H",
                             "type": {"kind": "text"}, "pii": false},
                            {"name": "rank", "stable_id": 2, "label": "R", "help": "H",
                             "type": {"kind": "int"}}
                        ]}],
            "rules": [{"name": "near", "model": "demo:item", "ops": {"read": true},
                       "filter": {"and": [["body", "contains", "x"], ["rank", "=", 1]]}}],
            "schedules": [{"name": "sweep", "label": "L", "help": "H", "cron": "0 * * * *",
                           "function": "f", "run_as": "demo:user", "model": "demo:item",
                           "filter": ["body", "=", "x"]}],
            "principal": {"model": "demo:item", "login": "body", "active": "rank",
                          "roles": "rank", "company": "rank", "companies": "rank"}
        });
        serde_json::from_value(src).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn unindexable_paths_and_substring_matches_warn() {
        let mut findings = Vec::new();
        check(&[manifest()], &mut findings);
        let seen: Vec<(&str, &str, &str)> = findings
            .iter()
            .map(|f| (f.code, f.pointer.as_str(), f.message.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    code::UNINDEXED_PATH,
                    "/models/0/order/0/field",
                    "the default order \"body\" ends at body, a text field of \"demo:item\", \
                     which no planned index covers"
                ),
                (
                    code::SUBSTRING_PATH,
                    "/rules/0/filter/and/0/0",
                    "record rule near matches \"body\" with contains, which no index serves: \
                     every run reads the rows the other conditions leave"
                ),
                (
                    code::UNINDEXED_PATH,
                    "/schedules/0/filter/0",
                    "schedule sweep \"body\" ends at body, a text field of \"demo:item\", \
                     which no planned index covers"
                ),
                (
                    code::UNINDEXED_PATH,
                    "/principal/login",
                    "the principal login \"body\" ends at body, a text field of \"demo:item\", \
                     which no planned index covers"
                ),
            ]
        );
        assert!(findings.iter().all(|f| f.severity == Severity::Warning));
        assert!(
            findings
                .iter()
                .all(|f| f.module == "demo" && f.fix.is_some())
        );
    }

    #[test]
    fn covered_and_derived_paths_are_quiet() {
        let mut m = manifest();
        m.rules.clear();
        m.schedules.clear();
        m.principal = None;
        if let Some(model) = m.models.first_mut() {
            model.order = vec![crate::manifest::OrderTerm {
                field: "rank".into(),
                desc: false,
            }];
        }
        let mut findings = Vec::new();
        check(&[m], &mut findings);
        assert_eq!(findings, []);
    }

    #[test]
    fn every_use_is_named() {
        let names = [
            (Use::Sort, "the default order"),
            (Use::Rule("near".into()), "record rule near"),
            (Use::Schedule("sweep".into()), "schedule sweep"),
            (Use::Login, "the principal login"),
            (Use::Reference, "the reference"),
            (
                Use::Grouping("demo:item_board".into()),
                "the grouping of view demo:item_board",
            ),
        ];
        for (used, name) in names {
            assert_eq!(used.to_string(), name);
        }
    }

    #[test]
    fn a_descending_sort_on_an_unindexable_field_says_why() {
        let mut m = manifest();
        m.rules.clear();
        m.schedules.clear();
        m.principal = None;
        if let Some(model) = m.models.first_mut() {
            model.order = vec![crate::manifest::OrderTerm {
                field: "body".into(),
                desc: true,
            }];
        }
        let mut findings = Vec::new();
        check(&[m], &mut findings);
        assert_eq!(findings.len(), 1, "{findings:?}");
        let finding = &findings[0];
        assert!(
            finding.message.contains("\"body\" descending ends at"),
            "{}",
            finding.message
        );
        assert!(
            finding
                .fix
                .as_deref()
                .is_some_and(|f| f.contains("ascending index")),
            "{:?}",
            finding.fix
        );
    }

    #[test]
    fn an_order_term_only_the_authors_index_covers_is_kept_and_warned() {
        let mut m = manifest();
        m.rules.clear();
        m.schedules.clear();
        m.principal = None;
        let label = json!({"name": "label", "stable_id": 3, "label": "L", "help": "H",
                           "type": {"kind": "string"}, "pii": false, "index": true});
        let code = json!({"name": "code", "stable_id": 4, "label": "C", "help": "H",
                          "type": {"kind": "string", "max": 900}, "pii": false});
        let unique = json!({"kind": "unique", "name": "code_unique", "fields": ["code"],
                            "message": "Each code once"});
        if let Some(model) = m.models.first_mut() {
            for f in [label, code] {
                model
                    .fields
                    .push(serde_json::from_value(f).unwrap_or_else(|e| panic!("{e}")));
            }
            model
                .constraints
                .push(serde_json::from_value(unique).unwrap_or_else(|e| panic!("{e}")));
            model.order = ["label", "code", "rank"]
                .map(|field| crate::manifest::OrderTerm {
                    field: field.into(),
                    desc: false,
                })
                .to_vec();
        }
        let mut findings = Vec::new();
        check(&[m.clone()], &mut findings);
        let seen: Vec<(&str, &str, &str)> = findings
            .iter()
            .map(|f| (f.code, f.pointer.as_str(), f.message.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                (
                    code::UNINDEXED_PATH,
                    "/models/0/order/0/field",
                    "the default order of \"demo:item\" keeps label, a string without max, in its \
                     index (label, code, rank, id), whose entry is wider than the field's own \
                     index: a long value could make an insert fail"
                ),
                (
                    code::UNINDEXED_PATH,
                    "/models/0/order/1/field",
                    "the default order of \"demo:item\" keeps code, a string with max above 600, in \
                     its index (label, code, rank, id), whose entry is wider than the field's own \
                     index: a long value could make an insert fail"
                ),
            ]
        );
        assert!(findings.iter().all(|f| f.severity == Severity::Warning));
        // The planner keeps both in the order's index, for speed.
        let order = crate::paths::orders(&[m]);
        assert_eq!(order.len(), 1);
        assert_eq!(order[0].terms.len(), 4);
    }

    #[test]
    fn a_views_grouping_on_an_unbounded_field_warns() {
        let mut m = manifest();
        m.rules.clear();
        m.schedules.clear();
        m.principal = None;
        if let Some(model) = m.models.first_mut() {
            model.order.clear();
        }
        let mut value = serde_json::to_value(&m).unwrap_or_else(|e| panic!("{e}"));
        value["views"] = json!([{"id": "demo:item_board", "kind": "board", "model": "demo:item",
                                 "group_by": ["body", "rank"]}]);
        let m: Manifest = serde_json::from_value(value).unwrap_or_else(|e| panic!("{e}"));
        let mut findings = Vec::new();
        check(&[m], &mut findings);
        let seen: Vec<(&str, &str, &str)> = findings
            .iter()
            .map(|f| (f.code, f.pointer.as_str(), f.message.as_str()))
            .collect();
        assert_eq!(
            seen,
            [(
                code::UNINDEXED_PATH,
                "/views/0/group_by/0",
                "the grouping of view demo:item_board \"body\" ends at body, a text field of \
                 \"demo:item\", which no planned index covers"
            )]
        );
    }
}
