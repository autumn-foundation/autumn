//! What the client does with an action's outcome.
//!
//! This is the client's half of the action protocol, kept apart from GPUI so
//! the tests run it on plain trees.

use std::collections::HashSet;

use autumn_view::{ActionOutcome, ActionRef, Effect, Key, Pending, View};

use crate::net::is_local_path;

/// What to do once an outcome is applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Next {
    /// The screen is up to date.
    Stay,
    /// The screen and the server disagree. Fetch the whole screen again.
    Refetch(String),
    /// Show the screen at this path.
    Navigate(String),
    /// Show the screen, then run the rest of the action.
    Resume(ActionRef),
    /// Show the screen, ask the user this, and run the rest on a yes.
    Ask(String, ActionRef),
    /// The server asked for something the client refuses. The screen is
    /// left as the replacements made it.
    Refuse(String),
}

/// Apply `outcome` to `screen` and say what comes next.
///
/// Every replacement is applied first. Then:
///
/// - The first [`Effect::Navigate`] wins, when its path is on the same app.
///   The server stops at its first effect, so a second one is not expected
///   and is ignored.
/// - A focus effect does not end here: see [`focus`].
/// - Otherwise a region key the screen lacks, or a screen that breaks a
///   [`View::check`] rule once patched, means a refetch.
/// - Otherwise a pending load carries on, and a pending question is asked.
#[must_use]
pub fn apply(outcome: &ActionOutcome, screen: &mut View) -> Next {
    let missing = outcome.apply_to(screen);
    if let Some(effect) = outcome.effects.first() {
        match effect {
            Effect::Navigate { path, .. } if is_local_path(path) => {
                return Next::Navigate(path.clone());
            }
            Effect::Navigate { path, .. } => {
                return Next::Refuse(format!("navigate to {path:?}: not a path on this app"));
            }
            Effect::Focus { .. } => {}
            other => return Next::Refuse(format!("unknown effect {other:?}")),
        }
    }
    if !missing.is_empty() {
        let keys: Vec<&str> = missing.iter().map(autumn_view::Key::as_str).collect();
        return Next::Refetch(format!("no region keyed {}", keys.join(", ")));
    }
    if let Err(err) = screen.check() {
        return Next::Refetch(format!("the patched screen is invalid: {err}"));
    }
    match &outcome.pending {
        None => Next::Stay,
        Some(Pending::Load { resume }) => Next::Resume(resume.clone()),
        Some(Pending::Confirm { question, resume }) => Next::Ask(question.clone(), resume.clone()),
        Some(other) => Next::Refuse(format!("unknown pending step {other:?}")),
    }
}

/// The form and the input `outcome` moves the focus to, when that is its
/// first effect.
#[must_use]
pub fn focus(outcome: &ActionOutcome) -> Option<(Key, Key)> {
    match outcome.effects.first() {
        Some(Effect::Focus { form, input }) => Some((form.clone(), input.clone())),
        _ => None,
    }
}

/// The action the form keyed `form` runs, with what its inputs hold now.
/// `None` when that form is not on screen.
#[must_use]
pub fn submission(screen: &View, form: &Key) -> Option<ActionRef> {
    screen.form(form)?.submission()?.ok()
}

/// The name of the control that stops a submit of the form keyed `form`: see
/// [`View::missing`].
#[must_use]
pub fn missing(screen: &View, form: &Key) -> Option<Key> {
    let (name, _) = screen.form(form)?.missing()?.control()?;
    Some(name.clone())
}

/// Whether Enter in an input submits the form keyed `form`. As in a browser,
/// it presses the first submit button, so a disabled one stops it.
#[must_use]
pub fn enter_submits(screen: &View, form: &Key) -> bool {
    let mut first = None;
    if let Some(form) = screen.form(form) {
        form.walk(&mut |node| {
            if let View::Submit { disabled, .. } = node {
                first.get_or_insert(!disabled);
            }
        });
    }
    first == Some(true)
}

/// What `screen` runs by itself: the seconds between two runs, and the action.
#[must_use]
pub fn refreshes(screen: &View) -> Vec<(u16, ActionRef)> {
    let mut found = Vec::new();
    screen.walk(&mut |node| {
        if let View::Refresh { seconds, action } = node {
            found.push((*seconds, action.clone()));
        }
    });
    found
}

/// The details that stay open once `outcome` is applied and `screen` is what
/// it left. As in a browser, new content starts closed.
pub fn keep_open(open: &mut HashSet<Key>, outcome: &ActionOutcome, screen: &View) {
    let mut kept = HashSet::new();
    screen.walk(&mut |node| {
        if let View::Details { key, .. } = node {
            kept.insert(key);
        }
    });
    for replaced in &outcome.replaced {
        replaced.view.walk(&mut |node| {
            if let View::Details { key, .. } = node {
                kept.remove(key);
            }
        });
    }
    open.retain(|key| kept.contains(key));
}

/// Every control of `screen`, with the key of its form.
#[must_use]
pub fn inputs(screen: &View) -> Vec<(&Key, &View)> {
    let mut found = Vec::new();
    screen.walk(&mut |node| {
        if let View::Form { key, child, .. } = node {
            child.walk(&mut |node| {
                if node.control().is_some() {
                    found.push((key, node));
                }
            });
        }
    });
    found
}

#[cfg(test)]
mod tests {
    use autumn_view::{Space, details, form, input, list, refresh, region, stack, submit, text};

    use super::*;

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    fn screen() -> View {
        stack(
            Space::Md,
            [
                region(k("count"), text("2 open")),
                region(k("tasks"), text("…")),
            ],
        )
    }

    #[test]
    fn a_screen_lists_what_it_runs_by_itself() {
        let count = ActionRef::new("count").expect("a name");
        assert!(refreshes(&screen()).is_empty());
        let view = stack(Space::Md, [screen(), refresh(2, count.clone())]);
        assert_eq!(refreshes(&view), [(2, count)]);
    }

    #[test]
    fn details_stay_open_unless_an_outcome_replaces_or_drops_them() {
        let one = |key: &str| details(k(key), "Why", text("no relay"));
        let mut view = stack(
            Space::Md,
            [
                region(k("a"), one("first")),
                region(k("b"), one("second")),
                region(k("c"), one("third")),
            ],
        );
        let mut open: HashSet<Key> = ["first", "second", "third"].map(k).into();
        let outcome = ActionOutcome::new()
            .replace(k("b"), one("second"))
            .replace(k("c"), text("gone"));
        assert_eq!(apply(&outcome, &mut view), Next::Stay);
        keep_open(&mut open, &outcome, &view);
        assert_eq!(open, [k("first")].into());
    }

    #[test]
    fn replacements_apply_and_the_screen_stays() {
        let mut view = screen();
        let outcome = ActionOutcome::new()
            .replace(k("count"), text("1 open"))
            .replace(k("tasks"), text("one task"));
        assert_eq!(apply(&outcome, &mut view), Next::Stay);
        assert_eq!(view.region(&k("count")), Some(&text("1 open")));
        assert_eq!(view.region(&k("tasks")), Some(&text("one task")));
    }

    #[test]
    fn an_empty_outcome_changes_nothing() {
        let mut view = screen();
        assert_eq!(apply(&ActionOutcome::new(), &mut view), Next::Stay);
        assert_eq!(view, screen());
    }

    #[test]
    fn a_missing_region_asks_for_a_refetch_after_applying_the_rest() {
        let mut view = screen();
        let outcome = ActionOutcome::new()
            .replace(k("count"), text("0 open"))
            .replace(k("gone"), text("x"));
        assert_eq!(
            apply(&outcome, &mut view),
            Next::Refetch("no region keyed gone".into())
        );
        assert_eq!(view.region(&k("count")), Some(&text("0 open")));
    }

    #[test]
    fn a_patch_that_breaks_the_screen_asks_for_a_refetch() {
        // The new tree brings a second list keyed like one already on screen.
        let mut view = stack(Space::Md, [region(k("a"), text("x")), list(k("tasks"), [])]);
        let outcome = ActionOutcome::new().replace(k("a"), list(k("tasks"), []));
        assert!(matches!(apply(&outcome, &mut view), Next::Refetch(_)));
    }

    #[test]
    fn navigate_wins_and_only_local_paths_are_followed() {
        let mut view = screen();
        let outcome = ActionOutcome::new()
            .replace(k("count"), text("0 open"))
            .effect(Effect::navigate("/done"))
            .effect(Effect::navigate("/other"));
        assert_eq!(apply(&outcome, &mut view), Next::Navigate("/done".into()));

        for path in ["https://evil.test/", "//evil.test", "done", "/a\\b"] {
            let outcome = ActionOutcome::new().effect(Effect::navigate(path));
            assert!(
                matches!(apply(&outcome, &mut screen()), Next::Refuse(_)),
                "{path:?}"
            );
        }
    }

    fn action(name: &str) -> ActionRef {
        ActionRef::new(name).expect("test action")
    }

    fn new_task(value: &str, disabled: bool) -> View {
        form(
            k("new"),
            action("add"),
            stack(
                Space::Sm,
                [
                    input(k("title"), "Title").value(value).into(),
                    submit("Add").disabled(disabled).into(),
                ],
            ),
        )
    }

    #[test]
    fn a_pending_load_carries_on_unless_the_screen_disagrees() {
        let loading = ActionOutcome::new()
            .replace(k("tasks"), text("Loading…"))
            .load(action("rest"));
        assert_eq!(apply(&loading, &mut screen()), Next::Resume(action("rest")));
        let missing = loading.replace(k("gone"), text("x"));
        assert!(matches!(apply(&missing, &mut screen()), Next::Refetch(_)));
    }

    #[test]
    fn a_question_is_asked_before_the_rest_runs() {
        let asks = ActionOutcome::new()
            .replace(k("tasks"), text("2 picked"))
            .confirm("Delete 2?", action("rest"));
        let next = apply(&asks, &mut screen());
        assert_eq!(next, Next::Ask("Delete 2?".to_owned(), action("rest")));
        // A screen that no longer fits is fetched again, and nothing runs.
        let missing = asks.replace(k("gone"), text("x"));
        assert!(matches!(apply(&missing, &mut screen()), Next::Refetch(_)));
    }

    #[test]
    fn a_focus_effect_names_its_input_and_the_screen_stays() {
        let outcome = ActionOutcome::new()
            .replace(k("tasks"), new_task("", false))
            .effect(Effect::Focus {
                form: k("new"),
                input: k("title"),
            });
        assert_eq!(apply(&outcome, &mut screen()), Next::Stay);
        assert_eq!(focus(&outcome), Some((k("new"), k("title"))));
        assert_eq!(focus(&ActionOutcome::new()), None);
    }

    #[test]
    fn a_form_sends_what_its_inputs_hold() {
        let mut view = region(k("r"), new_task("a", false));
        assert_eq!(inputs(&view).len(), 1);
        assert!(view.fill(&k("new"), &k("title"), "typed"));
        let sent = submission(&view, &k("new")).expect("sent");
        assert_eq!(sent.get("title"), Some("typed"));
        assert_eq!(submission(&view, &k("other")), None);
    }

    #[test]
    fn a_required_control_with_nothing_in_it_stops_its_own_form() {
        let title = input(k("title"), "Title").required(true).into();
        let one = form(
            k("new"),
            action("add"),
            stack(Space::Sm, [title, submit("Add").into()]),
        );
        let mut view = stack(Space::Md, [region(k("r"), one), screen()]);
        assert_eq!(missing(&view, &k("new")), Some(k("title")));
        assert_eq!(missing(&view, &k("other")), None);
        assert!(view.fill(&k("new"), &k("title"), "x"));
        assert_eq!(missing(&view, &k("new")), None);
    }

    #[test]
    fn a_disabled_first_submit_stops_enter_but_not_a_click_on_the_second() {
        assert!(enter_submits(&new_task("a", false), &k("new")));
        assert!(!enter_submits(&new_task("a", false), &k("other")));

        let two = form(
            k("new"),
            ActionRef::new("add").expect("action"),
            stack(
                Space::Sm,
                [submit("Draft").disabled(true).into(), submit("Add").into()],
            ),
        );
        assert!(!enter_submits(&two, &k("new")));
        assert!(submission(&two, &k("new")).is_some());
    }
}
