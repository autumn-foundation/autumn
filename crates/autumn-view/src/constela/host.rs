//! Host components: an element a document marks with `data-view="<name>"`
//! lowers to a view chosen by name, not by tag.
//!
//! Constela allows `data-view` and `data-view-*` attributes, and no script on
//! an Autumn page reads them. So the same document is valid upstream, where
//! the marker is inert, renders through `Document::render` as plain
//! elements, and lowers here to the views the markers name. Props are passed
//! as `data-view-<prop>` attributes, so they are strings.
//!
//! The built-in vocabulary covers the layout autumn-view has (`stack`, `row`,
//! `card`, `list`, `item`, `empty`) and what a page reports with (`table`,
//! `stat`, `details`), and a `form` with each `input` in it. An app adds its own names with
//! [`Lowering::host`](super::Lowering::host): a closure that gets the lowered
//! children and the element's allowlisted actions, and returns a `View`.

use std::fmt;

use crate::{ActionRef, Variant, View};
use autumn_constela::Element;

use super::error::ConfigError;

/// The attribute that names an element's host.
pub const MARKER: &str = "data-view";

/// The prefix of a host prop's attribute.
pub const PROP_PREFIX: &str = "data-view-";

/// The built-in host names.
pub const BUILTIN: &[&str] = &[
    "stack", "row", "card", "list", "item", "empty", "table", "stat", "details", "form", "input",
];

/// Names kept for later built-ins. A document that uses one is refused, and
/// an app may not register one.
pub const RESERVED: &[&str] = &["region", "footer"];

/// The longest host name, in bytes.
const MAX_HOST_NAME: usize = 64;

/// A host name an app registered: 1 to 64 bytes of `a-z`, `0-9` and `-`,
/// neither built in nor reserved.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct HostName(String);

impl HostName {
    /// Check `name` for registration.
    pub fn new(name: &str) -> Result<Self, ConfigError> {
        let well_formed = !name.is_empty()
            && name.len() <= MAX_HOST_NAME
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !well_formed {
            return Err(ConfigError::BadHostName(name.to_owned()));
        }
        if BUILTIN.contains(&name) || RESERVED.contains(&name) {
            return Err(ConfigError::ReservedHost(name.to_owned()));
        }
        Ok(Self(name.to_owned()))
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::borrow::Borrow<str> for HostName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// What an app's host closure receives: the marked element, its children
/// already lowered, and its bindings already resolved through the allowlist.
///
/// Props come from the document, so they are untrusted text. A renderer escapes
/// the text of a view. A host may not return a `View::Raw`.
pub struct Host<'a> {
    name: &'a str,
    element: &'a Element,
    children: Vec<View>,
    actions: Vec<(&'a str, HostAction<'a>)>,
}

impl fmt::Debug for Host<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Host")
            .field("name", &self.name)
            .field("tag", &self.element.tag())
            .field("children", &self.children)
            .field("actions", &self.actions)
            .finish()
    }
}

impl<'a> Host<'a> {
    pub(crate) const fn new(
        name: &'a str,
        element: &'a Element,
        children: Vec<View>,
        actions: Vec<(&'a str, HostAction<'a>)>,
    ) -> Self {
        Self {
            name,
            element,
            children,
            actions,
        }
    }

    /// The host name the element was marked with.
    #[must_use]
    pub const fn name(&self) -> &str {
        self.name
    }

    /// The value of the prop `name`: the element's `data-view-<name>`
    /// attribute. Document text, so untrusted.
    #[must_use]
    pub fn prop(&self, name: &str) -> Option<&'a str> {
        prop(self.element, name)
    }

    /// The action bound to `event` (`"click"`) on the element itself,
    /// resolved through the allowlist: offered, decoded and written back by
    /// the app's own `Action` impl.
    ///
    /// To draw it as a button, use [`Self::offer`]: the offer may fix the
    /// button's variant and label, and a button that carries this action
    /// without them refuses the document.
    #[must_use]
    pub fn action(&self, event: &str) -> Option<&ActionRef> {
        self.offer(event).map(HostAction::action)
    }

    /// The action bound to `event` on the element itself, with the variant
    /// and label the app's offer gives its buttons.
    #[must_use]
    pub fn offer(&self, event: &str) -> Option<&HostAction<'a>> {
        self.actions
            .iter()
            .find(|(bound, _)| *bound == event)
            .map(|(_, action)| action)
    }

    /// The element's children, lowered.
    #[must_use]
    pub fn children(&self) -> &[View] {
        &self.children
    }

    /// The element's children, lowered, by value.
    #[must_use]
    pub fn into_children(self) -> Vec<View> {
        self.children
    }
}

/// An action bound on a host element, resolved through the allowlist, with
/// the look the app's offer gives it.
///
/// Every `View::Button` an app host returns that carries this action, and
/// every submit button of a `View::Form` that does, must
/// have the offer's variant and label, where the offer fixes them, or the
/// document is refused with `view.host_offer`. [`Self::button`] draws one
/// that does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAction<'a> {
    action: ActionRef,
    variant: Option<Variant>,
    label: Option<&'a str>,
}

impl<'a> HostAction<'a> {
    pub(crate) const fn new(
        action: ActionRef,
        variant: Option<Variant>,
        label: Option<&'a str>,
    ) -> Self {
        Self {
            action,
            variant,
            label,
        }
    }

    /// The app action: offered, decoded and written back by the app's own
    /// `Action` impl.
    #[must_use]
    pub const fn action(&self) -> &ActionRef {
        &self.action
    }

    /// The variant the offer fixes, if it fixes one.
    #[must_use]
    pub const fn variant(&self) -> Option<Variant> {
        self.variant
    }

    /// The label the offer fixes, if it fixes one.
    #[must_use]
    pub const fn label(&self) -> Option<&'a str> {
        self.label
    }

    /// A button for the action: the offer's label, else `label`; the offer's
    /// variant, else `Primary`.
    #[must_use]
    pub fn button(&self, label: impl Into<String>) -> View {
        View::Button {
            label: self.label.map_or_else(|| label.into(), str::to_owned),
            about: None,
            variant: self.variant.unwrap_or(Variant::Primary),
            action: self.action.clone(),
            disabled: false,
        }
    }
}

/// The value of an element's `data-view-<name>` attribute.
pub fn prop<'e>(element: &'e Element, name: &str) -> Option<&'e str> {
    element.attributes().find_map(|attribute| {
        attribute
            .name()
            .strip_prefix(PROP_PREFIX)
            .filter(|prop| *prop == name)
            .map(|_| attribute.value())
    })
}

/// Why an app's host closure refused an element. The message is shown to the
/// generator with the element's path, so it should say what to change.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct HostError(String);

impl HostError {
    /// A refusal with this message.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_are_checked() {
        assert!(HostName::new("task-summary").is_ok());
        assert_eq!(
            HostName::new("a".repeat(64).as_str()).map(|n| n.as_str().len()),
            Ok(64)
        );
        for bad in ["", "Task", "a_b", "a b", &"a".repeat(65)] {
            assert_eq!(
                HostName::new(bad),
                Err(ConfigError::BadHostName(bad.to_owned())),
                "{bad}"
            );
        }
        for reserved in BUILTIN.iter().chain(RESERVED) {
            assert_eq!(
                HostName::new(reserved),
                Err(ConfigError::ReservedHost((*reserved).to_owned()))
            );
        }
    }
}
