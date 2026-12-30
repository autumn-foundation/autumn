//! The form host and what is in it: each `input` host, and the submit button.
//!
//! ```html
//! <form data-view="form" data-view-key="new">  <!-- onSubmit: add -->
//!   <input data-view="input" data-view-name="title" data-view-label="Title">
//!   <button type="submit">Add</button>
//! </form>
//! ```
//!
//! The document binds the form's `submit` to an offered action. The offer
//! names the fields a person types ([`Offer::input`](super::Offer::input)),
//! and the form holds exactly one input for each. So a document can neither
//! write such a field nor ask a person for one the app did not offer.

use std::collections::BTreeSet;

use crate::{Action, ActionRef, Key, Space, Variant, View, form, input, is_blank, stack};
use autumn_constela::Element;
use autumn_constela::tree::Node;

use super::allow::{Carrier, bind};
use super::error::{LowerError, TreePath, codes, excerpt};
use super::host;
use super::walk::{Walker, one_or_stack, prop_fault, required, text_only, variant};
use super::web_only;

/// What the offer of a form says about the parts in it.
pub(super) struct FormOffer<'o> {
    variant: Option<Variant>,
    label: Option<&'o str>,
    inputs: Vec<&'o Key>,
}

impl FormOffer<'_> {
    /// Whether a submit button has the look and text the offer fixes. The
    /// document's own always do; an app host draws its own.
    fn keeps(&self, label: &str, variant: Variant) -> bool {
        self.variant.is_none_or(|fixed| fixed == variant)
            && self.label.is_none_or(|fixed| fixed == label)
    }

    /// The inputs the form takes, as a list for a message.
    fn listing(&self) -> String {
        if self.inputs.is_empty() {
            return "this form's action takes no inputs".to_owned();
        }
        let names: Vec<String> = self
            .inputs
            .iter()
            .map(|name| format!("{:?}", name.as_str()))
            .collect();
        format!("this form's action takes the inputs {}", names.join(", "))
    }
}

impl<A: Action> Walker<'_, '_, A> {
    /// A form host.
    pub(super) fn form(
        &self,
        element: &Element,
        path: &TreePath,
        depth: usize,
    ) -> Result<View, LowerError> {
        if self.form.is_some() {
            return Err(prop_fault(path, "a form host is inside another form host"));
        }
        // The page's requests go to its action route, never to the document's
        // target.
        for attribute in element.attributes() {
            if let Some(why) = web_only::submits("form", attribute.name(), attribute.value()) {
                return Err(LowerError::one(
                    path.as_str(),
                    codes::FORM_SUBMIT,
                    format!(
                        "{}={:?}: {why}",
                        attribute.name(),
                        excerpt(attribute.value())
                    ),
                ));
            }
        }
        let key = self.prefixed_key(element, path)?;
        let (action, offer) = self.submission(element, path)?;
        let inside = Walker {
            lowering: self.lowering,
            form: Some(&offer),
        };
        let children = inside.children(element, path, depth)?;
        let child = one_or_stack(children).unwrap_or_else(|| stack(Space::Md, []));

        // The lowered tree, not the document: an app host may draw an input.
        let (mut held, mut submits, mut astray) = (BTreeSet::new(), false, None);
        child.walk(&mut |node| match node {
            View::Input { name, .. } | View::Select { name, .. } | View::Checkbox { name, .. } => {
                held.insert(name.clone());
            }
            View::Submit { label, variant, .. } => {
                submits = true;
                if !offer.keeps(label, *variant) {
                    astray = Some((label.clone(), *variant));
                }
            }
            _ => {}
        });
        if let Some((label, variant)) = astray {
            return Err(LowerError::one(
                path.as_str(),
                codes::HOST_OFFER,
                format!(
                    "a host in this form draws a {variant:?} submit button labelled {:?}, but \
                     the app's offer gives it the variant {:?} and the label {:?}",
                    excerpt(&label),
                    offer.variant.unwrap_or(variant),
                    excerpt(offer.label.unwrap_or(&label)),
                ),
            ));
        }
        if offer.inputs.len() != held.len() || !offer.inputs.iter().all(|name| held.contains(*name))
        {
            return Err(prop_fault(
                path,
                &format!("{}; give it one input host for each", offer.listing()),
            ));
        }
        if !submits {
            return Err(prop_fault(
                path,
                "a form host needs a submit button: a <button> with text and no binding",
            ));
        }
        Ok(form(key, action, child))
    }

    /// The action a form's submit runs, without the typed fields, and what
    /// its offer says.
    fn submission(
        &self,
        element: &Element,
        path: &TreePath,
    ) -> Result<(ActionRef, FormOffer<'_>), LowerError> {
        let binding = match element.events() {
            [binding] => binding,
            [] => {
                return Err(prop_fault(
                    path,
                    "a form host needs a submit binding to an offered action",
                ));
            }
            _ => {
                return Err(LowerError::one(
                    path.as_str(),
                    codes::BINDING_UNLOWERED,
                    "a form host carries one binding, its submit",
                ));
            }
        };
        if binding.event() != "submit" {
            return Err(LowerError::one(
                path.as_str(),
                codes::BINDING_UNLOWERED,
                format!(
                    "a form host carries its submit, not {:?}",
                    excerpt(binding.event())
                ),
            ));
        }
        let bound = bind(self.lowering.actions, binding, Carrier::Form)
            .map_err(|(code, message)| LowerError::one(path.as_str(), code, message))?;
        Ok((
            bound.action,
            FormOffer {
                variant: bound.variant,
                label: bound.label,
                inputs: bound.inputs,
            },
        ))
    }

    /// An input host.
    pub(super) fn input(&self, element: &Element, path: &TreePath) -> Result<View, LowerError> {
        let Some(offer) = self.form else {
            return Err(prop_fault(path, "an input host belongs inside a form host"));
        };
        let own = required(element, "name", path)?;
        let label = required(element, "label", path)?;
        let Some(name) = offer.inputs.iter().find(|name| name.as_str() == own) else {
            return Err(prop_fault(
                path,
                &format!("{}, not {:?}", offer.listing(), excerpt(own)),
            ));
        };
        if !element.children().is_empty() {
            return Err(prop_fault(path, "an input host takes no children"));
        }
        let mut built = input((*name).clone(), label);
        if let Some(value) = host::prop(element, "value") {
            built = built.value(value);
        }
        if let Some(error) = host::prop(element, "error").filter(|error| !is_blank(error)) {
            built = built.error(error);
        }
        Ok(built.into())
    }
}

/// A button with no binding inside a form host.
pub(super) fn submit(
    node: &Node,
    element: &Element,
    offer: &FormOffer<'_>,
    path: &TreePath,
) -> Result<View, LowerError> {
    // A plain or a reset button would do something else in a browser.
    let kind = element.attribute("type").unwrap_or("submit");
    if kind != "submit" {
        return Err(prop_fault(
            path,
            &format!(
                "a button of type {:?} with no binding does nothing here; use type submit, \
                     or bind a click",
                excerpt(kind)
            ),
        ));
    }
    let text = text_only(element).ok_or_else(|| web_only::refuse(node, path))?;
    let label = offer.label.map_or(text, str::to_owned);
    if is_blank(&label) {
        return Err(LowerError::one(
            path.as_str(),
            codes::INVALID,
            "a button needs text: it is the button's accessible name",
        ));
    }
    let variant = match offer.variant {
        Some(variant) => variant,
        None => variant(element, path)?,
    };
    Ok(View::Submit {
        label,
        variant,
        disabled: element.attribute("disabled").is_some(),
    })
}
