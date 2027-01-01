//! What running an action returns.
//!
//! An action never patches a page or a widget. It names the regions whose
//! content changed and gives their new trees, and it reports what it wants
//! the client to do next as [`Effect`]s, which the client performs. This is
//! the contract Constela uses for generated UI: the server decides, the
//! client acts, and nothing in between guesses.

use crate::action::ActionRef;
use crate::key::Key;
use crate::view::{View, ViewError, is_blank, is_navigable};

/// The result of one action.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(rename_all = "camelCase")
)]
pub struct ActionOutcome {
    /// Each region whose content changed, with what it shows now. On the web
    /// each becomes an htmx out-of-band swap; a native client replaces the
    /// subtree under the key.
    pub replaced: Vec<Replaced>,
    /// What the client is asked to do, in order.
    pub effects: Vec<Effect>,
    /// The step the action stopped at, if it is not finished. The client
    /// completes it and runs the rest of the action.
    #[cfg_attr(
        feature = "wire",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub pending: Option<Pending>,
}

/// A step an action stopped at until the client completes it.
///
/// It carries the rest of the action as an [`ActionRef`]. The client runs
/// that as it runs any other action, so the server keeps no suspended state,
/// and the handler decodes and authorizes it again.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(tag = "kind", rename_all = "camelCase")
)]
pub enum Pending {
    /// Show the replaced regions, then run `resume` at once. The action has
    /// slow work left, and the regions say so in the meantime.
    Load {
        /// The rest of the action.
        resume: ActionRef,
    },
    /// Ask the user `question`, and run `resume` only when the answer is yes.
    ///
    /// The app writes the question, so it can say what the rest does and to
    /// how many records. It protects a user from a slip, not the app from a
    /// client: a client can post `resume` with no question.
    Confirm {
        /// What the user says yes or no to.
        question: String,
        /// The rest of the action.
        resume: ActionRef,
    },
}

impl Pending {
    /// The action the client runs once the step is complete.
    #[must_use]
    pub const fn resume(&self) -> &ActionRef {
        match self {
            Self::Load { resume } | Self::Confirm { resume, .. } => resume,
        }
    }
}

/// One replaced region.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "wire", derive(serde::Serialize, serde::Deserialize))]
pub struct Replaced {
    /// The region's key.
    pub key: Key,
    /// What the region shows now.
    pub view: View,
}

/// Something the server asks the client to do. The server never does it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
#[cfg_attr(
    feature = "wire",
    derive(serde::Serialize, serde::Deserialize),
    serde(tag = "kind", rename_all = "camelCase")
)]
pub enum Effect {
    /// Show another screen of the same app.
    Navigate {
        /// A path on the same app, starting with `/`.
        path: String,
        /// What to tell the user on that screen, such as "Saved.".
        ///
        /// A native client shows it above the screen. On the web the next
        /// page is a new request, so the app keeps
        /// [`ActionOutcome::message`] in its session until then.
        #[cfg_attr(
            feature = "wire",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        message: Option<String>,
    },
    /// Put the keyboard focus in an input that a replaced region shows: the
    /// one to correct, or the next one to fill in.
    Focus {
        /// The form.
        form: Key,
        /// The name of its input.
        input: Key,
    },
}

impl Effect {
    /// Show the screen at `path`.
    #[must_use]
    pub fn navigate(path: impl Into<String>) -> Self {
        Self::Navigate {
            path: path.into(),
            message: None,
        }
    }

    /// Show the screen at `path`, and tell the user `message` there.
    #[must_use]
    pub fn navigate_with(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Navigate {
            path: path.into(),
            message: Some(message.into()),
        }
    }
}

impl ActionOutcome {
    /// An outcome that changes nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace what the region keyed `key` shows.
    #[must_use]
    pub fn replace(mut self, key: Key, view: impl Into<View>) -> Self {
        self.replaced.push(Replaced {
            key,
            view: view.into(),
        });
        self
    }

    /// Ask the client to do something.
    #[must_use]
    pub fn effect(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }

    /// Stop here with slow work left. The client shows the replaced regions,
    /// then runs `resume`. See [`Pending::Load`].
    #[must_use]
    pub fn load(mut self, resume: ActionRef) -> Self {
        self.pending = Some(Pending::Load { resume });
        self
    }

    /// Stop here until the user says yes to `question`. The client shows the
    /// replaced regions, asks, and runs `resume` on a yes. See
    /// [`Pending::Confirm`].
    #[must_use]
    pub fn confirm(mut self, question: impl Into<String>, resume: ActionRef) -> Self {
        self.pending = Some(Pending::Confirm {
            question: question.into(),
            resume,
        });
        self
    }

    /// What to tell the user on the next screen: the message of a navigate
    /// that is the first effect, the only one a client performs.
    ///
    /// A web handler puts it where the next page finds it, such as
    /// autumn-web's `Flash`.
    #[must_use]
    pub fn message(&self) -> Option<&str> {
        match self.effects.first() {
            Some(Effect::Navigate { message, .. }) => message.as_deref(),
            _ => None,
        }
    }

    /// Check every replaced view by [`View::check`] and every effect's own
    /// rule: a navigate path is a same-app path of printable ASCII, its message
    /// is not blank, and a focused input is in a replaced view. A pending load needs a replaced
    /// region, where the user sees that work is left, and no navigate, which
    /// would leave the screen the rest of the action changes. A client checks
    /// an outcome before it applies any of it.
    ///
    /// # Errors
    ///
    /// The first [`ViewError`] found: replaced views first, then effects.
    pub fn check(&self) -> Result<(), ViewError> {
        for replaced in &self.replaced {
            replaced.view.check()?;
        }
        for effect in &self.effects {
            match effect {
                Effect::Navigate { path, .. } if !is_navigable(path) => {
                    return Err(ViewError::BadNavigate(path.clone()));
                }
                Effect::Navigate {
                    message: Some(message),
                    ..
                } if is_blank(message) => return Err(ViewError::BlankMessage),
                Effect::Navigate { .. } if self.pending.is_some() => {
                    return Err(ViewError::PendingNavigate);
                }
                Effect::Focus { form, input } if !self.shows_input(form, input) => {
                    return Err(ViewError::BadFocus {
                        form: form.clone(),
                        input: input.clone(),
                    });
                }
                Effect::Navigate { .. } | Effect::Focus { .. } => {}
            }
        }
        if let Some(Pending::Confirm { question, .. }) = &self.pending
            && is_blank(question)
        {
            return Err(ViewError::BlankMessage);
        }
        if self.pending.is_some() && self.replaced.is_empty() {
            return Err(ViewError::PendingUnseen);
        }
        Ok(())
    }

    fn shows_input(&self, form: &Key, input: &Key) -> bool {
        let mut found = false;
        for form in self.replaced.iter().filter_map(|r| r.view.form(form)) {
            form.walk(&mut |node| {
                found |= node.control().is_some_and(|(name, _)| name == input);
            });
        }
        found
    }

    /// Apply every replacement to `tree`. Returns the keys `tree` has no
    /// region for, which a client treats as an error: its screen and the
    /// server disagree.
    pub fn apply_to(&self, tree: &mut View) -> Vec<Key> {
        self.replaced
            .iter()
            .filter(|r| !tree.replace_region(&r.key, r.view.clone()))
            .map(|r| r.key.clone())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::token::Space;
    use crate::view::{region, stack, text};

    fn k(s: &str) -> Key {
        Key::new(s).expect("test key")
    }

    #[test]
    fn check_refuses_foreign_or_unprintable_navigate_paths() {
        let go = |path: &str| ActionOutcome::new().effect(Effect::navigate(path));
        assert_eq!(go("/done").check(), Ok(()));
        for bad in ["https://evil.test/", "//evil.test", "/t\u{e2}ches", "done"] {
            assert_eq!(
                go(bad).check(),
                Err(ViewError::BadNavigate(bad.to_owned())),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn check_refuses_focus_on_an_input_the_outcome_does_not_show() {
        let field = crate::view::input(k("title"), "Title").into();
        let form = crate::view::form(
            k("new"),
            ActionRef::new("add").expect("test action"),
            stack(Space::Sm, [field, crate::view::submit("Add").into()]),
        );
        let focus = |form: &str, input: &str| Effect::Focus {
            form: k(form),
            input: k(input),
        };
        let shown = ActionOutcome::new().replace(k("r"), form);
        assert_eq!(shown.clone().effect(focus("new", "title")).check(), Ok(()));
        for (form, input) in [("new", "other"), ("other", "title")] {
            assert_eq!(
                shown.clone().effect(focus(form, input)).check(),
                Err(ViewError::BadFocus {
                    form: k(form),
                    input: k(input)
                })
            );
        }
        assert!(
            ActionOutcome::new()
                .effect(focus("new", "title"))
                .check()
                .is_err()
        );
    }

    #[test]
    fn a_pending_load_needs_a_region_and_no_navigate() {
        let resume = ActionRef::new("report.build").expect("test action");
        let bare = ActionOutcome::new().load(resume.clone());
        assert_eq!(bare.check(), Err(ViewError::PendingUnseen));

        let shown = bare.replace(k("report"), text("Building…"));
        assert_eq!(shown.check(), Ok(()));
        assert_eq!(shown.pending.as_ref().map(Pending::resume), Some(&resume));

        let leaves = shown.effect(Effect::navigate("/"));
        assert_eq!(leaves.check(), Err(ViewError::PendingNavigate));
    }

    #[test]
    fn check_refuses_a_bad_replaced_view() {
        let outcome = ActionOutcome::new().replace(k("a"), crate::view::empty("\u{200B}", ""));
        assert_eq!(outcome.check(), Err(ViewError::Unlabelled));
    }

    #[test]
    fn apply_to_replaces_each_region_and_reports_the_missing() {
        let mut tree = stack(
            Space::Md,
            [region(k("a"), text("0")), region(k("b"), text("0"))],
        );
        let outcome = ActionOutcome::new()
            .replace(k("a"), text("1"))
            .replace(k("b"), text("2"))
            .replace(k("gone"), text("3"));
        assert_eq!(outcome.apply_to(&mut tree), vec![k("gone")]);
        assert_eq!(tree.region(&k("a")), Some(&text("1")));
        assert_eq!(tree.region(&k("b")), Some(&text("2")));
    }
}
