//! A stored total whose rows mix currencies, met by an install (docs/decisions.md 7.20 part 5
//! "Mixing, at run time"). Such a total was stored before anything compared the currencies, so its
//! rows are the tenant's own and only a person can say which currency is right. One the tenant had
//! before keeps its stored value, counted and named ([`KeptTotals`]), like an amount that does not
//! fit its currency (`ZN-H870`); one whose column is new has nothing to keep, so its tenant is held
//! (`ZN-M160`).

use std::collections::{BTreeMap, BTreeSet};

use zn_engine::registry::{Model, ModelRef, Registry};
use zn_runtime::{Batch, LogicCode, LogicError, Values};

use crate::plan::Group;

/// The records a kept total names; the others are only counted.
pub const NAMED: usize = 10;

/// Whether `error`, thrown by `group` of `model`, is the mix check of a formula (`ZN-H871`, which
/// the SDK's `records.ts` writes in front of its text). Only of a formula: a module's own function
/// may throw any text, and that stays its own error.
#[must_use]
pub fn refused(model: &Model, group: &Group, error: &LogicError) -> bool {
    error.code == LogicCode::Error
        && error.message.starts_with("ZN-H871: ")
        && !group.fields.is_empty()
        && group.fields.iter().all(|name| {
            model
                .field(name)
                .and_then(|f| f.compute.as_ref())
                .is_some_and(|c| c.formula.is_some())
        })
}

/// The stored computes a tenant had before the install, as (model id, field name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Had(BTreeSet<(String, String)>);

impl Had {
    /// Whether every field of `group` had its column.
    #[must_use]
    pub fn holds(&self, model: &Model, group: &Group) -> bool {
        group
            .fields
            .iter()
            .all(|f| self.0.contains(&(model.id.clone(), f.clone())))
    }
}

impl FromIterator<(String, String)> for Had {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(fields: I) -> Self {
        Self(fields.into_iter().collect())
    }
}

/// The records among `ids`, in their order, whose rows mix currencies in a formula of `group`, read
/// from the `batch` its call is given (row `i` holds `ids[i]`): the build puts what the check
/// compares into `depends`, so no statement is sent and no row is read again. The rules are the
/// evaluators' ([`crate::formula`], the SDK's `records.ts`): into money a row in another currency
/// than the record's, into a decimal two rows of one relation in two; an empty currency never
/// mixes.
#[must_use]
pub fn found(
    registry: &Registry,
    model: &Model,
    group: &Group,
    ids: &[i64],
    batch: &Batch,
) -> Vec<i64> {
    let mut mixes = BTreeSet::new();
    for field in group.fields.iter().filter_map(|name| model.field(name)) {
        let Some(formula) = field.compute.as_ref().and_then(|c| c.formula.as_ref()) else {
            continue;
        };
        let compared = zn_engine::money::compared(registry, model, field, formula);
        for (relation, currency) in &compared.rows {
            let steps: Vec<&str> = relation.split('.').chain([*currency]).collect();
            for row in 0..ids.len() {
                let mut one = None;
                if let Some(own) = compared.own {
                    each(batch, row, &[own], &mut |id| one = Some(id));
                    if one.is_none() {
                        continue;
                    }
                }
                each(batch, row, &steps, &mut |id| {
                    if *one.get_or_insert(id) != id {
                        mixes.insert(row);
                    }
                });
            }
        }
    }
    mixes
        .into_iter()
        .filter_map(|row| ids.get(row).copied())
        .collect()
}

/// Shows `see` every id `steps` reach from `row` of `batch`: a reference's own value, or the `id`
/// of each row of a relation the batch holds nested.
fn each(batch: &Batch, row: usize, steps: &[&str], see: &mut dyn FnMut(i64)) {
    let Some((step, rest)) = steps.split_first() else {
        return;
    };
    let Some(column) = batch.column(step) else {
        return;
    };
    match column.values() {
        Values::Children(children) => {
            let offsets = children.offsets();
            let (Some(&from), Some(&to)) = (offsets.get(row), offsets.get(row + 1)) else {
                return;
            };
            let rest = if rest.is_empty() { &["id"] } else { rest };
            for child in from..to {
                each(children.batch(), child as usize, rest, see);
            }
        }
        Values::I64(ids) if rest.is_empty() && column.is_valid(row) => {
            if let Some(&id) = ids.get(row) {
                see(id);
            }
        }
        _ => {}
    }
}

/// `ids` without `mixed`, which [`found`] took from them in their order.
#[must_use]
pub fn without(ids: &[i64], mixed: &[i64]) -> Vec<i64> {
    let mut mixed = mixed.iter().peekable();
    ids.iter()
        .filter(|id| mixed.next_if_eq(id).is_none())
        .copied()
        .collect()
}

/// The records of one total that kept their stored value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Records {
    pub count: u64,
    /// The first [`NAMED`] of them.
    pub first: Vec<i64>,
}

impl Records {
    pub fn add(&mut self, id: i64) {
        self.count = self.count.saturating_add(1);
        if self.first.len() < NAMED {
            self.first.push(id);
        }
    }
}

/// The totals an install left as stored because their rows mix currencies, by (model id, field
/// name).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptTotals(BTreeMap<(String, String), Records>);

impl KeptTotals {
    /// Counts the records `ids` of `model` under each field of `group`; none of them may be here
    /// yet (a recompute pass reads each record once).
    pub fn add(&mut self, model: &Model, group: &Group, ids: &[i64]) {
        if ids.is_empty() {
            return;
        }
        for field in &group.fields {
            let records = self.0.entry((model.id.clone(), field.clone())).or_default();
            for &id in ids {
                records.add(id);
            }
        }
    }

    /// Takes in `found`, what the recompute pass of `group` of `model` kept, in place of what is
    /// here for its totals: the pass reads every record after its cursor, so one met earlier that
    /// it computed is kept no more.
    pub fn replace(&mut self, model: &Model, group: &Group, found: Self) {
        self.0
            .retain(|(id, field), _| *id != model.id || !group.fields.contains(field));
        self.0.extend(found.0);
    }

    /// The kept records of `field` of `model`.
    #[must_use]
    pub fn of(model: &str, field: &str, records: Records) -> Self {
        Self(BTreeMap::from([(
            (model.to_owned(), field.to_owned()),
            records,
        )]))
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Each total as (model id, field name) with its records, in that order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str, &Records)> {
        self.0
            .iter()
            .map(|((model, field), records)| (model.as_str(), field.as_str(), records))
    }
}

/// The records the settles of an install's data step left as stored, by (model id, field name):
/// their ids, since one settle may meet a record in more than one round, and the data of two
/// modules may reach the same total. Bounded by the records those settles met, whose ids they hold
/// anyway.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept(BTreeMap<(String, String), BTreeSet<i64>>);

impl Kept {
    /// Adds the records `ids` of `model` under each field of `group`.
    pub fn add(&mut self, model: &Model, group: &Group, ids: &[i64]) {
        for field in &group.fields {
            self.0
                .entry((model.id.clone(), field.clone()))
                .or_default()
                .extend(ids);
        }
    }

    /// Adds the records `ids` of `model` under `name`, which is no field: a constraint.
    pub fn named(&mut self, model: &Model, name: &str, ids: BTreeSet<i64>) {
        let at = (model.id.clone(), name.to_owned());
        self.0.entry(at).or_default().extend(ids);
    }

    /// Takes in every record of `later`.
    pub fn extend(&mut self, later: Self) {
        for (at, ids) in later.0 {
            self.0.entry(at).or_default().extend(ids);
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Takes out the records `ids`, whose totals were computed after all: a later write of the data
    /// step put their rows in one currency.
    pub fn computed(&mut self, model: &Model, group: &Group, ids: &[i64]) {
        if self.0.is_empty() {
            return;
        }
        for field in &group.fields {
            if let Some(kept) = self.0.get_mut(&(model.id.clone(), field.clone())) {
                for id in ids {
                    kept.remove(id);
                }
            }
        }
        self.0.retain(|_, kept| !kept.is_empty());
    }

    /// The totals with their counts and first records.
    #[must_use]
    pub fn totals(&self) -> KeptTotals {
        let records = |ids: &BTreeSet<i64>| {
            let mut records = Records::default();
            for &id in ids {
                records.add(id);
            }
            records
        };
        KeptTotals(
            self.0
                .iter()
                .map(|(total, ids)| (total.clone(), records(ids)))
                .collect(),
        )
    }
}

/// What a settle of an install does with a mixed total ([`crate::Effects::keep_mixed`]).
#[derive(Debug)]
pub(crate) struct Install<'a> {
    pub had: &'a Had,
    /// The records this write created: their totals hold nothing worth keeping yet.
    pub created: BTreeSet<(ModelRef, i64)>,
    pub kept: Kept,
    /// The record whose total ended the settle: its model's id and its own.
    pub stopped: Option<(String, i64)>,
}

#[cfg(test)]
mod tests {
    use serde_json::{Value as Json, json};
    use zn_engine::manifest::Manifest;
    use zn_engine::physical::Catalog;
    use zn_runtime::{Children, Column};

    use super::*;

    /// Bills of charges, with stored formulas: `total`, money, and `figure`, a decimal, sum the
    /// charges; `shared_total` sums the charges of a `ref_many`; `noted` is a function's.
    fn registry() -> Registry {
        let field = |name: &str, stable_id: u32, kind: &Json| json!({"name": name, "stable_id": stable_id, "label": "F", "help": "F", "type": kind});
        let required = |mut field: Json| {
            field["required"] = json!(true);
            field
        };
        let currency = json!({"kind": "ref", "target": "till:currency"});
        let money = json!({"kind": "money", "currency": "currency"});
        let sum = |name: &str, id: u32, kind: &Json, path: &str, own: &[&str]| {
            let depends: Vec<String> = [format!("{path}.amount"), format!("{path}.currency")]
                .into_iter()
                .chain(own.iter().map(|p| (*p).to_owned()))
                .collect();
            let mut f = field(name, id, kind);
            f["readonly"] = json!(true);
            f["compute"] = json!({"function": name, "store": true, "depends": depends,
                "formula": {"op": "round", "scale": 2, "args": [
                    {"op": "sum", "path": path, "of": {"field": "amount"}}]}});
            f
        };
        let mut noted = field("noted", 7, &json!({"kind": "int"}));
        noted["readonly"] = json!(true);
        noted["compute"] =
            json!({"function": "noted", "store": true, "depends": ["charges.amount"]});
        let mut code = field("code", 1, &json!({"kind": "string", "max": 3}));
        code["pii"] = json!(false);
        let decimal = json!({"kind": "decimal", "precision": 16, "scale": 2});
        let manifest: Manifest = serde_json::from_value(json!({
            "format": 1,
            "module": {"name": "till", "version": "1.0.0", "framework": "^0.1", "label": "Till",
                       "summary": "Bills"},
            "logic": {"file": "dist/logic.js", "sha256": "0".repeat(64),
                      "exports": ["figure", "noted", "shared_total", "total"],
                      "files": [{"path": "models/bill.ts", "line": 1}]},
            "models": [
                {"id": "till:currency", "stable_id": 1, "label": "C", "help": "C",
                 "capabilities": {"currency": {"code": "code", "decimals": "decimals"}},
                 "fields": [required(code), {"name": "decimals", "stable_id": 2, "label": "D",
                     "help": "D", "type": {"kind": "int"}, "required": true, "default": 2}],
                 "constraints": [{"kind": "unique", "name": "code_unique", "fields": ["code"],
                                  "message": "Once"}]},
                {"id": "till:charge", "stable_id": 2, "label": "C", "help": "C", "fields": [
                    required(field("currency", 1, &currency)),
                    field("amount", 2, &money),
                    field("bill", 3, &json!({"kind": "ref", "target": "till:bill"}))]},
                {"id": "till:bill", "stable_id": 3, "label": "B", "help": "B", "fields": [
                    required(field("currency", 1, &currency)),
                    field("charges", 2,
                          &json!({"kind": "children", "target": "till:charge", "inverse": "bill"})),
                    field("shared", 3, &json!({"kind": "ref_many", "target": "till:charge"})),
                    sum("total", 4, &money, "charges", &["currency"]),
                    sum("figure", 5, &decimal, "charges", &[]),
                    sum("shared_total", 6, &money, "shared", &["currency"]),
                    noted]},
            ],
        }))
        .unwrap_or_else(|e| panic!("{e}"));
        Registry::load(&[manifest], &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
    }

    fn bill(registry: &Registry) -> &Model {
        registry
            .model("till:bill")
            .unwrap_or_else(|| panic!("no bill"))
    }

    fn group(fields: &[&str]) -> Group {
        Group {
            module: "till".into(),
            function: "f".into(),
            fields: fields.iter().map(|f| (*f).to_owned()).collect(),
            depends: vec![],
        }
    }

    /// The rows of a relation: `rows[i]` holds the currencies of record `i`'s, with the ids of the
    /// currencies plain, or nested when a formula also reads through them.
    fn relation(rows: &[&[Option<i64>]], nested: bool) -> Column {
        let all: Vec<Option<i64>> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        let mut offsets = vec![0];
        for row in rows {
            let n = u32::try_from(row.len()).unwrap_or_default();
            offsets.push(offsets.last().copied().unwrap_or_default() + n);
        }
        let ids = (0..).take(all.len()).collect();
        let batch = Batch::new(all.len())
            .with("id", Column::new(Values::I64(ids)))
            .and_then(|b| b.with("currency", reference(&all, nested)))
            .and_then(|b| Children::new(offsets, b))
            .unwrap_or_else(|e| panic!("{e:?}"));
        Column::new(Values::Children(batch))
    }

    /// A reference column: its ids, or the rows they name.
    fn reference(ids: &[Option<i64>], nested: bool) -> Column {
        if !nested {
            return Column::i64_opt(ids.iter().copied());
        }
        let mut offsets = vec![0];
        for id in ids {
            let last = offsets.last().copied().unwrap_or_default();
            offsets.push(last + u32::from(id.is_some()));
        }
        let named: Vec<i64> = ids.iter().flatten().copied().collect();
        let rows = Batch::new(named.len())
            .with("id", Column::new(Values::I64(named)))
            .and_then(|b| Children::new(offsets, b))
            .unwrap_or_else(|e| panic!("{e:?}"));
        Column::new(Values::Children(rows))
    }

    const EUR: Option<i64> = Some(1);
    const USD: Option<i64> = Some(2);
    const IDS: [i64; 6] = [11, 12, 13, 14, 15, 16];

    /// Six bills: all euro; one charge in dollars; every charge in dollars; no charge; a charge
    /// without a currency; and one without a currency of its own.
    fn six(path: &str, nested: bool) -> Batch {
        let own = [EUR, EUR, EUR, EUR, EUR, None];
        let rows: [&[Option<i64>]; 6] = [
            &[EUR, EUR],
            &[EUR, USD, EUR],
            &[USD, USD],
            &[],
            &[EUR, None],
            &[EUR, USD],
        ];
        Batch::new(6)
            .with("currency", reference(&own, nested))
            .and_then(|b| b.with(path, relation(&rows, nested)))
            .unwrap_or_else(|e| panic!("{e:?}"))
    }

    #[test]
    fn the_mixed_records_of_a_page_are_read_from_its_batch() {
        let registry = registry();
        let model = bill(&registry);
        for nested in [false, true] {
            let batch = six("charges", nested);
            let of = |fields: &[&str]| found(&registry, model, &group(fields), &IDS, &batch);
            // Into money: a row in another currency than the bill's; one without a currency never
            // mixes.
            assert_eq!(of(&["total"]), [12, 13], "{nested}");
            // Into a decimal: rows in two currencies, whatever the bill's.
            assert_eq!(of(&["figure"]), [12, 16], "{nested}");
            assert_eq!(of(&["total", "figure"]), [12, 13, 16], "{nested}");
            // A function's own compute, a field the model lacks and a relation the batch does not
            // hold.
            assert!(
                of(&["noted", "gone", "shared_total"]).is_empty(),
                "{nested}"
            );
            let shared = six("shared", nested);
            assert_eq!(
                found(&registry, model, &group(&["shared_total"]), &IDS, &shared),
                [12, 13],
                "{nested}"
            );
        }
        assert_eq!(without(&IDS, &[12, 13]), [11, 14, 15, 16]);
        assert_eq!(without(&IDS, &IDS), Vec::<i64>::new());
        assert_eq!(without(&IDS, &[]), IDS);
    }

    #[test]
    fn a_kept_total_counts_every_record_and_names_the_first() {
        let registry = registry();
        let model = bill(&registry);
        let ids: Vec<i64> = (1..=25).collect();
        let mut kept = KeptTotals::default();
        kept.add(model, &group(&["total"]), &[]);
        assert!(kept.is_empty());
        kept.add(model, &group(&["total"]), &ids[..5]);
        kept.add(model, &group(&["total"]), &ids[5..]);
        let first = (1..=10).collect::<Vec<i64>>();
        let records = Records { count: 25, first };
        assert_eq!(kept, KeptTotals::of("till:bill", "total", records));
    }

    #[test]
    fn a_record_met_again_counts_once_and_one_computed_later_not_at_all() {
        let registry = registry();
        let model = bill(&registry);
        let (total, figure) = (group(&["total"]), group(&["figure"]));
        let mut kept = Kept::default();
        kept.computed(model, &total, &[3]);
        kept.add(model, &total, &[7, 3]);
        kept.add(model, &total, &[3, 5]);
        kept.add(model, &figure, &[3]);
        let of = |field: &str, first: Vec<i64>| {
            let count = u64::try_from(first.len()).unwrap_or_default();
            KeptTotals::of("till:bill", field, Records { count, first })
        };
        let mut both = of("total", vec![3, 5, 7]);
        both.replace(model, &figure, of("figure", vec![3]));
        assert_eq!(kept.totals(), both);
        // A pass over one total replaces what was kept of it, with nothing too, and of no other.
        both.replace(model, &figure, of("figure", vec![8]));
        both.replace(model, &total, KeptTotals::default());
        assert_eq!(both, of("figure", vec![8]));
        // The rows of one record agree since: it was computed, under that total only.
        kept.computed(model, &total, &[3, 4]);
        kept.computed(model, &figure, &[3]);
        assert_eq!(kept.totals(), of("total", vec![5, 7]));
    }
}
