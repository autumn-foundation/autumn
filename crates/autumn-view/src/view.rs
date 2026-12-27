//! The semantic tree.
//!
//! A [`View`] says what a screen means: a card with a title, a list of tasks,
//! a destructive button that deletes one. It says nothing about tags, classes
//! or pixels. Each renderer decides those for its own target.

use std::collections::BTreeSet;
use std::fmt;

use crate::action::{ActionRef, MAX_FIELDS, MAX_VALUE_LEN};
use crate::key::{Key, KeyError};
use crate::token::{Level, Space, Tone, Variant};

/// The most text a user can type into one input, in UTF-16 code units, the
/// unit HTML's `maxlength` counts.
///
/// One unit is at most three bytes of UTF-8, so typed text always fits
/// [`MAX_VALUE_LEN`] and a submit never fails on its length.
pub const MAX_INPUT_LEN: usize = MAX_VALUE_LEN / 3;

/// One node of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(
        tag = "kind",
        rename_all = "camelCase",
        rename_all_fields = "camelCase"
    )
)]
pub enum View {
    /// A part of the screen an action can replace. Its key is unique in the
    /// tree.
    Region {
        /// The region's key.
        key: Key,
        /// What the region shows.
        child: Box<Self>,
    },
    /// Children top to bottom.
    Stack {
        /// The gap between children.
        gap: Space,
        /// The children.
        children: Vec<Self>,
    },
    /// Children left to right, centered on one line.
    Row {
        /// The gap between children.
        gap: Space,
        /// The children.
        children: Vec<Self>,
    },
    /// A surface with an optional title, a body and an optional footer.
    Card {
        /// The title.
        title: Option<String>,
        /// The body, top to bottom.
        body: Vec<Self>,
        /// The footer, left to right.
        footer: Vec<Self>,
    },
    /// A heading.
    Heading {
        /// Its level.
        level: Level,
        /// Its text.
        text: String,
    },
    /// A run of text.
    Text {
        /// The text.
        text: String,
        /// How it reads.
        tone: Tone,
    },
    /// A button that runs an action.
    Button {
        /// The visible text, and the accessible name.
        label: String,
        /// The look.
        variant: Variant,
        /// What a press runs.
        action: ActionRef,
        /// Whether the button is shown but cannot be pressed.
        disabled: bool,
    },
    /// Inputs a user fills in and sends together.
    ///
    /// A [`View::Submit`] inside it, or Enter in one of its inputs, runs
    /// `action` with each input's text added as a field: see
    /// [`View::submission`]. The form is replaced as a whole, so it holds no
    /// region and no second form. Text a user typed lasts until an action
    /// replaces a region around the form.
    Form {
        /// The form's key, unique in the tree.
        key: Key,
        /// What a submit runs. Its own fields are sent as they are.
        action: ActionRef,
        /// The inputs, the submit button and what is around them.
        child: Box<Self>,
    },
    /// One line of text a user types, inside a [`View::Form`].
    Input {
        /// The action field the text is sent as, unique in its form.
        name: Key,
        /// The visible label, and the accessible name.
        label: String,
        /// The text it starts with.
        value: String,
        /// Why the last text was refused, shown with the input.
        error: Option<String>,
    },
    /// The button that submits the [`View::Form`] around it.
    Submit {
        /// The visible text, and the accessible name.
        label: String,
        /// The look.
        variant: Variant,
        /// Whether the button is shown but cannot be pressed.
        disabled: bool,
    },
    /// A link to another screen.
    Link {
        /// The visible text.
        label: String,
        /// A path on the same app, starting with `/`.
        href: String,
    },
    /// A list of keyed items. Keys are unique within the list.
    List {
        /// The list's key.
        key: Key,
        /// The items, in order.
        items: Vec<Item>,
    },
    /// Rows of cells under column headers.
    Table {
        /// The table's key, unique among the tables of the tree.
        key: Key,
        /// The header of each column.
        columns: Vec<String>,
        /// The rows, in order. Each has one cell for each column.
        rows: Vec<TableRow>,
        /// What the table says when it has no rows.
        empty: String,
    },
    /// One figure with its label, such as a count.
    Stat {
        /// What the figure counts.
        label: String,
        /// The figure, as it reads.
        value: String,
    },
    /// What a list or region shows when it has nothing.
    Empty {
        /// A short title.
        title: String,
        /// One sentence that says what to do.
        body: String,
    },
    /// Markup for the web only.
    ///
    /// The HTML renderer writes it as given; it is not escaped. The headless
    /// renderer shows it as an opaque node. A native renderer refuses it, so
    /// [`View::is_portable`] is false for any tree that holds one.
    Raw {
        /// The HTML, already escaped by whoever built it.
        html: String,
    },
}

/// One item of a [`View::List`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Item {
    /// The item's key, unique within its list.
    pub key: Key,
    /// What the item shows.
    pub view: View,
}

/// One row of a [`View::Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct TableRow {
    /// The row's key, unique within its table.
    pub key: Key,
    /// What each column shows, in column order.
    pub cells: Vec<View>,
}

/// A rule a tree breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewError {
    /// Two regions share a key.
    DuplicateRegion(Key),
    /// Two lists share a key.
    DuplicateList(Key),
    /// Two tables have the same key.
    DuplicateTable(Key),
    /// Two rows of one table have the same key.
    DuplicateRow {
        /// The table.
        table: Key,
        /// The repeated row key.
        row: Key,
    },
    /// A table has no columns.
    NoColumns(Key),
    /// A row does not have one cell for each column.
    CellCount {
        /// The table.
        table: Key,
        /// The row.
        row: Key,
    },
    /// Two items of one list share a key.
    DuplicateItem {
        /// The list.
        list: Key,
        /// The repeated item key.
        item: Key,
    },
    /// Two forms share a key.
    DuplicateForm(Key),
    /// A form holds another form.
    NestedForm(Key),
    /// A form holds a region. A form is replaced as a whole: put the region
    /// around it.
    RegionInForm {
        /// The form.
        form: Key,
        /// The region inside it.
        region: Key,
    },
    /// An input or a submit button, named here by its label, is in no form.
    OutsideForm(String),
    /// Two inputs of one form share a name, or an input takes the name of a
    /// field the form's action already has.
    DuplicateInput {
        /// The form.
        form: Key,
        /// The repeated name.
        input: Key,
    },
    /// A form has no submit button, so a user cannot send it.
    NoSubmit(Key),
    /// A form's inputs and its action's own fields are together more than
    /// [`MAX_FIELDS`].
    TooManyInputs(Key),
    /// An input starts with more than [`MAX_VALUE_LEN`] bytes, which it could
    /// not send back.
    InputTooLong(Key),
    /// An input has an error with no text.
    BlankError(Key),
    /// A focus effect names an input that no replaced region shows.
    BadFocus {
        /// The form.
        form: Key,
        /// The input.
        input: Key,
    },
    /// An action stopped with work left, but replaced no region that says so.
    PendingUnseen,
    /// An action stopped with work left and also asks for another screen.
    PendingNavigate,
    /// A button, input, link or empty state has no label, so it has no
    /// accessible name. A label of only whitespace or zero-width characters counts as
    /// none: see [`is_blank`].
    Unlabelled,
    /// A link's target is not a path on the same app.
    ExternalHref(String),
    /// A navigate effect's path is not a path on the same app, or holds a
    /// byte an HTTP header cannot carry. Percent-encode anything outside
    /// printable ASCII.
    BadNavigate(String),
}

impl fmt::Display for ViewError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateRegion(key) => write!(f, "two regions are keyed {key:?}"),
            Self::DuplicateList(key) => write!(f, "two lists are keyed {key:?}"),
            Self::DuplicateTable(key) => write!(f, "two tables are keyed {key:?}"),
            Self::DuplicateRow { table, row } => {
                write!(f, "table {table:?} has two rows keyed {row:?}")
            }
            Self::NoColumns(key) => write!(f, "table {key:?} has no columns"),
            Self::CellCount { table, row } => write!(
                f,
                "row {row:?} of table {table:?} needs one cell for each column"
            ),
            Self::DuplicateItem { list, item } => {
                write!(f, "list {list:?} has two items keyed {item:?}")
            }
            Self::DuplicateForm(key) => write!(f, "two forms are keyed {key:?}"),
            Self::NestedForm(key) => write!(f, "form {key:?} is inside another form"),
            Self::RegionInForm { form, region } => {
                write!(
                    f,
                    "form {form:?} holds the region {region:?}; put the region around it"
                )
            }
            Self::OutsideForm(label) => write!(f, "{label:?} is an input or submit in no form"),
            Self::DuplicateInput { form, input } => {
                write!(f, "form {form:?} sends the field {input:?} twice")
            }
            Self::NoSubmit(key) => write!(f, "form {key:?} has no submit button"),
            Self::TooManyInputs(key) => {
                write!(f, "form {key:?} sends more than {MAX_FIELDS} fields")
            }
            Self::InputTooLong(name) => {
                write!(
                    f,
                    "input {name:?} starts with more than {MAX_VALUE_LEN} bytes"
                )
            }
            Self::BlankError(name) => write!(f, "input {name:?} has a blank error"),
            Self::BadFocus { form, input } => write!(
                f,
                "no replaced region shows the input {input:?} of form {form:?} to focus"
            ),
            Self::PendingUnseen => {
                f.write_str("a pending load replaces no region, so nothing shows it")
            }
            Self::PendingNavigate => {
                f.write_str("a pending load cannot also navigate to another screen")
            }
            Self::Unlabelled => {
                f.write_str("a button, input, link or empty state has a blank label")
            }
            Self::ExternalHref(href) => write!(f, "link target {href:?} is not a path on this app"),
            Self::BadNavigate(path) => {
                write!(
                    f,
                    "navigate path {path:?} is not a printable path on this app"
                )
            }
        }
    }
}

impl std::error::Error for ViewError {}

impl View {
    /// Check the rules every renderer relies on:
    ///
    /// - region, list and form keys are unique, and item keys within a list;
    /// - every button, input, link and empty state has a label;
    /// - a link's target is on the same app;
    /// - an input or submit button is in a form, and a form holds a submit
    ///   button, no region, no form and no field twice.
    ///
    /// # Errors
    ///
    /// The first [`ViewError`] found, in document order. A form's own faults
    /// come after those of what it holds.
    pub fn check(&self) -> Result<(), ViewError> {
        Checker::default().visit(self, None)
    }

    /// Whether every node can be drawn by every renderer: the tree holds no
    /// [`View::Raw`].
    #[must_use]
    pub fn is_portable(&self) -> bool {
        let mut portable = true;
        self.walk(&mut |node| portable &= !matches!(node, Self::Raw { .. }));
        portable
    }

    /// Visit every node, parents before children, in document order.
    pub fn walk<'a>(&'a self, visit: &mut impl FnMut(&'a Self)) {
        visit(self);
        for child in self.children() {
            child.walk(visit);
        }
    }

    /// The direct children, in document order.
    #[must_use]
    pub fn children(&self) -> Vec<&Self> {
        match self {
            Self::Region { child, .. } | Self::Form { child, .. } => vec![child],
            Self::Stack { children, .. } | Self::Row { children, .. } => children.iter().collect(),
            Self::Card { body, footer, .. } => body.iter().chain(footer).collect(),
            Self::List { items, .. } => items.iter().map(|item| &item.view).collect(),
            Self::Table { rows, .. } => rows.iter().flat_map(|row| &row.cells).collect(),
            Self::Heading { .. }
            | Self::Text { .. }
            | Self::Button { .. }
            | Self::Input { .. }
            | Self::Submit { .. }
            | Self::Link { .. }
            | Self::Stat { .. }
            | Self::Empty { .. }
            | Self::Raw { .. } => Vec::new(),
        }
    }

    fn children_mut(&mut self) -> Vec<&mut Self> {
        match self {
            Self::Region { child, .. } | Self::Form { child, .. } => vec![child],
            Self::Stack { children, .. } | Self::Row { children, .. } => {
                children.iter_mut().collect()
            }
            Self::Card { body, footer, .. } => body.iter_mut().chain(footer).collect(),
            Self::List { items, .. } => items.iter_mut().map(|item| &mut item.view).collect(),
            Self::Table { rows, .. } => rows.iter_mut().flat_map(|row| &mut row.cells).collect(),
            Self::Heading { .. }
            | Self::Text { .. }
            | Self::Button { .. }
            | Self::Input { .. }
            | Self::Submit { .. }
            | Self::Link { .. }
            | Self::Stat { .. }
            | Self::Empty { .. }
            | Self::Raw { .. } => Vec::new(),
        }
    }

    /// The child of the region keyed `key`.
    #[must_use]
    pub fn region(&self, key: &Key) -> Option<&Self> {
        let mut found = None;
        self.walk(&mut |node| {
            if found.is_none()
                && let Self::Region { key: k, child } = node
                && k == key
            {
                found = Some(child.as_ref());
            }
        });
        found
    }

    /// Replace what the region keyed `key` shows. The region itself stays.
    /// Returns whether the region was found.
    pub fn replace_region(&mut self, key: &Key, with: Self) -> bool {
        self.region_mut(key).is_some_and(|child| {
            *child = with;
            true
        })
    }

    /// The [`View::Form`] keyed `key`.
    #[must_use]
    pub fn form(&self, key: &Key) -> Option<&Self> {
        if matches!(self, Self::Form { key: k, .. } if k == key) {
            return Some(self);
        }
        self.children()
            .into_iter()
            .find_map(|child| child.form(key))
    }

    /// Set the text of the input `name` of the form keyed `form`, as a user
    /// who types does. Returns whether the input was found.
    pub fn fill(&mut self, form: &Key, name: &Key, text: &str) -> bool {
        match self {
            Self::Form { key, child, .. } if key == form => child.set_input(name, text),
            _ => self
                .children_mut()
                .into_iter()
                .any(|child| child.fill(form, name, text)),
        }
    }

    fn set_input(&mut self, input: &Key, text: &str) -> bool {
        if let Self::Input { name, value, .. } = self {
            if name == input {
                text.clone_into(value);
                return true;
            }
            return false;
        }
        self.children_mut()
            .into_iter()
            .any(|child| child.set_input(input, text))
    }

    /// What a submit of this form runs: its action, with the text of each
    /// input added as a field, in document order. `None` when this node is
    /// not a [`View::Form`].
    ///
    /// Line breaks are dropped from the text, as a browser drops them from a
    /// one-line input. Every client that does not post an HTML form builds
    /// its action here, so all of them send what the browser sends.
    ///
    /// # Errors
    ///
    /// [`KeyError`] when the fields break [`ActionRef::with`]'s rules. It
    /// does not happen for a form that passes [`View::check`].
    #[must_use]
    pub fn submission(&self) -> Option<Result<ActionRef, KeyError>> {
        let Self::Form { action, child, .. } = self else {
            return None;
        };
        let mut submitted = Ok(action.clone());
        child.walk(&mut |node| {
            if let (Self::Input { name, value, .. }, Ok(action)) = (node, &submitted) {
                let text = value.replace(['\r', '\n'], "");
                submitted = action.clone().with(name.as_str(), text);
            }
        });
        Some(submitted)
    }

    /// The child of the region keyed `key`, to change in place.
    pub fn region_mut(&mut self, key: &Key) -> Option<&mut Self> {
        if matches!(self, Self::Region { key: k, .. } if k == key) {
            return match self {
                Self::Region { child, .. } => Some(child.as_mut()),
                _ => None,
            };
        }
        for child in self.children_mut() {
            if let Some(found) = child.region_mut(key) {
                return Some(found);
            }
        }
        None
    }
}

/// The keys [`View::check`] has seen.
#[derive(Default)]
struct Checker<'a> {
    regions: BTreeSet<&'a Key>,
    lists: BTreeSet<&'a Key>,
    tables: BTreeSet<&'a Key>,
    forms: BTreeSet<&'a Key>,
}

/// What [`View::check`] has seen of the form it is in.
struct Form<'a> {
    key: &'a Key,
    fields: BTreeSet<&'a str>,
    submits: bool,
}

impl<'a> Checker<'a> {
    fn visit(&mut self, node: &'a View, mut form: Option<&mut Form<'a>>) -> Result<(), ViewError> {
        if let View::Form { key, action, child } = node {
            if form.is_some() {
                return Err(ViewError::NestedForm(key.clone()));
            }
            return self.form(key, action, child);
        }
        self.node(node, form.as_deref_mut())?;
        for child in node.children() {
            self.visit(child, form.as_deref_mut())?;
        }
        Ok(())
    }

    fn form(
        &mut self,
        key: &'a Key,
        action: &'a ActionRef,
        child: &'a View,
    ) -> Result<(), ViewError> {
        if !self.forms.insert(key) {
            return Err(ViewError::DuplicateForm(key.clone()));
        }
        let fields = action.fields().iter().map(|(name, _)| name.as_str());
        let mut form = Form {
            key,
            fields: fields.collect(),
            submits: false,
        };
        self.visit(child, Some(&mut form))?;
        if !form.submits {
            return Err(ViewError::NoSubmit(key.clone()));
        }
        if form.fields.len() > MAX_FIELDS {
            return Err(ViewError::TooManyInputs(key.clone()));
        }
        Ok(())
    }

    fn table(
        &mut self,
        key: &'a Key,
        columns: &[String],
        rows: &'a [TableRow],
        empty: &str,
    ) -> Result<(), ViewError> {
        if !self.tables.insert(key) {
            return Err(ViewError::DuplicateTable(key.clone()));
        }
        if columns.is_empty() {
            return Err(ViewError::NoColumns(key.clone()));
        }
        if is_blank(empty) || columns.iter().any(|column| is_blank(column)) {
            return Err(ViewError::Unlabelled);
        }
        let mut seen = BTreeSet::new();
        for row in rows {
            if !seen.insert(&row.key) {
                return Err(ViewError::DuplicateRow {
                    table: key.clone(),
                    row: row.key.clone(),
                });
            }
            if row.cells.len() != columns.len() {
                return Err(ViewError::CellCount {
                    table: key.clone(),
                    row: row.key.clone(),
                });
            }
        }
        Ok(())
    }

    fn node(&mut self, node: &'a View, form: Option<&mut Form<'a>>) -> Result<(), ViewError> {
        match node {
            View::Region { key, .. } => {
                if let Some(form) = form {
                    return Err(ViewError::RegionInForm {
                        form: form.key.clone(),
                        region: key.clone(),
                    });
                }
                if !self.regions.insert(key) {
                    return Err(ViewError::DuplicateRegion(key.clone()));
                }
            }
            View::List { key, items } => {
                if !self.lists.insert(key) {
                    return Err(ViewError::DuplicateList(key.clone()));
                }
                let mut seen = BTreeSet::new();
                for item in items {
                    if !seen.insert(&item.key) {
                        return Err(ViewError::DuplicateItem {
                            list: key.clone(),
                            item: item.key.clone(),
                        });
                    }
                }
            }
            View::Table {
                key,
                columns,
                rows,
                empty,
            } => self.table(key, columns, rows, empty)?,
            View::Button { label, .. }
            | View::Link { label, .. }
            | View::Stat { label, .. }
            | View::Input { label, .. }
            | View::Submit { label, .. }
            | View::Empty { title: label, .. }
                if is_blank(label) =>
            {
                return Err(ViewError::Unlabelled);
            }
            View::Link { href, .. } if !is_local_path(href) => {
                return Err(ViewError::ExternalHref(href.clone()));
            }
            View::Input {
                name,
                label,
                value,
                error,
            } => {
                let form = form.ok_or_else(|| ViewError::OutsideForm(label.clone()))?;
                if !form.fields.insert(name.as_str()) {
                    return Err(ViewError::DuplicateInput {
                        form: form.key.clone(),
                        input: name.clone(),
                    });
                }
                if value.len() > MAX_VALUE_LEN {
                    return Err(ViewError::InputTooLong(name.clone()));
                }
                if error.as_deref().is_some_and(is_blank) {
                    return Err(ViewError::BlankError(name.clone()));
                }
            }
            View::Submit { label, .. } => {
                form.ok_or_else(|| ViewError::OutsideForm(label.clone()))?
                    .submits = true;
            }
            _ => {}
        }
        Ok(())
    }
}

/// Whether `text` would give a control no accessible name.
///
/// It is blank when empty, or when it holds only whitespace and zero-width
/// characters (U+200B, U+200C, U+200D, U+2060, U+FEFF). This is the rule
/// autumn-ui's widgets assert, so a tree that passes [`View::check`] never
/// trips one.
#[must_use]
pub fn is_blank(text: &str) -> bool {
    text.chars().all(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}'
            )
    })
}

/// A path a navigate effect may carry: a same-app path (see
/// [`is_local_path`]) of printable ASCII only, so it fits an HTTP header
/// such as htmx's `HX-Location` as it is.
pub(crate) fn is_navigable(path: &str) -> bool {
    is_local_path(path) && path.bytes().all(|b| b.is_ascii_graphic())
}

/// A path on the same app: it starts with one `/`, and holds no scheme, no
/// backslash and no control byte.
pub(crate) fn is_local_path(href: &str) -> bool {
    href.starts_with('/')
        && !href.starts_with("//")
        && !href.contains('\\')
        && !href.bytes().any(|b| b.is_ascii_control())
}

// --- Builders -------------------------------------------------------------

/// A region keyed `key` that shows `child`.
#[must_use]
pub fn region(key: Key, child: impl Into<View>) -> View {
    View::Region {
        key,
        child: Box::new(child.into()),
    }
}

/// Children top to bottom.
#[must_use]
pub fn stack(gap: Space, children: impl IntoIterator<Item = View>) -> View {
    View::Stack {
        gap,
        children: children.into_iter().collect(),
    }
}

/// Children left to right.
#[must_use]
pub fn row(gap: Space, children: impl IntoIterator<Item = View>) -> View {
    View::Row {
        gap,
        children: children.into_iter().collect(),
    }
}

/// A heading.
#[must_use]
pub fn heading(level: Level, text: impl Into<String>) -> View {
    View::Heading {
        level,
        text: text.into(),
    }
}

/// Text in the default tone.
#[must_use]
pub fn text(text: impl Into<String>) -> View {
    View::Text {
        text: text.into(),
        tone: Tone::Default,
    }
}

/// Muted text.
#[must_use]
pub fn muted(text: impl Into<String>) -> View {
    View::Text {
        text: text.into(),
        tone: Tone::Muted,
    }
}

/// A link to a path on the same app.
#[must_use]
pub fn link(label: impl Into<String>, href: impl Into<String>) -> View {
    View::Link {
        label: label.into(),
        href: href.into(),
    }
}

/// What an empty list or region shows.
#[must_use]
pub fn empty(title: impl Into<String>, body: impl Into<String>) -> View {
    View::Empty {
        title: title.into(),
        body: body.into(),
    }
}

/// A keyed list.
#[must_use]
pub fn list(key: Key, items: impl IntoIterator<Item = Item>) -> View {
    View::List {
        key,
        items: items.into_iter().collect(),
    }
}

/// One list item.
#[must_use]
pub fn item(key: Key, view: impl Into<View>) -> Item {
    Item {
        key,
        view: view.into(),
    }
}

/// A table. It shows `empty` when it has no rows.
#[must_use]
pub fn table(
    key: Key,
    columns: impl IntoIterator<Item = impl Into<String>>,
    rows: impl IntoIterator<Item = TableRow>,
    empty: impl Into<String>,
) -> View {
    View::Table {
        key,
        columns: columns.into_iter().map(Into::into).collect(),
        rows: rows.into_iter().collect(),
        empty: empty.into(),
    }
}

/// One table row, with a cell for each column.
#[must_use]
pub fn table_row(key: Key, cells: impl IntoIterator<Item = View>) -> TableRow {
    TableRow {
        key,
        cells: cells.into_iter().collect(),
    }
}

/// One figure with its label.
#[must_use]
pub fn stat(label: impl Into<String>, value: impl Into<String>) -> View {
    View::Stat {
        label: label.into(),
        value: value.into(),
    }
}

/// A button builder. It becomes a [`View`] through `From`.
///
/// ```
/// use autumn_view::{ActionRef, Variant, View, button};
///
/// let action = ActionRef::new("save")?;
/// let view: View = button("Save", action).variant(Variant::Secondary).into();
/// assert!(matches!(view, View::Button { variant: Variant::Secondary, .. }));
/// # Ok::<(), autumn_view::KeyError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Button {
    label: String,
    variant: Variant,
    action: ActionRef,
    disabled: bool,
}

/// A primary button that runs `action`.
pub fn button(label: impl Into<String>, action: ActionRef) -> Button {
    Button {
        label: label.into(),
        variant: Variant::Primary,
        action,
        disabled: false,
    }
}

impl Button {
    /// Set the look.
    pub const fn variant(mut self, variant: Variant) -> Self {
        self.variant = variant;
        self
    }

    /// Show the button, but let nobody press it.
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl From<Button> for View {
    fn from(b: Button) -> Self {
        Self::Button {
            label: b.label,
            variant: b.variant,
            action: b.action,
            disabled: b.disabled,
        }
    }
}

/// A form keyed `key` whose submit runs `action` with its inputs' text.
///
/// ```
/// use autumn_view::{ActionRef, Key, Space, form, input, row, submit};
///
/// let view = form(
///     Key::new("new-task")?,
///     ActionRef::new("task.add")?,
///     row(Space::Sm, [
///         input(Key::new("title")?, "New task").value("Water the plants").into(),
///         submit("Add").into(),
///     ]),
/// );
/// let action = view.submission().expect("a form")?;
/// assert_eq!(action.get("title"), Some("Water the plants"));
/// # Ok::<(), autumn_view::KeyError>(())
/// ```
#[must_use]
pub fn form(key: Key, action: ActionRef, child: impl Into<View>) -> View {
    View::Form {
        key,
        action,
        child: Box::new(child.into()),
    }
}

/// An input builder. It becomes a [`View`] through `From`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Input {
    name: Key,
    label: String,
    value: String,
    error: Option<String>,
}

/// An empty input sent as the action field `name`.
pub fn input(name: Key, label: impl Into<String>) -> Input {
    Input {
        name,
        label: label.into(),
        value: String::new(),
        error: None,
    }
}

impl Input {
    /// Set the text it starts with.
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    /// Say why the last text was refused.
    pub fn error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }
}

impl From<Input> for View {
    fn from(i: Input) -> Self {
        Self::Input {
            name: i.name,
            label: i.label,
            value: i.value,
            error: i.error,
        }
    }
}

/// A submit button builder. It becomes a [`View`] through `From`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Submit {
    label: String,
    variant: Variant,
    disabled: bool,
}

/// A primary button that submits the form around it.
pub fn submit(label: impl Into<String>) -> Submit {
    Submit {
        label: label.into(),
        variant: Variant::Primary,
        disabled: false,
    }
}

impl Submit {
    /// Set the look.
    pub const fn variant(mut self, variant: Variant) -> Self {
        self.variant = variant;
        self
    }

    /// Show the button, but let nobody press it.
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl From<Submit> for View {
    fn from(s: Submit) -> Self {
        Self::Submit {
            label: s.label,
            variant: s.variant,
            disabled: s.disabled,
        }
    }
}

/// A card builder. It becomes a [`View`] through `From`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[must_use]
pub struct Card {
    title: Option<String>,
    body: Vec<View>,
    footer: Vec<View>,
}

/// An empty card.
pub fn card() -> Card {
    Card::default()
}

impl Card {
    /// Set the title.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Add to the body.
    pub fn child(mut self, child: impl Into<View>) -> Self {
        self.body.push(child.into());
        self
    }

    /// Add to the footer.
    pub fn footer(mut self, child: impl Into<View>) -> Self {
        self.footer.push(child.into());
        self
    }
}

impl From<Card> for View {
    fn from(c: Card) -> Self {
        Self::Card {
            title: c.title,
            body: c.body,
            footer: c.footer,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    fn act(name: &str) -> ActionRef {
        ActionRef::new(name).expect("test action")
    }

    #[test]
    fn zero_width_labels_are_blank() {
        for blank in [
            "",
            " ",
            "\u{200B}",
            "\u{200C}\u{200D}",
            "\u{2060}",
            " \u{FEFF} ",
        ] {
            assert!(is_blank(blank), "{blank:?} should be blank");
            assert_eq!(
                View::from(button(blank, act("a"))).check(),
                Err(ViewError::Unlabelled),
                "button {blank:?}"
            );
            assert_eq!(
                link(blank, "/x").check(),
                Err(ViewError::Unlabelled),
                "link {blank:?}"
            );
            assert_eq!(
                empty(blank, "body").check(),
                Err(ViewError::Unlabelled),
                "empty {blank:?}"
            );
        }
        assert!(!is_blank("a\u{200B}"));
        assert_eq!(empty("Nothing", "").check(), Ok(()));
    }

    #[test]
    fn navigate_paths_are_local_printable_ascii() {
        assert!(is_navigable("/tasks?page=2"));
        assert!(is_navigable("/t%C3%A2ches"));
        for bad in [
            "",
            "tasks",
            "//evil.test/",
            "https://evil.test/",
            "/a\\b",
            "/t\u{e2}ches",
            "/a b",
            "/a\nb",
        ] {
            assert!(!is_navigable(bad), "{bad:?} should be refused");
        }
    }

    #[test]
    fn a_table_that_does_not_line_up_is_refused() {
        let make = |columns: &[&str], rows: Vec<TableRow>, empty: &str| {
            table(k("jobs"), columns.iter().copied(), rows, empty).check()
        };
        let line = |key: &str, cells: usize| table_row(k(key), vec![text("x"); cells]);

        assert_eq!(make(&["A", "B"], vec![line("1", 2)], "None."), Ok(()));
        assert_eq!(make(&["A"], vec![], "None."), Ok(()));
        assert_eq!(
            make(&[], vec![], "None."),
            Err(ViewError::NoColumns(k("jobs")))
        );
        assert_eq!(
            make(&["A", " "], vec![], "None."),
            Err(ViewError::Unlabelled)
        );
        assert_eq!(make(&["A"], vec![], ""), Err(ViewError::Unlabelled));
        for cells in [1, 3] {
            assert_eq!(
                make(&["A", "B"], vec![line("1", cells)], "None."),
                Err(ViewError::CellCount {
                    table: k("jobs"),
                    row: k("1")
                })
            );
        }
        assert_eq!(
            make(&["A"], vec![line("1", 1), line("1", 1)], "None."),
            Err(ViewError::DuplicateRow {
                table: k("jobs"),
                row: k("1")
            })
        );
        let twice = stack(
            Space::Sm,
            [
                table(k("jobs"), ["A"], [], "None."),
                table(k("jobs"), ["A"], [], "None."),
            ],
        );
        assert_eq!(twice.check(), Err(ViewError::DuplicateTable(k("jobs"))));
        assert_eq!(stat("", "3").check(), Err(ViewError::Unlabelled));
    }

    #[test]
    fn duplicate_regions_lists_and_items_are_refused() {
        let twice = stack(
            Space::Md,
            [region(k("a"), text("1")), region(k("a"), text("2"))],
        );
        assert_eq!(twice.check(), Err(ViewError::DuplicateRegion(k("a"))));

        let lists = stack(Space::Md, [list(k("l"), []), list(k("l"), [])]);
        assert_eq!(lists.check(), Err(ViewError::DuplicateList(k("l"))));

        let items = list(k("l"), [item(k("x"), text("1")), item(k("x"), text("2"))]);
        assert_eq!(
            items.check(),
            Err(ViewError::DuplicateItem {
                list: k("l"),
                item: k("x")
            })
        );
    }

    #[test]
    fn empty_labels_and_external_links_are_refused() {
        assert_eq!(
            View::from(button(" ", act("a"))).check(),
            Err(ViewError::Unlabelled)
        );
        for href in [
            "https://evil.test",
            "//evil.test",
            "javascript:alert(1)",
            "/a\\b",
            "/a\nb",
        ] {
            assert_eq!(
                link("Go", href).check(),
                Err(ViewError::ExternalHref(href.to_owned())),
                "{href}"
            );
        }
        assert_eq!(link("Go", "/tasks?done=1").check(), Ok(()));
    }

    #[test]
    fn raw_makes_a_tree_web_only() {
        let portable = card().title("t").child(text("x"));
        assert!(View::from(portable.clone()).is_portable());
        let web_only = portable.child(View::Raw {
            html: "<b>x</b>".into(),
        });
        assert!(!View::from(web_only).is_portable());
    }

    #[test]
    fn replace_region_swaps_the_child_and_keeps_the_region() {
        let mut tree = stack(
            Space::Md,
            [
                region(k("a"), text("a0")),
                View::from(card().child(region(k("b"), text("b0")))),
            ],
        );
        assert!(tree.replace_region(&k("b"), text("b1")));
        assert_eq!(tree.region(&k("b")), Some(&text("b1")));
        assert_eq!(tree.region(&k("a")), Some(&text("a0")));
        assert!(!tree.replace_region(&k("missing"), text("x")));
        assert_eq!(tree.check(), Ok(()));
    }

    #[test]
    fn walk_visits_in_document_order() {
        let tree = View::from(
            card()
                .title("t")
                .child(text("body"))
                .footer(button("Go", act("go"))),
        );
        let mut seen = Vec::new();
        tree.walk(&mut |node| match node {
            View::Text { text, .. } => seen.push(text.clone()),
            View::Button { label, .. } => seen.push(label.clone()),
            _ => {}
        });
        assert_eq!(seen, ["body", "Go"]);
    }

    /// A form whose action has one field of its own, and these children.
    fn task_form(children: impl IntoIterator<Item = View>) -> View {
        let action = act("add").with("list", "7").expect("valid");
        form(k("new"), action, stack(Space::Sm, children))
    }

    #[test]
    fn a_submission_is_the_action_with_each_input_as_a_field() {
        let mut page = region(
            k("r"),
            task_form([
                input(k("title"), "Title").value("a\r\nb").into(),
                input(k("note"), "Note").into(),
                submit("Add").into(),
            ]),
        );
        assert_eq!(page.check(), Ok(()));
        assert!(page.fill(&k("new"), &k("note"), "typed"));
        assert!(!page.fill(&k("new"), &k("missing"), "x"));
        assert!(!page.fill(&k("missing"), &k("note"), "x"));
        assert_eq!(page.submission(), None, "a region is not a form");

        let expected = act("add")
            .with("list", "7")
            .and_then(|a| a.with("title", "ab"))
            .and_then(|a| a.with("note", "typed"));
        let sent = page.form(&k("new")).and_then(View::submission);
        assert_eq!(sent, Some(expected));
        assert_eq!(page.form(&k("missing")), None);
    }

    #[test]
    fn the_longest_typed_text_fits_one_field() {
        // U+FFFF is the most bytes one UTF-16 unit takes.
        let longest = "\u{FFFF}".repeat(MAX_INPUT_LEN);
        assert_eq!(longest.encode_utf16().count(), MAX_INPUT_LEN);
        let page = task_form([
            input(k("title"), "Title").value(longest).into(),
            submit("Add").into(),
        ]);
        assert_eq!(page.check(), Ok(()));
        assert!(matches!(page.submission(), Some(Ok(_))));
    }

    #[test]
    fn a_form_that_cannot_be_sent_is_refused() {
        let title = || View::from(input(k("title"), "Title"));
        let add = || View::from(submit("Add"));
        assert_eq!(task_form([title(), add()]).check(), Ok(()));

        let cases = [
            (task_form([title()]), ViewError::NoSubmit(k("new"))),
            (title(), ViewError::OutsideForm("Title".into())),
            (add(), ViewError::OutsideForm("Add".into())),
            (
                task_form([title(), title(), add()]),
                ViewError::DuplicateInput {
                    form: k("new"),
                    input: k("title"),
                },
            ),
            (
                // The action itself sends `list`.
                task_form([input(k("list"), "List").into(), add()]),
                ViewError::DuplicateInput {
                    form: k("new"),
                    input: k("list"),
                },
            ),
            (
                task_form([task_form([add()])]),
                ViewError::NestedForm(k("new")),
            ),
            (
                task_form([region(k("r"), text("x")), add()]),
                ViewError::RegionInForm {
                    form: k("new"),
                    region: k("r"),
                },
            ),
            (
                stack(Space::Md, [task_form([add()]), task_form([add()])]),
                ViewError::DuplicateForm(k("new")),
            ),
            (
                task_form([
                    input(k("a"), "A")
                        .value("x".repeat(MAX_VALUE_LEN + 1))
                        .into(),
                    add(),
                ]),
                ViewError::InputTooLong(k("a")),
            ),
            (
                task_form([input(k("a"), "A").error(" ").into(), add()]),
                ViewError::BlankError(k("a")),
            ),
            (
                task_form([input(k("a"), "\u{200B}").into(), add()]),
                ViewError::Unlabelled,
            ),
            (task_form([submit(" ").into()]), ViewError::Unlabelled),
        ];
        for (view, expected) in cases {
            assert_eq!(view.check(), Err(expected));
        }
    }

    #[test]
    fn a_form_sends_at_most_max_fields_with_its_actions_own() {
        let with_inputs = |count: usize| {
            let inputs = (0..count).map(|i| input(k(&format!("i{i}")), "I").into());
            task_form(inputs.chain([View::from(submit("Add"))]))
        };
        assert_eq!(with_inputs(MAX_FIELDS - 1).check(), Ok(()));
        assert!(matches!(
            with_inputs(MAX_FIELDS - 1).submission(),
            Some(Ok(_))
        ));
        assert_eq!(
            with_inputs(MAX_FIELDS).check(),
            Err(ViewError::TooManyInputs(k("new")))
        );
    }
}
