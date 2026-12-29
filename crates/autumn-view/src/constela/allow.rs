//! The actions a generated page may offer, and the one path from a
//! document's binding to an app action.
//!
//! A Constela document names actions by its own strings. An app runs typed
//! actions (`autumn_view::Action`). The [`Allowlist`] is the bridge, and the
//! only one: each [`Offer`] says "the document action `toggle` runs the app
//! action `task.toggle`". A binding whose action is not offered does not
//! lower. One that is offered lowers to an `ActionRef` the app's own decoder
//! produced and its own encoder wrote back:
//!
//! 1. the payload is read as flat fields ([`super::payload`]);
//! 2. an `ActionRef` is built under the **app's** name, never the
//!    document's;
//! 3. `A::from_ref` decodes it, so the app's decoder is the only judge of
//!    what the fields mean;
//! 4. `to_ref` encodes the decoded value again, and the result must have the
//!    same name and the same fields. A field the action does not take, or a
//!    value it reads differently (`"03"` for `3`), is refused rather than
//!    passed on.
//!
//! So every action in a lowered tree is one the app can run, written the way
//! the app writes it. The document still picks field values, such as which
//! task a button toggles: that is the power any client posting to the action
//! route has, so the handler's own authorization stays the trust boundary.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use crate::{Action, ActionError, ActionRef, Key, Variant};
use autumn_constela::EventBinding;
use http::StatusCode;

use super::error::{ConfigError, codes, excerpt};
use super::payload;

/// The longest document action name, in bytes.
const MAX_DOCUMENT_ACTION: usize = 64;

/// One action a page offers: a document action name, the app action it runs,
/// and the look the app gives its button.
///
/// ```
/// # use autumn_view::{Action, ActionError, ActionRef, Variant};
/// # use autumn_view::constela::Offer;
/// # enum Todo { Clear }
/// # impl Action for Todo {
/// #     fn to_ref(&self) -> ActionRef { ActionRef::new("todo.clear").expect("valid") }
/// #     fn from_ref(a: &ActionRef) -> Result<Self, ActionError> { Ok(Self::Clear) }
/// # }
/// let offer = Offer::<Todo>::new("clearDone", "todo.clear")?
///     .variant(Variant::Destructive)
///     .label("Clear finished tasks");
/// # Ok::<(), autumn_view::constela::ConfigError>(())
/// ```
pub struct Offer<A> {
    document_action: String,
    app_action: String,
    variant: Option<Variant>,
    label: Option<String>,
    /// Each field a person types, with a sample the decoder accepts.
    inputs: Vec<(Key, String)>,
    action: PhantomData<fn() -> A>,
}

impl<A> fmt::Debug for Offer<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Offer")
            .field("document_action", &self.document_action)
            .field("app_action", &self.app_action)
            .field("variant", &self.variant)
            .field("label", &self.label)
            .field("inputs", &self.inputs)
            .finish()
    }
}

impl<A: Action> Offer<A> {
    /// The document action `document_action` runs the app action named
    /// `app_action`. Pass the app's own name constant, such as
    /// `TaskAction::TOGGLE`.
    ///
    /// # Errors
    ///
    /// [`ConfigError::BadDocumentAction`] when `document_action` is not a
    /// Constela action name (a JavaScript identifier) of at most 64 bytes,
    /// and [`ConfigError::BadAppAction`] when `ActionRef` refuses
    /// `app_action`.
    pub fn new(document_action: &str, app_action: &str) -> Result<Self, ConfigError> {
        if !is_document_action(document_action) {
            return Err(ConfigError::BadDocumentAction(document_action.to_owned()));
        }
        ActionRef::new(app_action).map_err(ConfigError::BadAppAction)?;
        Ok(Self {
            document_action: document_action.to_owned(),
            app_action: app_action.to_owned(),
            variant: None,
            label: None,
            inputs: Vec::new(),
            action: PhantomData,
        })
    }

    /// The field `name` is text a person types. The offer then lowers only on
    /// a form, which must hold an input for each such field and no other. The
    /// document cannot write the field itself.
    ///
    /// The lowering decodes the form's action before anybody types, so it
    /// puts `sample` in the field. Give a value the app's decoder accepts. It
    /// is never shown or sent.
    ///
    /// On the route, [`Allowlist::decode`] accepts typed text that the app
    /// writes back another way, such as trimmed text. A value that does not
    /// decode is a `422`, which a page does not show. So decode typed text
    /// into a `String`, and let the handler answer a bad value with an error
    /// on the input.
    ///
    /// # Errors
    ///
    /// [`ConfigError::BadInput`] when `name` is not a [`Key`] or `sample` is
    /// too long for a field, and [`ConfigError::DuplicateInput`] when the
    /// offer has the input already.
    pub fn input(mut self, name: &str, sample: impl Into<String>) -> Result<Self, ConfigError> {
        let key = Key::new(name).map_err(ConfigError::BadInput)?;
        let sample = sample.into();
        ActionRef::new(self.app_action.as_str())
            .and_then(|action| action.with(name, sample.as_str()))
            .map_err(ConfigError::BadInput)?;
        if self.takes(name) {
            return Err(ConfigError::DuplicateInput(name.to_owned()));
        }
        self.inputs.push((key, sample));
        Ok(self)
    }

    /// Whether a person types the field `name`.
    fn takes(&self, name: &str) -> bool {
        self.inputs.iter().any(|(input, _)| input.as_str() == name)
    }

    /// Whether the offer needs a form.
    pub(crate) const fn needs_form(&self) -> bool {
        !self.inputs.is_empty()
    }

    /// The look of the offer's buttons. The app picks it, so a document cannot
    /// make a destructive action look harmless. Without it, the document's
    /// `data-view-variant` picks among primary, secondary and ghost.
    #[must_use]
    pub const fn variant(mut self, variant: Variant) -> Self {
        self.variant = Some(variant);
        self
    }

    /// The text of the offer's buttons, in place of the document's. Required
    /// with [`Variant::Destructive`].
    #[must_use]
    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.label = Some(text.into());
        self
    }
}

/// Whether `name` can be a Constela action name: a JavaScript identifier, as
/// Constela's validation requires, of at most [`MAX_DOCUMENT_ACTION`] bytes.
fn is_document_action(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= MAX_DOCUMENT_ACTION
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// The app actions a generated page may offer, keyed by document action name.
///
/// Empty, it offers nothing: every binding is refused. Build it once, at
/// startup, and use it both to lower the page ([`super::Lowering::new`]) and
/// on the page's action route ([`Self::decode`]), so the route accepts
/// exactly what the page offers.
pub struct Allowlist<A> {
    offers: BTreeMap<String, Offer<A>>,
}

impl<A> fmt::Debug for Allowlist<A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.offers.values()).finish()
    }
}

impl<A: Action> Default for Allowlist<A> {
    fn default() -> Self {
        Self::new()
    }
}

impl<A: Action> Allowlist<A> {
    /// An allowlist that offers nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            offers: BTreeMap::new(),
        }
    }

    /// Add an offer.
    ///
    /// # Errors
    ///
    /// [`ConfigError::DuplicateOffer`] when its document action is already
    /// offered, [`ConfigError::BlankLabel`] when its label is blank, and
    /// [`ConfigError::UnlabelledDestructive`] when it is destructive without
    /// a label.
    pub fn offer(mut self, offer: Offer<A>) -> Result<Self, ConfigError> {
        if offer.label.as_deref().is_some_and(crate::is_blank) {
            return Err(ConfigError::BlankLabel(offer.document_action));
        }
        if offer.variant == Some(Variant::Destructive) && offer.label.is_none() {
            return Err(ConfigError::UnlabelledDestructive(offer.document_action));
        }
        if self.offers.contains_key(&offer.document_action) {
            return Err(ConfigError::DuplicateOffer(offer.document_action));
        }
        self.offers.insert(offer.document_action.clone(), offer);
        Ok(self)
    }

    /// Whether `action` names an app action this list offers.
    #[must_use]
    pub fn permits(&self, action: &ActionRef) -> bool {
        self.offers
            .values()
            .any(|offer| offer.app_action == action.name())
    }

    /// Decode an action a page posted, for the page's action route.
    ///
    /// The name must be one this list offers, and the action must decode
    /// through `A::from_ref` into an action this list offers, written back
    /// by `to_ref` with the same name and fields: the check the lowering
    /// makes of every button. The route then accepts exactly the actions a
    /// lowered page can carry. Text a person typed ([`Offer::input`]) only
    /// has to decode. Authorization (may this viewer touch this
    /// task?) is still the handler's.
    ///
    /// # Errors
    ///
    /// [`Refusal::NotOffered`] (a `403`), or [`Refusal::Decode`] or
    /// [`Refusal::NotCanonical`] (a `422`).
    pub fn decode(&self, action: &ActionRef) -> Result<A, Refusal> {
        if !self.permits(action) {
            return Err(Refusal::NotOffered(action.name().to_owned()));
        }
        let typed = A::from_ref(action).map_err(Refusal::Decode)?;
        let encoded = typed.to_ref();
        if !self.permits(&encoded) {
            return Err(Refusal::NotOffered(encoded.name().to_owned()));
        }
        let problem = if encoded.name() == action.name() {
            // One offer must allow every typed field. A page carries one offer
            // per form, so the fields of two offers do not add up.
            let mut problems = self
                .offers
                .values()
                .filter(|offer| offer.app_action == action.name())
                .map(|offer| non_canonical(action, &encoded, |field| offer.takes(field)));
            // `permits` found an offer, so there is a first one.
            let first = problems.next().flatten();
            first.filter(|_| problems.all(|problem| problem.is_some()))
        } else {
            Some(format!("it decodes to the action {:?}", encoded.name()))
        };
        if let Some(problem) = problem {
            return Err(Refusal::NotCanonical {
                name: action.name().to_owned(),
                problem,
            });
        }
        Ok(typed)
    }

    /// The document action names offered, in order: the vocabulary to put in
    /// a generation prompt.
    pub fn document_actions(&self) -> impl Iterator<Item = &str> {
        self.offers.keys().map(String::as_str)
    }

    /// The offer for a document action.
    pub(crate) fn get(&self, document_action: &str) -> Option<&Offer<A>> {
        self.offers.get(document_action)
    }

    /// The offered document actions, as a list for a message.
    pub(crate) fn listing(&self) -> String {
        if self.offers.is_empty() {
            return "this page offers no actions".to_owned();
        }
        let names: Vec<String> = self
            .document_actions()
            .map(|name| format!("{name:?}"))
            .collect();
        format!("this page offers {}", names.join(", "))
    }
}

/// Why the action route refused a posted action.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The page offers no action of this name.
    #[error("action {0:?} is not offered by this page")]
    NotOffered(String),
    /// The action is offered, but its fields do not decode.
    #[error(transparent)]
    Decode(ActionError),
    /// The action decodes, but not from the fields the app writes for it: a
    /// field it does not take, one it lacks, or a value written another way
    /// (`01` for `1`). No page the lowering accepted carries such an action.
    #[error("action {name:?} is not written the way the app writes it: {problem}")]
    NotCanonical {
        /// The action's name.
        name: String,
        /// How it differs from the app's own encoding.
        problem: String,
    },
}

impl Refusal {
    /// The status that answers it: `403` for an action the page does not
    /// offer, `422` for one that does not decode or is not canonical.
    #[must_use]
    pub const fn http_status(&self) -> StatusCode {
        match self {
            Self::NotOffered(_) => StatusCode::FORBIDDEN,
            Self::Decode(_) | Self::NotCanonical { .. } => StatusCode::UNPROCESSABLE_ENTITY,
        }
    }
}

/// A binding resolved through the allowlist.
pub struct Bound<'o> {
    /// The canonical app action.
    pub action: ActionRef,
    /// The look the app chose, if any.
    pub variant: Option<Variant>,
    /// The label the app chose, if any.
    pub label: Option<&'o str>,
    /// The fields a person types. `action` does not hold them.
    pub inputs: Vec<&'o Key>,
}

/// What carries a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    /// A button or an app host: the document writes every field.
    Button,
    /// A form: its inputs add the fields a person types.
    Form,
}

/// Resolve a binding to the canonical app action it runs.
///
/// The error is a diagnostic code and message; the caller adds the path.
pub fn bind<'o, A: Action>(
    allowlist: &'o Allowlist<A>,
    binding: &EventBinding,
    carrier: Carrier,
) -> Result<Bound<'o>, (&'static str, String)> {
    let name = binding.action();
    let offer = allowlist.get(name).ok_or_else(|| {
        (
            codes::ACTION_NOT_ALLOWED,
            format!(
                "action {:?} is not offered by this page; {}",
                excerpt(name),
                allowlist.listing()
            ),
        )
    })?;
    if carrier == Carrier::Button && offer.needs_form() {
        return Err((codes::BINDING_UNLOWERED, needs_form(name)));
    }
    let fields = payload::parse(binding.payload_json())
        .map_err(|err| (codes::PAYLOAD, format!("the payload of {name:?}: {err}")))?;

    let mut built = ActionRef::new(offer.app_action.as_str())
        .map_err(|err| (codes::ACTION_DECODE, format!("app action name: {err}")))?;
    for (field, value) in &fields {
        if offer.takes(field) {
            return Err((
                codes::PAYLOAD,
                format!(
                    "the payload of {name:?}: a person types the field {:?}; leave it out, and \
                     give the form an input for it",
                    excerpt(field)
                ),
            ));
        }
        built = built.with(field.as_str(), value.as_str()).map_err(|err| {
            (
                codes::PAYLOAD,
                format!("the payload of {name:?}: field {:?}: {err}", excerpt(field)),
            )
        })?;
    }

    for (field, sample) in &offer.inputs {
        built = built
            .with(field.as_str(), sample.as_str())
            .map_err(|err| (codes::PAYLOAD, format!("the inputs of {name:?}: {err}")))?;
    }

    let typed = A::from_ref(&built).map_err(|err| {
        (
            codes::ACTION_DECODE,
            format!("the payload of {name:?} does not decode: {err}"),
        )
    })?;
    let canonical = typed.to_ref();
    if canonical.name() != offer.app_action {
        return Err((
            codes::ACTION_DECODE,
            format!(
                "{name:?} decodes to the app action {:?}, not the offered {:?}",
                canonical.name(),
                offer.app_action
            ),
        ));
    }
    if let Some(problem) = non_canonical(&built, &canonical, |field| offer.takes(field)) {
        return Err((
            codes::ACTION_DECODE,
            format!("the payload of {name:?}: {problem}"),
        ));
    }
    // The samples were only for the decoder. The inputs add the real text.
    let action = if offer.needs_form() {
        without_inputs(&canonical, offer)?
    } else {
        canonical
    };
    Ok(Bound {
        action,
        variant: offer.variant,
        label: offer.label.as_deref(),
        inputs: offer.inputs.iter().map(|(name, _)| name).collect(),
    })
}

/// Why a binding to an offer with inputs lowers only on a form.
pub fn needs_form(name: &str) -> String {
    format!(
        "a person types a field of {:?}, so only a form carries it; bind its submit on \
         data-view=\"form\", with an input for that field",
        excerpt(name)
    )
}

/// `canonical` without the fields a person types.
fn without_inputs<A: Action>(
    canonical: &ActionRef,
    offer: &Offer<A>,
) -> Result<ActionRef, (&'static str, String)> {
    canonical
        .fields()
        .iter()
        .filter(|(field, _)| !offer.takes(field))
        .try_fold(
            ActionRef::new(canonical.name())
                .map_err(|err| (codes::ACTION_DECODE, err.to_string()))?,
            |action, (field, value)| {
                action
                    .with(field.as_str(), value.as_str())
                    .map_err(|err| (codes::ACTION_DECODE, err.to_string()))
            },
        )
}

/// How `built` differs from its canonical form, comparing fields without
/// regard to order. `None` when they hold the same fields and values. A field
/// that a person types (`typed`) may have another value.
fn non_canonical(
    built: &ActionRef,
    canonical: &ActionRef,
    typed: impl Fn(&str) -> bool,
) -> Option<String> {
    for (field, value) in built.fields() {
        match canonical.get(field) {
            None => {
                return Some(format!(
                    "field {:?} is not one this action takes",
                    excerpt(field)
                ));
            }
            Some(written) if written != value && !typed(field) => {
                return Some(format!(
                    "value {:?} of field {:?} is not canonical; the app writes it {:?}",
                    excerpt(value),
                    excerpt(field),
                    excerpt(written)
                ));
            }
            Some(_) => {}
        }
    }
    canonical
        .fields()
        .iter()
        .find(|(field, _)| built.get(field).is_none())
        .map(|(field, _)| format!("field {:?} is missing", excerpt(field)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn document_action_names_follow_constela() {
        for good in ["toggle", "clearDone", "_x", "$a1"] {
            assert!(is_document_action(good), "{good}");
        }
        for bad in ["", "clear-done", "1a", "a b", &"a".repeat(65)] {
            assert!(!is_document_action(bad), "{bad}");
        }
        assert!(is_document_action(&"a".repeat(64)));
    }

    #[test]
    fn non_canonical_names_the_difference() {
        let a = |fields: &[(&str, &str)]| {
            fields
                .iter()
                .try_fold(ActionRef::new("t").expect("valid"), |acc, (k, v)| {
                    acc.with(*k, *v)
                })
                .expect("valid")
        };
        assert_eq!(
            non_canonical(&a(&[("id", "3")]), &a(&[("id", "3")]), |_| false),
            None
        );
        assert_eq!(
            non_canonical(
                &a(&[("b", "2"), ("a", "1")]),
                &a(&[("a", "1"), ("b", "2")]),
                |_| false
            ),
            None
        );
        assert!(
            non_canonical(&a(&[("id", "03")]), &a(&[("id", "3")]), |_| false)
                .is_some_and(|m| m.contains("not canonical"))
        );
        assert!(
            non_canonical(&a(&[("id", "3"), ("x", "1")]), &a(&[("id", "3")]), |_| {
                false
            })
            .is_some_and(|m| m.contains("not one this action takes"))
        );
        assert!(
            non_canonical(&a(&[]), &a(&[("id", "3")]), |_| false)
                .is_some_and(|m| m.contains("missing"))
        );
    }
}
