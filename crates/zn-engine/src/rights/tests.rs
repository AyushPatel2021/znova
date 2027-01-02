//! The one answer for a field, on the contacts fixture.

use super::*;
use crate::manifest::Manifest;
use crate::physical::Catalog;

fn registry() -> Registry {
    let manifest: Manifest =
        serde_json::from_str(include_str!("../../tests/fixtures/contacts.json"))
            .unwrap_or_else(|e| panic!("{e}"));
    Registry::load(&[manifest], &Catalog::default()).unwrap_or_else(|e| panic!("{e:?}"))
}

fn contact(reg: &Registry) -> &Model {
    reg.model("contacts:contact")
        .unwrap_or_else(|| panic!("no contact"))
}

fn names(rights: &FieldRights<'_, '_>) -> Vec<String> {
    rights.fields().map(|f| f.name.clone()).collect()
}

#[test]
fn a_secret_field_is_no_for_every_role() {
    let reg = registry();
    let model = contact(&reg);
    let Some(secret) = model.fields().iter().find(|f| f.secret) else {
        panic!("the fixture has a secret field");
    };
    for roles in [&[][..], &["contacts:user"], &["contacts:manager"]] {
        let roles = reg.role_set(roles.iter().copied());
        let rights = reg.rights(model, &roles);
        assert_eq!(rights.read(secret), Right::No);
        assert!(rights.field(&secret.name).is_none());
        assert!(!names(&rights).contains(&secret.name));
    }
}

#[test]
fn a_list_into_a_model_the_caller_may_not_read_is_no_and_a_ref_stays() {
    let reg = registry();
    let model = contact(&reg);
    let reader = reg.role_set(["contacts:user"]);
    let nobody = RoleSet::default();
    let (reads, lacks) = (reg.rights(model, &reader), reg.rights(model, &nobody));
    let lists: Vec<&Field> = model
        .fields()
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                FieldKind::RefMany { .. } | FieldKind::Children { .. }
            )
        })
        .collect();
    assert!(
        lists
            .iter()
            .any(|f| matches!(f.kind, FieldKind::RefMany { .. }))
            && lists
                .iter()
                .any(|f| matches!(f.kind, FieldKind::Children { .. })),
        "the fixture has both kinds of list"
    );
    for f in lists {
        assert!(
            reads.reads_target(f) && !lacks.reads_target(f),
            "{}",
            f.name
        );
        assert_eq!(reads.read(f), Right::Yes, "{}", f.name);
        assert_eq!(lacks.read(f), Right::No, "{}", f.name);
        assert!(lacks.field(&f.name).is_none(), "{}", f.name);
        assert!(reads.field(&f.name).is_some(), "{}", f.name);
    }
    let Some(employer) = model.field("employer") else {
        panic!("a contact has an employer");
    };
    // The id is a value of the contact; only a path past it needs the target.
    assert_eq!(lacks.read(employer), Right::Yes);
    assert!(!lacks.reads_target(employer));
    assert!(reads.reads_target(employer));
}

#[test]
fn an_unknown_name_and_a_field_that_points_nowhere() {
    let reg = registry();
    let model = contact(&reg);
    let nobody = RoleSet::default();
    let rights = reg.rights(model, &nobody);
    assert!(rights.field("nope").is_none());
    let Some(name) = model.field("name") else {
        panic!("a contact has a name");
    };
    assert_eq!(rights.read(name), Right::Yes);
    assert!(rights.reads_target(name));
    assert!(rights.through(name).is_none());
    assert!(std::ptr::eq(rights.model(), model));
}

#[test]
fn the_rights_on_a_target_are_the_same_callers() {
    let reg = registry();
    let model = contact(&reg);
    let (Some(tags), Some(tag), Some(employer)) = (
        model.field("tags"),
        reg.model("contacts:tag"),
        model.field("employer"),
    ) else {
        panic!("a contact has tags and an employer");
    };
    let (reader, nobody) = (reg.role_set(["contacts:user"]), RoleSet::default());
    for (roles, reads) in [(&reader, true), (&nobody, false)] {
        let Some(there) = reg.rights(model, roles).through(tags) else {
            panic!("tags point at a model");
        };
        assert!(std::ptr::eq(there.model(), tag));
        assert_eq!(there.reads_target(employer), reads, "the roles go along");
    }
}

#[test]
fn the_fields_keep_the_models_order() {
    let reg = registry();
    let model = contact(&reg);
    let reader = reg.role_set(["contacts:user"]);
    let want: Vec<String> = model
        .fields()
        .iter()
        .filter(|f| !f.secret)
        .map(|f| f.name.clone())
        .collect();
    assert_eq!(names(&reg.rights(model, &reader)), want);
}
