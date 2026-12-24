//! Templates in the manifest (docs/decisions.md 7.24 parts 3 and 17): the reports a module prints
//! (`reports/<name>/<name>.ts` beside `<name>.html`, `reports`), the partials other templates include
//! (`partials/<name>.html`, `partials`), its patches of templates by block name (`patches/<name>.html`,
//! `patches`) and the brand capability of the company model. The template files travel as text in the
//! manifest, the one artifact `zn check`, the registry load and the install all read; `zn-template`
//! parses and checks them (`check::templates`).

use serde::{Deserialize, Serialize};

use super::Ai;

/// A report a module prints (`report("<module>:<name>", {...})`), its layout in the template language.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    /// `<module>:<name>`; the module part is the declaring module, the name `snake_case`.
    pub id: String,
    pub label: String,
    pub help: String,
    /// The model whose records it prints.
    pub model: String,
    /// Any one of these roles may print it (implied roles count). Never empty.
    pub roles: Vec<String>,
    /// One record per document, or many records in one document.
    pub records: ReportRecords,
    /// A path ending in a language tag: the document's language.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// A text template with `{path}` slots for the file name; default the label and the record's
    /// display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    /// Exported logic function giving the layout extra values (`data.*`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Field paths `data` reads; the layout's own paths are derived from it and need no listing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Roles that may save a tenant's override of it, besides account-wide administrators.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub customize: Vec<String>,
    /// What AI may do with a print: `never` until an AI tool prints (rule 10).
    pub ai: Ai,
    /// The layout (`<name>.html`), in the template language.
    pub layout: String,
    /// The file names of the report's `assets/` folder, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assets: Vec<String>,
}

/// How many records one document covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportRecords {
    One,
    Many,
}

/// A partial (`partials/<name>.html`): its root `<z-partial of="<model>">` names the model and whether
/// other modules may include it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Partial {
    /// `<module>:<name>` of the declaring module, the name the file's.
    pub id: String,
    pub source: String,
}

/// A patch of a template by block name (`patches/<name>.html`, `<z-patch template="<id>">`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TemplatePatch {
    /// `<module>:<name>` of the declaring module, the name the file's.
    pub id: String,
    pub source: String,
}

/// `capabilities.brand` of the company model: where templates find the logo and the colours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Brand {
    /// A `file` field: the logo.
    pub logo: String,
    /// A `string` field: the main colour, a six-digit hex colour.
    pub color: String,
    /// A `string` field: the accent colour, a six-digit hex colour.
    pub accent: String,
}
