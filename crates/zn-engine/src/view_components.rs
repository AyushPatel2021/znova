//! The components registry (docs/decisions.md 4.4 part 7): every component a view's template may
//! use besides the HTML elements of the element policy, and the widgets a `field` may name. An entry
//! says which props the component takes (each with its kind, required or not), how it gets an
//! automatic id (`names_by`), which children it takes and whether its children read another model
//! (`scope`).
//!
//! Names and entries are owned values, never a closed enum of components: a module's component will
//! be an entry like the framework's (`<module>-<name>`, 4.2 part 11.2's rule for kinds) once the
//! client build takes module components, so no path that checks a tree matches over a fixed list.
//! Each entry has a contract `version`, raised when its props or their meaning change; the golden
//! test in `tests/view_tree.rs` holds every framework entry, so a component cannot change without
//! that test and its version moving in the same diff. The widgets are a table of the same kind: the
//! framework's widgets per field kind, the first listing a kind being its default.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::manifest::FieldKind;

/// What a prop's value names, so `zn check` knows how to judge a static value (`ZN-E532`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropKind {
    /// Shown text, never judged.
    Text,
    /// A switch: written bare, or bound.
    Flag,
    /// A field of the model in scope.
    Field,
    /// A widget of the table that fits the element's field.
    Widget,
    /// An action of the model in scope.
    Action,
    /// Roles, separated by spaces.
    Roles,
    /// A view, `<module>:<name>`.
    View,
    /// A link, checked as the element policy checks a URL attribute.
    Url,
    /// Where the screen of the element's action opens: one of the targets that action declares
    /// (decisions 4.5 part 3).
    Target,
}

/// One prop of a component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prop {
    /// As written in a template, kebab-case.
    pub name: String,
    pub required: bool,
    pub kind: PropKind,
}

/// How a component's element gets its automatic id (4.4 part 4) when it has no explicit one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NamesBy {
    /// It has none: a positional id, `<tag>@<n>`.
    Position,
    /// The value of this attribute (`field` by `name`).
    Attribute(String),
    /// The name, after its module, of the view this attribute names (`part` by `view`).
    ViewName(String),
}

/// Which children a component takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    /// None: a leaf.
    None,
    Any,
    /// Only elements of these tags (a `<template>` holding them counts as them).
    Only(Vec<String>),
}

/// Whether a component's children read the model of the view or another one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The model in scope where it sits.
    Same,
    /// The target of its field when that field is a `children` or `ref_many` field (a list of the
    /// lines inside the order's `lines` field).
    FieldTarget,
}

/// One component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Component {
    /// Its tag, kebab-case.
    pub name: String,
    /// The component's contract version, from 1.
    pub version: u32,
    pub props: Vec<Prop>,
    pub names_by: NamesBy,
    pub children: Children,
    pub scope: Scope,
}

/// One widget a `field` may name with `widget`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Widget {
    pub name: String,
    /// The widget's contract version, from 1.
    pub version: u32,
    /// The field kinds it shows, by their manifest names (`date`, `ref_many`).
    pub kinds: Vec<String>,
}

/// Every component and widget a view may use.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Components {
    entries: Vec<Component>,
    index: HashMap<String, usize>,
    widgets: Vec<Widget>,
    widget_index: HashMap<String, usize>,
}

impl Component {
    /// The prop written `name` (compared in its kebab-case form).
    #[must_use]
    pub fn prop(&self, name: &str) -> Option<&Prop> {
        self.props.iter().find(|p| p.name == name)
    }

    /// Whether the component takes children at all.
    #[must_use]
    pub fn takes_children(&self) -> bool {
        self.children != Children::None
    }

    /// Whether an element of `tag` may sit directly in it.
    #[must_use]
    pub fn takes_child(&self, tag: &str) -> bool {
        match &self.children {
            Children::None => false,
            Children::Any => true,
            Children::Only(tags) => tags.iter().any(|t| t == tag),
        }
    }

    /// The attribute the component is named by, when it has one.
    #[must_use]
    pub fn naming_attribute(&self) -> Option<&str> {
        match &self.names_by {
            NamesBy::Position => None,
            NamesBy::Attribute(a) | NamesBy::ViewName(a) => Some(a),
        }
    }
}

impl Widget {
    /// Whether it shows a field of `kind`.
    #[must_use]
    pub fn fits(&self, kind: &FieldKind) -> bool {
        let name = kind_name(kind);
        self.kinds.iter().any(|k| k == name)
    }
}

impl Components {
    /// The framework's components and widgets, built once.
    #[must_use]
    pub fn framework_once() -> &'static Self {
        static FRAMEWORK: OnceLock<Components> = OnceLock::new();
        FRAMEWORK.get_or_init(Self::framework)
    }

    /// The framework's components and widgets.
    #[must_use]
    pub fn framework() -> Self {
        let prop = |name: &str, required: bool, kind: PropKind| Prop {
            name: name.to_owned(),
            required,
            kind,
        };
        let component = |name: &str, props: Vec<Prop>, children: Children| Component {
            name: name.to_owned(),
            version: 1,
            props,
            names_by: NamesBy::Position,
            children,
            scope: Scope::Same,
        };
        let label = || prop("label", false, PropKind::Text);
        let only = |tag: &str| Children::Only(vec![tag.to_owned()]);
        let components = vec![
            component("body", Vec::new(), Children::Any),
            component("group", vec![label()], Children::Any),
            Component {
                names_by: NamesBy::Attribute("name".to_owned()),
                scope: Scope::FieldTarget,
                ..component(
                    "field",
                    vec![
                        prop("name", true, PropKind::Field),
                        label(),
                        prop("help", false, PropKind::Text),
                        prop("placeholder", false, PropKind::Text),
                        prop("widget", false, PropKind::Widget),
                        prop("readonly", false, PropKind::Flag),
                        prop("required", false, PropKind::Flag),
                    ],
                    Children::Any,
                )
            },
            component("tabs", Vec::new(), only("tab")),
            component("tab", vec![label()], Children::Any),
            Component {
                version: 2,
                ..component(
                    "action-button",
                    vec![
                        prop("action", true, PropKind::Action),
                        label(),
                        prop("target", false, PropKind::Target),
                    ],
                    Children::Any,
                )
            },
            component(
                "role-only",
                vec![prop("roles", true, PropKind::Roles)],
                Children::Any,
            ),
            Component {
                names_by: NamesBy::ViewName("view".to_owned()),
                ..component(
                    "part",
                    vec![prop("view", true, PropKind::View)],
                    Children::None,
                )
            },
            component("parts", Vec::new(), only("part")),
        ];
        let widgets = framework_widgets();
        let index = components
            .iter()
            .enumerate()
            .map(|(i, c)| (c.name.clone(), i))
            .collect();
        let widget_index = widgets
            .iter()
            .enumerate()
            .map(|(i, w)| (w.name.clone(), i))
            .collect();
        Self {
            entries: components,
            index,
            widgets,
            widget_index,
        }
    }

    /// Every component, framework first.
    #[must_use]
    pub fn components(&self) -> &[Component] {
        &self.entries
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Component> {
        self.index.get(name).and_then(|&i| self.entries.get(i))
    }

    /// Every widget.
    #[must_use]
    pub fn widgets(&self) -> &[Widget] {
        &self.widgets
    }

    #[must_use]
    pub fn widget(&self, name: &str) -> Option<&Widget> {
        self.widget_index
            .get(name)
            .and_then(|&i| self.widgets.get(i))
    }

    /// The widget a field of `kind` shows when the view names none: the first that fits.
    #[must_use]
    pub fn default_widget(&self, kind: &FieldKind) -> Option<&Widget> {
        self.widgets.iter().find(|w| w.fits(kind))
    }

    /// The names of the widgets that fit `kind`, for a finding's fix.
    #[must_use]
    pub fn widgets_for(&self, kind: &FieldKind) -> Vec<&str> {
        self.widgets
            .iter()
            .filter(|w| w.fits(kind))
            .map(|w| w.name.as_str())
            .collect()
    }
}

/// A field kind's manifest name.
#[must_use]
pub fn kind_name(kind: &FieldKind) -> &'static str {
    match kind {
        FieldKind::String { .. } => "string",
        FieldKind::Text => "text",
        FieldKind::RichText => "rich_text",
        FieldKind::Email => "email",
        FieldKind::Phone => "phone",
        FieldKind::Url => "url",
        FieldKind::Bool => "bool",
        FieldKind::Int => "int",
        FieldKind::Decimal { .. } => "decimal",
        FieldKind::Money { .. } => "money",
        FieldKind::Date => "date",
        FieldKind::Datetime => "datetime",
        FieldKind::Enum { .. } => "enum",
        FieldKind::Ref { .. } => "ref",
        FieldKind::RefMany { .. } => "ref_many",
        FieldKind::Children { .. } => "children",
        FieldKind::Json => "json",
        FieldKind::File { .. } => "file",
    }
}

/// The framework's widgets per field kind, the first listing a kind being its default.
fn framework_widgets() -> Vec<Widget> {
    let widget = |name: &str, kinds: &[&str]| Widget {
        name: name.to_owned(),
        version: 1,
        kinds: kinds.iter().map(|&k| k.to_owned()).collect(),
    };
    vec![
        widget("text", &["string", "email", "phone", "url"]),
        widget("textarea", &["text", "string"]),
        widget("rich_text", &["rich_text"]),
        widget("email", &["email"]),
        widget("phone", &["phone"]),
        widget("link", &["url"]),
        widget("checkbox", &["bool"]),
        widget("switch", &["bool"]),
        widget("number", &["int", "decimal"]),
        widget("money", &["money"]),
        widget("date", &["date"]),
        widget("date_short", &["date"]),
        widget("datetime", &["datetime"]),
        widget("select", &["enum"]),
        widget("radio", &["enum"]),
        widget("badge", &["enum"]),
        widget("ref", &["ref"]),
        widget("tags", &["ref_many"]),
        widget("list", &["children", "ref_many"]),
        widget("json", &["json"]),
        widget("file", &["file"]),
        widget("image", &["file"]),
    ]
}
