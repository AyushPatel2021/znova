//! The principal declaration (docs/decisions.md section 7.1): exactly one installed module names the
//! model users live in and which of its own fields hold the login, the active flag, the roles and the
//! companies. The registry keeps it only when every part resolves, so a loaded registry's
//! [`Registry::principal`](super::Registry::principal) is always usable by the server's reader. Its
//! optional `language` says where a user's language is read (docs/decisions.md 7.20 part 8,
//! `ZN-E478`).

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
        let (mut resolved, problems) = resolve(&self.reg, module, user, decl);
        for (key, message, fix) in problems {
            let at = format!("/principal/{key}");
            self.findings
                .push(Finding::error(code::PRINCIPAL_FIELD, module, at, message).fix(fix));
        }
        if let Some(wanted) = &decl.language {
            match language(&self.reg, module, user, wanted) {
                Ok(found) => {
                    if let Some(p) = resolved.as_mut() {
                        p.language = Some(found);
                    }
                }
                Err(problems) => {
                    for (key, message, fix) in problems {
                        let at = format!("/principal/language/{key}");
                        let finding =
                            Finding::error(code::PRINCIPAL_LANGUAGE, module, at, message).fix(fix);
                        self.findings.push(finding);
                    }
                    resolved = None;
                }
            }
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
                language: None,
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

// ── A user's language (docs/decisions.md 7.20 part 8) ──

/// `principal.language`, resolved: the model with one row per user, its reference to the user, and
/// the path from that row to the `string` field holding the user's BCP 47 tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Language {
    pub model: ModelRef,
    pub user: String,
    pub path: String,
}

/// Most `ref` hops of a language path: the principal reader joins each one in its statement.
pub const MAX_LANGUAGE_HOPS: usize = 2;

/// `principal.language` checked against the principal model `principal`.
fn language(
    reg: &Registry,
    module: &str,
    principal: ModelRef,
    decl: &manifest::PrincipalLanguage,
) -> Result<Language, Vec<Problem>> {
    let model = match reg.model(&decl.model) {
        Some(m) if m.origin.module == module => m,
        found => {
            let message = match found {
                Some(m) => format!(
                    "{:?} belongs to {:?}; the language model must be a model of {module:?}",
                    m.id, m.origin.module
                ),
                None => format!("unknown model {:?}", decl.model),
            };
            let own = list(
                reg.models()
                    .iter()
                    .filter(|m| m.origin.module == module)
                    .map(|m| m.id.as_str()),
            );
            return Err(vec![(
                "model",
                message,
                format!("name one of {module:?}'s own models: {own}"),
            )]);
        }
    };
    let mut problems = Vec::new();
    let user_ok = |f: &Field| {
        matches!(f.kind, FieldKind::Ref { .. })
            && f.target == Some(principal)
            && f.required
            && unique_alone(model, &f.name)
    };
    if let Err((message, fix)) = pick(
        model,
        module,
        &decl.user,
        "a required ref field to the principal model with a unique constraint on it alone",
        &user_ok,
    ) {
        problems.push(("user", message, fix));
    }
    if let Err(message) = language_path(reg, model, &decl.path) {
        problems.push((
            "path",
            message,
            format!(
                "write the path as at most {MAX_LANGUAGE_HOPS} stored ref fields, then a non-secret string field holding a BCP 47 tag, such as language.code"
            ),
        ));
    }
    if problems.is_empty() {
        Ok(Language {
            model: model.handle(),
            user: decl.user.clone(),
            path: decl.path.clone(),
        })
    } else {
        Err(problems)
    }
}

/// Every hop a stored `ref`, at most [`MAX_LANGUAGE_HOPS`] of them, ending in a stored, non-secret
/// `string` field.
fn language_path(reg: &Registry, model: &Model, path: &str) -> Result<(), String> {
    let hops = path.split('.').count().saturating_sub(1);
    if hops > MAX_LANGUAGE_HOPS {
        return Err(format!(
            "{path:?} takes {hops} ref hops; at most {MAX_LANGUAGE_HOPS}"
        ));
    }
    let stored = |f: &Field| f.compute.as_ref().is_none_or(|c| c.store);
    let mut at = model;
    let mut segments = path.split('.').peekable();
    while let Some(name) = segments.next() {
        let Some(field) = at.field(name) else {
            return Err(format!("{:?} has no field {name:?}", at.id));
        };
        if !stored(field) {
            return Err(format!("{name:?} of {:?} is not stored", at.id));
        }
        if segments.peek().is_none() {
            return if matches!(field.kind, FieldKind::String { .. }) && !field.secret {
                Ok(())
            } else {
                Err(format!(
                    "{name:?} of {:?} is not a non-secret string field",
                    at.id
                ))
            };
        }
        let target = match field.kind {
            FieldKind::Ref { .. } => field.target.and_then(|t| reg.get(t)),
            _ => None,
        };
        let Some(next) = target else {
            return Err(format!("{name:?} of {:?} is not a ref field", at.id));
        };
        at = next;
    }
    Err(format!("{path:?} names no field"))
}
