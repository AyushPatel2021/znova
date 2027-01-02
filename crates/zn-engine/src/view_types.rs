//! The view types registry (docs/decisions.md 4.2 part 11.4): every kind of view, the framework's
//! and, from 4.1 build step 3, the kinds modules declare. An entry says where the kind shows records
//! (`place`), whether it is built or reserved for a later step, which kind keys it takes and needs,
//! whether a group term may carry an axis, how many group terms it shows and the options it declares
//! (part 12, [`crate::view_options`]). Its sizes and their defaults are options of the type `size`,
//! so the kind takes a size exactly when it declares that option, and no list here repeats them.
//!
//! Names and entries are owned values, never a closed enum of kinds: a module's kind will be an entry
//! like the framework's, so no path that accepts a view matches over a fixed list. Each entry has a
//! contract `version`, raised when its keys or their meaning change; the golden test in
//! `tests/views.rs` holds every framework entry, so a kind cannot change without that test and its
//! version moving in the same diff.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::manifest::{ALL, OptionScalar, OptionValue, View};
use crate::view_options::{KindOptions, OptionType, ViewOption, view_options};

/// Where a kind shows its records (11.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Place {
    /// A screen shows its records in it; the kind switcher offers it.
    Records,
    /// The form of one record.
    Record,
    /// The search bar's view.
    Search,
    /// One of 4.1's parts, shown beside a view.
    Part,
}

/// Whether a view of the kind is accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KindState {
    Built,
    /// Not accepted yet: the step that builds it.
    Reserved(String),
}

/// A kind key of a view's root (11.2), by its manifest name. `label` is every kind's and is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ViewKey {
    GroupBy,
    Page,
    Columns,
    Lanes,
    LanePage,
    Rows,
    Start,
    End,
}

/// How many terms of its default grouping a kind shows (4.2 part 2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    None,
    All,
    FirstTwo,
    First,
    /// The first term, as the colours of its records (a calendar).
    FirstAsColours,
}

/// One kind of view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewKind {
    /// `board`; a module's kind `<module>:<name>`.
    pub name: String,
    /// The kind's contract version, from 1.
    pub version: u32,
    pub place: Place,
    pub state: KindState,
    /// The kind keys a view of it may set, the sizes aside: those are `options`. Ask [`Self::takes`].
    pub takes: Vec<ViewKey>,
    /// The kind keys a view of it must set.
    pub needs: Vec<ViewKey>,
    /// Whether a group term may carry an axis (a pivot's columns).
    pub axis: bool,
    pub shown: Shown,
    /// The options a view of it may set (part 12), borrowed from the table read once, so a registry
    /// load copies none. A module's kind declares none until 4.1 build step 3.
    pub options: Cow<'static, KindOptions>,
}

/// Every kind, in the kind switcher's order for [`Place::Records`] (4.3 part 4): the framework's,
/// then the kinds modules declare.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ViewTypes {
    kinds: Vec<ViewKind>,
    index: HashMap<String, usize>,
}

impl ViewKey {
    /// Every key, in the manifest's order.
    pub const ALL: [ViewKey; 8] = [
        ViewKey::GroupBy,
        ViewKey::Page,
        ViewKey::Columns,
        ViewKey::Lanes,
        ViewKey::LanePage,
        ViewKey::Rows,
        ViewKey::Start,
        ViewKey::End,
    ];

    /// The manifest's name of the key (`lane_page`).
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            ViewKey::GroupBy => "group_by",
            ViewKey::Page => "page",
            ViewKey::Columns => "columns",
            ViewKey::Lanes => "lanes",
            ViewKey::LanePage => "lane_page",
            ViewKey::Rows => "rows",
            ViewKey::Start => "start",
            ViewKey::End => "end",
        }
    }

    /// The root attribute's name as the author writes it (`lane-page`).
    #[must_use]
    pub fn written(self) -> &'static str {
        match self {
            ViewKey::GroupBy => "group-by",
            ViewKey::LanePage => "lane-page",
            other => other.name(),
        }
    }

    /// The size `view` sets for this key, when the key is a size and the view sets it.
    #[must_use]
    pub fn size_of(self, view: &View) -> Option<u32> {
        match self {
            ViewKey::Page => view.page,
            ViewKey::Columns => view.columns,
            ViewKey::Lanes => view.lanes,
            ViewKey::LanePage => view.lane_page,
            ViewKey::Rows => view.rows,
            ViewKey::GroupBy | ViewKey::Start | ViewKey::End => None,
        }
    }

    /// Whether `view` sets this key.
    #[must_use]
    pub fn is_set(self, view: &View) -> bool {
        match self {
            ViewKey::GroupBy => !view.group_by.is_empty(),
            ViewKey::Start => view.start.is_some(),
            ViewKey::End => view.end.is_some(),
            size => size.size_of(view).is_some(),
        }
    }

    /// Whether the key is a size: how many records or groups one page of the view's read holds.
    #[must_use]
    pub fn is_size(self) -> bool {
        !matches!(self, ViewKey::GroupBy | ViewKey::Start | ViewKey::End)
    }
}

impl ViewKind {
    /// Whether a view of the kind may set `key`: a size when the kind declares it as an option.
    #[must_use]
    pub fn takes(&self, key: ViewKey) -> bool {
        if key.is_size() {
            self.size_option(key).is_some() || crate::mutant("takes-every-size")
        } else {
            self.takes.contains(&key)
        }
    }

    #[must_use]
    pub fn needs(&self, key: ViewKey) -> bool {
        self.needs.contains(&key)
    }

    /// The kind's size for `key` when a view sets none: its option's general default.
    #[must_use]
    pub fn default_of(&self, key: ViewKey) -> Option<u32> {
        general(&self.size_option(key)?.default)
    }

    #[must_use]
    pub fn is_built(&self) -> bool {
        self.state == KindState::Built
    }

    /// The size a view of this kind uses for `key` where no device is known: the one at its top level,
    /// else the general one of its options, else the kind's default. `None` for a key that is no size
    /// or that the kind does not take.
    #[must_use]
    pub fn size(&self, view: &View, key: ViewKey) -> Option<u32> {
        let option = self.size_option(key)?;
        key.size_of(view)
            .filter(|_| !crate::mutant("size-no-top"))
            .or_else(|| {
                view.options
                    .get(key.name())
                    .filter(|_| !crate::mutant("size-no-options"))
                    .and_then(general)
            })
            .or_else(|| general(&option.default))
    }

    /// The option that declares the size `key`, when the kind has it.
    fn size_option(&self, key: ViewKey) -> Option<&ViewOption> {
        self.options.get(key.name()).filter(|option| {
            (key.is_size() || crate::mutant("size-any-key"))
                && (option.value == OptionType::Size {} || crate::mutant("takes-any-type"))
        })
    }
}

impl ViewTypes {
    /// The framework's kinds (11.4's table) with their options, in the kind switcher's order. When
    /// the options' file does not read, the kinds have none and `check::view_options` says why.
    #[must_use]
    pub fn framework() -> Self {
        let mut kinds = Self::without_options();
        if let Ok(table) = view_options() {
            for kind in &mut kinds {
                if let Some(options) = table.kinds.get(&kind.name) {
                    kind.options = Cow::Borrowed(options);
                }
            }
        }
        let index = kinds
            .iter()
            .enumerate()
            .map(|(i, k)| (k.name.clone(), i))
            .collect();
        Self { kinds, index }
    }

    /// The framework's kinds before their options join: what the options' file is checked against.
    pub(crate) fn without_options() -> Vec<ViewKind> {
        use ViewKey::{End, GroupBy, Start};
        let built = |name: &str, place: Place, takes: &[ViewKey], shown: Shown| ViewKind {
            name: name.to_owned(),
            version: 1,
            place,
            state: KindState::Built,
            takes: takes.to_vec(),
            needs: Vec::new(),
            axis: false,
            shown,
            options: Cow::Owned(KindOptions::new()),
        };
        let reserved = |name: &str, place: Place, step: &str| ViewKind {
            state: KindState::Reserved(step.to_owned()),
            ..built(name, place, &[], Shown::None)
        };
        vec![
            ViewKind {
                version: 3,
                ..built("list", Place::Records, &[GroupBy], Shown::All)
            },
            ViewKind {
                version: 2,
                ..built("board", Place::Records, &[GroupBy], Shown::FirstTwo)
            },
            ViewKind {
                version: 2,
                needs: vec![Start],
                ..built(
                    "calendar",
                    Place::Records,
                    &[GroupBy, Start, End],
                    Shown::FirstAsColours,
                )
            },
            ViewKind {
                version: 2,
                needs: vec![Start],
                ..built(
                    "timeline",
                    Place::Records,
                    &[GroupBy, Start, End],
                    Shown::First,
                )
            },
            ViewKind {
                version: 2,
                ..built("chart", Place::Records, &[GroupBy], Shown::All)
            },
            ViewKind {
                axis: true,
                ..built("pivot", Place::Records, &[GroupBy], Shown::All)
            },
            reserved("map", Place::Records, "VK9 (decisions 4.2 part 7)"),
            built("form", Place::Record, &[], Shown::None),
            built("search", Place::Search, &[], Shown::None),
            reserved("insights", Place::Part, "4.1 build step 2"),
            reserved("preview", Place::Part, "4.1 build step 3"),
            reserved("assistant", Place::Part, "4.1 build step 3"),
        ]
    }

    /// Every kind, in the kind switcher's order.
    #[must_use]
    pub fn kinds(&self) -> &[ViewKind] {
        &self.kinds
    }

    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ViewKind> {
        self.index.get(name).and_then(|&i| self.kinds.get(i))
    }

    /// The kind's place in the kind switcher's order (its position in [`ViewTypes::kinds`]).
    #[must_use]
    pub fn rank(&self, name: &str) -> Option<usize> {
        self.index.get(name).copied()
    }

    /// The built kinds' names, for a finding's fix.
    #[must_use]
    pub fn built(&self) -> Vec<&str> {
        self.kinds
            .iter()
            .filter(|k| k.is_built())
            .map(|k| k.name.as_str())
            .collect()
    }
}

/// The size an option's value gives where no device is known: one value for every device, or the
/// general one beside values per device class.
fn general(value: &OptionValue) -> Option<u32> {
    let scalar = match value {
        OptionValue::General(scalar) => scalar,
        OptionValue::Devices(by_class) => by_class.get(ALL).or_else(|| {
            by_class
                .values()
                .next()
                .filter(|_| crate::mutant("size-any-class"))
        })?,
    };
    match scalar {
        OptionScalar::Int(size) => u32::try_from(*size).ok(),
        OptionScalar::Bool(_) | OptionScalar::Text(_) => None,
    }
}
