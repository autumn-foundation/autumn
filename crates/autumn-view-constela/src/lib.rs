//! Lower an evaluated Constela document to an autumn-view tree.
//!
//! **Experimental.** ADR 0060, phase 2 (`docs/adr/0060-autumn-view-semantic-ui.md`,
//! amendment 1). The API will change, and the crate folds into autumn-view
//! as a `constela` feature once the ADR is accepted.
//!
//! A model writes a Constela document. `autumn_web::constela` parses,
//! validates and evaluates it into an [`EvaluatedUi`]. This crate turns that
//! tree into an [`autumn_view::View`], so model-written UI reaches every
//! autumn-view renderer: HTML, the headless test screen, and the JSON a
//! native client draws.
//!
//! ```text
//!  JSON ─parse─▶ Document ─evaluate─▶ EvaluatedUi ─lower─▶ View ─▶ HTML, Screen, JSON
//!                   │
//!                   └─check─▶ every lowering fault, at JSON paths
//! ```
//!
//! # What lowers to what
//!
//! Headings, text-only paragraphs, same-app links and plain `div`s lower to
//! their views. A document asks for layout through host markers:
//! `data-view="stack"`, `"row"`, `"card"`, `"list"`, `"item"` and `"empty"`
//! are built in, with props as `data-view-<prop>` attributes, and an app adds
//! its own names with [`Lowering::host`]. Every other element lowers whole to
//! `View::Raw`, holding Constela's own escaped markup, which only the web
//! draws. [`Lowering::require_portable`] refuses that instead.
//!
//! # Actions
//!
//! A button lowers only through the app's [`Allowlist`]. The document's
//! action name never reaches the view: it selects an [`Offer`], and the
//! button carries the app action that offer names, decoded by the app's own
//! `Action::from_ref` and written back by its `to_ref`. A binding anywhere
//! else, including inside `Raw`, refuses the document. A document's own
//! action steps do not run on this path; the app's handler does.
//!
//! ```
//! use autumn_view::{Action, ActionError, ActionRef, View};
//! use autumn_view_constela::{Allowlist, Lowering, Offer};
//! use autumn_web::constela::{Document, Limits, RenderContext};
//!
//! #[derive(Debug, PartialEq)]
//! enum Counter { Bump }
//!
//! impl Action for Counter {
//!     fn to_ref(&self) -> ActionRef {
//!         ActionRef::new("counter.bump").unwrap_or_else(|_| unreachable!())
//!     }
//!     fn from_ref(action: &ActionRef) -> Result<Self, ActionError> {
//!         match action.name() {
//!             "counter.bump" => Ok(Self::Bump),
//!             _ => Err(ActionError::unknown(action)),
//!         }
//!     }
//! }
//!
//! let document = Document::parse(r#"{
//!   "version": "1.0",
//!   "actions": [{ "name": "bump", "steps": [] }],
//!   "view": { "kind": "element", "tag": "button",
//!             "props": { "onClick": { "event": "click", "action": "bump" } },
//!             "children": [{ "kind": "text", "value": { "expr": "lit", "value": "Bump" } }] }
//! }"#, &Limits::default())?;
//!
//! let actions = Allowlist::new().offer(Offer::<Counter>::new("bump", "counter.bump")?)?;
//! let lowering = Lowering::new(&actions);
//! autumn_view_constela::check(&document, &lowering)?;
//!
//! let ui = document.evaluate(&RenderContext::default())?;
//! let View::Button { label, action, .. } = lowering.lower(&ui)? else { unreachable!() };
//! assert_eq!(label, "Bump");
//! assert_eq!(Counter::from_ref(&action), Ok(Counter::Bump));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Guarantees of an `Ok`
//!
//! - It passes `View::check`.
//! - Every `ActionRef` in it is `to_ref` of a value the app's decoder
//!   produced from an offered action.
//! - Every `View::Button` an app host drew with a bound action has the
//!   variant and label that action's offer fixes.
//! - Every `View::Raw` in it is Constela's serialization of a subtree that
//!   holds no binding, no host marker, no markup that would submit a
//!   request, and no id, id reference or URL fragment in autumn-view's
//!   `view-` namespace.
//! - It holds no `View::Region`: the app wraps it in its own region.
//! - It nests at most [`MAX_VIEW_DEPTH`] levels, holds at most
//!   [`MAX_VIEW_NODES`] nodes and encodes to at most [`MAX_VIEW_BYTES`] on
//!   the wire, each inside `wire::Limits::default()` with room for the page
//!   the app builds around it.

// autumn-panic-gate: request-path module — it lowers a document written by a
// language model, on every request that renders one, so every panic in it is
// reachable by hostile input and would be a 500 rather than a diagnostic.
// Production code path must be panic-free. See CONTRIBUTING.md "Request-path
// panic gate". Justify exceptions with #[allow(clippy::<lint>, reason = "…")]
// at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]
#![forbid(unsafe_code)]

mod allow;
mod error;
mod host;
mod lowering;
mod payload;
mod preflight;
mod raw;
mod walk;

pub use allow::{Allowlist, Offer, Refusal};
pub use error::{ConfigError, LowerError, codes};
pub use host::{Host, HostAction, HostError};
pub use lowering::Lowering;
pub use payload::MAX_PAYLOAD_BYTES;
pub use walk::{MAX_VIEW_BYTES, MAX_VIEW_DEPTH, MAX_VIEW_NODES};

use autumn_view::{Action, View};
use autumn_web::constela::{Document, EvaluatedUi};

/// Lower an evaluated document to a [`View`].
///
/// See the [crate docs](crate) for the table and the guarantees of an `Ok`.
///
/// # Errors
///
/// [`LowerError`] with the first fault found, at a tree path such as
/// `ui.body[0].children[2]`. Its [`codes`] say which rule the document
/// broke.
pub fn lower<A: Action>(ui: &EvaluatedUi, lowering: &Lowering<'_, A>) -> Result<View, LowerError> {
    walk::lower(ui, lowering)
}

/// Check a parsed document against a lowering, statically, and report every
/// fault found at JSON paths into the document (up to
/// `autumn_web::constela::MAX_DIAGNOSTICS`, then one `view.limit`
/// diagnostic).
///
/// Call it once per generated document, to send the model every fault in one
/// repair round. It does not replace [`lower`]: values an expression computes
/// are only known when the document is evaluated.
///
/// # Errors
///
/// [`LowerError`] carrying every fault found.
pub fn check<A: Action>(document: &Document, lowering: &Lowering<'_, A>) -> Result<(), LowerError> {
    preflight::check(document, lowering)
}
