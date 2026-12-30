//! The lowering table: an evaluated Constela tree to an autumn-view tree.
//!
//! | Evaluated node | When | Becomes |
//! |---|---|---|
//! | text | blank, between blocks | dropped |
//! | text | otherwise | `Text` |
//! | element with `data-view` | a built-in or registered host | that host's view |
//! | `thead`, `tbody`, `tr`, `th`, `td` | in place in a table host | that table's parts |
//! | `summary` | first in a details host, text only, plain | that details' summary |
//! | `h1`, `h2`, `h3` | text only, plain | `Heading` |
//! | `p` | text only, plain | `Text`, toned by `data-view-tone` |
//! | `a` | text only, `href` to this app, plain | `Link` |
//! | `h1` to `h3`, `p`, `a` | as above, but the text is blank | dropped |
//! | `button` | in a form host, no binding, text only, plain | that form's `Submit` |
//! | `button` | one click binding, text only, plain | `Button` through the allowlist |
//! | `div` | plain | its children: one as itself, several in a `Stack` |
//! | island | | its children, in place |
//! | markdown, any other element | | refused: no view holds it |
//!
//! "Plain" means no event binding, no `ref`, and no attribute but `class`
//! and `data-view-*` (a button may also carry `type` and `disabled`, a link
//! `href`). Anything else keeps its meaning only as HTML, so it is refused:
//! a page a model writes draws on every renderer.

use std::collections::BTreeSet;

use crate::{
    Action, Item, Key, Level, Space, Tone, Variant, View, card, empty, heading, is_blank, item,
    link, list, row, stack, stat,
};
use autumn_constela::tree::Node;
use autumn_constela::{Element, EvaluatedUi};

use super::allow::{Carrier, bind};
use super::error::{LowerError, TreePath, codes, excerpt};
use super::form::{FormOffer, submit};
use super::host::{self, BUILTIN, Host, HostAction, MARKER, PROP_PREFIX, RESERVED};
use super::lowering::Lowering;
use super::web_only;

/// The most levels a lowered tree may nest.
///
/// A view level is at most three JSON levels on the wire (a table, which is
/// four, counts as two view levels), and a button adds three more, so the
/// deepest tree stays under `wire::Limits::default()`'s depth of 64 with room
/// for the page around it: the app's region and a stack holding it, served as
/// a page or as an outcome.
pub const MAX_VIEW_DEPTH: usize = 20;

/// The most nodes a lowered tree may hold. It leaves 1 000 of
/// `wire::Limits::default()`'s 10 000 for the page the app builds around
/// the lowered view.
pub const MAX_VIEW_NODES: usize = 9_000;

/// The most bytes a lowered tree may encode to on the wire. It leaves 64 KiB
/// of `wire::Limits::default()`'s 1 MiB for the page the app builds around
/// the lowered view.
pub const MAX_VIEW_BYTES: usize = 960 * 1024;

/// The most structural elements the walk descends through. Transparent
/// `div`s and islands add levels to the walk but none to the view, so this
/// is looser than [`MAX_VIEW_DEPTH`]. It keeps the recursion bounded when an
/// app raises Constela's `RenderLimits::max_depth`.
const MAX_WALK_DEPTH: usize = 64;

/// Lower `ui` with `lowering`.
pub fn lower<A: Action>(ui: &EvaluatedUi, lowering: &Lowering<'_, A>) -> Result<View, LowerError> {
    if !ui.portals().is_empty() {
        return Err(LowerError::one(
            TreePath::portal(0).as_str(),
            codes::PORTAL,
            "a portal names a place in the host page, which a lowered view has no \
             place for; put its content in the body",
        ));
    }
    let walker = Walker {
        lowering,
        form: None,
    };
    let mut views = Vec::new();
    for (index, node) in ui.body().iter().enumerate() {
        walker.lower_into(node, &TreePath::body(index), 0, &mut views)?;
    }
    let view = one_or_stack(views).unwrap_or_else(|| stack(Space::Md, []));
    bound(&view)?;
    wire_bytes(&view)?;
    view.check().map_err(|err| {
        LowerError::one(TreePath::root().as_str(), codes::INVALID, err.to_string())
    })?;
    Ok(view)
}

/// One view as itself, several in a stack, none as nothing.
pub(super) fn one_or_stack(mut views: Vec<View>) -> Option<View> {
    match views.len() {
        0 => None,
        1 => views.pop(),
        _ => Some(stack(Space::Md, views)),
    }
}

/// Refuse a tree over [`MAX_VIEW_DEPTH`] levels or [`MAX_VIEW_NODES`] nodes.
/// App hosts' views count too. A table counts as two levels: its rows and its
/// cells each nest on the wire.
fn bound(view: &View) -> Result<(), LowerError> {
    let mut pending = vec![(view, 1usize)];
    let mut nodes = 0usize;
    while let Some((node, depth)) = pending.pop() {
        nodes = nodes.saturating_add(1);
        if nodes > MAX_VIEW_NODES {
            return Err(LowerError::one(
                "ui",
                codes::TOO_LARGE,
                format!("the lowered view has more than {MAX_VIEW_NODES} nodes"),
            ));
        }
        if depth > MAX_VIEW_DEPTH {
            return Err(LowerError::one(
                "ui",
                codes::TOO_DEEP,
                format!("the lowered view nests deeper than {MAX_VIEW_DEPTH} levels"),
            ));
        }
        let levels = if matches!(node, View::Table { .. }) {
            2
        } else {
            1
        };
        let below = depth.saturating_add(levels);
        pending.extend(node.children().into_iter().map(|child| (child, below)));
    }
    Ok(())
}

/// Refuse a tree that encodes to more than [`MAX_VIEW_BYTES`] on the wire.
///
/// The encoding is counted, not kept, and stops at the bound: a tree of
/// many megabytes costs no more to refuse than one at the bound.
fn wire_bytes(view: &View) -> Result<(), LowerError> {
    let mut budget = Budget {
        used: 0,
        cap: MAX_VIEW_BYTES,
    };
    match serde_json::to_writer(&mut budget, view) {
        Ok(()) => Ok(()),
        Err(_) if budget.used > budget.cap => Err(LowerError::one(
            "ui",
            codes::TOO_LARGE,
            format!(
                "the lowered view is more than {MAX_VIEW_BYTES} bytes on the wire; show less, \
                 or page it"
            ),
        )),
        Err(err) => Err(LowerError::one(
            "ui",
            codes::INVALID,
            format!("the lowered view does not encode: {err}"),
        )),
    }
}

/// A writer that counts what it is given and fails once it passes `cap`.
struct Budget {
    used: usize,
    cap: usize,
}

impl std::io::Write for Budget {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.used = self.used.saturating_add(buf.len());
        if self.used > self.cap {
            return Err(std::io::Error::other("over the byte bound"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub(super) struct Walker<'l, 'a, A> {
    pub(super) lowering: &'l Lowering<'a, A>,
    /// The offer of the form host the walk is in.
    pub(super) form: Option<&'l FormOffer<'l>>,
}

impl<A: Action> Walker<'_, '_, A> {
    /// Lower `node` and push what it becomes onto `out`: nothing, one view,
    /// or (for an island) its children's views.
    pub(super) fn lower_into(
        &self,
        node: &Node,
        path: &TreePath,
        depth: usize,
        out: &mut Vec<View>,
    ) -> Result<(), LowerError> {
        if depth > MAX_WALK_DEPTH {
            return Err(LowerError::one(
                path.as_str(),
                codes::TOO_DEEP,
                format!(
                    "the document nests hosts and plain elements deeper than {MAX_WALK_DEPTH} levels"
                ),
            ));
        }
        match node {
            Node::Text(text) => {
                if !is_blank(text) {
                    out.push(crate::text(&**text));
                }
            }
            Node::Element(element) => {
                if let Some(view) = self.element(node, element, path, depth)? {
                    out.push(view);
                }
            }
            Node::Island(island) => {
                for (index, child) in island.children().iter().enumerate() {
                    self.lower_into(child, &path.child(index), depth.saturating_add(1), out)?;
                }
            }
            Node::Markup(_) => return Err(web_only::refuse(node, path)),
            _ => {
                return Err(LowerError::one(
                    path.as_str(),
                    codes::UNSUPPORTED_NODE,
                    "a node kind this version of the lowering does not know",
                ));
            }
        }
        Ok(())
    }

    /// Lower an element by the table in the module docs.
    fn element(
        &self,
        node: &Node,
        element: &Element,
        path: &TreePath,
        depth: usize,
    ) -> Result<Option<View>, LowerError> {
        if let Some(name) = element.attribute(MARKER) {
            return self.host(element, name, path, depth).map(Some);
        }
        let lowered = match element.tag() {
            "h1" | "h2" | "h3" if plain(element, &[]) => {
                text_only(element).map(|text| heading(level(element.tag()), text))
            }
            "p" if plain(element, &[]) => match text_only(element) {
                Some(text) => Some(View::Text {
                    text,
                    tone: tone(element, path)?,
                }),
                None => None,
            },
            // A fragment into the `view-` namespace is refused by the
            // web-only scan.
            "a" if plain(element, &["href"])
                && !element
                    .attribute("href")
                    .is_some_and(web_only::targets_view_id) =>
            {
                text_only(element)
                    .zip(element.attribute("href"))
                    .filter(|(_, href)| link("label", *href).check().is_ok())
                    .map(|(label, href)| link(label, href))
            }
            "button" if !element.events().is_empty() => {
                return self.button(element, path).map(Some);
            }
            "button" if plain(element, &["type", "disabled"]) => match self.form {
                Some(form) => return submit(node, element, form, path).map(Some),
                None => None,
            },
            "div" if plain(element, &[]) => {
                return Ok(one_or_stack(self.children(element, path, depth)?));
            }
            _ => None,
        };
        match lowered {
            // Blank text is a fact of the data, not of the document, so it
            // must not refuse the page. It shows nothing, and a heading or a
            // link would have no name.
            Some(
                View::Heading { text, .. }
                | View::Text { text, .. }
                | View::Link { label: text, .. },
            ) if is_blank(&text) => Ok(None),
            Some(view) => Ok(Some(view)),
            None => Err(web_only::refuse(node, path)),
        }
    }

    /// The children of `element`, lowered.
    pub(super) fn children(
        &self,
        element: &Element,
        path: &TreePath,
        depth: usize,
    ) -> Result<Vec<View>, LowerError> {
        let mut out = Vec::new();
        for (index, child) in element.children().iter().enumerate() {
            self.lower_into(child, &path.child(index), depth.saturating_add(1), &mut out)?;
        }
        Ok(out)
    }

    /// A button with a binding: through the allowlist, or refused.
    fn button(&self, element: &Element, path: &TreePath) -> Result<View, LowerError> {
        let unlowered = |why: &str| {
            LowerError::one(
                path.as_str(),
                codes::BINDING_UNLOWERED,
                format!(
                    "this button's binding cannot lower: {why}; a lowered button has one \
                     click binding, only text children, and no attribute but class, type, \
                     disabled and data-view-*"
                ),
            )
        };
        let [binding] = element.events() else {
            return Err(unlowered("it has more than one binding"));
        };
        if binding.event() != "click" {
            return Err(unlowered(&format!(
                "it binds {:?}, and only a click lowers",
                excerpt(binding.event())
            )));
        }
        if !plain_attributes(element, &["type", "disabled"]) {
            let extra = element
                .attributes()
                .map(autumn_constela::Attribute::name)
                .find(|name| !ignorable(name) && !matches!(*name, "type" | "disabled"));
            return Err(unlowered(&extra.map_or_else(
                || "it has a ref".to_owned(),
                |name| format!("it has the attribute {name:?}"),
            )));
        }
        let Some(text) = text_only(element) else {
            return Err(unlowered("its children are not only text"));
        };
        let bound = bind(self.lowering.actions, binding, Carrier::Button)
            .map_err(|(code, message)| LowerError::one(path.as_str(), code, message))?;
        let label = bound.label.map_or(text, str::to_owned);
        if is_blank(&label) {
            return Err(LowerError::one(
                path.as_str(),
                codes::INVALID,
                "a button needs text: it is the button's accessible name",
            ));
        }
        let variant = match bound.variant {
            Some(variant) => variant,
            None => variant(element, path)?,
        };
        Ok(View::Button {
            label,
            // The words after the label in the accessible name. The label,
            // which the app may fix, always comes first.
            about: host::prop(element, "about")
                .filter(|about| !is_blank(about))
                .map(str::to_owned),
            variant,
            action: bound.action,
            disabled: element.attribute("disabled").is_some(),
        })
    }

    /// An element marked `data-view="<name>"`.
    fn host(
        &self,
        element: &Element,
        name: &str,
        path: &TreePath,
        depth: usize,
    ) -> Result<View, LowerError> {
        match name {
            "stack" | "row" => {
                no_bindings(element, name, path)?;
                let gap = gap(element, path)?;
                let children = self.children(element, path, depth)?;
                Ok(if name == "row" {
                    row(gap, children)
                } else {
                    stack(gap, children)
                })
            }
            "card" => {
                no_bindings(element, name, path)?;
                let mut built = card();
                if let Some(title) = host::prop(element, "title").filter(|t| !is_blank(t)) {
                    built = built.title(title);
                }
                if let Some(note) = host::prop(element, "note").filter(|n| !is_blank(n)) {
                    built = built.note(note);
                }
                for child in self.children(element, path, depth)? {
                    built = built.child(child);
                }
                Ok(built.into())
            }
            "list" => {
                no_bindings(element, name, path)?;
                let key = self.prefixed_key(element, path)?;
                let items = self.items(element, &key, path, depth)?;
                Ok(list(key, items))
            }
            "item" => Err(prop_fault(
                path,
                "an item host belongs directly inside a list host",
            )),
            "empty" => {
                no_bindings(element, name, path)?;
                let title = required(element, "title", path)?;
                let body = required(element, "body", path)?;
                if !self.children(element, path, depth)?.is_empty() {
                    return Err(prop_fault(
                        path,
                        "an empty host takes no children; give its text as data-view-title and data-view-body",
                    ));
                }
                Ok(empty(title, body))
            }
            "table" => {
                no_bindings(element, name, path)?;
                self.table(element, path, depth)
            }
            "stat" => {
                no_bindings(element, name, path)?;
                let label = required(element, "label", path)?;
                // A blank value is a fact of the data, so it does not refuse
                // the page.
                let value = host::prop(element, "value")
                    .ok_or_else(|| prop_fault(path, "this host needs data-view-value"))?;
                if !self.children(element, path, depth)?.is_empty() {
                    return Err(prop_fault(
                        path,
                        "a stat host takes no children; give its text as data-view-label and data-view-value",
                    ));
                }
                Ok(stat(label, value))
            }
            "form" => self.form(element, path, depth),
            "input" => {
                no_bindings(element, name, path)?;
                self.input(element, path)
            }
            "details" => {
                no_bindings(element, name, path)?;
                self.details(element, path, depth)
            }
            _ if RESERVED.contains(&name) => Err(LowerError::one(
                path.as_str(),
                codes::HOST_UNKNOWN,
                format!("data-view={name:?} is reserved for a later built-in"),
            )),
            _ => self.app_host(element, name, path, depth),
        }
    }

    /// An element marked with a name the app registered.
    fn app_host(
        &self,
        element: &Element,
        name: &str,
        path: &TreePath,
        depth: usize,
    ) -> Result<View, LowerError> {
        let Some(render) = self.lowering.hosts.get(name) else {
            let known: Vec<String> = BUILTIN
                .iter()
                .copied()
                .chain(self.lowering.hosts.keys().map(host::HostName::as_str))
                .map(|known| format!("{known:?}"))
                .collect();
            return Err(LowerError::one(
                path.as_str(),
                codes::HOST_UNKNOWN,
                format!(
                    "data-view={:?} names no host; the hosts are {}",
                    excerpt(name),
                    known.join(", ")
                ),
            ));
        };
        let children = self.children(element, path, depth)?;
        let mut actions = Vec::new();
        for binding in element.events() {
            let bound = bind(self.lowering.actions, binding, Carrier::Button)
                .map_err(|(code, message)| LowerError::one(path.as_str(), code, message))?;
            actions.push((
                binding.event(),
                HostAction::new(bound.action, bound.variant, bound.label),
            ));
        }
        let fixed: Vec<HostAction<'_>> = actions
            .iter()
            .map(|(_, action)| action)
            .filter(|action| action.variant().is_some() || action.label().is_some())
            .cloned()
            .collect();
        let view = render(Host::new(name, element, children, actions)).map_err(|err| {
            LowerError::one(
                path.as_str(),
                codes::HOST_FAILED,
                format!("host {name:?}: {err}"),
            )
        })?;
        offers_kept(&view, &fixed, name, path)?;
        portable_host(&view, name, path)?;
        Ok(view)
    }

    /// The key of a list, table or details host, under the lowering's prefix.
    pub(super) fn prefixed_key(
        &self,
        element: &Element,
        path: &TreePath,
    ) -> Result<Key, LowerError> {
        let own = required(element, "key", path)?;
        Key::new(own).map_err(|err| key_fault(path, own, &err.to_string()))?;
        Key::new(format!("{}-{own}", self.lowering.key_prefix)).map_err(|err| {
            key_fault(
                path,
                own,
                &format!(
                    "with the page's prefix {:?}, {err}",
                    self.lowering.key_prefix
                ),
            )
        })
    }

    /// A list host's items. Every child must be an item host, possibly
    /// inside islands; blank text between them is dropped.
    fn items(
        &self,
        list: &Element,
        list_key: &Key,
        path: &TreePath,
        depth: usize,
    ) -> Result<Vec<Item>, LowerError> {
        let mut nodes = Vec::new();
        flatten_islands(list.children(), path, &mut nodes);
        let mut seen = BTreeSet::new();
        let mut items = Vec::new();
        for (node, item_path) in nodes {
            let element = match node {
                Node::Text(text) if is_blank(text) => continue,
                Node::Element(element) if element.attribute(MARKER) == Some("item") => element,
                Node::Element(element) => {
                    return Err(prop_fault(
                        &item_path,
                        &format!(
                            "a list host holds only item hosts, not <{}> without data-view=\"item\"",
                            element.tag()
                        ),
                    ));
                }
                _ => {
                    return Err(prop_fault(
                        &item_path,
                        "a list host holds only item hosts, not text or markup",
                    ));
                }
            };
            no_bindings(element, "item", &item_path)?;
            let own = required(element, "key", &item_path)?;
            let key = Key::new(own).map_err(|err| key_fault(&item_path, own, &err.to_string()))?;
            if !seen.insert(key.clone()) {
                return Err(key_fault(
                    &item_path,
                    own,
                    &format!("the list {list_key} already has an item with this key"),
                ));
            }
            let children = self.children(element, &item_path, depth.saturating_add(1))?;
            let view = one_or_stack(children).unwrap_or_else(|| stack(Space::Md, []));
            items.push(item(key, view));
        }
        Ok(items)
    }
}

/// Refuse an app host's view that draws a bound action as a button, or as the
/// submit button of a form, without the variant or label its offer fixes. The app gave a destructive action
/// its look and words; a host that drew it as a harmless primary button
/// labelled by the document would undo that.
fn offers_kept(
    view: &View,
    fixed: &[HostAction<'_>],
    name: &str,
    path: &TreePath,
) -> Result<(), LowerError> {
    if fixed.is_empty() {
        return Ok(());
    }
    // Iterative: the app's view is not bounded until `bound` runs.
    let mut pending = vec![(view, None)];
    while let Some((node, form)) = pending.pop() {
        let form = match node {
            View::Form { action, .. } => Some(action),
            _ => form,
        };
        let drawn = match node {
            View::Button {
                label,
                variant,
                action,
                ..
            } => Some((label, variant, action)),
            View::Submit { label, variant, .. } => form.map(|action| (label, variant, action)),
            _ => None,
        };
        if let Some((label, variant, action)) = drawn
            && let Some(offer) = fixed.iter().find(|offer| {
                offer.action() == action
                    && (offer.variant().is_some_and(|fixed| fixed != *variant)
                        || offer.label().is_some_and(|fixed| fixed != label))
            })
        {
            return Err(LowerError::one(
                path.as_str(),
                codes::HOST_OFFER,
                format!(
                    "host {name:?} draws the action {:?} as a {variant:?} button labelled {:?}, \
                     but the app's offer gives it the variant {:?} and the label {:?}; draw it \
                     with Host::offer and HostAction::button",
                    action.name(),
                    excerpt(label),
                    offer.variant().unwrap_or(*variant),
                    excerpt(offer.label().unwrap_or(label)),
                ),
            ));
        }
        pending.extend(node.children().into_iter().map(|child| (child, form)));
    }
    Ok(())
}

/// Refuse an app host's view that holds `View::Raw`: the host's output gets
/// the same rule as the document's own markup.
fn portable_host(view: &View, name: &str, path: &TreePath) -> Result<(), LowerError> {
    // Iterative: the app's view is not bounded until `bound` runs.
    let mut pending = vec![view];
    while let Some(node) = pending.pop() {
        if matches!(node, View::Raw { .. }) {
            return Err(LowerError::one(
                path.as_str(),
                codes::WEB_ONLY,
                format!(
                    "host {name:?} returns web-only markup, and this page must draw on \
                     every renderer; return portable views from it"
                ),
            ));
        }
        pending.extend(node.children());
    }
    Ok(())
}

/// The children of a list or a part of a table, with every island opened in place, each with its
/// path.
pub(super) fn flatten_islands<'n>(
    nodes: &'n [Node],
    path: &TreePath,
    out: &mut Vec<(&'n Node, TreePath)>,
) {
    // An explicit stack: an island inside an island inside a list is legal,
    // and the walk's own depth bound does not apply here.
    let mut pending: Vec<(&'n Node, TreePath)> = nodes
        .iter()
        .enumerate()
        .rev()
        .map(|(index, node)| (node, path.child(index)))
        .collect();
    while let Some((node, node_path)) = pending.pop() {
        if let Node::Island(island) = node {
            pending.extend(
                island
                    .children()
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, child)| (child, node_path.child(index))),
            );
        } else {
            out.push((node, node_path));
        }
    }
}

/// Whether an attribute is one a lowered element drops without losing
/// meaning: `class`, and the host props.
pub(super) fn ignorable(name: &str) -> bool {
    name == "class" || name.starts_with(PROP_PREFIX)
}

/// Whether `element` has no binding, no ref, and no attribute but the
/// ignorable ones and `extra`.
pub(super) fn plain(element: &Element, extra: &[&str]) -> bool {
    element.events().is_empty() && plain_attributes(element, extra)
}

/// Whether `element` has no ref and no attribute but the ignorable ones and
/// `extra`. Its bindings are not looked at.
fn plain_attributes(element: &Element, extra: &[&str]) -> bool {
    element.element_ref().is_none()
        && element
            .attributes()
            .all(|attribute| ignorable(attribute.name()) || extra.contains(&attribute.name()))
}

/// The concatenated text of `element`'s children, when every child is text.
pub(super) fn text_only(element: &Element) -> Option<String> {
    element
        .children()
        .iter()
        .try_fold(String::new(), |mut text, child| match child {
            Node::Text(piece) => {
                text.push_str(piece);
                Some(text)
            }
            _ => None,
        })
}

fn level(tag: &str) -> Level {
    match tag {
        "h1" => Level::H1,
        "h2" => Level::H2,
        _ => Level::H3,
    }
}

pub(super) fn prop_fault(path: &TreePath, message: &str) -> LowerError {
    LowerError::one(path.as_str(), codes::HOST_PROP, message)
}

pub(super) fn key_fault(path: &TreePath, key: &str, why: &str) -> LowerError {
    LowerError::one(
        path.as_str(),
        codes::KEY,
        format!("key {:?}: {why}", excerpt(key)),
    )
}

/// A prop the host needs.
pub(super) fn required<'e>(
    element: &'e Element,
    name: &str,
    path: &TreePath,
) -> Result<&'e str, LowerError> {
    host::prop(element, name)
        .filter(|value| !is_blank(value))
        .ok_or_else(|| prop_fault(path, &format!("this host needs data-view-{name}")))
}

/// Refuse a binding on a built-in host.
fn no_bindings(element: &Element, name: &str, path: &TreePath) -> Result<(), LowerError> {
    element.events().first().map_or(Ok(()), |binding| {
        Err(LowerError::one(
            path.as_str(),
            codes::BINDING_UNLOWERED,
            format!(
                "the built-in host {name:?} cannot carry the binding {:?} → {:?}; bind a click \
                 on a button inside it",
                excerpt(binding.event()),
                excerpt(binding.action())
            ),
        ))
    })
}

/// `data-view-gap`: one of autumn-view's space names, `md` by default.
fn gap(element: &Element, path: &TreePath) -> Result<Space, LowerError> {
    let Some(value) = host::prop(element, "gap") else {
        return Ok(Space::Md);
    };
    Space::ALL
        .into_iter()
        .find(|space| space.name() == value)
        .ok_or_else(|| {
            prop_fault(
                path,
                &format!(
                    "data-view-gap={:?} is not one of none, xs, sm, md, lg, xl",
                    excerpt(value)
                ),
            )
        })
}

/// `data-view-tone` on a paragraph or a table cell: `default`, `muted`, `strong` or `warning`.
pub(super) fn tone(element: &Element, path: &TreePath) -> Result<Tone, LowerError> {
    match host::prop(element, "tone") {
        None | Some("default") => Ok(Tone::Default),
        Some("muted") => Ok(Tone::Muted),
        Some("strong") => Ok(Tone::Strong),
        Some("warning") => Ok(Tone::Warning),
        Some(other) => Err(prop_fault(
            path,
            &format!(
                "data-view-tone={:?} is not default, muted, strong or warning",
                excerpt(other)
            ),
        )),
    }
}

/// `data-view-variant` on a button whose offer does not fix one.
///
/// The destructive look is the app's to give, with its own label, so a
/// document cannot ask for it.
pub(super) fn variant(element: &Element, path: &TreePath) -> Result<Variant, LowerError> {
    match host::prop(element, "variant") {
        None | Some("primary") => Ok(Variant::Primary),
        Some("secondary") => Ok(Variant::Secondary),
        Some("ghost") => Ok(Variant::Ghost),
        Some("destructive") => Err(prop_fault(
            path,
            "data-view-variant=\"destructive\" is the app's to choose, on its offer; use \
             primary, secondary or ghost",
        )),
        Some(other) => Err(prop_fault(
            path,
            &format!(
                "data-view-variant={:?} is not primary, secondary or ghost",
                excerpt(other)
            ),
        )),
    }
}
