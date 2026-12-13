//! The `IntoChangeset` trait.

use super::changeset::Changeset;
use super::helpers::{validation_errors_to_map, validation_errors_to_map_with};

// ── IntoChangeset ──────────────────────────────────────────────────

/// Validate `self` and wrap in a [`Changeset`].
///
/// Blanket-implemented for every type that implements [`validator::Validate`].
pub trait IntoChangeset: Sized {
    /// Run validation and produce a `Changeset<Self>`.
    fn into_changeset(self) -> Changeset<Self>;

    /// Build a changeset. Use `resolve` to look up a message for a field and
    /// error code.
    /// Return `None` from `resolve` to keep autumn-web's default English
    /// message.
    ///
    /// The default implementation ignores `resolve` and defers to
    /// [`into_changeset`](Self::into_changeset). This keeps a hand-rolled
    /// `IntoChangeset` impl written before this method compiling unchanged.
    fn into_changeset_with(
        self,
        _resolve: impl Fn(&str, &str) -> Option<String>,
    ) -> Changeset<Self> {
        self.into_changeset()
    }
}

impl<T: validator::Validate> IntoChangeset for T {
    fn into_changeset(self) -> Changeset<Self> {
        match validator::Validate::validate(&self) {
            Ok(()) => Changeset::new(self),
            Err(errors) => Changeset::from_errors(self, validation_errors_to_map(&errors)),
        }
    }

    fn into_changeset_with(
        self,
        resolve: impl Fn(&str, &str) -> Option<String>,
    ) -> Changeset<Self> {
        match validator::Validate::validate(&self) {
            Ok(()) => Changeset::new(self),
            Err(errors) => {
                Changeset::from_errors(self, validation_errors_to_map_with(&errors, &resolve))
            }
        }
    }
}
