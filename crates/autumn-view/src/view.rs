//! The semantic tree.
//!
//! A [`View`] says what a screen means: a card with a title, a list of tasks,
//! a destructive button that deletes one. It says nothing about tags, classes
//! or pixels. Each renderer decides those for its own target.

use std::collections::BTreeSet;
use std::fmt;

use crate::action::{ActionRef, CHECKED, MAX_FIELDS, MAX_VALUE_LEN, MAX_VALUES_LEN};
use crate::key::{Key, KeyError};
use crate::token::{Level, Space, Tone, Variant};

/// The most text a user can type into a one-line input, in UTF-16 code units,
/// the unit HTML's `maxlength` counts.
///
/// One unit is at most three bytes of UTF-8, so typed text always fits its
/// share of [`MAX_VALUES_LEN`] and a submit never fails on its length.
pub const MAX_INPUT_LEN: usize = MAX_LINE_BYTES / 3;

/// The most text a user can type into a [`Format::Area`], in UTF-16 code
/// units.
pub const MAX_AREA_LEN: usize = MAX_VALUE_LEN / 3;

/// The most bytes a one-line input sends.
const MAX_LINE_BYTES: usize = 4096;

/// What a [`View::Input`] holds, so each client can offer the right keys.
///
/// It is a hint to the client, not a check: a client sends any text, and the
/// app decides what is valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Format {
    /// One line of text.
    #[default]
    Line,
    /// Several lines of text.
    Area,
    /// Several lines of code or data, such as JSON. It is an [`Self::Area`]
    /// in a fixed-width font.
    Code,
    /// A secret. No renderer shows it, and none sends back a value the tree
    /// starts with.
    Password,
    /// A whole number.
    Integer,
    /// A number that can have a fraction.
    Decimal,
    /// A date, such as `2026-12-30`.
    Date,
    /// A date and a time with no zone, such as `2026-12-30T09:30`.
    DateTime,
}

impl Format {
    /// Whether the text can have line breaks.
    #[must_use]
    pub const fn is_multiline(self) -> bool {
        matches!(self, Self::Area | Self::Code)
    }

    /// The most text a user can type, in UTF-16 code units.
    #[must_use]
    pub const fn max_len(self) -> usize {
        match self {
            Self::Area | Self::Code => MAX_AREA_LEN,
            _ => MAX_INPUT_LEN,
        }
    }

    /// The most bytes the input sends.
    const fn max_bytes(self) -> usize {
        match self {
            Self::Area | Self::Code => MAX_VALUE_LEN,
            _ => MAX_LINE_BYTES,
        }
    }

    /// How the text is written, for a client with no picker of its own.
    #[must_use]
    pub const fn pattern(self) -> Option<&'static str> {
        match self {
            Self::Date => Some("YYYY-MM-DD"),
            Self::DateTime => Some("YYYY-MM-DDTHH:MM"),
            _ => None,
        }
    }

    #[cfg(feature = "wire")]
    #[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference.
    const fn is_line(&self) -> bool {
        matches!(self, Self::Line)
    }
}

/// One option of a [`View::Select`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Choice {
    /// What the form sends.
    pub value: String,
    /// What the user reads.
    pub label: String,
}

/// The longest a [`View::Refresh`] waits, one hour.
pub const MAX_REFRESH_SECONDS: u16 = 3600;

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
        /// A short remark at the end of the title's line, such as a count.
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        note: Option<String>,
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
        /// The visible text.
        label: String,
        /// What the button acts on, when the label alone does not say: ten
        /// rows may each have a "Retry". It is not drawn. It is part of the
        /// accessible name: see [`accessible_name`].
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        about: Option<String>,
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
    /// Text a user types, inside a [`View::Form`].
    #[cfg_attr(feature = "wire", serde(serialize_with = "input_on_wire"))]
    Input {
        /// The action field the text is sent as, unique in its form.
        name: Key,
        /// The visible label, and the accessible name.
        label: String,
        /// What the text is.
        #[cfg_attr(feature = "wire", serde(default))]
        format: Format,
        /// The text it starts with. No renderer shows a password's, and it is
        /// never encoded.
        value: String,
        /// A remark that helps the user fill it in, shown with the input.
        #[cfg_attr(feature = "wire", serde(default))]
        hint: Option<String>,
        /// Whether a client stops a submit while it is empty: see
        /// [`View::missing`].
        #[cfg_attr(feature = "wire", serde(default))]
        required: bool,
        /// Why the last text was refused, shown with the input.
        error: Option<String>,
    },
    /// A choice of one option, inside a [`View::Form`].
    ///
    /// To let the user choose nothing, or to start with nothing chosen, give
    /// it an option with an empty value.
    Select {
        /// The action field the option's value is sent as, unique in its
        /// form.
        name: Key,
        /// The visible label, and the accessible name.
        label: String,
        /// The options, in order. Their values are unique.
        options: Vec<Choice>,
        /// The value of the chosen option.
        value: String,
        /// Whether a client stops a submit while nothing is chosen: see
        /// [`View::missing`].
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "std::ops::Not::not")
        )]
        required: bool,
        /// Why the last choice was refused, shown with the select.
        error: Option<String>,
    },
    /// A yes or no, inside a [`View::Form`].
    ///
    /// A checked one sends the field `true`. An unchecked one sends no field,
    /// as in an HTML form: see [`ActionRef::checked`].
    Checkbox {
        /// The action field, unique in its form.
        name: Key,
        /// The visible label, and the accessible name.
        label: String,
        /// Whether it is checked.
        checked: bool,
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
        /// The button it looks like. `None` is plain link text. It is a link
        /// in both cases, for a screen reader too.
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        variant: Option<Variant>,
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
        columns: Vec<Column>,
        /// How the user picks rows. Only a table in a [`View::Form`] has it.
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        picks: Option<Picks>,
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
    /// Content that is closed until the user opens it.
    ///
    /// Only the client knows whether it is open. An action that replaces a
    /// region around it closes it.
    Details {
        /// The key, unique among the details of the tree.
        key: Key,
        /// What shows while it is closed, and opens it.
        summary: String,
        /// What it holds.
        child: Box<Self>,
    },
    /// An action the client runs by itself, again and again, while this node
    /// is on screen. It draws nothing.
    ///
    /// No person asks for each run, so the action must only read. It can be
    /// posted like every other action, and the app authorizes it the same way.
    /// An outcome that replaces a region around this node without it stops it.
    Refresh {
        /// The seconds between two runs, 1 to [`MAX_REFRESH_SECONDS`].
        seconds: u16,
        /// What each run posts.
        action: ActionRef,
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

/// The header of one column of a [`View::Table`].
///
/// A column that does not sort is its label alone in JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(from = "column_on_wire::Column", into = "column_on_wire::Column")
)]
pub struct Column {
    /// The visible header.
    pub label: String,
    /// How the user sorts the rows by this column, if they can.
    pub sort: Option<Sort>,
}

/// How a user sorts a table by one column.
///
/// The header is a link to the same screen with its rows in another order.
/// The app orders them, so a client never sorts one page of many.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Sort {
    /// The path the header opens, as in [`View::Link`].
    pub href: String,
    /// The order the rows have now by this column. `None` when they are
    /// sorted by another one.
    pub order: Option<Order>,
}

/// An order of rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub enum Order {
    /// The smallest first.
    Ascending,
    /// The largest first.
    Descending,
}

/// How a user picks rows of a [`View::Table`].
///
/// The form around the table sends the keys of the picked rows as one field,
/// with a space between two: see [`ActionRef::picked`]. With no row picked it sends
/// no field. However many rows there are, they take one of the action's
/// fields.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Picks {
    /// The action field, unique in its form.
    pub name: Key,
    /// The accessible name of the checkbox that picks every row, such as
    /// "Select all rows".
    pub all: String,
}

/// The checkbox of a row a user can pick.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Pick {
    /// Its accessible name, such as "Select Ada Park".
    pub label: String,
    /// Whether the row is picked.
    pub picked: bool,
}

/// One row of a [`View::Table`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct TableRow {
    /// The row's key, unique within its table.
    pub key: Key,
    /// The row's checkbox, in a table with [`Picks`]. `None` for a row nobody
    /// can pick.
    #[cfg_attr(
        feature = "wire",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub pick: Option<Pick>,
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
    /// A row can be picked, but its table sends no picks.
    PickUnsent {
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
    /// An input, a select, a checkbox or a submit button, named here by its
    /// label, is in no form.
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
    /// An input starts with more bytes than it could send back.
    InputTooLong(Key),
    /// The fields of a form could together hold more than
    /// [`MAX_VALUES_LEN`] bytes, so a submit could fail on its length.
    FormTooLong(Key),
    /// A select's value is none of its options, or two options have one
    /// value.
    BadOptions(Key),
    /// An input has an error or a hint with no text.
    BlankError(Key),
    /// A focus effect names an input that no replaced region shows.
    BadFocus {
        /// The form.
        form: Key,
        /// The input.
        input: Key,
    },
    /// An input with this label is inside details. Closed, it would hide its
    /// error, and an effect could focus an input nobody sees.
    InputInDetails(String),
    /// Two details have the same key.
    DuplicateDetails(Key),
    /// A refresh waits less than a second or longer than
    /// [`MAX_REFRESH_SECONDS`].
    BadRefresh(u16),
    /// A refresh is inside this form. On the web it would send the form's
    /// inputs.
    RefreshInForm(Key),
    /// An action stopped with work left, but replaced no region. The region
    /// says what goes on, and on the web page it also holds the rest.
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
    /// A navigate effect has a message, or a pending confirm a question, with
    /// no text.
    BlankMessage,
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
            Self::PickUnsent { table, row } => write!(
                f,
                "row {row:?} can be picked, but table {table:?} sends no picks"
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
            Self::OutsideForm(label) => write!(
                f,
                "{label:?} is an input, select, checkbox or submit in no form"
            ),
            Self::DuplicateInput { form, input } => {
                write!(f, "form {form:?} sends the field {input:?} twice")
            }
            Self::NoSubmit(key) => write!(f, "form {key:?} has no submit button"),
            Self::TooManyInputs(key) => {
                write!(f, "form {key:?} sends more than {MAX_FIELDS} fields")
            }
            Self::InputTooLong(name) => {
                write!(f, "input {name:?} starts with more than it can send")
            }
            Self::FormTooLong(key) => {
                write!(
                    f,
                    "form {key:?} could send more than {MAX_VALUES_LEN} bytes"
                )
            }
            Self::BadOptions(name) => write!(
                f,
                "select {name:?} needs options with unique values, and its value among them"
            ),
            Self::BlankError(name) => write!(f, "input {name:?} has a blank error or hint"),
            Self::BadFocus { form, input } => write!(
                f,
                "no replaced region shows the input {input:?} of form {form:?} to focus"
            ),
            Self::InputInDetails(label) => write!(f, "the input {label:?} is inside details"),
            Self::DuplicateDetails(key) => write!(f, "two details are keyed {key:?}"),
            Self::BadRefresh(seconds) => write!(
                f,
                "a refresh every {seconds} s is not between 1 and {MAX_REFRESH_SECONDS} s"
            ),
            Self::RefreshInForm(key) => write!(f, "form {key:?} holds a refresh"),
            Self::PendingUnseen => {
                f.write_str("a pending step replaces no region, so nothing shows it")
            }
            Self::PendingNavigate => {
                f.write_str("a pending step cannot also navigate to another screen")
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
            Self::BlankMessage => f.write_str("a navigate or a confirm has a blank message"),
        }
    }
}

impl std::error::Error for ViewError {}

impl View {
    /// Check the rules every renderer relies on:
    ///
    /// - region, list and form keys are unique, and item keys within a list;
    /// - every button, input, link, summary and empty state has a label;
    /// - a refresh waits 1 to [`MAX_REFRESH_SECONDS`] seconds and is in no form,
    ///   and details hold no input;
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
            Self::Region { child, .. } | Self::Form { child, .. } | Self::Details { child, .. } => {
                vec![child]
            }
            Self::Stack { children, .. } | Self::Row { children, .. } => children.iter().collect(),
            Self::Card { body, footer, .. } => body.iter().chain(footer).collect(),
            Self::List { items, .. } => items.iter().map(|item| &item.view).collect(),
            Self::Table { rows, .. } => rows.iter().flat_map(|row| &row.cells).collect(),
            Self::Heading { .. }
            | Self::Text { .. }
            | Self::Button { .. }
            | Self::Input { .. }
            | Self::Select { .. }
            | Self::Checkbox { .. }
            | Self::Submit { .. }
            | Self::Link { .. }
            | Self::Stat { .. }
            | Self::Refresh { .. }
            | Self::Empty { .. }
            | Self::Raw { .. } => Vec::new(),
        }
    }

    fn children_mut(&mut self) -> Vec<&mut Self> {
        match self {
            Self::Region { child, .. } | Self::Form { child, .. } | Self::Details { child, .. } => {
                vec![child]
            }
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
            | Self::Select { .. }
            | Self::Checkbox { .. }
            | Self::Submit { .. }
            | Self::Link { .. }
            | Self::Stat { .. }
            | Self::Refresh { .. }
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

    /// The field name and the label of a node a user fills in: an input, a
    /// select or a checkbox.
    #[must_use]
    pub const fn control(&self) -> Option<(&Key, &str)> {
        match self {
            Self::Input { name, label, .. }
            | Self::Select { name, label, .. }
            | Self::Checkbox { name, label, .. } => Some((name, label.as_str())),
            _ => None,
        }
    }

    /// Set the control `name` of the form keyed `form`, as a user does: an
    /// input's text, the value of a select's option, or `true` or `false` for
    /// a checkbox. Returns whether the control was found and takes `text`.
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
        if self.control().is_some_and(|(name, _)| name != input) {
            return false;
        }
        match self {
            Self::Input { value, .. } => {
                text.clone_into(value);
                return true;
            }
            Self::Select { options, value, .. } => {
                let offered = options.iter().any(|option| option.value == text);
                if offered {
                    text.clone_into(value);
                }
                return offered;
            }
            Self::Checkbox { checked, .. } => {
                let offered = matches!(text, CHECKED | "false");
                if offered {
                    *checked = text == CHECKED;
                }
                return offered;
            }
            _ => {}
        }
        self.children_mut()
            .into_iter()
            .any(|child| child.set_input(input, text))
    }

    /// Pick the row `row` of the table that sends the field `name` in the form
    /// keyed `form`, or take the pick back. Returns whether the user can pick
    /// that row.
    pub fn pick(&mut self, form: &Key, name: &Key, row: &Key, picked: bool) -> bool {
        self.picking(form, name).is_some_and(|rows| {
            let pick = rows
                .iter_mut()
                .find(|own| own.key == *row)
                .and_then(|own| own.pick.as_mut());
            pick.is_some_and(|pick| {
                pick.picked = picked;
                true
            })
        })
    }

    /// Pick every row a user can pick in that table, or none. Returns whether
    /// the table was found.
    pub fn pick_all(&mut self, form: &Key, name: &Key, picked: bool) -> bool {
        self.picking(form, name).is_some_and(|rows| {
            for pick in rows.iter_mut().filter_map(|row| row.pick.as_mut()) {
                pick.picked = picked;
            }
            true
        })
    }

    /// The rows of the table that sends the field `name` in the form `form`.
    fn picking(&mut self, form: &Key, name: &Key) -> Option<&mut Vec<TableRow>> {
        if matches!(self, Self::Form { key, .. } if key == form) {
            return self.picked_rows(name);
        }
        self.children_mut()
            .into_iter()
            .find_map(|child| child.picking(form, name))
    }

    fn picked_rows(&mut self, field: &Key) -> Option<&mut Vec<TableRow>> {
        if matches!(self, Self::Table { picks: Some(picks), .. } if picks.name == *field) {
            return match self {
                Self::Table { rows, .. } => Some(rows),
                _ => None,
            };
        }
        self.children_mut()
            .into_iter()
            .find_map(|child| child.picked_rows(field))
    }

    /// The first required control of this form that holds nothing, in document
    /// order. `None` when there is none, or this node is not a [`View::Form`].
    ///
    /// A client asks this before it submits the form. While there is one, it
    /// sends nothing, says so at that control and moves the focus there. The
    /// rule is a browser's: a space is text, and a select holds nothing when
    /// its first option is chosen and has an empty value.
    ///
    /// It helps the user and protects nothing. A client can post any action,
    /// so the app still checks what it gets.
    #[must_use]
    pub fn missing(&self) -> Option<&Self> {
        let Self::Form { child, .. } = self else {
            return None;
        };
        let mut found = None;
        child.walk(&mut |node| {
            if found.is_none() && node.lacks_value() {
                found = Some(node);
            }
        });
        found
    }

    fn lacks_value(&self) -> bool {
        match self {
            Self::Input {
                required: true,
                format,
                value,
                ..
            } => sent_text(*format, value).is_empty(),
            Self::Select {
                required: true,
                options,
                value,
                ..
            } => value.is_empty() && options.first().is_some_and(|first| first.value.is_empty()),
            _ => false,
        }
    }

    /// What a submit of this form runs: its action, with each input's text,
    /// each select's value, each checked checkbox and the picked rows of each
    /// table added as a field, in document order. `None` when this node is not
    /// a [`View::Form`].
    ///
    /// Line breaks are dropped from one line of text, as a browser drops
    /// them. In a [`Format::Area`] and a [`Format::Code`] each one is a
    /// `\n`. Every client that does not post an HTML form builds its action
    /// here, so all of them send what the browser sends.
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
            let (name, text) = match node {
                Self::Input {
                    name,
                    format,
                    value,
                    ..
                } => (name, sent_text(*format, value)),
                Self::Select { name, value, .. } => (name, value.clone()),
                Self::Checkbox {
                    name,
                    checked: true,
                    ..
                } => (name, CHECKED.to_owned()),
                Self::Table {
                    picks: Some(picks),
                    rows,
                    ..
                } => match sent_picks(rows) {
                    Some(keys) => (&picks.name, keys),
                    None => return,
                },
                _ => return,
            };
            if let Ok(action) = &submitted {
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
    details: BTreeSet<&'a Key>,
    /// Whether the node is inside [`View::Details`].
    in_details: bool,
    forms: BTreeSet<&'a Key>,
}

/// What [`View::check`] has seen of the form it is in.
struct Form<'a> {
    key: &'a Key,
    fields: BTreeSet<&'a str>,
    /// The most bytes the fields can hold.
    bytes: usize,
    submits: bool,
}

impl<'a> Form<'a> {
    /// Count the control `name`, which sends at most `bytes`.
    fn add(&mut self, name: &'a Key, bytes: usize) -> Result<(), ViewError> {
        if !self.fields.insert(name.as_str()) {
            return Err(ViewError::DuplicateInput {
                form: self.key.clone(),
                input: name.clone(),
            });
        }
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(())
    }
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
        let outside = self.in_details;
        self.in_details |= matches!(node, View::Details { .. });
        for child in node.children() {
            self.visit(child, form.as_deref_mut())?;
        }
        self.in_details = outside;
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
            bytes: action.fields().iter().map(|(_, value)| value.len()).sum(),
            submits: false,
        };
        self.visit(child, Some(&mut form))?;
        if !form.submits {
            return Err(ViewError::NoSubmit(key.clone()));
        }
        if form.fields.len() > MAX_FIELDS {
            return Err(ViewError::TooManyInputs(key.clone()));
        }
        if form.bytes > MAX_VALUES_LEN {
            return Err(ViewError::FormTooLong(key.clone()));
        }
        Ok(())
    }

    fn table(
        &mut self,
        key: &'a Key,
        columns: &[Column],
        rows: &'a [TableRow],
        empty: &str,
    ) -> Result<(), ViewError> {
        if !self.tables.insert(key) {
            return Err(ViewError::DuplicateTable(key.clone()));
        }
        if columns.is_empty() {
            return Err(ViewError::NoColumns(key.clone()));
        }
        if is_blank(empty) || columns.iter().any(|column| is_blank(&column.label)) {
            return Err(ViewError::Unlabelled);
        }
        for sort in columns.iter().filter_map(|column| column.sort.as_ref()) {
            if !is_local_path(&sort.href) {
                return Err(ViewError::ExternalHref(sort.href.clone()));
            }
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

    /// Check how the rows of the table `key` are picked, and count what the
    /// picks can send.
    fn picks(
        &self,
        key: &Key,
        picks: Option<&'a Picks>,
        rows: &[TableRow],
        form: Option<&mut Form<'a>>,
    ) -> Result<(), ViewError> {
        let mut bytes = 0;
        for row in rows {
            let Some(pick) = &row.pick else { continue };
            if picks.is_none() {
                return Err(ViewError::PickUnsent {
                    table: key.clone(),
                    row: row.key.clone(),
                });
            }
            if is_blank(&pick.label) {
                return Err(ViewError::Unlabelled);
            }
            bytes += row.key.as_str().len() + usize::from(bytes > 0);
        }
        let Some(Picks { name, all }) = picks else {
            return Ok(());
        };
        if is_blank(all) {
            return Err(ViewError::Unlabelled);
        }
        if self.in_details {
            return Err(ViewError::InputInDetails(all.clone()));
        }
        if bytes > MAX_VALUE_LEN {
            return Err(ViewError::InputTooLong(name.clone()));
        }
        form.ok_or_else(|| ViewError::OutsideForm(all.clone()))?
            .add(name, bytes)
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
                picks,
                rows,
                empty,
            } => {
                self.table(key, columns, rows, empty)?;
                self.picks(key, picks.as_ref(), rows, form)?;
            }
            View::Details { key, .. } if !self.details.insert(key) => {
                return Err(ViewError::DuplicateDetails(key.clone()));
            }
            View::Input { label, .. }
            | View::Select { label, .. }
            | View::Checkbox { label, .. }
                if self.in_details =>
            {
                return Err(ViewError::InputInDetails(label.clone()));
            }
            View::Refresh { seconds, .. } => {
                if let Some(form) = form {
                    return Err(ViewError::RefreshInForm(form.key.clone()));
                }
                if !(1..=MAX_REFRESH_SECONDS).contains(seconds) {
                    return Err(ViewError::BadRefresh(*seconds));
                }
            }
            View::Button {
                about: Some(about), ..
            } if is_blank(about) => {
                return Err(ViewError::Unlabelled);
            }
            View::Button { label, .. }
            | View::Details { summary: label, .. }
            | View::Link { label, .. }
            | View::Stat { label, .. }
            | View::Input { label, .. }
            | View::Select { label, .. }
            | View::Checkbox { label, .. }
            | View::Submit { label, .. }
            | View::Empty { title: label, .. }
                if is_blank(label) =>
            {
                return Err(ViewError::Unlabelled);
            }
            View::Link { href, .. } if !is_local_path(href) => {
                return Err(ViewError::ExternalHref(href.clone()));
            }
            View::Input { .. } | View::Select { .. } | View::Checkbox { .. } => {
                control(node, form)?;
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

/// Write a [`View::Input`] with no value when it is a password, so a secret
/// does not reach a client however the node was built.
#[cfg(feature = "wire")]
#[allow(
    clippy::ref_option,
    clippy::trivially_copy_pass_by_ref,
    clippy::too_many_arguments
)] // serde passes a reference to each field.
fn input_on_wire<S: serde::Serializer>(
    name: &Key,
    label: &str,
    format: &Format,
    value: &str,
    hint: &Option<String>,
    required: &bool,
    error: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    #[derive(serde::Serialize)]
    struct Fields<'a> {
        name: &'a Key,
        label: &'a str,
        #[serde(skip_serializing_if = "Format::is_line")]
        format: Format,
        value: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        hint: Option<&'a str>,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        required: bool,
        error: Option<&'a str>,
    }
    let fields = Fields {
        name,
        label,
        format: *format,
        value: if *format == Format::Password {
            ""
        } else {
            value
        },
        hint: hint.as_deref(),
        required: *required,
        error: error.as_deref(),
    };
    serde::Serialize::serialize(&fields, serializer)
}

/// Check a control and count what it can send.
fn control<'a>(node: &'a View, form: Option<&mut Form<'a>>) -> Result<(), ViewError> {
    match node {
        View::Input {
            name,
            label,
            format,
            value,
            hint,
            error,
            ..
        } => {
            form.ok_or_else(|| ViewError::OutsideForm(label.clone()))?
                .add(name, format.max_bytes())?;
            if value.len() > format.max_bytes() {
                return Err(ViewError::InputTooLong(name.clone()));
            }
            if [hint, error]
                .into_iter()
                .flatten()
                .any(|text| is_blank(text))
            {
                return Err(ViewError::BlankError(name.clone()));
            }
        }
        View::Select {
            name,
            label,
            options,
            value,
            error,
            ..
        } => {
            let longest = options.iter().map(|option| option.value.len()).max();
            form.ok_or_else(|| ViewError::OutsideForm(label.clone()))?
                .add(name, longest.unwrap_or(0))?;
            check_options(name, options, value)?;
            if error.as_deref().is_some_and(is_blank) {
                return Err(ViewError::BlankError(name.clone()));
            }
        }
        View::Checkbox { name, label, .. } => {
            form.ok_or_else(|| ViewError::OutsideForm(label.clone()))?
                .add(name, CHECKED.len())?;
        }
        _ => {}
    }
    Ok(())
}

/// Check the options of a select: each has a label and a value of its own
/// that an action can carry, and `value` is one of them.
fn check_options(name: &Key, options: &[Choice], value: &str) -> Result<(), ViewError> {
    let mut seen = BTreeSet::new();
    for option in options {
        if is_blank(&option.label) {
            return Err(ViewError::Unlabelled);
        }
        if option.value.len() > MAX_VALUE_LEN {
            return Err(ViewError::InputTooLong(name.clone()));
        }
        if !seen.insert(option.value.as_str()) {
            return Err(ViewError::BadOptions(name.clone()));
        }
    }
    if seen.contains(value) {
        Ok(())
    } else {
        Err(ViewError::BadOptions(name.clone()))
    }
}

/// The JSON of a [`Column`]: its label, or an object once it sorts.
#[cfg(feature = "wire")]
mod column_on_wire {
    use super::Sort;

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(untagged)]
    pub enum Column {
        Plain(String),
        Sorted { label: String, sort: Sort },
    }

    impl From<Column> for super::Column {
        fn from(column: Column) -> Self {
            match column {
                Column::Plain(label) => Self { label, sort: None },
                Column::Sorted { label, sort } => Self {
                    label,
                    sort: Some(sort),
                },
            }
        }
    }

    impl From<super::Column> for Column {
        fn from(super::Column { label, sort }: super::Column) -> Self {
            match sort {
                None => Self::Plain(label),
                Some(sort) => Self::Sorted { label, sort },
            }
        }
    }
}

/// The keys of the picked rows with a space between two, or `None` when there
/// is none. A key has no space.
pub(crate) fn sent_picks(rows: &[TableRow]) -> Option<String> {
    let keys: Vec<&str> = rows
        .iter()
        .filter(|row| row.pick.as_ref().is_some_and(|pick| pick.picked))
        .map(|row| row.key.as_str())
        .collect();
    (!keys.is_empty()).then(|| keys.join(" "))
}

/// Whether every row a user can pick is picked, and there is one.
#[must_use]
pub fn all_picked(rows: &[TableRow]) -> bool {
    let mut picks = rows.iter().filter_map(|row| row.pick.as_ref()).peekable();
    picks.peek().is_some() && picks.all(|pick| pick.picked)
}

/// What an input of `format` that holds `text` sends.
fn sent_text(format: Format, text: &str) -> String {
    if format.is_multiline() {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.replace(['\r', '\n'], "")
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

/// Text that stands out: see [`Tone::Strong`].
#[must_use]
pub fn strong(text: impl Into<String>) -> View {
    View::Text {
        text: text.into(),
        tone: Tone::Strong,
    }
}

/// Text about a state that needs a look: see [`Tone::Warning`].
#[must_use]
pub fn warning(text: impl Into<String>) -> View {
    View::Text {
        text: text.into(),
        tone: Tone::Warning,
    }
}

/// Content behind a `summary` that opens it.
#[must_use]
pub fn details(key: Key, summary: impl Into<String>, child: impl Into<View>) -> View {
    View::Details {
        key,
        summary: summary.into(),
        child: Box::new(child.into()),
    }
}

/// Run `action`, which only reads, every `seconds` seconds.
#[must_use]
pub const fn refresh(seconds: u16, action: ActionRef) -> View {
    View::Refresh { seconds, action }
}

/// The accessible name of a button: its label, then what it acts on. It
/// starts with the visible label, so a user can say what they see.
#[must_use]
pub fn accessible_name(label: &str, about: Option<&str>) -> String {
    about.map_or_else(|| label.to_owned(), |about| format!("{label}: {about}"))
}

/// A link to a path on the same app.
#[must_use]
pub fn link(label: impl Into<String>, href: impl Into<String>) -> View {
    View::Link {
        label: label.into(),
        href: href.into(),
        variant: None,
    }
}

/// A link that looks like a button, such as "Cancel" beside "Save".
///
/// Use it to leave a screen. To change something, use [`button`].
#[must_use]
pub fn link_button(label: impl Into<String>, href: impl Into<String>, variant: Variant) -> View {
    View::Link {
        label: label.into(),
        href: href.into(),
        variant: Some(variant),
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
    columns: impl IntoIterator<Item = impl Into<Column>>,
    rows: impl IntoIterator<Item = TableRow>,
    empty: impl Into<String>,
) -> View {
    View::Table {
        key,
        columns: columns.into_iter().map(Into::into).collect(),
        picks: None,
        rows: rows.into_iter().collect(),
        empty: empty.into(),
    }
}

/// A [`table`] in a form, whose rows the user picks. Give a row its checkbox
/// with [`TableRow::pick`].
///
/// ```
/// use autumn_view::{
///     ActionRef, Key, Space, form, pick_table, picks, stack, submit, table_row, text,
/// };
///
/// let (field, row) = (Key::new("ids")?, Key::new("7")?);
/// let people = pick_table(
///     Key::new("people")?,
///     picks(field.clone(), "Select all rows"),
///     ["Name"],
///     [table_row(row.clone(), [text("Ada")]).pick("Select Ada")],
///     "No people.",
/// );
/// let bulk = Key::new("bulk")?;
/// let mut view = form(
///     bulk.clone(),
///     ActionRef::new("people.delete")?,
///     stack(Space::Sm, [people, submit("Delete").into()]),
/// );
/// assert!(view.pick(&bulk, &field, &row, true));
/// let action = view.submission().expect("a form")?;
/// assert_eq!(action.picked("ids").collect::<Vec<_>>(), ["7"]);
/// # Ok::<(), autumn_view::KeyError>(())
/// ```
#[must_use]
pub fn pick_table(
    key: Key,
    picks: Picks,
    columns: impl IntoIterator<Item = impl Into<Column>>,
    rows: impl IntoIterator<Item = TableRow>,
    empty: impl Into<String>,
) -> View {
    View::Table {
        key,
        columns: columns.into_iter().map(Into::into).collect(),
        picks: Some(picks),
        rows: rows.into_iter().collect(),
        empty: empty.into(),
    }
}

/// Picks sent as the action field `name`. `all` names the checkbox that picks
/// every row.
#[must_use]
pub fn picks(name: Key, all: impl Into<String>) -> Picks {
    Picks {
        name,
        all: all.into(),
    }
}

impl Column {
    /// A column that does not sort.
    #[must_use]
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            sort: None,
        }
    }

    /// Let the user sort by this column: see [`Sort`].
    #[must_use]
    pub fn sort(mut self, href: impl Into<String>, order: Option<Order>) -> Self {
        self.sort = Some(Sort {
            href: href.into(),
            order,
        });
        self
    }
}

impl<T: Into<String>> From<T> for Column {
    fn from(label: T) -> Self {
        Self::new(label)
    }
}

/// One table row, with a cell for each column.
#[must_use]
pub fn table_row(key: Key, cells: impl IntoIterator<Item = View>) -> TableRow {
    TableRow {
        key,
        pick: None,
        cells: cells.into_iter().collect(),
    }
}

impl TableRow {
    /// Let the user pick this row with a checkbox named `label`. The table is
    /// a [`pick_table`].
    #[must_use]
    pub fn pick(mut self, label: impl Into<String>) -> Self {
        self.pick = Some(Pick {
            label: label.into(),
            picked: false,
        });
        self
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
    about: Option<String>,
    variant: Variant,
    action: ActionRef,
    disabled: bool,
}

/// A primary button that runs `action`.
pub fn button(label: impl Into<String>, action: ActionRef) -> Button {
    Button {
        label: label.into(),
        about: None,
        variant: Variant::Primary,
        action,
        disabled: false,
    }
}

impl Button {
    /// Say what the button acts on, for the accessible name.
    pub fn about(mut self, about: impl Into<String>) -> Self {
        self.about = Some(about.into());
        self
    }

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
            about: b.about,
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
    format: Format,
    value: String,
    hint: Option<String>,
    required: bool,
    error: Option<String>,
}

/// An empty input sent as the action field `name`.
pub fn input(name: Key, label: impl Into<String>) -> Input {
    Input {
        name,
        label: label.into(),
        format: Format::Line,
        value: String::new(),
        hint: None,
        required: false,
        error: None,
    }
}

impl Input {
    /// Say what the text is.
    pub const fn format(mut self, format: Format) -> Self {
        self.format = format;
        self
    }

    /// Add a remark that helps the user fill it in.
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Stop a submit while it is empty: see [`View::missing`].
    pub const fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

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
    /// A [`Format::Password`] drops its value, so a secret the app read does
    /// not go to a client.
    fn from(i: Input) -> Self {
        Self::Input {
            name: i.name,
            label: i.label,
            format: i.format,
            value: if i.format == Format::Password {
                String::new()
            } else {
                i.value
            },
            hint: i.hint,
            required: i.required,
            error: i.error,
        }
    }
}

/// An option that sends `value` and reads `label`.
#[must_use]
pub fn choice(value: impl Into<String>, label: impl Into<String>) -> Choice {
    Choice {
        value: value.into(),
        label: label.into(),
    }
}

/// A select builder. It becomes a [`View`] through `From`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[must_use]
pub struct Select {
    name: Key,
    label: String,
    options: Vec<Choice>,
    value: String,
    required: bool,
    error: Option<String>,
}

/// A select sent as the action field `name`. It starts with its first
/// option, as a browser's does.
pub fn select(
    name: Key,
    label: impl Into<String>,
    options: impl IntoIterator<Item = Choice>,
) -> Select {
    let options: Vec<Choice> = options.into_iter().collect();
    Select {
        name,
        label: label.into(),
        value: options
            .first()
            .map_or_else(String::new, |o| o.value.clone()),
        options,
        required: false,
        error: None,
    }
}

impl Select {
    /// Choose the option with this value.
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    /// Stop a submit while its first option is chosen and has an empty value:
    /// see [`View::missing`].
    pub const fn required(mut self, required: bool) -> Self {
        self.required = required;
        self
    }

    /// Say why the last choice was refused.
    pub fn error(mut self, error: impl Into<String>) -> Self {
        self.error = Some(error.into());
        self
    }
}

impl From<Select> for View {
    fn from(s: Select) -> Self {
        Self::Select {
            name: s.name,
            label: s.label,
            options: s.options,
            value: s.value,
            required: s.required,
            error: s.error,
        }
    }
}

/// A checkbox sent as the action field `name`.
#[must_use]
pub fn checkbox(name: Key, label: impl Into<String>, checked: bool) -> View {
    View::Checkbox {
        name,
        label: label.into(),
        checked,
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
    note: Option<String>,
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

    /// Put a short remark, such as a count, at the end of the title's line.
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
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
            note: c.note,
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
    fn details_have_their_own_keys_a_summary_and_no_input() {
        let one = |key: &str| details(k(key), "Why", text("The relay did not answer."));
        assert_eq!(row(Space::Sm, [one("a"), one("b")]).check(), Ok(()));
        assert_eq!(
            row(Space::Sm, [one("a"), one("a")]).check(),
            Err(ViewError::DuplicateDetails(k("a")))
        );
        assert_eq!(
            details(k("a"), " ", text("x")).check(),
            Err(ViewError::Unlabelled)
        );
        let fields = |hidden: View| {
            form(
                k("f"),
                act("go"),
                stack(Space::Sm, [hidden, submit("Go").into()]),
            )
        };
        let title = || View::from(input(k("title"), "Title"));
        assert_eq!(
            fields(details(k("a"), "More", title())).check(),
            Err(ViewError::InputInDetails("Title".to_owned()))
        );
        // An input after the details is outside them.
        let after = stack(Space::Sm, [one("a"), title()]);
        assert_eq!(fields(after).check(), Ok(()));
    }

    #[test]
    fn a_refresh_waits_within_bounds_and_is_in_no_form() {
        let every = |seconds| refresh(seconds, act("jobs.counters"));
        for good in [1, 2, MAX_REFRESH_SECONDS] {
            assert_eq!(every(good).check(), Ok(()));
        }
        for bad in [0, MAX_REFRESH_SECONDS + 1, u16::MAX] {
            assert_eq!(every(bad).check(), Err(ViewError::BadRefresh(bad)));
        }
        let inside = form(
            k("f"),
            act("go"),
            stack(Space::Sm, [every(2), submit("Go").into()]),
        );
        assert_eq!(inside.check(), Err(ViewError::RefreshInForm(k("f"))));
    }

    #[test]
    fn a_button_says_what_it_acts_on() {
        let retry = |about: &str| View::from(button("Retry", act("retry")).about(about));
        assert_eq!(retry("send_mail").check(), Ok(()));
        assert_eq!(retry(" ").check(), Err(ViewError::Unlabelled));
        assert_eq!(
            accessible_name("Retry", Some("send_mail")),
            "Retry: send_mail"
        );
        assert_eq!(accessible_name("Retry", None), "Retry");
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
