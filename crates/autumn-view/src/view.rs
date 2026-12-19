//! The semantic tree.
//!
//! A [`View`] says what a screen means: a card with a title, a list of tasks,
//! a destructive button that deletes one. It says nothing about tags, classes
//! or pixels. Each renderer decides those for its own target.

use std::collections::BTreeSet;
use std::fmt;

use crate::action::ActionRef;
use crate::key::Key;
use crate::token::{Level, Space, Tone, Variant};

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

/// A rule a tree breaks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewError {
    /// Two regions share a key.
    DuplicateRegion(Key),
    /// Two lists share a key.
    DuplicateList(Key),
    /// Two items of one list share a key.
    DuplicateItem {
        /// The list.
        list: Key,
        /// The repeated item key.
        item: Key,
    },
    /// A button, link or empty state has no label, so it has no accessible
    /// name. A label of only whitespace or zero-width characters counts as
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
            Self::DuplicateItem { list, item } => {
                write!(f, "list {list:?} has two items keyed {item:?}")
            }
            Self::Unlabelled => f.write_str("a button, link or empty state has a blank label"),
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
    /// Check the rules every renderer relies on: unique region keys, unique
    /// list keys, unique item keys within a list, a label on every button,
    /// link and empty state, and same-app link targets.
    ///
    /// # Errors
    ///
    /// The first [`ViewError`] found, in document order.
    pub fn check(&self) -> Result<(), ViewError> {
        let mut regions = BTreeSet::new();
        let mut lists = BTreeSet::new();
        let mut result = Ok(());
        self.walk(&mut |node| {
            if result.is_err() {
                return;
            }
            result = check_node(node, &mut regions, &mut lists);
        });
        result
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
            Self::Region { child, .. } => vec![child],
            Self::Stack { children, .. } | Self::Row { children, .. } => children.iter().collect(),
            Self::Card { body, footer, .. } => body.iter().chain(footer).collect(),
            Self::List { items, .. } => items.iter().map(|item| &item.view).collect(),
            Self::Heading { .. }
            | Self::Text { .. }
            | Self::Button { .. }
            | Self::Link { .. }
            | Self::Empty { .. }
            | Self::Raw { .. } => Vec::new(),
        }
    }

    fn children_mut(&mut self) -> Vec<&mut Self> {
        match self {
            Self::Region { child, .. } => vec![child],
            Self::Stack { children, .. } | Self::Row { children, .. } => {
                children.iter_mut().collect()
            }
            Self::Card { body, footer, .. } => body.iter_mut().chain(footer).collect(),
            Self::List { items, .. } => items.iter_mut().map(|item| &mut item.view).collect(),
            Self::Heading { .. }
            | Self::Text { .. }
            | Self::Button { .. }
            | Self::Link { .. }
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

fn check_node(
    node: &View,
    regions: &mut BTreeSet<Key>,
    lists: &mut BTreeSet<Key>,
) -> Result<(), ViewError> {
    match node {
        View::Region { key, .. } if !regions.insert(key.clone()) => {
            Err(ViewError::DuplicateRegion(key.clone()))
        }
        View::List { key, items } => {
            if !lists.insert(key.clone()) {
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
            Ok(())
        }
        View::Button { label, .. } | View::Link { label, .. } if is_blank(label) => {
            Err(ViewError::Unlabelled)
        }
        View::Empty { title, .. } if is_blank(title) => Err(ViewError::Unlabelled),
        View::Link { href, .. } if !is_local_path(href) => {
            Err(ViewError::ExternalHref(href.clone()))
        }
        _ => Ok(()),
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
}
