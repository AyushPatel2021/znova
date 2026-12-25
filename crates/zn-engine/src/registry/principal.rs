//! The principal declaration (docs/decisions.md section 7.1): exactly one installed module names the
//! model users live in and which of its own fields hold the login, the active flag, the roles and the
//! companies. The registry keeps it only when every part resolves, so a loaded registry's
//! [`Registry::principal`](super::Registry::principal) is always usable by the server's reader.

use super::build::Builder;
use super::{Field, Model, ModelRef, Principal, Registry};
use crate::check::names::list;
use crate::check::{Finding, code};
use crate::manifest::{self, Constraint, FieldKind, Manifest};

/// One problem: the key under `/principal`, the message and the fix.
type Problem = (&'static str, String, String);

impl Builder<'_> {
    pub(super) fn principal(&mut self, m: &Manifest) {
        let Some(decl) = &m.principal else {
            return;
        };
        let module = m.module.name.as_str();
        if let Some(first) = &self.principal_by {
            let finding = Finding::error(
                code::PRINCIPAL_TWICE,
                module,
                "/principal",
                format!(
                    "{first:?} already declares the principal; exactly one installed module may"
                ),
            )
            .fix("remove principal from one of the two modules: users live in one model");
            self.findings.push(finding);
            return;
        }
        self.principal_by = Some(module.to_owned());
        let user = match own_model(&self.reg, module, &decl.model) {
            Ok(user) => user,
            Err((message, fix)) => {
                let finding =
                    Finding::error(code::PRINCIPAL_MODEL, module, "/principal/model", message)
                        .fix(fix);
                self.findings.push(finding);
                return;
            }
        };
        let (resolved, problems) = resolve(&self.reg, module, user, decl);
        for (key, message, fix) in problems {
            let at = format!("/principal/{key}");
            self.findings
                .push(Finding::error(code::PRINCIPAL_FIELD, module, at, message).fix(fix));
        }
        self.reg.principal = resolved;
    }
}

/// The declared model, when it is a model of `module`.
fn own_model(reg: &Registry, module: &str, id: &str) -> Result<ModelRef, (String, String)> {
    let own = || {
        list(
            reg.models()
                .iter()
                .filter(|m| m.origin.module == module)
                .map(|m| m.id.as_str()),
        )
    };
    match reg.model(id) {
        Some(model) if model.origin.module == module => Ok(model.handle()),
        Some(model) => Err((
            format!(
                "{id:?} belongs to {:?}; the principal must be a model of {module:?}",
                model.origin.module
            ),
            format!("name one of {module:?}'s own models: {}", own()),
        )),
        None => Err((
            format!("unknown model {id:?}"),
            format!("name one of {module:?}'s own models: {}", own()),
        )),
    }
}

/// Every declared field checked; the resolved declaration when all of them are right.
fn resolve(
    reg: &Registry,
    module: &str,
    user: ModelRef,
    decl: &manifest::Principal,
) -> (Option<Principal>, Vec<Problem>) {
    let mut problems = Vec::new();
    let Some(model) = reg.get(user) else {
        return (None, problems);
    };
    let mut field = |key: &'static str, name: &str, want: &str, ok: &dyn Fn(&Field) -> bool| {
        pick(model, module, name, want, ok)
            .map_err(|(message, fix)| problems.push((key, message, fix)))
            .ok()
    };
    // Login, active, roles and companies change only through writes the account check, the user
    // audit and the session bump see (decisions 7.9 "Account administration"), so none is computed:
    // a recompute would change them past all three.
    let written = |f: &Field| f.compute.is_none();
    let login_ok = |f: &Field| {
        matches!(f.kind, FieldKind::String { .. } | FieldKind::Email)
            && f.required
            && !f.secret
            && written(f)
            && unique_alone(model, &f.name)
    };
    let login = field(
        "login",
        &decl.login,
        "a required, non-secret, not computed string or email field with a unique constraint on it alone",
        &login_ok,
    );
    let active = field(
        "active",
        &decl.active,
        "a bool field that is not computed",
        &|f| matches!(f.kind, FieldKind::Bool) && written(f),
    );
    let company = field("company", &decl.company, "a ref field", &|f| {
        matches!(f.kind, FieldKind::Ref { .. })
    });
    let company_target = company.and_then(|f| f.target);
    let companies = field(
        "companies",
        &decl.companies,
        "a ref_many field to the model of company that is not computed",
        &|f| {
            matches!(f.kind, FieldKind::RefMany { .. })
                && written(f)
                && company_target.is_none_or(|t| f.target == Some(t))
        },
    );
    let (roles_name, key_name) = decl
        .roles
        .split_once('.')
        .unwrap_or((decl.roles.as_str(), ""));
    let roles = field(
        "roles",
        roles_name,
        "a ref_many field to the role model that is not computed",
        &|f| matches!(f.kind, FieldKind::RefMany { .. }) && written(f),
    );
    let tz = decl.tz.as_deref().map(|name| {
        field(
            "tz",
            name,
            "a non-secret string field (an IANA time zone)",
            &|f| matches!(f.kind, FieldKind::String { .. }) && !f.secret,
        )
    });
    let role_key = roles
        .and_then(|r| r.target)
        .and_then(|t| reg.get(t))
        .and_then(|role_model| match role_key(role_model, module, key_name) {
            Ok(()) => Some(role_model),
            Err((message, fix)) => {
                problems.push(("roles", message, fix));
                None
            }
        });
    match (login, active, roles, role_key, company, companies, tz) {
        (
            Some(login),
            Some(active),
            Some(roles),
            Some(role_model),
            Some(company),
            Some(companies),
            None | Some(Some(_)),
        ) => (
            Some(Principal {
                module: module.to_owned(),
                model: user,
                login: login.name.clone(),
                active: active.name.clone(),
                roles: roles.name.clone(),
                role_model: role_model.handle(),
                role_key: key_name.to_owned(),
                company: company.name.clone(),
                companies: companies.name.clone(),
                tz: tz.flatten().map(|f| f.name.clone()),
            }),
            problems,
        ),
        _ => (None, problems),
    }
}

/// The role model must belong to the declaring module (the install executor keeps one record per
/// installed role in it), hold the role id in a required, readonly, unique string `key` (an editable
/// key would let anyone who may update roles rename one into another, more powerful role), display the
/// key or a text field (no display counts as the key), and default every other required field.
fn role_key(role_model: &Model, module: &str, key: &str) -> Result<(), (String, String)> {
    let shape = "write roles as <ref_many field>.<key field>, the key a required, readonly string field of the role model with a unique constraint on it alone";
    if role_model.origin.module != module {
        return Err((
            format!(
                "the role model {:?} belongs to {:?}, not {module:?}",
                role_model.id, role_model.origin.module
            ),
            "point roles at a role model of the declaring module".to_owned(),
        ));
    }
    let key_ok = |f: &Field| {
        matches!(f.kind, FieldKind::String { .. })
            && f.required
            && f.readonly
            && !f.secret
            && unique_alone(role_model, &f.name)
    };
    if !own_field(role_model, module, key).is_some_and(key_ok) {
        return Err((
            format!("{key:?} is not a role key of {:?}", role_model.id),
            format!("{shape}: {}", candidates(role_model, module, &key_ok)),
        ));
    }
    let display = role_model.display.as_deref().unwrap_or(key);
    let display_ok = display == key
        || role_model
            .field(display)
            .is_some_and(|f| matches!(f.kind, FieldKind::String { .. } | FieldKind::Text));
    if !display_ok {
        return Err((
            format!(
                "{:?} displays {display:?}, which cannot hold a role label",
                role_model.id
            ),
            "display the key or a string or text field, which receives the role label".to_owned(),
        ));
    }
    let undefaulted: Vec<&str> = role_model
        .fields()
        .iter()
        .filter(|f| f.required && f.name != key && f.name != display)
        .filter(|f| f.default.is_none() && f.default_function.is_none() && f.compute.is_none())
        .map(|f| f.name.as_str())
        .collect();
    if undefaulted.is_empty() {
        Ok(())
    } else {
        Err((
            format!(
                "{:?} has required fields without a default ({}), so role records cannot be created for installed roles",
                role_model.id,
                undefaulted.join(", ")
            ),
            "give them a default or make them optional".to_owned(),
        ))
    }
}

/// The declared field when it is right; else the message and fix that say what `want` means.
fn pick<'a>(
    model: &'a Model,
    module: &str,
    name: &str,
    want: &str,
    ok: &dyn Fn(&Field) -> bool,
) -> Result<&'a Field, (String, String)> {
    match own_field(model, module, name) {
        Some(f) if ok(f) => Ok(f),
        found => {
            let message = match found {
                Some(_) => format!("{name:?} is not {want}"),
                None => format!(
                    "{:?} has no stored field {name:?} declared by {module:?}",
                    model.id
                ),
            };
            let fix = format!(
                "name {want} of {:?}: {}",
                model.id,
                candidates(model, module, ok)
            );
            Err((message, fix))
        }
    }
}

/// A stored field of `model` that `module` itself declared (not one an extension added).
fn own_field<'a>(model: &'a Model, module: &str, name: &str) -> Option<&'a Field> {
    model
        .field(name)
        .filter(|f| f.origin.module == module && f.compute.as_ref().is_none_or(|c| c.store))
}

/// A unique constraint lists exactly this field.
fn unique_alone(model: &Model, name: &str) -> bool {
    model.constraints.iter().any(|c| {
        matches!(c, Constraint::Unique { fields, .. } if fields.len() == 1 && fields.first().is_some_and(|f| f == name))
    })
}

fn candidates(model: &Model, module: &str, ok: &dyn Fn(&Field) -> bool) -> String {
    list(
        model
            .fields()
            .iter()
            .filter(|f| own_field(model, module, &f.name).is_some() && ok(f))
            .map(|f| f.name.as_str()),
    )
}
