//! What running an action returns.
//!
//! An action never patches a page or a widget. It names the regions whose
//! content changed and gives their new trees, and it reports what it wants
//! the client to do next as [`Effect`]s, which the client performs. This is
//! the contract `autumn_web::constela` uses for generated UI: the server
//! decides, the client acts, and nothing in between guesses.

use crate::key::Key;
use crate::view::{View, ViewError, is_navigable};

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
    },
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

    /// Check every replaced view by [`View::check`] and every effect's own
    /// rule: a navigate path is a same-app path of printable ASCII. A client
    /// checks an outcome before it applies any of it.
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
                Effect::Navigate { path } if !is_navigable(path) => {
                    return Err(ViewError::BadNavigate(path.clone()));
                }
                Effect::Navigate { .. } => {}
            }
        }
        Ok(())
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
        let go = |path: &str| {
            ActionOutcome::new().effect(Effect::Navigate {
                path: path.to_owned(),
            })
        };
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
