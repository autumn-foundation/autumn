//! What the client does with an action's outcome.
//!
//! This is the client's half of the action protocol, kept apart from GPUI so
//! the tests run it on plain trees.

use autumn_view::{ActionOutcome, Effect, View};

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
/// - Otherwise a region key the screen lacks, or a screen that breaks a
///   [`View::check`] rule once patched, means a refetch.
#[must_use]
pub fn apply(outcome: &ActionOutcome, screen: &mut View) -> Next {
    let missing = outcome.apply_to(screen);
    if let Some(effect) = outcome.effects.first() {
        return match effect {
            Effect::Navigate { path } if is_local_path(path) => Next::Navigate(path.clone()),
            Effect::Navigate { path } => {
                Next::Refuse(format!("navigate to {path:?}: not a path on this app"))
            }
            other => Next::Refuse(format!("unknown effect {other:?}")),
        };
    }
    if !missing.is_empty() {
        let keys: Vec<&str> = missing.iter().map(autumn_view::Key::as_str).collect();
        return Next::Refetch(format!("no region keyed {}", keys.join(", ")));
    }
    if let Err(err) = screen.check() {
        return Next::Refetch(format!("the patched screen is invalid: {err}"));
    }
    Next::Stay
}

#[cfg(test)]
mod tests {
    use autumn_view::{Key, Space, list, region, stack, text};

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
            .effect(Effect::Navigate {
                path: "/done".into(),
            })
            .effect(Effect::Navigate {
                path: "/other".into(),
            });
        assert_eq!(apply(&outcome, &mut view), Next::Navigate("/done".into()));

        for path in ["https://evil.test/", "//evil.test", "done", "/a\\b"] {
            let outcome = ActionOutcome::new().effect(Effect::Navigate { path: path.into() });
            assert!(
                matches!(apply(&outcome, &mut screen()), Next::Refuse(_)),
                "{path:?}"
            );
        }
    }
}
