//! The evaluated view: what a render decided, before it is HTML.
//!
//! [`Document::evaluate`](super::Document::evaluate) expands a validated
//! document against a [`RenderContext`](super::RenderContext) into an
//! [`EvaluatedUi`]. Every decision a render makes is made there: `if`, `each`,
//! components and slots are expanded, expressions are evaluated and coerced,
//! tag and attribute names pass the [`policy`] allowlists,
//! computed URLs pass the scheme check, ids and id references carry the id
//! prefix, `target="_blank"` links carry `rel="noopener noreferrer"`, and
//! `markdown` content has been through the sanitizer. The tree holds exactly
//! what the HTML will say. [`EvaluatedUi::to_rendered`] then writes it.
//! [`Document::render`](super::Document::render) is the two steps in a row.
//!
//! A second renderer reads the tree instead of the HTML. Event bindings stay
//! structured ([`EventBinding`]): the event, the action name, the payload as
//! the JSON text the attribute carries, and the debounce and throttle windows.
//!
//! # The escaping guarantee
//!
//! A Constela document supplies tag and attribute names at runtime, which
//! maud's `html!` cannot take, so the markup is written here and handed back as
//! [`Html::from_already_escaped`]. That puts the escaping obligation on this module, and it is
//! discharged in one place: every string the serializer writes goes through
//! its escape function, which escapes the full five-character set, and every
//! attribute value is written inside double quotes. Nothing else in the
//! serializer writes a string from a tree unescaped:
//!
//! - tag names are entries of [`policy::ALLOWED_TAGS`],
//! - attribute names passed [`policy::is_allowed_attr`],
//!   or are the renderer's own `data-constela-*` names,
//! - and the one node that is markup rather than text, [`Node::Markup`], holds
//!   the output of the allowlist sanitizer behind
//!   `autumn_rich_text::render_user_content_html` (the `markdown` feature),
//!   the same one
//!   Autumn's user-submitted rich text goes through.
//!
//! The fields of every tree type are private, and only evaluation builds an
//! [`Element`], an [`Island`] or a [`SanitizedHtml`]. So a tree the serializer
//! sees has names that passed the allowlists, and trusted markup that passed
//! the sanitizer. A [`Node::Text`] anyone builds is escaped like any other.
//!
//! # What the server does not do
//!
//! Autumn ships no Constela client runtime. An event binding is written as
//! `data-constela-on-*` attributes describing what the document asked for, and
//! the host app decides whether to wire those to htmx, to its own script, or
//! to nothing at all. See the [module docs](super#interactivity), and
//! [`Document::dispatch`](super::Document::dispatch) for running an action's
//! pure steps on the server.

// autumn-panic-gate: request-path module — it parses, validates and renders a
// document written by a language model, so every panic in it is reachable by
// hostile input and would be a 500 rather than a diagnostic. Production code
// path must be panic-free. See CONTRIBUTING.md "Request-path panic gate".
// Justify exceptions with #[allow(clippy::<lint>, reason = "…")] at the
// narrowest scope.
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

use std::collections::BTreeMap;
use std::fmt;
use std::iter::FusedIterator;

use maud::Html;

use super::ast::IslandStrategy;
use super::policy;
use super::render::{RenderedPortal, RenderedUi};

/// The attribute-name prefix of an event binding's action.
const ON_PREFIX: &str = "data-constela-on-";
/// The attribute-name prefix of an event binding's payload.
const PAYLOAD_PREFIX: &str = "data-constela-payload-";
/// The attribute-name prefix of an event binding's debounce window.
const DEBOUNCE_PREFIX: &str = "data-constela-debounce-";
/// The attribute-name prefix of an event binding's throttle window.
const THROTTLE_PREFIX: &str = "data-constela-throttle-";
/// The attribute an element's `ref` is written as.
const REF_ATTR: &str = "data-constela-ref";

/// A document evaluated against one [`RenderContext`](super::RenderContext).
///
/// Built only by [`Document::evaluate`](super::Document::evaluate). Write it
/// as HTML with [`Self::to_rendered`], or read it to render it some other way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedUi {
    pub(super) body: Box<[Node]>,
    /// Bytes of markup the body serializes to, as the output meter counted
    /// them. Used to size the buffer.
    pub(super) body_len: usize,
    pub(super) portals: Box<[EvaluatedPortal]>,
    pub(super) title: Option<String>,
    pub(super) meta: BTreeMap<String, String>,
}

impl EvaluatedUi {
    /// The main content, in document order.
    #[must_use]
    pub fn body(&self) -> &[Node] {
        &self.body
    }

    /// Content a `portal` node asked to be placed elsewhere in the host page,
    /// in the order each portal finished: a portal nested in another comes
    /// before it. See [`RenderedUi::portals`].
    #[must_use]
    pub fn portals(&self) -> &[EvaluatedPortal] {
        &self.portals
    }

    /// The document's `route.title`, evaluated.
    #[must_use]
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The document's `route.meta`, evaluated.
    #[must_use]
    pub const fn meta(&self) -> &BTreeMap<String, String> {
        &self.meta
    }

    /// Write the tree as HTML: the body, and each portal's content.
    ///
    /// Byte for byte what [`Document::render`](super::Document::render)
    /// returns for the same document and context.
    #[must_use]
    pub fn to_rendered(&self) -> RenderedUi {
        RenderedUi {
            body: write_nodes(&self.body, self.body_len),
            portals: self.portals.iter().map(EvaluatedPortal::rendered).collect(),
            title: self.title.clone(),
            meta: self.meta.clone(),
        }
    }

    /// [`Self::to_rendered`], consuming the tree: the title, metadata and
    /// portal targets move rather than copy, and each part of the tree is
    /// dropped once it is written.
    #[must_use]
    pub fn into_rendered(self) -> RenderedUi {
        let Self {
            body,
            body_len,
            portals,
            title,
            meta,
        } = self;
        let written = write_nodes(&body, body_len);
        drop(body);
        let portals = portals
            .into_vec()
            .into_iter()
            .map(|portal| RenderedPortal {
                content: write_nodes(&portal.children, portal.html_len),
                target: portal.target.into_string(),
            })
            .collect();
        RenderedUi {
            body: written,
            portals,
            title,
            meta,
        }
    }
}

/// The content of one `portal` node, and the destination it named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluatedPortal {
    pub(super) target: Box<str>,
    pub(super) children: Box<[Node]>,
    /// Bytes of markup the children serialize to, as the output meter counted
    /// them. Used to size the buffer.
    pub(super) html_len: usize,
}

impl EvaluatedPortal {
    /// The requested destination, verbatim from the document: typically
    /// `"head"`, `"body"` or a CSS selector.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The portal's content, in document order.
    #[must_use]
    pub fn children(&self) -> &[Node] {
        &self.children
    }

    fn rendered(&self) -> RenderedPortal {
        RenderedPortal {
            target: self.target.to_string(),
            content: write_nodes(&self.children, self.html_len),
        }
    }
}

/// One node of an evaluated view.
///
/// `if`, `each`, `component`, `slot`, `suspense` and `errorBoundary` leave no
/// node of their own: they are expanded into the nodes they produce. A `code`
/// node is the `pre` and `code` elements it is written as.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Node {
    /// An HTML element.
    Element(Box<Element>),
    /// Text, unescaped. The serializer escapes it. Never empty in a tree that
    /// evaluation built: a text node that evaluates to `""` leaves no node.
    Text(Box<str>),
    /// An `island` node: its content, inside the wrapper that carries its
    /// hydration strategy.
    Island(Box<Island>),
    /// HTML from a `markdown` node, already sanitized. The only node whose
    /// content is written without escaping.
    Markup(SanitizedHtml),
}

impl Node {
    /// This node as HTML.
    #[must_use]
    pub fn to_markup(&self) -> Html {
        let mut out = String::new();
        write_node(&mut out, self);
        Html::from_already_escaped(out)
    }
}

/// An HTML element, with its attributes and event bindings evaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// A tag name on [`policy::ALLOWED_TAGS`], behind a reference so the
    /// field is one pointer wide.
    pub(super) tag: &'static &'static str,
    /// Every attribute but the renderer's `data-constela-*` ones, in the order
    /// they are written.
    pub(super) attributes: PackedAttributes,
    /// Whether the last of [`Self::attributes`] is a `rel` the renderer added.
    /// It is written after the event bindings.
    pub(super) rel_added: bool,
    pub(super) reference: Option<Box<str>>,
    pub(super) events: Box<[EventBinding]>,
    /// Empty for a void element.
    pub(super) children: Box<[Node]>,
}

impl Element {
    /// The tag name, lowercase.
    #[must_use]
    pub const fn tag(&self) -> &str {
        self.tag
    }

    /// The element's attributes with their final values, in the order they
    /// are written: the document's own, in prop-name order, then the `rel`
    /// the renderer adds to a `target="_blank"` link that has none.
    ///
    /// The renderer's own `data-constela-*` attributes are not here: see
    /// [`Self::element_ref`] and [`Self::events`].
    #[must_use]
    pub fn attributes(&self) -> Attributes<'_> {
        self.attributes.iter()
    }

    /// The value of the first attribute called `name`.
    #[must_use]
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes()
            .find(|attribute| attribute.name() == name)
            .map(Attribute::value)
    }

    /// The element's `ref`, which a `focus` step names. Written as
    /// `data-constela-ref`.
    #[must_use]
    pub fn element_ref(&self) -> Option<&str> {
        self.reference.as_deref()
    }

    /// The element's event bindings, in prop-name order.
    #[must_use]
    pub fn events(&self) -> &[EventBinding] {
        &self.events
    }

    /// The element's children. A void element (`br`, `img`, …) has none.
    #[must_use]
    pub fn children(&self) -> &[Node] {
        &self.children
    }

    /// Whether this is a void element, written without a closing tag.
    #[must_use]
    pub fn is_void(&self) -> bool {
        policy::VOID_TAGS.contains(self.tag)
    }

    /// Call `write` with each attribute as it is written: a name prefix, the
    /// rest of the name, and the unescaped value.
    ///
    /// The one definition of the attribute order, shared by the serializer and
    /// by the output accounting in evaluation.
    pub(super) fn visit_attributes(&self, mut write: impl FnMut(&str, &str, &str)) {
        let mut attributes = self.attributes();
        let leading = if self.rel_added {
            attributes.len().saturating_sub(1)
        } else {
            attributes.len()
        };
        for attribute in attributes.by_ref().take(leading) {
            write("", attribute.name(), attribute.value());
        }
        if let Some(name) = self.element_ref() {
            write(REF_ATTR, "", name);
        }
        for binding in &self.events {
            binding.visit_attributes(&mut write);
        }
        for attribute in attributes {
            write("", attribute.name(), attribute.value());
        }
    }
}

/// An element's attributes, packed: every name and value in one buffer, and
/// their lengths in a second.
///
/// The lengths are the number of attributes, then each attribute's name
/// length and value length, each written by [`push_len`]: one byte for a
/// length under 128, at most ten for any `usize`. An element with no
/// attributes has two empty buffers. Both allocations are exactly as long as
/// their contents, so the tree meter charges what they take.
///
/// Lengths rather than offsets, so no attribute is ever too long to pack: a
/// value of any size the markup cap allows is kept, and a short one costs
/// one byte of table.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct PackedAttributes {
    text: Box<str>,
    lens: Box<[u8]>,
}

impl PackedAttributes {
    /// Pack `attributes`, in order, as (name, value) pairs.
    pub(super) fn pack<N: AsRef<str>, V: AsRef<str>>(attributes: &[(N, V)]) -> Self {
        if attributes.is_empty() {
            return Self::default();
        }
        let text_len = attributes
            .iter()
            .map(|(name, value)| name.as_ref().len().saturating_add(value.as_ref().len()))
            .fold(0usize, usize::saturating_add);
        let lens_len = attributes
            .iter()
            .map(|(name, value)| {
                len_bytes(name.as_ref().len()).saturating_add(len_bytes(value.as_ref().len()))
            })
            .fold(len_bytes(attributes.len()), usize::saturating_add);
        let mut text = String::with_capacity(text_len);
        let mut lens = Vec::with_capacity(lens_len);
        push_len(&mut lens, attributes.len());
        for (name, value) in attributes {
            let (name, value) = (name.as_ref(), value.as_ref());
            text.push_str(name);
            push_len(&mut lens, name.len());
            text.push_str(value);
            push_len(&mut lens, value.len());
        }
        Self {
            text: text.into_boxed_str(),
            lens: lens.into_boxed_slice(),
        }
    }

    /// The bytes the two allocations take: the names and values, and their
    /// lengths.
    pub(super) const fn heap_bytes(&self) -> usize {
        self.text.len().saturating_add(self.lens.len())
    }

    fn iter(&self) -> Attributes<'_> {
        let mut lens: &[u8] = &self.lens;
        let remaining = take_len(&mut lens);
        Attributes {
            text: &self.text,
            lens,
            remaining,
        }
    }
}

impl fmt::Debug for PackedAttributes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

/// Append `n` to `out` as LEB128: seven bits a byte, low bits first, with
/// the high bit set on every byte but the last.
fn push_len(out: &mut Vec<u8>, mut n: usize) {
    loop {
        let low = u8::try_from(n & 0x7f).unwrap_or_default();
        n = n.checked_shr(7).unwrap_or_default();
        if n == 0 {
            out.push(low);
            return;
        }
        out.push(low | 0x80);
    }
}

/// The bytes [`push_len`] writes for `n`: 1 under 128, 2 under 16 384, and
/// so on. Never more than `n` for `n ≥ 1`, and 1 for 0.
pub(super) const fn len_bytes(mut n: usize) -> usize {
    let mut bytes = 1usize;
    while n >= 0x80 {
        n = match n.checked_shr(7) {
            Some(rest) => rest,
            None => 0,
        };
        bytes = bytes.saturating_add(1);
    }
    bytes
}

/// Read one length [`push_len`] wrote off the front of `bytes`.
///
/// Only [`PackedAttributes::pack`] writes the lengths, so they are well
/// formed. A broken one still reads as some number, 0 at the end of the
/// buffer, and never panics.
fn take_len(bytes: &mut &[u8]) -> usize {
    let mut n = 0usize;
    let mut shift = 0u32;
    while let Some((&byte, rest)) = bytes.split_first() {
        *bytes = rest;
        n |= usize::from(byte & 0x7f)
            .checked_shl(shift)
            .unwrap_or_default();
        if byte & 0x80 == 0 {
            break;
        }
        shift = shift.saturating_add(7);
    }
    n
}

/// The attributes of an [`Element`], in the order they are written. See
/// [`Element::attributes`].
#[derive(Debug, Clone)]
pub struct Attributes<'a> {
    /// The names and values not read yet.
    text: &'a str,
    /// Their lengths.
    lens: &'a [u8],
    /// The attributes not read yet.
    remaining: usize,
}

impl<'a> Iterator for Attributes<'a> {
    type Item = Attribute<'a>;

    fn next(&mut self) -> Option<Attribute<'a>> {
        self.remaining = self.remaining.checked_sub(1)?;
        let name_len = take_len(&mut self.lens);
        let value_len = take_len(&mut self.lens);
        // Only `PackedAttributes::pack` builds the buffers, so every length
        // is in bounds and ends on a character boundary. Read with `get`
        // anyway: a broken length gives an empty string, not a panic.
        let name = self.text.get(..name_len).unwrap_or_default();
        let rest = self.text.get(name_len..).unwrap_or_default();
        let value = rest.get(..value_len).unwrap_or_default();
        self.text = rest.get(value_len..).unwrap_or_default();
        Some(Attribute { name, value })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for Attributes<'_> {}

impl FusedIterator for Attributes<'_> {}

/// One attribute of an [`Element`], with its final value. Borrowed from the
/// element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attribute<'a> {
    name: &'a str,
    value: &'a str,
}

impl<'a> Attribute<'a> {
    /// The attribute name, canonical: lowercase, with `className` and
    /// `htmlFor` mapped to `class` and `for`.
    #[must_use]
    pub const fn name(self) -> &'a str {
        self.name
    }

    /// The value, unescaped. An empty value is written as the bare name,
    /// which HTML reads as the empty string: a `true` boolean prop
    /// (`disabled`) and an empty string (`alt=""`) both end up here.
    #[must_use]
    pub const fn value(self) -> &'a str {
        self.value
    }
}

/// An event binding: what the document asked an event on an element to do.
///
/// Written as `data-constela-on-{event}="{action}"`, plus
/// `data-constela-payload-{event}`, `data-constela-debounce-{event}` and
/// `data-constela-throttle-{event}` when set. Nothing runs it: the host app
/// decides what an action name means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventBinding {
    pub(super) event: Box<str>,
    pub(super) action: Box<str>,
    pub(super) payload: Option<Box<str>>,
    pub(super) debounce: Option<u32>,
    pub(super) throttle: Option<u32>,
}

impl EventBinding {
    /// The event name, reduced by
    /// [`policy::canonical_event`]: lowercase
    /// ASCII letters, digits and `-`, never empty.
    #[must_use]
    pub fn event(&self) -> &str {
        &self.event
    }

    /// The name of the action the document bound to the event. Validation
    /// proved the document declares it.
    #[must_use]
    pub fn action(&self) -> &str {
        &self.action
    }

    /// The handler's payload, evaluated and serialized as JSON: the text the
    /// `data-constela-payload-{event}` attribute carries. `None` when the
    /// handler has no payload.
    ///
    /// The render bounds its size, by the markup cap. A consumer that parses
    /// it, in the browser or anywhere else, should parse it under a size and
    /// depth bound of its own, as for any JSON it did not write.
    #[must_use]
    pub fn payload_json(&self) -> Option<&str> {
        self.payload.as_deref()
    }

    /// The debounce window in milliseconds.
    #[must_use]
    pub const fn debounce_ms(&self) -> Option<u32> {
        self.debounce
    }

    /// The throttle window in milliseconds.
    #[must_use]
    pub const fn throttle_ms(&self) -> Option<u32> {
        self.throttle
    }

    fn visit_attributes(&self, write: &mut impl FnMut(&str, &str, &str)) {
        write(ON_PREFIX, &self.event, &self.action);
        if let Some(payload) = &self.payload {
            write(PAYLOAD_PREFIX, &self.event, payload);
        }
        if let Some(ms) = self.debounce {
            write(DEBOUNCE_PREFIX, &self.event, &ms.to_string());
        }
        if let Some(ms) = self.throttle {
            write(THROTTLE_PREFIX, &self.event, &ms.to_string());
        }
    }
}

/// An `island` node's content, and the hydration strategy it asked for.
///
/// Written as `<div data-constela-island="{id}" data-constela-strategy="…">`
/// around the content. The id is written as the document gave it: it names
/// the island for a client runtime, and is not an element id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Island {
    pub(super) id: Box<str>,
    pub(super) strategy: IslandStrategy,
    pub(super) children: Box<[Node]>,
}

impl Island {
    /// The island's name, verbatim from the document.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// When a client runtime should hydrate the island.
    #[must_use]
    pub const fn strategy(&self) -> IslandStrategy {
        self.strategy
    }

    /// The island's content.
    #[must_use]
    pub fn children(&self) -> &[Node] {
        &self.children
    }
}

/// HTML that a `markdown` node produced, after the user-content sanitizer.
///
/// Only evaluation builds one, from the sanitizer's output, so holding one
/// means the sanitizer ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SanitizedHtml(pub(super) Box<str>);

impl SanitizedHtml {
    /// The sanitized HTML.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The opening of an island's wrapper, up to its id.
pub(super) const ISLAND_OPEN: &str = "<div data-constela-island=\"";
/// Between an island's id and its strategy.
pub(super) const ISLAND_STRATEGY: &str = "\" data-constela-strategy=\"";
/// The end of an island's opening tag.
pub(super) const ISLAND_OPEN_END: &str = "\">";
/// The end of an island's wrapper.
pub(super) const ISLAND_CLOSE: &str = "</div>";

/// HTML-escape `input` onto `out`.
///
/// Escapes the full five-character set rather than the three a text node
/// strictly needs, so the same function is correct in an attribute value too
/// and there is no way to reach for the wrong one.
fn push_escaped(out: &mut String, input: &str) {
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
}

/// The length of `input` once escaped, measured without building it.
pub(super) fn escaped_len(input: &str) -> usize {
    input
        .bytes()
        .map(|byte| match byte {
            b'&' | b'\'' => 5,
            b'<' | b'>' => 4,
            b'"' => 6,
            _ => 1,
        })
        .fold(0usize, usize::saturating_add)
}

/// The bytes one attribute is written as: ` name` when the value is empty,
/// ` name="value"` otherwise, with the value escaped.
pub(super) fn attribute_len(prefix: &str, name: &str, value: &str) -> usize {
    let name_len = prefix.len().saturating_add(name.len()).saturating_add(1);
    if value.is_empty() {
        name_len
    } else {
        name_len
            .saturating_add(escaped_len(value))
            .saturating_add(3)
    }
}

/// Write `nodes` into a buffer of `capacity` bytes.
fn write_nodes(nodes: &[Node], capacity: usize) -> Html {
    let mut out = String::with_capacity(capacity);
    for node in nodes {
        write_node(&mut out, node);
    }
    Html::from_already_escaped(out)
}

fn write_node(out: &mut String, node: &Node) {
    match node {
        Node::Element(element) => write_element(out, element),
        Node::Text(text) => push_escaped(out, text),
        Node::Island(island) => {
            out.push_str(ISLAND_OPEN);
            push_escaped(out, &island.id);
            out.push_str(ISLAND_STRATEGY);
            out.push_str(island.strategy.as_str());
            out.push_str(ISLAND_OPEN_END);
            for child in &island.children {
                write_node(out, child);
            }
            out.push_str(ISLAND_CLOSE);
        }
        Node::Markup(html) => out.push_str(html.as_str()),
    }
}

fn write_element(out: &mut String, element: &Element) {
    out.push('<');
    out.push_str(element.tag);
    element.visit_attributes(|prefix, name, value| {
        out.push(' ');
        out.push_str(prefix);
        out.push_str(name);
        if !value.is_empty() {
            out.push_str("=\"");
            push_escaped(out, value);
            out.push('"');
        }
    });
    out.push('>');
    if element.is_void() {
        return;
    }
    for child in &element.children {
        write_node(out, child);
    }
    out.push_str("</");
    out.push_str(element.tag);
    out.push('>');
}

#[cfg(test)]
mod tests {
    use super::*;

    fn escape(input: &str) -> String {
        let mut out = String::new();
        push_escaped(&mut out, input);
        out
    }

    fn packed(attributes: &[(&str, &str)]) -> PackedAttributes {
        PackedAttributes::pack(attributes)
    }

    fn element(
        tag: &'static &'static str,
        attributes: &[(&str, &str)],
        children: Vec<Node>,
    ) -> Node {
        Node::Element(Box::new(Element {
            tag,
            attributes: packed(attributes),
            rel_added: false,
            reference: None,
            events: Box::new([]),
            children: children.into(),
        }))
    }

    #[test]
    fn escaping_covers_the_five_character_set() {
        assert_eq!(
            escape(r#"<a href="x">&'"#),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        // Non-ASCII and control characters pass through: they are text, not
        // markup.
        assert_eq!(escape("é\u{1}\n€"), "é\u{1}\n€");
    }

    #[test]
    fn escaped_len_matches_the_escaped_text() {
        for input in ["", "plain", r#"<a href="x">&'"#, "€ & <€>", "\u{0}\t"] {
            assert_eq!(escaped_len(input), escape(input).len(), "{input}");
        }
    }

    #[test]
    fn text_is_escaped() {
        let node = Node::Text(r#"<script>"&'"#.into());
        assert_eq!(
            node.to_markup().into_string(),
            "&lt;script&gt;&quot;&amp;&#39;"
        );
    }

    #[test]
    fn every_attribute_value_is_escaped_inside_double_quotes() {
        let node = element(
            &"a",
            &[("title", r#"" onmouseover="x"#), ("href", "/a?b=1&c=<2>")],
            vec![Node::Text("go".into())],
        );
        assert_eq!(
            node.to_markup().into_string(),
            r#"<a title="&quot; onmouseover=&quot;x" href="/a?b=1&amp;c=&lt;2&gt;">go</a>"#
        );
    }

    #[test]
    fn an_empty_value_is_written_as_the_bare_name() {
        let node = element(&"input", &[("disabled", "")], vec![]);
        assert_eq!(node.to_markup().into_string(), "<input disabled>");
    }

    #[test]
    fn a_void_element_has_no_closing_tag() {
        let node = element(&"br", &[], vec![]);
        assert_eq!(node.to_markup().into_string(), "<br>");
    }

    #[test]
    fn sanitized_markup_is_written_as_it_is() {
        let node = Node::Markup(SanitizedHtml("<p><em>hi</em></p>".into()));
        assert_eq!(node.to_markup().into_string(), "<p><em>hi</em></p>");
    }

    #[test]
    fn an_island_writes_its_wrapper_and_escapes_its_id() {
        let node = Node::Island(Box::new(Island {
            id: "a\"b".into(),
            strategy: IslandStrategy::Visible,
            children: vec![Node::Text("x".into())].into(),
        }));
        assert_eq!(
            node.to_markup().into_string(),
            r#"<div data-constela-island="a&quot;b" data-constela-strategy="visible">x</div>"#
        );
        // An empty id is still written with its quotes, unlike an attribute.
        let node = Node::Island(Box::new(Island {
            id: "".into(),
            strategy: IslandStrategy::Load,
            children: Box::new([]),
        }));
        assert_eq!(
            node.to_markup().into_string(),
            r#"<div data-constela-island="" data-constela-strategy="load"></div>"#
        );
    }

    #[test]
    fn event_bindings_are_written_after_the_ref_and_before_an_added_rel() {
        let node = Node::Element(Box::new(Element {
            tag: &"a",
            attributes: packed(&[("target", "_blank"), ("rel", "noopener noreferrer")]),
            rel_added: true,
            reference: Some("r<".into()),
            events: vec![EventBinding {
                event: "click".into(),
                action: "go".into(),
                payload: Some(r#"{"a":"<'>"}"#.into()),
                debounce: Some(30),
                throttle: Some(40),
            }]
            .into(),
            children: Box::new([]),
        }));
        assert_eq!(
            node.to_markup().into_string(),
            concat!(
                r#"<a target="_blank" data-constela-ref="r&lt;" data-constela-on-click="go""#,
                r#" data-constela-payload-click="{&quot;a&quot;:&quot;&lt;&#39;&gt;&quot;}""#,
                r#" data-constela-debounce-click="30" data-constela-throttle-click="40""#,
                r#" rel="noopener noreferrer"></a>"#
            )
        );
    }

    #[test]
    fn packed_attributes_keep_their_order_values_and_lookup() {
        let pairs = [
            ("title", "é€ \"x\""),
            ("hidden", ""),
            ("data-ü", "ß"),
            ("alt", ""),
            ("title", "second"),
            ("lang", "日本語"),
        ];
        let node = element(&"div", &pairs, vec![]);
        let Node::Element(element) = &node else {
            unreachable!("built as an element")
        };
        let attributes = element.attributes();
        assert_eq!(attributes.len(), pairs.len());
        let read: Vec<(&str, &str)> = attributes
            .map(|attribute| (attribute.name(), attribute.value()))
            .collect();
        assert_eq!(read, pairs);
        // The first of two attributes with one name; an empty value is an
        // empty string, not an absent one.
        assert_eq!(element.attribute("title"), Some("é€ \"x\""));
        assert_eq!(element.attribute("hidden"), Some(""));
        assert_eq!(element.attribute("lang"), Some("日本語"));
        assert_eq!(element.attribute("dir"), None);
        assert_eq!(
            node.to_markup().into_string(),
            concat!(
                r#"<div title="é€ &quot;x&quot;" hidden data-ü="ß" alt"#,
                r#" title="second" lang="日本語"></div>"#
            )
        );
        // The iterator counts down as it goes, and stops for good.
        let mut attributes = element.attributes();
        attributes.next();
        assert_eq!(attributes.len(), pairs.len() - 1);
        assert_eq!(attributes.by_ref().count(), pairs.len() - 1);
        assert_eq!(attributes.next(), None);
    }

    #[test]
    fn packed_attributes_take_their_bytes_and_one_byte_for_each_short_length() {
        let attributes = packed(&[("id", "c-a"), ("hidden", ""), ("lang", "é")]);
        // The count, then a name length and a value length per attribute.
        assert_eq!(&*attributes.lens, &[3, 2, 3, 6, 0, 4, 2]);
        assert_eq!(&*attributes.text, "idc-ahiddenlangé");
        assert_eq!(
            attributes.heap_bytes(),
            "idc-ahiddenlangé".len() + 1 + 3 * 2
        );
        let none = PackedAttributes::default();
        assert_eq!(none.heap_bytes(), 0);
        assert_eq!(none.iter().len(), 0);
        assert_eq!(packed(&[]), none);
        let empty_pair = packed(&[("", "")]);
        let empty: Vec<(&str, &str)> = empty_pair
            .iter()
            .map(|attribute| (attribute.name(), attribute.value()))
            .collect();
        assert_eq!(empty, [("", "")]);
        assert_eq!(empty_pair.heap_bytes(), 3);
    }

    #[test]
    fn a_long_value_takes_a_longer_length_and_reads_back_whole() {
        let long = "v".repeat(200_000);
        let attributes = packed(&[("title", &long), ("data-a", "")]);
        // 200 000 needs three bytes of seven bits.
        assert_eq!(&*attributes.lens, &[2, 5, 0xc0, 0x9a, 0x0c, 6, 0]);
        assert_eq!(attributes.heap_bytes(), 5 + 200_000 + 6 + 7);
        let read: Vec<(&str, &str)> = attributes
            .iter()
            .map(|attribute| (attribute.name(), attribute.value()))
            .collect();
        assert_eq!(read, [("title", long.as_str()), ("data-a", "")]);
    }

    #[test]
    fn every_length_reads_back_as_written() {
        let mut lengths = vec![0, 1, 127, 128, 255, 16_383, 16_384, usize::MAX];
        lengths.extend((0..usize::BITS).map(|bit| 1usize << bit));
        lengths.extend((1..usize::BITS).map(|bit| (1usize << bit) - 1));
        #[cfg(target_pointer_width = "64")]
        lengths.extend([1 << 32, (1 << 32) + 5, 5 * (1 << 30)]);
        for n in lengths {
            let mut out = Vec::new();
            push_len(&mut out, n);
            assert_eq!(out.len(), len_bytes(n), "{n}");
            assert!(n == 0 || len_bytes(n) <= n, "{n}");
            out.push(0x2a);
            let mut bytes = out.as_slice();
            assert_eq!(take_len(&mut bytes), n);
            assert_eq!(bytes, [0x2a], "{n} read no further than its own bytes");
        }
        assert_eq!(len_bytes(0), 1);
        assert_eq!(len_bytes(127), 1);
        assert_eq!(len_bytes(128), 2);
        assert_eq!(len_bytes(usize::MAX), usize::BITS.div_ceil(7) as usize);
        // A truncated length reads what is there and stops.
        let mut bytes: &[u8] = &[0x81];
        assert_eq!(take_len(&mut bytes), 1);
        assert!(bytes.is_empty());
        let mut bytes: &[u8] = &[];
        assert_eq!(take_len(&mut bytes), 0);
    }

    #[test]
    fn an_added_rel_is_written_after_the_ref_and_bindings_and_nothing_else_is() {
        // `rel_added` moves only the last attribute; a document's own `rel`
        // earlier in the list stays where it is.
        let node = Node::Element(Box::new(Element {
            tag: &"a",
            attributes: packed(&[("rel", "nofollow"), ("target", "_blank"), ("rel", "x")]),
            rel_added: true,
            reference: Some(String::new().into_boxed_str()),
            events: vec![EventBinding {
                event: "x".into(),
                action: "".into(),
                payload: None,
                debounce: None,
                throttle: None,
            }]
            .into(),
            children: Box::new([]),
        }));
        assert_eq!(
            node.to_markup().into_string(),
            r#"<a rel="nofollow" target="_blank" data-constela-ref data-constela-on-x rel="x"></a>"#
        );
    }

    #[test]
    fn attribute_len_matches_what_the_serializer_writes() {
        let node = Node::Element(Box::new(Element {
            tag: &"a",
            attributes: packed(&[("title", "<\"&'>"), ("hidden", "")]),
            rel_added: false,
            reference: Some("r".into()),
            events: vec![EventBinding {
                event: "click".into(),
                action: "go".into(),
                payload: None,
                debounce: Some(5),
                throttle: None,
            }]
            .into(),
            children: Box::new([]),
        }));
        let Node::Element(element) = &node else {
            unreachable!("built as an element")
        };
        let mut attrs = 0usize;
        element.visit_attributes(|prefix, name, value| {
            attrs += attribute_len(prefix, name, value);
        });
        assert_eq!(
            node.to_markup().into_string().len(),
            "<a>".len() + attrs + "</a>".len()
        );
    }
}
