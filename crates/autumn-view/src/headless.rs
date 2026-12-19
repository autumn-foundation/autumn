//! A screen with no browser and no window, for tests.
//!
//! A [`Screen`] holds a rendered [`View`] and answers what a user could see and
//! do on it: which text shows, which actions a press would run. Clicking a
//! button returns its action; the test runs the app's handler and applies the
//! outcome, exactly as a client does.
//!
//! ```
//! use autumn_view::headless::Screen;
//! use autumn_view::{ActionRef, Space, View, button, stack, text};
//!
//! let view = stack(Space::Md, [
//!     text("My project"),
//!     button("Open project", ActionRef::new("open")?).into(),
//! ]);
//! let screen = Screen::new(view)?;
//! screen.assert_visible("My project");
//! screen.assert_absent("Delete project");
//! assert_eq!(screen.click("Open project").name(), "open");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::fmt::{self, Write as _};

use crate::action::ActionRef;
use crate::key::Key;
use crate::outcome::{ActionOutcome, Effect};
use crate::view::{View, ViewError};

/// A rendered view a test reads and drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    root: View,
    effects: Vec<Effect>,
}

/// One button a user could press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Control<'a> {
    /// Its label.
    pub label: &'a str,
    /// What a press runs.
    pub action: &'a ActionRef,
}

/// Why [`Screen::apply`] failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyError {
    /// The outcome replaced regions this screen does not have.
    UnknownRegions(Vec<Key>),
    /// The screen broke a rule after the replacement.
    Invalid(ViewError),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownRegions(keys) => write!(f, "the screen has no regions {keys:?}"),
            Self::Invalid(err) => write!(f, "the screen is invalid after the action: {err}"),
        }
    }
}

impl std::error::Error for ApplyError {}

impl Screen {
    /// Render `root`.
    ///
    /// # Errors
    ///
    /// [`ViewError`] when the tree breaks a rule every renderer relies on.
    pub fn new(root: View) -> Result<Self, ViewError> {
        root.check()?;
        Ok(Self {
            root,
            effects: Vec::new(),
        })
    }

    /// The tree on screen.
    #[must_use]
    pub const fn view(&self) -> &View {
        &self.root
    }

    /// Every piece of text a user reads, in document order: headings, text,
    /// card titles, labels and empty states. A [`View::Raw`] contributes
    /// nothing; this screen cannot read markup.
    #[must_use]
    pub fn texts(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.root.walk(&mut |node| match node {
            View::Card {
                title: Some(title), ..
            } => out.push(title.as_str()),
            View::Heading { text, .. } | View::Text { text, .. } => out.push(text.as_str()),
            View::Button { label, .. } | View::Link { label, .. } => out.push(label.as_str()),
            View::Empty { title, body } => {
                out.push(title.as_str());
                out.push(body.as_str());
            }
            _ => {}
        });
        out
    }

    /// Whether some text on screen contains `needle`.
    #[must_use]
    pub fn shows(&self, needle: &str) -> bool {
        self.texts().iter().any(|t| t.contains(needle))
    }

    /// Fail the test unless `needle` shows.
    ///
    /// # Panics
    ///
    /// When no text on screen contains `needle`. The message holds the screen.
    #[track_caller]
    pub fn assert_visible(&self, needle: &str) {
        assert!(
            self.shows(needle),
            "expected {needle:?} on screen:\n{}",
            self.outline()
        );
    }

    /// Fail the test if `needle` shows.
    ///
    /// # Panics
    ///
    /// When some text on screen contains `needle`. The message holds the
    /// screen.
    #[track_caller]
    pub fn assert_absent(&self, needle: &str) {
        assert!(
            !self.shows(needle),
            "did not expect {needle:?} on screen:\n{}",
            self.outline()
        );
    }

    /// Every button a user could press now, in document order. A disabled
    /// button is not one.
    #[must_use]
    pub fn controls(&self) -> Vec<Control<'_>> {
        let mut out = Vec::new();
        self.root.walk(&mut |node| {
            if let View::Button {
                label,
                action,
                disabled: false,
                ..
            } = node
            {
                out.push(Control { label, action });
            }
        });
        out
    }

    /// The action of the one enabled button labelled `label`.
    ///
    /// # Panics
    ///
    /// When no enabled button, or more than one, has that label.
    #[track_caller]
    #[must_use]
    pub fn click(&self, label: &str) -> ActionRef {
        let matches: Vec<_> = self
            .controls()
            .into_iter()
            .filter(|c| c.label == label)
            .collect();
        match matches.as_slice() {
            [one] => one.action.clone(),
            [] => panic!("no enabled button labelled {label:?}:\n{}", self.outline()),
            _ => panic!(
                "{} buttons labelled {label:?}:\n{}",
                matches.len(),
                self.outline()
            ),
        }
    }

    /// The content of a region.
    #[must_use]
    pub fn region(&self, key: &Key) -> Option<&View> {
        self.root.region(key)
    }

    /// Apply an action's outcome, as a client would: replace each region,
    /// then record the effects.
    ///
    /// # Errors
    ///
    /// [`ApplyError`] when a region is missing or the result breaks a rule.
    /// The screen is left as it was.
    pub fn apply(&mut self, outcome: &ActionOutcome) -> Result<(), ApplyError> {
        outcome.check().map_err(ApplyError::Invalid)?;
        let mut next = self.root.clone();
        let missing = outcome.apply_to(&mut next);
        if !missing.is_empty() {
            return Err(ApplyError::UnknownRegions(missing));
        }
        next.check().map_err(ApplyError::Invalid)?;
        self.root = next;
        self.effects.extend(outcome.effects.iter().cloned());
        Ok(())
    }

    /// The effects applied outcomes asked for, oldest first.
    #[must_use]
    pub fn effects(&self) -> &[Effect] {
        &self.effects
    }

    /// The screen as an indented outline, one node per line. Assertion
    /// messages use it.
    #[must_use]
    pub fn outline(&self) -> String {
        let mut out = String::new();
        outline(&self.root, 0, &mut out);
        out
    }
}

fn outline(node: &View, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let line = match node {
        View::Region { key, .. } => format!("region {key}"),
        View::Stack { .. } => "stack".to_owned(),
        View::Row { .. } => "row".to_owned(),
        View::Card { title, .. } => format!("card {}", title.as_deref().unwrap_or("")),
        View::Heading { level, text } => format!("{level:?} {text:?}"),
        View::Text { text, tone } => format!("text {text:?} {tone:?}"),
        View::Button {
            label,
            variant,
            action,
            disabled,
        } => format!(
            "[{label}] {variant:?} -> {action}{}",
            if *disabled { " (disabled)" } else { "" }
        ),
        View::Link { label, href } => format!("link {label:?} -> {href}"),
        View::List { key, items } => format!("list {key} ({} items)", items.len()),
        View::Empty { title, .. } => format!("empty {title:?}"),
        View::Raw { html } => format!("raw ({} bytes, web only)", html.len()),
    };
    let _ = writeln!(out, "{pad}{line}");
    for child in node.children() {
        outline(child, depth + 1, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Space;
    use crate::view::{button, card, empty, region, stack, text};

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    fn act(name: &str) -> ActionRef {
        ActionRef::new(name).expect("test action")
    }

    fn screen() -> Screen {
        Screen::new(stack(
            Space::Md,
            [
                region(k("count"), text("2 open")),
                card()
                    .title("Today")
                    .child(button("Delete", act("delete")))
                    .footer(button("Archive", act("archive")).disabled(true))
                    .into(),
            ],
        ))
        .expect("valid screen")
    }

    #[test]
    fn reads_titles_text_and_labels() {
        let s = screen();
        assert_eq!(s.texts(), ["2 open", "Today", "Delete", "Archive"]);
        s.assert_visible("open");
        s.assert_absent("closed");
    }

    #[test]
    fn disabled_buttons_are_not_controls() {
        let s = screen();
        let labels: Vec<_> = s.controls().iter().map(|c| c.label).collect();
        assert_eq!(labels, ["Delete"]);
        assert_eq!(s.click("Delete"), act("delete"));
    }

    #[test]
    #[should_panic(expected = "no enabled button labelled \"Archive\"")]
    fn clicking_a_disabled_button_fails() {
        let _ = screen().click("Archive");
    }

    #[test]
    fn apply_replaces_regions_and_keeps_effects() {
        let mut s = screen();
        let outcome = ActionOutcome::new()
            .replace(k("count"), empty("Nothing open", "Add a task."))
            .effect(Effect::Navigate {
                path: "/done".into(),
            });
        assert_eq!(s.apply(&outcome), Ok(()));
        s.assert_visible("Nothing open");
        s.assert_absent("2 open");
        assert_eq!(
            s.effects(),
            [Effect::Navigate {
                path: "/done".into()
            }]
        );
    }

    #[test]
    fn apply_refuses_unknown_regions_and_leaves_the_screen() {
        let mut s = screen();
        let before = s.clone();
        let outcome = ActionOutcome::new().replace(k("nope"), text("x"));
        assert_eq!(
            s.apply(&outcome),
            Err(ApplyError::UnknownRegions(vec![k("nope")]))
        );
        assert_eq!(s, before);
    }

    #[test]
    fn apply_refuses_a_replacement_that_breaks_a_rule() {
        let mut s = screen();
        let outcome = ActionOutcome::new().replace(k("count"), region(k("count"), text("x")));
        assert_eq!(
            s.apply(&outcome),
            Err(ApplyError::Invalid(ViewError::DuplicateRegion(k("count"))))
        );
    }

    #[test]
    fn the_outline_names_every_node() {
        let outline = screen().outline();
        assert!(outline.contains("region count"), "{outline}");
        assert!(
            outline.contains("[Archive] Primary -> archive (disabled)"),
            "{outline}"
        );
    }
}
