//! What can go wrong: a document that cannot be lowered, and a lowering that
//! was set up wrong.
//!
//! The two are kept apart on purpose. A [`LowerError`] is about the document,
//! so it carries Constela diagnostics a generator can repair from. A
//! [`ConfigError`] is about the app's own setup (a host name it may not
//! register, an offer it wrote twice), so it is raised once, at startup, and
//! never shown to a model.

use std::fmt;

use crate::KeyError;
use autumn_constela::{ConstelaError, Diagnostic};

/// The diagnostic codes the lowering reports. Stable: a generator's repair
/// prompt may match on them.
pub mod codes {
    /// The binding's action is not on the page's allowlist.
    pub const ACTION_NOT_ALLOWED: &str = "view.action_not_allowed";
    /// The binding's payload is not a small flat object of scalars.
    pub const PAYLOAD: &str = "view.payload";
    /// The payload did not decode into the app's action, or did not decode
    /// canonically.
    pub const ACTION_DECODE: &str = "view.action_decode";
    /// A binding sits where the lowering cannot carry it.
    pub const BINDING_UNLOWERED: &str = "view.binding_unlowered";
    /// A `data-view` host marker sits inside markup that has no view.
    pub const INSIDE_RAW: &str = "view.inside_raw";
    /// `data-view` names no host.
    pub const HOST_UNKNOWN: &str = "view.host_unknown";
    /// A host's prop is missing or bad, or a host has children it cannot
    /// take.
    pub const HOST_PROP: &str = "view.host_prop";
    /// The app's host closure refused the element.
    pub const HOST_FAILED: &str = "view.host_failed";
    /// The app's host closure drew an action bound on its element, or the
    /// submit button of the form around it, without the variant or label the
    /// app's offer gives it.
    pub const HOST_OFFER: &str = "view.host_offer";
    /// Markup would submit a request: a form that posts or names a
    /// target, a `formaction`, or a field in the action route's format.
    pub const FORM_SUBMIT: &str = "view.form_submit";
    /// An id or a link target in markup is in the `view-` namespace autumn-view's HTML
    /// renderer writes.
    pub const ID_NAMESPACE: &str = "view.id_namespace";
    /// Markup that has no view, so only the web could draw it.
    pub const WEB_ONLY: &str = "view.web_only";
    /// The document has a portal.
    pub const PORTAL: &str = "view.portal";
    /// A node kind the lowering does not know.
    pub const UNSUPPORTED_NODE: &str = "view.unsupported_node";
    /// The tree nests too deep.
    pub const TOO_DEEP: &str = "view.too_deep";
    /// The tree has too many nodes, or is too many bytes on the wire.
    pub const TOO_LARGE: &str = "view.too_large";
    /// A key is not a valid autumn-view key, or repeats.
    pub const KEY: &str = "view.key";
    /// The lowered tree breaks a rule of `View::check`.
    pub const INVALID: &str = "view.invalid";
    /// A static check stopped after `MAX_DIAGNOSTICS` faults.
    pub const LIMIT: &str = "view.limit";
}

/// A document that cannot be lowered.
///
/// It holds Constela [`Diagnostic`]s, never none. [`super::lower`] reports
/// the first fault it meets, at a tree path such as
/// `ui.body[0].children[2]`. [`super::check`] reports every fault it finds,
/// at JSON paths into the document such as
/// `view.children[1].props.onClick.action`.
///
/// Convert it into a [`ConstelaError`] to answer a request with it: Autumn
/// maps that to `422` with the same repair JSON a validation fault gets.
///
/// ```
/// # use autumn_view::constela::LowerError;
/// # use autumn_constela::ConstelaError;
/// fn respond(err: LowerError) -> ConstelaError {
///     ConstelaError::from(err)
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.summary())]
pub struct LowerError(Vec<Diagnostic>);

impl LowerError {
    /// One fault.
    pub(crate) fn one(
        path: impl Into<String>,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self(vec![Diagnostic::new(path, code, message)])
    }

    /// Several faults. `None` when there are none, so the type never holds an
    /// empty list.
    pub(crate) fn many(diagnostics: Vec<Diagnostic>) -> Option<Self> {
        if diagnostics.is_empty() {
            None
        } else {
            Some(Self(diagnostics))
        }
    }

    /// Every fault, in the order found. Never empty.
    #[must_use]
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.0
    }

    /// The first fault's code, one of [`codes`].
    #[must_use]
    pub fn code(&self) -> &'static str {
        self.0.first().map_or(codes::INVALID, |d| d.code)
    }

    /// The faults as `[{path, code, message}]`, the shape
    /// [`ConstelaError::to_json`] gives, for a generator's repair prompt.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Array(
            self.0
                .iter()
                .map(|d| {
                    serde_json::json!({
                        "path": d.path,
                        "code": d.code,
                        "message": d.message,
                    })
                })
                .collect(),
        )
    }

    fn summary(&self) -> String {
        let count = self.0.len();
        let first = self.0.first().map(ToString::to_string).unwrap_or_default();
        let plural = if count == 1 { "" } else { "s" };
        format!("constela document cannot be lowered ({count} problem{plural}): {first}")
    }
}

impl From<LowerError> for ConstelaError {
    /// As [`ConstelaError::Invalid`], so `?` in a handler answers `422`.
    fn from(err: LowerError) -> Self {
        Self::Invalid(err.0)
    }
}

/// A lowering set up wrong. Raised by the builders, once, when the app
/// starts; never caused by a document.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ConfigError {
    /// A host name outside `a-z`, `0-9` and `-`, empty, or over 64 bytes.
    #[error("host name {0:?} is not 1 to 64 bytes of a-z, 0-9 and -")]
    BadHostName(String),
    /// A host name the built-in vocabulary uses or reserves.
    #[error("host name {0:?} is built in or reserved")]
    ReservedHost(String),
    /// A host name registered twice.
    #[error("host {0:?} is registered twice")]
    DuplicateHost(String),
    /// A document action name that is not a Constela action name: a
    /// JavaScript identifier of at most 64 bytes.
    #[error("document action {0:?} is not an identifier of at most 64 bytes")]
    BadDocumentAction(String),
    /// A document action offered twice.
    #[error("document action {0:?} is offered twice")]
    DuplicateOffer(String),
    /// An app action name that `ActionRef` refuses.
    #[error("app action name is invalid: {0}")]
    BadAppAction(KeyError),
    /// A destructive offer without a label of the app's own. The document
    /// would otherwise label a destructive button.
    #[error("offer {0:?} is destructive, so it needs a label from the app")]
    UnlabelledDestructive(String),
    /// An offer whose label is blank, so its button would have no accessible
    /// name.
    #[error("offer {0:?} has a blank label")]
    BlankLabel(String),
    /// An offer's input whose name is not a key, or whose sample is too long.
    #[error("offer input is invalid: {0}")]
    BadInput(KeyError),
    /// An offer names one input twice.
    #[error("the input {0:?} is offered twice")]
    DuplicateInput(String),
    /// A key prefix that is not a key of at most 16 bytes.
    #[error("key prefix is invalid: {0}")]
    BadPrefix(KeyError),
}

/// The longest piece of document text a message quotes, in bytes.
pub const EXCERPT_BYTES: usize = 256;

/// At most [`EXCERPT_BYTES`] of `text`, cut on a character boundary.
pub fn excerpt(text: &str) -> &str {
    let mut end = text.len().min(EXCERPT_BYTES);
    while !text.is_char_boundary(end) {
        end = end.saturating_sub(1);
    }
    text.get(..end).unwrap_or_default()
}

/// Where a node sits in the evaluated tree, as `ui.body[0].children[2]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreePath(String);

impl TreePath {
    /// A node of the body.
    pub fn body(index: usize) -> Self {
        Self(format!("ui.body[{index}]"))
    }

    /// A portal of the document.
    pub fn portal(index: usize) -> Self {
        Self(format!("ui.portals[{index}]"))
    }

    /// The root of the body.
    pub fn root() -> Self {
        Self("ui".to_owned())
    }

    /// A child of this node.
    pub fn child(&self, index: usize) -> Self {
        Self(format!("{}.children[{index}]", self.0))
    }

    /// The path as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TreePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_excerpt_is_short_and_whole_characters() {
        assert_eq!(excerpt("short"), "short");
        let long = "€".repeat(200);
        let cut = excerpt(&long);
        assert!(cut.len() <= EXCERPT_BYTES);
        assert!(cut.chars().all(|c| c == '€'));
    }

    #[test]
    fn a_lower_error_is_never_empty() {
        assert_eq!(LowerError::many(Vec::new()), None);
        let err = LowerError::one("ui", codes::PORTAL, "no portals");
        assert_eq!(err.code(), codes::PORTAL);
        assert_eq!(err.diagnostics().len(), 1);
        assert!(err.to_string().contains("1 problem)"), "{err}");
    }

    #[test]
    fn tree_paths_nest() {
        assert_eq!(
            TreePath::body(1).child(2).as_str(),
            "ui.body[1].children[2]"
        );
        assert_eq!(TreePath::portal(0).to_string(), "ui.portals[0]");
        assert_eq!(TreePath::root().as_str(), "ui");
    }
}
