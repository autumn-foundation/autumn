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
use crate::outcome::{ActionOutcome, Effect, Pending};
use crate::token::Variant;
use crate::view::{Column, Format, Sort, TableRow, View, ViewError, accessible_name, sent_picks};

/// A rendered view a test reads and drives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Screen {
    root: View,
    effects: Vec<Effect>,
    pending: Option<Pending>,
}

/// One button a user could press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Control<'a> {
    /// Its label.
    pub label: &'a str,
    /// What it acts on, when the label does not say.
    pub about: Option<&'a str>,
    /// What a press runs. For a submit button, the form's action with the
    /// text its inputs hold now.
    pub action: ActionRef,
    /// The label of what a user must fill in first: see [`View::missing`].
    /// While there is one, a press runs nothing. `None` for a button that is
    /// not a submit button.
    pub missing: Option<&'a str>,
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
            pending: None,
        })
    }

    /// The tree on screen.
    #[must_use]
    pub const fn view(&self) -> &View {
        &self.root
    }

    /// Every piece of text a user can read, in document order: headings, text,
    /// card titles and notes, labels, column headers, figures, empty states,
    /// an input's label, hint, error and text, a select's label, error and
    /// chosen option, and a checkbox's label. A password's text does not
    /// count. What [`View::Details`] hold
    /// counts too: a user can open them. A [`View::Raw`] contributes nothing;
    /// this screen cannot read markup.
    #[must_use]
    pub fn texts(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.root.walk(&mut |node| match node {
            View::Card { title, note, .. } => {
                out.extend(title.as_deref());
                out.extend(note.as_deref());
            }
            View::Details { summary, .. } => out.push(summary.as_str()),
            View::Heading { text, .. } | View::Text { text, .. } => out.push(text.as_str()),
            View::Button { label, .. } | View::Submit { label, .. } | View::Link { label, .. } => {
                out.push(label.as_str());
            }
            View::Input {
                label,
                format,
                value,
                hint,
                error,
                ..
            } => {
                out.push(label.as_str());
                out.extend(hint.as_deref());
                out.extend(error.as_deref());
                if *format != Format::Password {
                    out.push(value.as_str());
                }
            }
            View::Select {
                label,
                options,
                value,
                error,
                ..
            } => {
                out.push(label.as_str());
                out.extend(error.as_deref());
                let chosen = options.iter().find(|option| option.value == *value);
                out.extend(chosen.map(|option| option.label.as_str()));
            }
            View::Checkbox { label, .. } => out.push(label.as_str()),
            View::Table {
                columns,
                rows,
                empty,
                ..
            } => {
                out.extend(columns.iter().map(|column| column.label.as_str()));
                if rows.is_empty() {
                    out.push(empty.as_str());
                }
            }
            View::Stat { label, value } => {
                out.push(label.as_str());
                out.push(value.as_str());
            }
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

    /// Every button a user could press now, in document order, submit buttons
    /// too. A disabled button is not one.
    #[must_use]
    pub fn controls(&self) -> Vec<Control<'_>> {
        let mut out = Vec::new();
        controls(&self.root, None, &mut out);
        out
    }

    /// Type `text` into the one input labelled `label`, in place of what it
    /// held.
    ///
    /// # Panics
    ///
    /// When no input, or more than one, has that label, or `text` is over
    /// [`Format::max_len`], where a client stops taking keys.
    #[track_caller]
    pub fn fill(&mut self, label: &str, text: &str) {
        self.set("input", label, |node| match node {
            View::Input { format, .. } => {
                assert!(
                    text.encode_utf16().count() <= format.max_len(),
                    "the text for {label:?} is longer than an input takes"
                );
                Some(text.to_owned())
            }
            _ => None,
        });
    }

    /// Choose the option that reads `option` in the one select labelled
    /// `label`.
    ///
    /// # Panics
    ///
    /// When no select, or more than one, has that label, or it does not have
    /// exactly one such option.
    #[track_caller]
    pub fn choose(&mut self, label: &str, option: &str) {
        self.set("select", label, |node| match node {
            View::Select { options, .. } => {
                let mut named = options.iter().filter(|choice| choice.label == option);
                match (named.next(), named.next()) {
                    (Some(one), None) => Some(one.value.clone()),
                    _ => panic!("the select {label:?} needs one option {option:?}: {options:?}"),
                }
            }
            _ => None,
        });
    }

    /// Check or uncheck the one checkbox labelled `label`.
    ///
    /// # Panics
    ///
    /// When no checkbox, or more than one, has that label.
    #[track_caller]
    pub fn check(&mut self, label: &str, checked: bool) {
        self.set("checkbox", label, |node| {
            matches!(node, View::Checkbox { .. }).then(|| checked.to_string())
        });
    }

    /// Pick the one table row whose checkbox is labelled `label`, or take the
    /// pick back.
    ///
    /// # Panics
    ///
    /// When no row, or more than one, has such a checkbox.
    #[track_caller]
    pub fn pick(&mut self, label: &str, picked: bool) {
        let mut matches = Vec::new();
        inputs(&self.root, None, &mut |form, node| {
            if let View::Table {
                picks: Some(picks),
                rows,
                ..
            } = node
            {
                let named = rows
                    .iter()
                    .filter(|row| row.pick.as_ref().is_some_and(|pick| pick.label == label));
                matches
                    .extend(named.map(|row| (form.clone(), picks.name.clone(), row.key.clone())));
            }
        });
        match matches.as_slice() {
            [(form, name, row)] => {
                self.root.pick(form, name, row, picked);
            }
            [] => panic!("no row to pick labelled {label:?}:\n{}", self.outline()),
            _ => panic!(
                "{} rows to pick are labelled {label:?}:\n{}",
                matches.len(),
                self.outline()
            ),
        }
    }

    /// Where the one link labelled `label` leads. The header of a column the
    /// user sorts by is a link too.
    ///
    /// # Panics
    ///
    /// When no link, or more than one, has that label.
    #[track_caller]
    #[must_use]
    pub fn href(&self, label: &str) -> &str {
        let mut matches = Vec::new();
        self.root.walk(&mut |node| match node {
            View::Link {
                label: own, href, ..
            } if own == label => matches.push(href.as_str()),
            View::Table { columns, .. } => matches.extend(
                columns
                    .iter()
                    .filter(|column| column.label == label)
                    .filter_map(|column| column.sort.as_ref())
                    .map(|sort| sort.href.as_str()),
            ),
            _ => {}
        });
        match matches.as_slice() {
            [one] => one,
            [] => panic!("no link labelled {label:?}:\n{}", self.outline()),
            _ => panic!(
                "{} links are labelled {label:?}:\n{}",
                matches.len(),
                self.outline()
            ),
        }
    }

    /// Set the one control labelled `label` that `text` gives a value for.
    #[track_caller]
    fn set(&mut self, kind: &str, label: &str, text: impl Fn(&View) -> Option<String>) {
        let mut matches = Vec::new();
        inputs(&self.root, None, &mut |form, node| {
            if let Some((name, own)) = node.control()
                && own == label
                && let Some(text) = text(node)
            {
                matches.push((form.clone(), name.clone(), text));
            }
        });
        match matches.as_slice() {
            [(form, name, text)] => {
                self.root.fill(form, name, text);
            }
            [] => panic!("no {kind} labelled {label:?}:\n{}", self.outline()),
            _ => panic!(
                "{} of {kind} are labelled {label:?}:\n{}",
                matches.len(),
                self.outline()
            ),
        }
    }

    /// The action of the one enabled button labelled `label`, or whose
    /// [`accessible_name`] is `label`. For a submit button, the form's action
    /// with the text its inputs hold now.
    ///
    /// # Panics
    ///
    /// When no enabled button, or more than one, has that label, or a client
    /// would stop the submit at an empty required control. To test what the
    /// app does with such an action, build it with [`View::submission`].
    #[track_caller]
    #[must_use]
    pub fn click(&self, label: &str) -> ActionRef {
        let matches: Vec<_> = self
            .controls()
            .into_iter()
            .filter(|c| c.label == label || accessible_name(c.label, c.about) == label)
            .collect();
        match matches.as_slice() {
            [one] => {
                if let Some(missing) = one.missing {
                    panic!("{missing:?} is required and empty:\n{}", self.outline());
                }
                one.action.clone()
            }
            [] => panic!("no enabled button labelled {label:?}:\n{}", self.outline()),
            _ => panic!(
                "{} buttons labelled {label:?}:\n{}",
                matches.len(),
                self.outline()
            ),
        }
    }

    /// The actions a client runs by itself from this screen, in document
    /// order: see [`View::Refresh`]. A test runs one and applies its outcome
    /// to stand for one interval that passed.
    #[must_use]
    pub fn refreshes(&self) -> Vec<&ActionRef> {
        let mut out = Vec::new();
        self.root.walk(&mut |node| {
            if let View::Refresh { action, .. } = node {
                out.push(action);
            }
        });
        out
    }

    /// The content of a region.
    #[must_use]
    pub fn region(&self, key: &Key) -> Option<&View> {
        self.root.region(key)
    }

    /// Apply an action's outcome, as a client would: replace each region,
    /// then record the effects and what is pending. Text typed into a form
    /// lasts unless the outcome replaces a region around it.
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
        self.pending.clone_from(&outcome.pending);
        Ok(())
    }

    /// The step the last applied outcome stopped at, if any.
    #[must_use]
    pub const fn pending(&self) -> Option<&Pending> {
        self.pending.as_ref()
    }

    /// What the last applied outcome asks the user, if anything: see
    /// [`Pending::Confirm`]. [`Self::resume`] says yes and [`Self::decline`]
    /// says no.
    #[must_use]
    pub fn asks(&self) -> Option<&str> {
        match &self.pending {
            Some(Pending::Confirm { question, .. }) => Some(question),
            _ => None,
        }
    }

    /// Say no to the question. The rest of the action does not run.
    ///
    /// # Panics
    ///
    /// When nothing is asked.
    #[track_caller]
    pub fn decline(&mut self) {
        assert!(
            self.asks().is_some(),
            "nothing is asked:\n{}",
            self.outline()
        );
        self.pending = None;
    }

    /// Complete the pending step, as a client does, and take the action that
    /// carries on. The test runs it and applies its outcome. For a question,
    /// this says yes.
    ///
    /// # Panics
    ///
    /// When nothing is pending.
    #[track_caller]
    #[must_use]
    pub fn resume(&mut self) -> ActionRef {
        let Some(pending) = self.pending.take() else {
            panic!("nothing is pending:\n{}", self.outline());
        };
        pending.resume().clone()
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

/// Collect the enabled buttons under `node`. `form` is the form around it.
fn controls<'a>(node: &'a View, form: Option<&'a View>, out: &mut Vec<Control<'a>>) {
    let form = if matches!(node, View::Form { .. }) {
        Some(node)
    } else {
        form
    };
    match node {
        View::Button {
            label,
            about,
            action,
            disabled: false,
            ..
        } => out.push(Control {
            label,
            about: about.as_deref(),
            action: action.clone(),
            missing: None,
        }),
        View::Submit {
            label,
            disabled: false,
            ..
        } => {
            // A checked tree has a form around every submit button, and that
            // form always encodes.
            if let Some(Ok(action)) = form.and_then(View::submission) {
                out.push(Control {
                    label,
                    about: None,
                    action,
                    missing: form
                        .and_then(View::missing)
                        .and_then(View::control)
                        .map(|(_, label)| label),
                });
            }
        }
        _ => {}
    }
    for child in node.children() {
        controls(child, form, out);
    }
}

/// Visit every node under `node` that is in a form, with the form's key.
fn inputs<'a>(node: &'a View, form: Option<&'a Key>, visit: &mut impl FnMut(&Key, &'a View)) {
    let form = match node {
        View::Form { key, .. } => Some(key),
        _ => form,
    };
    if let Some(form) = form {
        visit(form, node);
    }
    for child in node.children() {
        inputs(child, form, visit);
    }
}

/// Whether a control is required, for the outline.
const fn need(required: bool) -> &'static str {
    if required { " (required)" } else { "" }
}

/// The button a link looks like, for the outline.
fn look(variant: Option<Variant>) -> String {
    variant.map_or_else(String::new, |variant| format!(" {variant:?}"))
}

/// A table with its headers and its picked rows, for the outline.
fn table_line(key: &Key, columns: &[Column], rows: &[TableRow]) -> String {
    let headers = columns.iter().map(|column| match &column.sort {
        None => format!("{:?}", column.label),
        Some(Sort { href, order: None }) => format!("{:?} -> {href}", column.label),
        Some(Sort {
            href,
            order: Some(order),
        }) => format!("{:?} {order:?} -> {href}", column.label),
    });
    let headers = headers.collect::<Vec<_>>().join(", ");
    let picked = sent_picks(rows).map(|keys| format!(", picked {keys}"));
    let picked = picked.unwrap_or_default();
    format!("table {key} [{headers}] ({} rows{picked})", rows.len())
}

/// A control's error, for the outline.
fn fault(error: Option<&str>) -> String {
    error.map_or_else(String::new, |error| format!(" (error: {error:?})"))
}

fn outline(node: &View, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let line = match node {
        View::Region { key, .. } => format!("region {key}"),
        View::Stack { .. } => "stack".to_owned(),
        View::Row { .. } => "row".to_owned(),
        View::Card { title, note, .. } => {
            let remark = note.as_ref().map(|note| format!(" ({note})"));
            format!(
                "card {}{}",
                title.as_deref().unwrap_or(""),
                remark.unwrap_or_default()
            )
        }
        View::Heading { level, text } => format!("{level:?} {text:?}"),
        View::Text { text, tone } => format!("text {text:?} {tone:?}"),
        View::Button {
            label,
            about,
            variant,
            action,
            disabled,
        } => format!(
            "[{}] {variant:?} -> {action}{}",
            accessible_name(label, about.as_deref()),
            if *disabled { " (disabled)" } else { "" }
        ),
        View::Form { key, action, .. } => format!("form {key} -> {action}"),
        View::Input {
            name,
            label,
            format,
            value,
            required,
            error,
            ..
        } => {
            let kind = match format {
                Format::Line => String::new(),
                other => format!(" {other:?}"),
            };
            let value = match format {
                Format::Password if !value.is_empty() => "(hidden)".to_owned(),
                _ => format!("{value:?}"),
            };
            format!(
                "input{kind} {name} {label:?}{} = {value}{}",
                need(*required),
                fault(error.as_deref())
            )
        }
        View::Select {
            name,
            label,
            options,
            value,
            required,
            error,
        } => format!(
            "select {name} {label:?}{} = {value:?} of {} options{}",
            need(*required),
            options.len(),
            fault(error.as_deref())
        ),
        View::Checkbox {
            name,
            label,
            checked,
        } => format!(
            "checkbox {name} {label:?} [{}]",
            if *checked { "x" } else { " " }
        ),
        View::Submit {
            label,
            variant,
            disabled,
        } => format!(
            "[{label}] {variant:?} submit{}",
            if *disabled { " (disabled)" } else { "" }
        ),
        View::Link {
            label,
            href,
            variant,
        } => format!("link {label:?}{} -> {href}", look(*variant)),
        View::List { key, items } => format!("list {key} ({} items)", items.len()),
        View::Table {
            key, columns, rows, ..
        } => table_line(key, columns, rows),
        View::Stat { label, value } => format!("stat {label:?} = {value:?}"),
        View::Details { key, summary, .. } => format!("details {key} {summary:?}"),
        View::Refresh { seconds, action } => format!("refresh every {seconds} s -> {action}"),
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
    use crate::view::{
        MAX_INPUT_LEN, button, card, empty, form, input, region, row, stack, submit, text,
    };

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
    fn details_are_read_and_a_repeated_label_is_told_apart() {
        let job = |id: &str, name: &str| {
            row(
                Space::Sm,
                [
                    crate::details(k(id), "refused", text(format!("{name}: no relay"))),
                    button("Retry", act(id)).about(name).into(),
                ],
            )
        };
        let screen = Screen::new(
            card()
                .title("Failed")
                .note("2 total")
                .child(job("a", "mail"))
                .child(job("b", "bill"))
                .into(),
        )
        .expect("valid");
        for shown in ["2 total", "refused", "bill: no relay"] {
            screen.assert_visible(shown);
        }
        assert_eq!(screen.click("Retry: bill").name(), "b");
        let outline = screen.outline();
        for line in ["card Failed (2 total)", "[Retry: mail]", "details a"] {
            assert!(outline.contains(line), "{outline}");
        }
    }

    #[test]
    fn a_refresh_is_listed_until_a_region_drops_it() {
        let every = || crate::refresh(2, act("count"));
        let live = |n: &str| stack(Space::None, [text(n), every()]);
        let mut screen = Screen::new(region(k("count"), live("1"))).expect("valid");
        assert_eq!(screen.refreshes(), [&act("count")]);
        assert!(screen.controls().is_empty(), "nobody presses it");
        let next = |view| ActionOutcome::new().replace(k("count"), view);
        screen.apply(&next(live("2"))).expect("applies");
        screen.assert_visible("2");
        assert_eq!(screen.refreshes().len(), 1);
        screen.apply(&next(text("done"))).expect("applies");
        assert!(screen.refreshes().is_empty());
    }

    #[test]
    fn a_table_and_a_figure_are_read_and_their_buttons_clicked() {
        let rows = |n: usize| {
            (0..n).map(|i| {
                crate::table_row(
                    k(&i.to_string()),
                    [
                        text(format!("job {i}")),
                        button("Retry", act("retry")).into(),
                    ],
                )
            })
        };
        let make = |n: usize| {
            Screen::new(stack(
                Space::Md,
                [
                    crate::stat("Failed", n.to_string()),
                    crate::table(k("failed"), ["Job", "Actions"], rows(n), "No jobs."),
                ],
            ))
            .expect("valid")
        };

        let full = make(1);
        assert_eq!(
            full.texts(),
            ["Failed", "1", "Job", "Actions", "job 0", "Retry"]
        );
        assert_eq!(full.click("Retry"), act("retry"));
        let none = make(0);
        none.assert_visible("No jobs.");
        none.assert_absent("Retry");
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
            .effect(Effect::navigate("/done"));
        assert_eq!(s.apply(&outcome), Ok(()));
        s.assert_visible("Nothing open");
        s.assert_absent("2 open");
        assert_eq!(s.effects(), [Effect::navigate("/done")]);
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

    fn form_screen() -> Screen {
        let new_task = |key: &str, label: &str, add: &str| {
            let title = input(k("title"), label).value("draft").error("Too short");
            region(
                k(key),
                form(
                    k(key),
                    act("add"),
                    stack(Space::Sm, [title.into(), submit(add).into()]),
                ),
            )
        };
        Screen::new(stack(
            Space::Md,
            [
                new_task("a", "First", "Add first"),
                new_task("b", "Second", "Add second"),
            ],
        ))
        .expect("valid screen")
    }

    #[test]
    fn a_submit_sends_what_its_own_form_holds() {
        let mut s = form_screen();
        s.assert_visible("Too short");
        s.assert_visible("draft");
        s.fill("First", "Water the plants");
        let action = s.click("Add first");
        assert_eq!(action.name(), "add");
        assert_eq!(action.get("title"), Some("Water the plants"));
        assert_eq!(s.click("Add second").get("title"), Some("draft"));
        assert!(s.outline().contains("input title \"First\""));
    }

    #[test]
    fn typed_text_lasts_until_its_region_is_replaced() {
        let mut s = form_screen();
        s.fill("First", "one");
        s.fill("Second", "two");
        let outcome = ActionOutcome::new().replace(k("a"), text("Added"));
        assert_eq!(s.apply(&outcome), Ok(()));
        s.assert_absent("one");
        assert_eq!(s.click("Add second").get("title"), Some("two"));
    }

    #[test]
    fn a_disabled_submit_is_not_a_control() {
        let s = Screen::new(form(k("f"), act("add"), submit("Add").disabled(true)))
            .expect("valid screen");
        assert!(s.controls().is_empty());
    }

    #[test]
    #[should_panic(expected = "no input labelled \"Third\"")]
    fn filling_an_unknown_input_fails() {
        form_screen().fill("Third", "x");
    }

    #[test]
    #[should_panic(expected = "longer than an input takes")]
    fn filling_past_the_limit_fails() {
        form_screen().fill("First", &"x".repeat(MAX_INPUT_LEN + 1));
    }

    #[test]
    fn a_pending_load_resumes_once_and_a_finished_outcome_clears_it() {
        let mut s = screen();
        assert_eq!(s.pending(), None);
        let loading = ActionOutcome::new()
            .replace(k("count"), text("Counting…"))
            .load(act("count"));
        assert_eq!(s.apply(&loading), Ok(()));
        s.assert_visible("Counting…");
        assert_eq!(s.resume(), act("count"));
        assert_eq!(s.pending(), None);

        assert_eq!(s.apply(&loading), Ok(()));
        let done = ActionOutcome::new().replace(k("count"), text("2 open"));
        assert_eq!(s.apply(&done), Ok(()));
        assert_eq!(s.pending(), None);
    }

    #[test]
    #[should_panic(expected = "nothing is pending")]
    fn resuming_with_nothing_pending_fails() {
        let _ = screen().resume();
    }
}
